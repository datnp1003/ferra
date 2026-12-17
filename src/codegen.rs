// Ferra codegen v0.1 — Phase 3.
// Lowers the IR to x86-64 assembly (Intel-syntax mnemonics in AT&T
// operand order, as accepted by GNU `as`), System V ABI, Linux ELF.
// The output is assembled with `as` and linked with `ld` by main.rs.
//
// Codegen model — deliberately simple, no register allocation:
// * Every IR temp lives in its own 8-byte stack slot. Values are only
//   held in registers inside a single instruction sequence, never
//   across a call, so calls may clobber all caller-saved registers.
// * All integers are 64-bit slots, whatever their Ferra type (`i32`,
//   `i64`, `u32`, ...). Arithmetic is 64-bit; an `i32` value that
//   overflows 32 bits therefore keeps its 64-bit result instead of
//   wrapping — a documented v0.1 simplification. Comparisons are
//   signed; unsigned ordering is not distinguished yet.
// * Strings are pointers to data laid out as an 8-byte length quad
//   followed by the bytes (see ir::StrLit), so the length is always
//   `*(ptr - 8)` and embedded NULs are preserved. A `&str` literal
//   points at `.rodata`; a `String` points at a heap buffer with the
//   same layout, allocated by `ferra_string_from` (`ferra_alloc`) and
//   freed by `ferra_drop_string` when its owner drops (Phase 5a).
// * `Box<T>` is a pointer to one heap-allocated 8-byte slot
//   (`ferra_box_new` / `ferra_drop_box`, Phase 5a).
// * `Vec<T>` (Phase 5b) is a pointer to a heap header `[len:8]`
//   `[cap:8]` followed by one 8-byte slot per element
//   (`ferra_vec_new` / `ferra_vec_push` / `ferra_drop_vec`); `push`
//   grows the header with `realloc`, doubling capacity. Indexing
//   bounds-checks against the runtime length and panics with exit
//   101.
// * A slice `&[T]` (Phase 5b) is a pointer to a heap-allocated
//   16-byte box `[data_ptr:8][len:8]` (`ferra_slice_new` /
//   `ferra_drop_slice`); it views a Vec's buffer or a stack array
//   and never frees the data.
// * An `Option<T>`/`Result<T, E>` (Phase 7) is a pointer to a heap
//   box `[tag:8][payload:8]` (`ferra_enum_new` / `ferra_drop_box`;
//   the payload is dropped first by the IR's `emit_drop_value`).
//   `None` is tag 0, `Some` tag 1; `Ok` tag 0, `Err` tag 1.
// * `std::env::args()` (Phase 7) reads the OS argv saved by
//   `_start` into the `.bss` globals `ferra_argc`/`ferra_argv` and
//   builds a `Vec<String>` (`ferra_args`); `std::fs::read_to_string`
//   reads a file into a `Result<String, String>` (`ferra_read_to_string`).
// * Arrays occupy one 8-byte slot per element, consecutive temps
//   below the base temp; indexing bounds-checks and panics with
//   exit 101 (Phase 5a).
// * The runtime is a handful of assembly helpers emitted with the
//   program: decimal printing, bool/string printing, string equality,
//   and a divide-by-zero panic. `_start` calls `main` and exits with
//   its return value (0 when `main` returns `()`).

use crate::ir::*;
use std::fmt::Write as _;

/// Emit the whole program as one assembly text.
pub fn emit(prog: &IrProgram) -> String {
    let mut out = String::new();
    writeln!(out, "    # Ferra v0.1 codegen — x86-64, System V ABI, GNU as").unwrap();
    writeln!(out, "    .text").unwrap();
    writeln!(out, "    .globl _start").unwrap();
    writeln!(out, "_start:").unwrap();
    // Phase 7: save argc/argv for `std::env::args()` (`ferra_args`
    // reads the `.bss` globals `ferra_argc`/`ferra_argv`). At `_start`
    // (%rsp) is argc and 8(%rsp) is argv[0].
    writeln!(out, "    mov (%rsp), %rax").unwrap();
    writeln!(out, "    mov %rax, ferra_argc(%rip)").unwrap();
    writeln!(out, "    lea 8(%rsp), %rax").unwrap();
    writeln!(out, "    mov %rax, ferra_argv(%rip)").unwrap();
    // `std::net` (docs/design/NET.md §1): ignore SIGPIPE, so a write to a
    // closed socket returns an error instead of killing the
    // process. `rt_sigaction` (13): signum 13 (SIGPIPE), a
    // 40-byte `struct sigaction` on the stack (handler =
    // SIG_IGN (1), flags/restorer/mask = 0), no old action,
    // sigsetsize 8.
    writeln!(out, "    sub $40, %rsp").unwrap();
    writeln!(out, "    mov $1, %rdi                  # SIG_IGN").unwrap();
    writeln!(out, "    mov %rdi, (%rsp)").unwrap();
    writeln!(out, "    movq $0, 8(%rsp)").unwrap();
    writeln!(out, "    movq $0, 16(%rsp)").unwrap();
    writeln!(out, "    movq $0, 24(%rsp)").unwrap();
    writeln!(out, "    movq $0, 32(%rsp)").unwrap();
    writeln!(out, "    mov %rsp, %rsi               # act").unwrap();
    writeln!(out, "    mov $13, %rdi                 # SIGPIPE").unwrap();
    writeln!(out, "    xor %edx, %edx                # no oldact").unwrap();
    writeln!(out, "    mov $8, %r10                  # sigsetsize").unwrap();
    writeln!(out, "    mov $13, %rax                 # rt_sigaction").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    add $40, %rsp").unwrap();
    writeln!(out, "    call main").unwrap();
    writeln!(out, "    mov %rax, %rdi        # exit code = main's return value").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out).unwrap();

    for f in &prog.fns {
        emit_fn(&mut out, prog, f, false);
    }

    emit_runtime(&mut out, false);

    // Read-only data: interned strings, then small constants.
    writeln!(out, "    .section .rodata").unwrap();
    writeln!(out, "    .balign 8").unwrap();
    for s in &prog.strings {
        writeln!(out, "    .balign 8").unwrap();
        writeln!(out, "    .quad {}", s.bytes.len()).unwrap();
        writeln!(out, "{}:", s.label).unwrap();
        writeln!(out, "    {}", byte_list(&s.bytes)).unwrap();
    }
    // v4.0: `dyn Trait` vtables (§8.2) — `[kind, drop, method_0, ...]`
    // as `.quad` entries; GNU `as` resolves the function
    // addresses at assembly time, so (unlike the direct emitter)
    // no startup initializer is needed here.
    for (tr, concrete, kind, fns) in &prog.dyn_vtables {
        writeln!(out, "    .balign 8").unwrap();
        writeln!(
            out,
            "__vtable_{}_{}:",
            tr,
            crate::ast::type_mangle(concrete)
        )
        .unwrap();
        writeln!(out, "    .quad {kind}").unwrap();
        for fname in fns {
            writeln!(out, "    .quad {fname}").unwrap();
        }
    }
    writeln!(out, ".Lferra_true:").unwrap();
    writeln!(out, "    {}", byte_list(b"true")).unwrap();
    writeln!(out, ".Lferra_false:").unwrap();
    writeln!(out, "    {}", byte_list(b"false")).unwrap();
    writeln!(out, ".Lferra_nl:").unwrap();
    writeln!(out, "    .byte 10").unwrap();
    writeln!(out, ".Lferra_divzero:").unwrap();
    let divzero = b"attempt to divide by zero\n";
    writeln!(out, "    {}", byte_list(divzero)).unwrap();
    writeln!(out, ".Lferra_index:").unwrap();
    let index = b"index out of bounds\n";
    writeln!(out, "    {}", byte_list(index)).unwrap();
    writeln!(out, ".Lferra_oom:").unwrap();
    let oom = b"out of memory\n";
    writeln!(out, "    {}", byte_list(oom)).unwrap();
    // v1.3: channel panics (see docs/design/V1.3.md §2.4).
    writeln!(out, ".Lferra_chan_closed:").unwrap();
    writeln!(out, "    {}", byte_list(b"send on closed channel\n")).unwrap();
    writeln!(out, ".Lferra_chan_cap:").unwrap();
    writeln!(out, "    {}", byte_list(b"channel capacity must be positive\n")).unwrap();
    // v3.2: `Mutex` poisoning (docs/design/V3.2.md §5.2).
    writeln!(out, ".Lferra_mutex_poisoned:").unwrap();
    writeln!(out, "    {}", byte_list(b"mutex is poisoned\n")).unwrap();
    // Phase 7: the `Err` payloads of `std::fs::read_to_string`,
    // length-prefixed like every other string literal.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 16").unwrap();
    writeln!(out, ".Lferra_open_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot open file")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 16").unwrap();
    writeln!(out, ".Lferra_read_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot read file")).unwrap();
    // B0b: the `Err` payloads of `std::fs::write` /
    // `std::fs::write_bytes` and `std::fs::set_executable`.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 17").unwrap();
    writeln!(out, ".Lferra_write_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot write file")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 22").unwrap();
    writeln!(out, ".Lferra_chmod_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot set executable")).unwrap();
    // v2.0 port (P0): the `Err` payloads of the three new std
    // functions `create_dir_all` / `read_dir` / `current_dir`.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 23").unwrap();
    writeln!(out, ".Lferra_mkdir_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot create directory")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 21").unwrap();
    writeln!(out, ".Lferra_readdir_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot read directory")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 28").unwrap();
    writeln!(out, ".Lferra_getcwd_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot get current directory")).unwrap();
    // v3.4 (docs/design/V3.4.md §7): the `Err` payloads of the
    // two new std functions `remove_file` / `remove_dir`.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 14").unwrap();
    writeln!(out, ".Lferra_notfound_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"file not found")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 18").unwrap();
    writeln!(out, ".Lferra_remove_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot remove file")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 23").unwrap();
    writeln!(out, ".Lferra_rmdir_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot remove directory")).unwrap();
    // LSP port (P0): the `Err` payloads of the two new stdin
    // std functions.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 3").unwrap();
    writeln!(out, ".Lferra_stdin_eof:").unwrap();
    writeln!(out, "    {}", byte_list(b"eof")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 18").unwrap();
    writeln!(out, ".Lferra_stdin_read_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot read stdin")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 17").unwrap();
    writeln!(out, ".Lferra_stdin_size_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid read size")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 14").unwrap();
    writeln!(out, ".Lferra_io_read_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot read fd")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 15").unwrap();
    writeln!(out, ".Lferra_io_write_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot write fd")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 15").unwrap();
    writeln!(out, ".Lferra_io_close_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot close fd")).unwrap();
    // `std::net` (docs/design/NET.md §1.4): the `Err` payloads of the socket
    // builtins, length-prefixed like every other string literal.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 15").unwrap();
    writeln!(out, ".Lferra_net_invalid_addr:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid address")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 19").unwrap();
    writeln!(out, ".Lferra_net_bind_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot bind address")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 14").unwrap();
    writeln!(out, ".Lferra_net_connect_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot connect")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 13").unwrap();
    writeln!(out, ".Lferra_net_accept_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"accept failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 11").unwrap();
    writeln!(out, ".Lferra_net_read_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"read failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 17").unwrap();
    writeln!(out, ".Lferra_net_readsize_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid read size")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 12").unwrap();
    writeln!(out, ".Lferra_net_write_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"write failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 11").unwrap();
    writeln!(out, ".Lferra_net_send_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"send failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 11").unwrap();
    writeln!(out, ".Lferra_net_recv_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"recv failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 13").unwrap();
    writeln!(out, ".Lferra_net_utf8_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid utf-8")).unwrap();
    // v4.2 (docs/design/V4.2.md §1.5/§4.1): the new socket
    // error payloads.
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 15").unwrap();
    writeln!(out, ".Lferra_net_shutdown_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"shutdown failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 16").unwrap();
    writeln!(out, ".Lferra_net_invalid_shutdown:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid shutdown")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 12").unwrap();
    writeln!(out, ".Lferra_net_clone_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"clone failed")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 15").unwrap();
    writeln!(out, ".Lferra_net_invalid_timeout:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid timeout")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 19").unwrap();
    writeln!(out, ".Lferra_net_set_timeout_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot set timeout")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 22").unwrap();
    writeln!(out, ".Lferra_net_set_nb_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot set nonblocking")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 11").unwrap();
    writeln!(out, ".Lferra_net_would_block:").unwrap();
    writeln!(out, "    {}", byte_list(b"would block")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 9").unwrap();
    writeln!(out, ".Lferra_net_timed_out:").unwrap();
    writeln!(out, "    {}", byte_list(b"timed out")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 25").unwrap();
    writeln!(out, ".Lferra_net_local_addr_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"cannot get local address")).unwrap();
    writeln!(out, "    .bss").unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "ferra_numbuf:").unwrap();
    writeln!(out, "    .space 32").unwrap();
    // Phase 7: argc/argv saved by `_start` for `ferra_args`.
    writeln!(out, "ferra_argc:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_argv:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    // Allocator state for `ferra_alloc` / `ferra_free`
    // (docs/design/ALLOC-V2.md): size-class free-list buckets,
    // bump-chunk pointers, the allocator lock word (0 = free),
    // and the quarantine FIFO head/tail/count/bytes.
    writeln!(out, "ferra_buckets:").unwrap();
    writeln!(out, "    .space 5120").unwrap();
    writeln!(out, "ferra_arena_cur:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_arena_end:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_alloc_lock:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_ring:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_head:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_tail:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_count:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_bytes:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    out
}

/// v3.1.0: freestanding `--emit-asm` output (docs/design/V3.1.md §6, §9.2).
///
/// The same program as `emit`, but with no Linux underneath: the
/// generated `_start` sets the stack and halts after `main` returns,
/// the runtime is the freestanding subset (`emit_runtime(out, true)` —
/// bump allocator, halt panics, no `syscall` text anywhere except
/// inside a programmer-written `asm!` block), and the file carries
/// the `.data` runtime state, a `.bss` stack reservation, and the
/// absolute `__ferra_*` symbols. Link with e.g.
/// `ld -Ttext=0x100000 -e _start -o out.elf out.s`.
/// `main.rs` assembles and links this output; the structural checks
/// of §9.2 then run against the produced ELF.
pub struct AsmFreestandingOpts {
    pub text_base: u64,
    pub multiboot: bool,
    pub heap_size: u64,
    pub stack_size: u64,
    /// `"_start"` (program defines `main`) or `"kernel_main"`.
    pub entry: String,
    /// `__ferra_heap_start = <addr>` from a linker script, if any
    /// (default: the end of the `.bss` stack reservation).
    pub heap_start: Option<u64>,
}

pub fn emit_freestanding(prog: &IrProgram, opts: &AsmFreestandingOpts) -> String {
    let mut out = String::new();
    writeln!(out, "    # Ferra v3.1.0 codegen (freestanding) — x86-64, GNU as").unwrap();
    writeln!(out, "    .text").unwrap();
    if opts.multiboot {
        // Multiboot2 header: 60 bytes at the start of `.text`
        // (docs/design/V3.1.md §1.6 — the design says "first 32 bytes" for the
        // fixed part; the full header with the address, entry and
        // end tags is 60 bytes).
        writeln!(out, "__ferra_mb_header:").unwrap();
        writeln!(out, "    .long 0xE85250D6").unwrap();
        writeln!(out, "    .long 0").unwrap();
        writeln!(out, "    .long 60").unwrap();
        writeln!(out, "    .long -(0xE85250D6 + 60)").unwrap();
        writeln!(out, "    .word 2").unwrap();
        writeln!(out, "    .word 0").unwrap();
        writeln!(out, "    .long 24").unwrap();
        writeln!(out, "    .long __ferra_mb_header").unwrap();
        writeln!(out, "    .long __ferra_mb_header").unwrap();
        writeln!(out, "    .long __ferra_load_end").unwrap();
        writeln!(out, "    .long __ferra_bss_end").unwrap();
        writeln!(out, "    .word 3").unwrap();
        writeln!(out, "    .word 0").unwrap();
        writeln!(out, "    .long 12").unwrap();
        writeln!(out, "    .long {}", opts.entry).unwrap();
        writeln!(out, "    .word 0").unwrap();
        writeln!(out, "    .word 0").unwrap();
        writeln!(out, "    .long 8").unwrap();
    }
    if opts.entry == "_start" {
        writeln!(out, "    .globl _start").unwrap();
        writeln!(out, "_start:").unwrap();
        if opts.multiboot {
            // F0 stub contract (docs/design/V3.1.md §6.2): the Multiboot2
            // info pointer arrives in %rbx.
            writeln!(out, "    mov %rbx, __ferra_boot_info(%rip)").unwrap();
        } else {
            writeln!(out, "    movq $0, __ferra_boot_info(%rip)").unwrap();
        }
        writeln!(out, "    mov $__ferra_stack_top, %rsp").unwrap();
        writeln!(out, "    cld").unwrap();
        writeln!(out, "    call main").unwrap();
        writeln!(out, ".Lferra_halt_start:").unwrap();
        writeln!(out, "    hlt").unwrap();
        writeln!(out, "    jmp .Lferra_halt_start").unwrap();
        writeln!(out).unwrap();
    }
    // (kernel_main programs get no generated `_start` — the
    // bootloader jumps straight to `kernel_main`.)

    for f in &prog.fns {
        emit_fn(&mut out, prog, f, true);
    }

    emit_runtime(&mut out, true);

    // Read-only data: interned strings, then the panic-message
    // literals the freestanding panic helpers reference. (The
    // hosted-only `Err` payloads are omitted — their helpers are
    // not emitted in freestanding mode.)
    writeln!(out, "    .section .rodata").unwrap();
    writeln!(out, "    .balign 8").unwrap();
    for s in &prog.strings {
        writeln!(out, "    .balign 8").unwrap();
        writeln!(out, "    .quad {}", s.bytes.len()).unwrap();
        writeln!(out, "{}:", s.label).unwrap();
        writeln!(out, "    {}", byte_list(&s.bytes)).unwrap();
    }
    // v4.0: `dyn Trait` vtables (§8.2) — unreachable in
    // freestanding mode (the checker rejects `dyn` there), but
    // emitted for uniformity so a stray vtable reference can
    // never be an undefined symbol.
    for (tr, concrete, kind, fns) in &prog.dyn_vtables {
        writeln!(out, "    .balign 8").unwrap();
        writeln!(
            out,
            "__vtable_{}_{}:",
            tr,
            crate::ast::type_mangle(concrete)
        )
        .unwrap();
        writeln!(out, "    .quad {kind}").unwrap();
        for fname in fns {
            writeln!(out, "    .quad {fname}").unwrap();
        }
    }
    writeln!(out, ".Lferra_true:").unwrap();
    writeln!(out, "    {}", byte_list(b"true")).unwrap();
    writeln!(out, ".Lferra_false:").unwrap();
    writeln!(out, "    {}", byte_list(b"false")).unwrap();
    writeln!(out, ".Lferra_nl:").unwrap();
    writeln!(out, "    .byte 10").unwrap();
    writeln!(out, ".Lferra_divzero:").unwrap();
    writeln!(out, "    {}", byte_list(b"attempt to divide by zero\n")).unwrap();
    writeln!(out, ".Lferra_index:").unwrap();
    writeln!(out, "    {}", byte_list(b"index out of bounds\n")).unwrap();
    writeln!(out, ".Lferra_oom:").unwrap();
    writeln!(out, "    {}", byte_list(b"out of memory\n")).unwrap();
    writeln!(out, ".Lferra_chan_closed:").unwrap();
    writeln!(out, "    {}", byte_list(b"send on closed channel\n")).unwrap();
    writeln!(out, ".Lferra_chan_cap:").unwrap();
    writeln!(out, "    {}", byte_list(b"channel capacity must be positive\n")).unwrap();
    // v3.2: `Mutex` poisoning (docs/design/V3.2.md §5.2).
    writeln!(out, ".Lferra_mutex_poisoned:").unwrap();
    writeln!(out, "    {}", byte_list(b"mutex is poisoned\n")).unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .quad 13").unwrap();
    writeln!(out, ".Lferra_net_utf8_err:").unwrap();
    writeln!(out, "    {}", byte_list(b"invalid utf-8")).unwrap();

    // Mutable runtime state. `ferra_heap_cur` is initialised to
    // `__ferra_heap_start` at link time, so `kernel_main`
    // programs (which get no generated `_start`) can allocate
    // too.
    writeln!(out, "    .section .data").unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .globl ferra_heap_cur").unwrap();
    writeln!(out, "ferra_heap_cur:").unwrap();
    writeln!(out, "    .quad __ferra_heap_start").unwrap();
    // Allocator v2 state (docs/design/ALLOC-V2.md), zeroed.
    writeln!(out, "ferra_buckets:").unwrap();
    writeln!(out, "    .space 5120").unwrap();
    writeln!(out, "ferra_q_ring:").unwrap();
    writeln!(out, "    .quad ferra_q_ring_buf").unwrap();
    writeln!(out, "ferra_q_head:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_tail:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_count:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "ferra_q_bytes:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "    .globl __ferra_boot_info").unwrap();
    writeln!(out, "__ferra_boot_info:").unwrap();
    writeln!(out, "    .quad 0").unwrap();
    writeln!(out, "    .globl __ferra_panic_info").unwrap();
    writeln!(out, "__ferra_panic_info:").unwrap();
    writeln!(out, "    .space 32").unwrap();
    writeln!(out, "__ferra_load_end:").unwrap();

    // `.bss`: the stack reservation (NOBITS, zero-filled).
    writeln!(out, "    .section .bss").unwrap();
    writeln!(out, "    .balign 8").unwrap();
    writeln!(out, "    .globl ferra_q_ring_buf").unwrap();
    writeln!(out, "ferra_q_ring_buf:").unwrap();
    writeln!(out, "    .space 2097152").unwrap();
    writeln!(out, "    .globl __ferra_stack").unwrap();
    writeln!(out, "__ferra_stack:").unwrap();
    writeln!(out, "    .space {}", opts.stack_size).unwrap();
    writeln!(out, "    .globl __ferra_bss_end").unwrap();
    writeln!(out, "__ferra_bss_end:").unwrap();

    // Absolute layout symbols (docs/design/V3.1.md §6): the stack top and
    // the heap bounds. Defined after the sections so the
    // assembler sees the labels they depend on.
    writeln!(out, "    .globl __ferra_stack_top").unwrap();
    writeln!(out, "__ferra_stack_top = __ferra_bss_end").unwrap();
    writeln!(out, "    .globl __ferra_heap_start").unwrap();
    match opts.heap_start {
        Some(addr) => {
            writeln!(out, "__ferra_heap_start = {addr}").unwrap();
        }
        None => {
            writeln!(out, "__ferra_heap_start = __ferra_bss_end").unwrap();
        }
    }
    writeln!(out, "    .globl __ferra_heap_end").unwrap();
    writeln!(out, "__ferra_heap_end = __ferra_heap_start + {}", opts.heap_size).unwrap();
    let _ = opts.text_base;
    out
}

/// `.byte 104, 101, ...` for arbitrary bytes — no escaping worries,
/// embedded NULs included.
fn byte_list(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return ".byte 0".to_string();
    }
    let mut s = String::from(".byte ");
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        let _ = write!(s, "{b}");
    }
    s
}

/// Stack slot of a temp: temp `t` lives at `-8*(t+1)(%rbp)`.
fn slot(t: Temp) -> String {
    format!("-{}(%rbp)", 8 * (t as usize + 1))
}

const ARG_REGS: [&str; 6] = ["%rdi", "%rsi", "%rdx", "%rcx", "%r8", "%r9"];

fn emit_fn(out: &mut String, prog: &IrProgram, f: &IrFn, freestanding: bool) {
    // Frame: one 8-byte slot per temp, rounded up to a multiple of 16
    // so %rsp stays 16-byte aligned at every call (after `push %rbp`
    // it is 0 mod 16, and the frame keeps it there).
    let frame = (f.ntemps as usize * 8).next_multiple_of(16);
    writeln!(out, "    .globl {}", f.name).unwrap();
    writeln!(out, "{}:", f.name).unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    if frame > 4096 {
        // Stack probe (see elf.rs emit_fn): touch every
        // frame page descending so Windows guard-page
        // stack growth is never skipped.
        let mut off = 4096usize;
        while off <= frame {
            writeln!(out, "    orq $0, -{off}(%rbp)").unwrap();
            off += 4096;
        }
    }
    if frame > 0 {
        writeln!(out, "    sub ${frame}, %rsp").unwrap();
    }
    // Incoming arguments: first 6 in registers, the rest on the stack
    // at 16(%rbp), 24(%rbp), ... (above the saved %rbp and return
    // address).
    for (i, t) in f.param_temps.iter().enumerate() {
        if i < 6 {
            writeln!(out, "    mov {}, {}", ARG_REGS[i], slot(*t)).unwrap();
        } else {
            let off = 16 + 8 * (i - 6);
            writeln!(out, "    mov {off}(%rbp), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*t)).unwrap();
        }
    }
    // B0a: a struct/tuple return's hidden out-pointer arrives as an
    // extra last argument, after all declared parameters.
    if let Some(t) = f.ret_ptr_temp {
        let i = f.param_temps.len();
        if i < 6 {
            writeln!(out, "    mov {}, {}", ARG_REGS[i], slot(t)).unwrap();
        } else {
            let off = 16 + 8 * (i - 6);
            writeln!(out, "    mov {off}(%rbp), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(t)).unwrap();
        }
    }
    for ins in &f.instrs {
        emit_instr(out, prog, ins, freestanding);
    }
}

/// v3.1.0: the AT&T `mov` text for a sized load into `%rax`
/// from the address already in `%rax`.
fn emit_sized_load(out: &mut String, size: u8, signed: bool) {
    let line = match (size, signed) {
        (1, false) => "    movzbq (%rax), %rax",
        (1, true) => "    movsbq (%rax), %rax",
        (2, false) => "    movzwq (%rax), %rax",
        (2, true) => "    movswq (%rax), %rax",
        (4, false) => "    movl (%rax), %eax",
        (4, true) => "    movslq (%rax), %rax",
        (8, _) => "    movq (%rax), %rax",
        _ => unreachable!("bad sized-load width {size}"),
    };
    writeln!(out, "{line}").unwrap();
}

/// v3.1.0: the AT&T `mov` text for a sized store of `%rcx` to the
/// address already in `%rax`.
fn emit_sized_store(out: &mut String, size: u8) {
    let line = match size {
        1 => "    movb %cl, (%rax)",
        2 => "    movw %cx, (%rax)",
        4 => "    movl %ecx, (%rax)",
        8 => "    movq %rcx, (%rax)",
        _ => unreachable!("bad sized-store width {size}"),
    };
    writeln!(out, "{line}").unwrap();
}

/// v3.1.0: the bit width of an asm register name (`al` -> 8,
/// `ax` -> 16, `eax` -> 32, `rax`/`r8` -> 64).
fn asm_reg_width(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with('b') && lower.len() > 1 && lower.as_bytes()[1].is_ascii_digit()
        || matches!(
            lower.as_str(),
            "al" | "cl" | "dl" | "bl" | "spl" | "bpl" | "sil" | "dil"
        )
    {
        return 8;
    }
    if lower.ends_with('w') && lower.len() > 1 && lower.as_bytes()[1].is_ascii_digit()
        || matches!(
            lower.as_str(),
            "ax" | "cx" | "dx" | "bx" | "sp" | "bp" | "si" | "di"
        )
    {
        return 16;
    }
    if lower.ends_with('d') && lower.len() > 1 && lower.as_bytes()[1].is_ascii_digit()
        || matches!(
            lower.as_str(),
            "eax" | "ecx" | "edx" | "ebx" | "esp" | "ebp" | "esi" | "edi"
        )
    {
        return 32;
    }
    64
}

/// v3.1.0: emit an `asm!` block as GNU `as` text. Placeholders are
/// substituted with register names (compiler-chosen `reg`
/// operands are allocated from the same pool as the direct
/// emitter); `const` operands become immediates. The template is
/// Intel syntax, so it is wrapped in `.intel_syntax noprefix` /
/// `.att_syntax` and annotated with its source position.
fn emit_asm_text(
    out: &mut String,
    template: &str,
    operands: &[crate::ir::AsmIrOperand],
    _options: &[String],
) {
    // Allocate registers for `reg` operands, excluding named ones.
    let pool = [
        "rax", "rcx", "rdx", "rbx", "rsi", "rdi", "r8", "r9",
    ];
    let mut used: Vec<&str> = Vec::new();
    let mut subst: Vec<String> = Vec::with_capacity(operands.len());
    for op in operands {
        match op.kind {
            crate::ir::AsmIrOpKind::Const => {
                subst.push(op.const_val.to_string());
            }
            _ => {
                if let Some(name) = &op.reg {
                    used.push(name.as_str());
                    subst.push(name.clone());
                } else {
                    let name = pool
                        .iter()
                        .copied()
                        .find(|c| !used.contains(c))
                        .unwrap_or("rax");
                    used.push(name);
                    subst.push(name.to_string());
                }
            }
        }
    }
    let text = substitute_asm_placeholders(template, &subst);
    // Move `in` values into their registers; `out`/`inout`
    // values are moved back afterwards. (The direct emitter does
    // the same with machine code; here it is asm text.)
    for (op, reg) in operands.iter().zip(subst.iter()) {
        match op.kind {
            crate::ir::AsmIrOpKind::In => {
                writeln!(out, "    mov {}, %{reg}", slot(op.temp))
                    .unwrap();
            }
            crate::ir::AsmIrOpKind::InOut => {
                writeln!(out, "    mov {}, %rax", slot(op.temp)).unwrap();
                writeln!(out, "    mov (%rax), %{reg}").unwrap();
            }
            _ => {}
        }
    }
    writeln!(out, "    # asm! block").unwrap();
    writeln!(out, "    .intel_syntax noprefix").unwrap();
    for line in text.split([';', '\n']) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        writeln!(out, "    {line}").unwrap();
    }
    writeln!(out, "    .att_syntax").unwrap();
    for (op, reg) in operands.iter().zip(subst.iter()) {
        if matches!(
            op.kind,
            crate::ir::AsmIrOpKind::Out
                | crate::ir::AsmIrOpKind::InOut
        ) {
            // Store the register back through the place address.
            // `%rax` holds the address; the value moves via the
            // matching `%rcx` register so the address survives,
            // with the operand's width (`movb`/`movw`/`movl`/
            // `movq` — a bare `mov %al, %rcx` is invalid).
            let width = asm_reg_width(reg);
            let rcx = match width {
                8 => "cl",
                16 => "cx",
                32 => "ecx",
                _ => "rcx",
            };
            let store = match width {
                8 => "movb",
                16 => "movw",
                32 => "movl",
                _ => "movq",
            };
            writeln!(out, "    mov %{reg}, %{rcx}").unwrap();
            writeln!(out, "    mov {}, %rax", slot(op.temp)).unwrap();
            writeln!(out, "    {store} %{rcx}, (%rax)").unwrap();
        }
    }
}

/// v3.1.0: placeholder substitution for `--emit-asm` (same rules as
/// the direct emitter: `{n}` is positional, `{{`/`}}` escape).
/// Invalid placeholders were already rejected by the type
/// checker, so an unknown index falls back to leaving the text
/// untouched.
fn substitute_asm_placeholders(
    template: &str,
    subst: &[String],
) -> String {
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
                    out.push('{');
                    i += 1;
                    continue;
                }
                let idx: usize = num.parse().unwrap_or(usize::MAX);
                match subst.get(idx) {
                    Some(rep) => out.push_str(rep),
                    None => out.push_str(&template[i..=j]),
                }
                i = j + 1;
            }
            b'}' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                    out.push('}');
                    i += 2;
                    continue;
                }
                out.push('}');
                i += 1;
            }
            c => {
                out.push(c as char);
                i += 1;
            }
        }
    }
    out
}

/// v4.8 (docs/design/V4.8.md §6): SIMD emission for the
/// `--emit-asm` path — the same SSE2 sequences as `elf.rs`,
/// as assembly text. A vector value's 16 bytes start at
/// `slot(base + 1)` (lane 0 at the lowest address).
fn simd_vec_slot(base: Temp) -> String {
    slot(base + 1)
}

fn simd_lane_slot(base: Temp, kind: SimdKind, i: usize) -> String {
    let disp = -8 * (base as i64 + 2) + (i * kind.lane_bytes()) as i64;
    format!("{disp}(%rbp)")
}

fn emit_simd(
    out: &mut String,
    dest: Temp,
    op: SimdOp,
    kind: SimdKind,
    a: Temp,
    b: Temp,
    c: Temp,
) {
    use SimdKind::*;
    use SimdOp::*;
    let load = |out: &mut String, xmm: u8, base: Temp| {
        writeln!(out, "    movups {}, %xmm{xmm}", simd_vec_slot(base)).unwrap();
    };
    let store = |out: &mut String, xmm: u8, base: Temp| {
        writeln!(out, "    movups %xmm{xmm}, {}", simd_vec_slot(base)).unwrap();
    };
    match op {
        Add | Sub | Mul | Div
            if kind.is_float() || matches!(op, Add | Sub) =>
        {
            let mnemonic = match (kind, op) {
                (F32x4, Add) => "addps",
                (F32x4, Sub) => "subps",
                (F32x4, Mul) => "mulps",
                (F32x4, Div) => "divps",
                (F64x2, Add) => "addpd",
                (F64x2, Sub) => "subpd",
                (F64x2, Mul) => "mulpd",
                (F64x2, Div) => "divpd",
                (I32x4, Add) => "paddd",
                (I32x4, Sub) => "psubd",
                (I64x2, Add) => "paddq",
                (I64x2, Sub) => "psubq",
                _ => unreachable!("simd arith mnemonic"),
            };
            load(out, 0, a);
            load(out, 1, b);
            writeln!(out, "    {mnemonic} %xmm1, %xmm0").unwrap();
            store(out, 0, dest);
        }
        Mul if kind == I32x4 => {
            // SSE2 pmuludq decomposition (pmulld is SSE4.1).
            load(out, 0, a);
            load(out, 1, b);
            writeln!(out, "    movapd %xmm0, %xmm2").unwrap();
            writeln!(out, "    pshufd $0x31, %xmm2, %xmm2").unwrap();
            writeln!(out, "    movapd %xmm1, %xmm3").unwrap();
            writeln!(out, "    pshufd $0x31, %xmm3, %xmm3").unwrap();
            writeln!(out, "    pmuludq %xmm1, %xmm0").unwrap();
            writeln!(out, "    pmuludq %xmm3, %xmm2").unwrap();
            writeln!(out, "    pshufd $0x08, %xmm0, %xmm0").unwrap();
            writeln!(out, "    pshufd $0x08, %xmm2, %xmm2").unwrap();
            writeln!(out, "    punpckldq %xmm2, %xmm0").unwrap();
            store(out, 0, dest);
        }
        Mul => {
            // i64x2 scalarized.
            for i in 0..2 {
                writeln!(out, "    mov {}, %rax", simd_lane_slot(a, kind, i)).unwrap();
                writeln!(out, "    imul {}, %rax", simd_lane_slot(b, kind, i)).unwrap();
                writeln!(out, "    mov %rax, {}", simd_lane_slot(dest, kind, i)).unwrap();
            }
        }
        Div => {
            for i in 0..kind.lanes() {
                if kind == I32x4 {
                    writeln!(out, "    cmpl $0, {}", simd_lane_slot(b, kind, i)).unwrap();
                    writeln!(out, "    je ferra_panic_divzero").unwrap();
                    writeln!(out, "    movslq {}, %rax", simd_lane_slot(a, kind, i)).unwrap();
                    writeln!(out, "    movslq {}, %rcx", simd_lane_slot(b, kind, i)).unwrap();
                    writeln!(out, "    cqo").unwrap();
                    writeln!(out, "    idiv %rcx").unwrap();
                    writeln!(out, "    mov %eax, {}", simd_lane_slot(dest, kind, i)).unwrap();
                } else {
                    writeln!(out, "    cmpq $0, {}", simd_lane_slot(b, kind, i)).unwrap();
                    writeln!(out, "    je ferra_panic_divzero").unwrap();
                    writeln!(out, "    mov {}, %rax", simd_lane_slot(a, kind, i)).unwrap();
                    writeln!(out, "    mov {}, %rcx", simd_lane_slot(b, kind, i)).unwrap();
                    writeln!(out, "    cmp $-1, %rcx").unwrap();
                    writeln!(out, "    jne 1f").unwrap();
                    writeln!(out, "    neg %rax").unwrap();
                    writeln!(out, "    jmp 2f").unwrap();
                    writeln!(out, "1:  cqo").unwrap();
                    writeln!(out, "    idiv %rcx").unwrap();
                    writeln!(out, "2:  mov %rax, {}", simd_lane_slot(dest, kind, i)).unwrap();
                }
            }
        }
        BitAnd | BitOr | BitXor => {
            let mnemonic = match op {
                BitAnd => "pand",
                BitOr => "por",
                _ => "pxor",
            };
            load(out, 0, a);
            load(out, 1, b);
            writeln!(out, "    {mnemonic} %xmm1, %xmm0").unwrap();
            store(out, 0, dest);
        }
        Neg => {
            if kind.is_float() {
                load(out, 0, a);
                let mask: u64 = if kind == F32x4 {
                    0x8000_0000_8000_0000
                } else {
                    0x8000_0000_0000_0000
                };
                writeln!(out, "    movabs $0x{mask:x}, %rax").unwrap();
                writeln!(out, "    movq %rax, %xmm1").unwrap();
                writeln!(out, "    punpcklqdq %xmm1, %xmm1").unwrap();
                let mnemonic = if kind == F32x4 { "xorps" } else { "xorpd" };
                writeln!(out, "    {mnemonic} %xmm1, %xmm0").unwrap();
                store(out, 0, dest);
            } else {
                writeln!(out, "    pxor %xmm0, %xmm0").unwrap();
                load(out, 1, a);
                let mnemonic = if kind == I32x4 { "psubd" } else { "psubq" };
                writeln!(out, "    {mnemonic} %xmm1, %xmm0").unwrap();
                store(out, 0, dest);
            }
        }
        CmpEq | CmpNe | CmpLt | CmpLe | CmpGt | CmpGe => {
            if kind.is_float() {
                let (swap, imm) = match op {
                    CmpEq => (false, 0),
                    CmpLt => (false, 1),
                    CmpLe => (false, 2),
                    CmpNe => (false, 4),
                    CmpGt => (true, 1),
                    _ => (true, 2),
                };
                let (lhs, rhs) = if swap { (b, a) } else { (a, b) };
                load(out, 0, lhs);
                load(out, 1, rhs);
                let mnemonic = if kind == F32x4 { "cmpps" } else { "cmppd" };
                writeln!(out, "    {mnemonic} ${imm}, %xmm1, %xmm0").unwrap();
                store(out, 0, dest);
            } else if kind == I32x4 {
                let (swap, mnemonic, invert) = match op {
                    CmpEq => (false, "pcmpeqd", false),
                    CmpNe => (false, "pcmpeqd", true),
                    CmpGt => (false, "pcmpgtd", false),
                    CmpLt => (true, "pcmpgtd", false),
                    CmpLe => (false, "pcmpgtd", true),
                    _ => (true, "pcmpgtd", true),
                };
                let (lhs, rhs) = if swap { (b, a) } else { (a, b) };
                load(out, 0, lhs);
                load(out, 1, rhs);
                writeln!(out, "    {mnemonic} %xmm1, %xmm0").unwrap();
                if invert {
                    writeln!(out, "    pcmpeqd %xmm1, %xmm1").unwrap();
                    writeln!(out, "    pxor %xmm1, %xmm0").unwrap();
                }
                store(out, 0, dest);
            } else {
                let setcc = match op {
                    CmpEq => "sete",
                    CmpNe => "setne",
                    CmpLt => "setl",
                    CmpLe => "setle",
                    CmpGt => "setg",
                    _ => "setge",
                };
                for i in 0..2 {
                    writeln!(out, "    mov {}, %rax", simd_lane_slot(a, kind, i)).unwrap();
                    writeln!(out, "    cmp {}, %rax", simd_lane_slot(b, kind, i)).unwrap();
                    writeln!(out, "    {setcc} %al").unwrap();
                    writeln!(out, "    movzbq %al, %rax").unwrap();
                    writeln!(out, "    neg %rax").unwrap();
                    writeln!(out, "    mov %rax, {}", simd_lane_slot(dest, kind, i)).unwrap();
                }
            }
        }
        Splat => {
            match kind {
                F32x4 => {
                    writeln!(out, "    movsd {}, %xmm0", slot(a)).unwrap();
                    writeln!(out, "    cvtsd2ss %xmm0, %xmm0").unwrap();
                    writeln!(out, "    shufps $0, %xmm0, %xmm0").unwrap();
                }
                F64x2 => {
                    writeln!(out, "    movsd {}, %xmm0", slot(a)).unwrap();
                    writeln!(out, "    unpcklpd %xmm0, %xmm0").unwrap();
                }
                I32x4 => {
                    writeln!(out, "    mov {}, %rax", slot(a)).unwrap();
                    writeln!(out, "    movd %eax, %xmm0").unwrap();
                    writeln!(out, "    pshufd $0, %xmm0, %xmm0").unwrap();
                }
                I64x2 => {
                    writeln!(out, "    mov {}, %rax", slot(a)).unwrap();
                    writeln!(out, "    movq %rax, %xmm0").unwrap();
                    writeln!(out, "    punpcklqdq %xmm0, %xmm0").unwrap();
                }
            }
            store(out, 0, dest);
        }
        Extract => {
            writeln!(out, "    lea {}, %rax", simd_vec_slot(a)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(b)).unwrap();
            writeln!(out, "    lea (%rax,%rcx,{}), %rax", kind.lane_bytes()).unwrap();
            match kind {
                F32x4 => {
                    writeln!(out, "    movss (%rax), %xmm0").unwrap();
                    writeln!(out, "    cvtss2sd %xmm0, %xmm0").unwrap();
                    writeln!(out, "    movsd %xmm0, {}", slot(dest)).unwrap();
                }
                I32x4 => {
                    writeln!(out, "    movslq (%rax), %rax").unwrap();
                    writeln!(out, "    mov %rax, {}", slot(dest)).unwrap();
                }
                _ => {
                    writeln!(out, "    mov (%rax), %rax").unwrap();
                    writeln!(out, "    mov %rax, {}", slot(dest)).unwrap();
                }
            }
        }
        Insert => {
            load(out, 0, a);
            store(out, 0, dest);
            writeln!(out, "    lea {}, %rax", simd_vec_slot(dest)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(b)).unwrap();
            writeln!(out, "    lea (%rax,%rcx,{}), %rax", kind.lane_bytes()).unwrap();
            match kind {
                F32x4 => {
                    writeln!(out, "    movsd {}, %xmm0", slot(c)).unwrap();
                    writeln!(out, "    cvtsd2ss %xmm0, %xmm0").unwrap();
                    writeln!(out, "    movss %xmm0, (%rax)").unwrap();
                }
                I32x4 => {
                    writeln!(out, "    mov {}, %rcx", slot(c)).unwrap();
                    writeln!(out, "    mov %ecx, (%rax)").unwrap();
                }
                _ => {
                    writeln!(out, "    mov {}, %rcx", slot(c)).unwrap();
                    writeln!(out, "    mov %rcx, (%rax)").unwrap();
                }
            }
        }
        ReduceAdd => {
            load(out, 0, a);
            match kind {
                F32x4 => {
                    writeln!(out, "    movaps %xmm0, %xmm1").unwrap();
                    writeln!(out, "    shufps $0x4e, %xmm1, %xmm1").unwrap();
                    writeln!(out, "    addps %xmm1, %xmm0").unwrap();
                    writeln!(out, "    movaps %xmm0, %xmm1").unwrap();
                    writeln!(out, "    shufps $0xb1, %xmm1, %xmm1").unwrap();
                    writeln!(out, "    addps %xmm1, %xmm0").unwrap();
                    writeln!(out, "    cvtss2sd %xmm0, %xmm0").unwrap();
                    writeln!(out, "    movsd %xmm0, {}", slot(dest)).unwrap();
                }
                F64x2 => {
                    writeln!(out, "    movapd %xmm0, %xmm1").unwrap();
                    writeln!(out, "    unpckhpd %xmm1, %xmm1").unwrap();
                    writeln!(out, "    addsd %xmm1, %xmm0").unwrap();
                    writeln!(out, "    movsd %xmm0, {}", slot(dest)).unwrap();
                }
                I32x4 => {
                    writeln!(out, "    pshufd $0x4e, %xmm0, %xmm1").unwrap();
                    writeln!(out, "    paddd %xmm1, %xmm0").unwrap();
                    writeln!(out, "    pshufd $0xb1, %xmm0, %xmm1").unwrap();
                    writeln!(out, "    paddd %xmm1, %xmm0").unwrap();
                    writeln!(out, "    movd %xmm0, %eax").unwrap();
                    writeln!(out, "    movslq %eax, %rax").unwrap();
                    writeln!(out, "    mov %rax, {}", slot(dest)).unwrap();
                }
                I64x2 => {
                    writeln!(out, "    movapd %xmm0, %xmm1").unwrap();
                    writeln!(out, "    punpckhqdq %xmm1, %xmm1").unwrap();
                    writeln!(out, "    paddq %xmm1, %xmm0").unwrap();
                    writeln!(out, "    movq %xmm0, %rax").unwrap();
                    writeln!(out, "    mov %rax, {}", slot(dest)).unwrap();
                }
            }
        }
        Any | All => {
            load(out, 0, a);
            match kind {
                F32x4 => writeln!(out, "    movmskps %xmm0, %eax").unwrap(),
                F64x2 => writeln!(out, "    movmskpd %xmm0, %eax").unwrap(),
                _ => writeln!(out, "    pmovmskb %xmm0, %eax").unwrap(),
            }
            let mask = match kind {
                F32x4 => 0xF,
                F64x2 => 0x3,
                _ => 0xFFFF,
            };
            if op == All {
                writeln!(out, "    cmp ${mask}, %eax").unwrap();
                writeln!(out, "    sete %al").unwrap();
            } else {
                writeln!(out, "    cmp $0, %eax").unwrap();
                writeln!(out, "    setne %al").unwrap();
            }
            writeln!(out, "    movzbq %al, %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(dest)).unwrap();
        }
        Select => {
            load(out, 0, b);
            load(out, 1, a);
            writeln!(out, "    pand %xmm1, %xmm0").unwrap();
            load(out, 2, c);
            writeln!(out, "    pandn %xmm2, %xmm1").unwrap();
            writeln!(out, "    por %xmm1, %xmm0").unwrap();
            store(out, 0, dest);
        }
        Load => {
            writeln!(out, "    mov {}, %rax", slot(a)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(b)).unwrap();
            writeln!(out, "    lea (%rax,%rcx,8), %rax").unwrap();
            for i in 0..kind.lanes() {
                match kind {
                    F32x4 => {
                        writeln!(out, "    movsd {}(%rax), %xmm0", i * 8).unwrap();
                        writeln!(out, "    cvtsd2ss %xmm0, %xmm0").unwrap();
                        writeln!(out, "    movss %xmm0, {}", simd_lane_slot(dest, kind, i)).unwrap();
                    }
                    I32x4 => {
                        writeln!(out, "    mov {}(%rax), %ecx", i * 8).unwrap();
                        writeln!(out, "    mov %ecx, {}", simd_lane_slot(dest, kind, i)).unwrap();
                    }
                    _ => {
                        writeln!(out, "    mov {}(%rax), %rcx", i * 8).unwrap();
                        writeln!(out, "    mov %rcx, {}", simd_lane_slot(dest, kind, i)).unwrap();
                    }
                }
            }
        }
        Store => {
            writeln!(out, "    mov {}, %rax", slot(b)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(c)).unwrap();
            writeln!(out, "    lea (%rax,%rcx,8), %rax").unwrap();
            for i in 0..kind.lanes() {
                match kind {
                    F32x4 => {
                        writeln!(out, "    movss {}, %xmm0", simd_lane_slot(a, kind, i)).unwrap();
                        writeln!(out, "    cvtss2sd %xmm0, %xmm0").unwrap();
                        writeln!(out, "    movsd %xmm0, {}(%rax)", i * 8).unwrap();
                    }
                    I32x4 => {
                        writeln!(out, "    mov {}, %ecx", simd_lane_slot(a, kind, i)).unwrap();
                        writeln!(out, "    movslq %ecx, %rcx").unwrap();
                        writeln!(out, "    mov %rcx, {}(%rax)", i * 8).unwrap();
                    }
                    _ => {
                        writeln!(out, "    mov {}, %rcx", simd_lane_slot(a, kind, i)).unwrap();
                        writeln!(out, "    mov %rcx, {}(%rax)", i * 8).unwrap();
                    }
                }
            }
        }
        Add | Sub | Mul | Div => unreachable!("simd arith dispatch"),
    }
}

fn emit_instr(out: &mut String, prog: &IrProgram, ins: &IrInstr, freestanding: bool) {
    match ins {
        IrInstr::Const { dest, val } => {
            writeln!(out, "    mov ${val}, %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        // v1.1 (floats): the bit pattern goes straight into the
        // slot as an integer — no rodata pool needed.
        IrInstr::FloatConst { dest, bits } => {
            writeln!(out, "    movabs $0x{bits:x}, %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::IntToFloat { dest, src } => {
            writeln!(out, "    cvtsi2sdq {}, %xmm0", slot(*src)).unwrap();
            writeln!(out, "    movsd %xmm0, {}", slot(*dest)).unwrap();
        }
        IrInstr::FloatToInt { dest, src } => {
            writeln!(out, "    movsd {}, %xmm0", slot(*src)).unwrap();
            writeln!(out, "    cvttsd2si %xmm0, %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::FloatToFloat { dest, src } => {
            // `as f32`: round to single precision, then widen back.
            writeln!(out, "    movsd {}, %xmm0", slot(*src)).unwrap();
            writeln!(out, "    cvtsd2ss %xmm0, %xmm0").unwrap();
            writeln!(out, "    cvtss2sd %xmm0, %xmm0").unwrap();
            writeln!(out, "    movsd %xmm0, {}", slot(*dest)).unwrap();
        }
        IrInstr::StrConst { dest, label } => {
            writeln!(out, "    lea {label}(%rip), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::Copy { dest, src } => {
            if dest != src {
                writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
                writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
            }
        }
        IrInstr::Bin {
            dest,
            op,
            lhs,
            rhs,
        } => emit_bin(out, *dest, *op, *lhs, *rhs),
        IrInstr::Un { dest, op, src } => match op {
            IrUnOp::Neg => {
                writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
                writeln!(out, "    neg %rax").unwrap();
                writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
            }
            IrUnOp::NotBool => {
                writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
                writeln!(out, "    xor $1, %rax").unwrap();
                writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
            }
            IrUnOp::NotInt => {
                writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
                writeln!(out, "    not %rax").unwrap();
                writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
            }
            IrUnOp::NegFloat => {
                // `-x` flips the sign bit (so `-0.0` is -0.0, not
                // +0.0 as `0.0 - x` would give).
                writeln!(out, "    movsd {}, %xmm0", slot(*src)).unwrap();
                writeln!(out, "    movabs $0x8000000000000000, %rax").unwrap();
                writeln!(out, "    movq %rax, %xmm1").unwrap();
                writeln!(out, "    xorpd %xmm1, %xmm0").unwrap();
                writeln!(out, "    movsd %xmm0, {}", slot(*dest)).unwrap();
            }
        },
        IrInstr::Load { dest, addr } => {
            writeln!(out, "    mov {}, %rax", slot(*addr)).unwrap();
            writeln!(out, "    mov (%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        // v3.1.0: sized load/store through a raw pointer.
        IrInstr::LoadSized {
            dest,
            addr,
            size,
            signed,
        } => {
            writeln!(out, "    mov {}, %rax", slot(*addr)).unwrap();
            emit_sized_load(out, *size, *signed);
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::StoreSized { addr, src, size } => {
            writeln!(out, "    mov {}, %rcx", slot(*src)).unwrap();
            writeln!(out, "    mov {}, %rax", slot(*addr)).unwrap();
            emit_sized_store(out, *size);
        }
        // v3.1.0: volatile load/store — one `mov` of the right
        // width, annotated `/* volatile */` (docs/design/V3.1.md §4.4).
        IrInstr::VolatileLoad {
            dest,
            src,
            size,
            signed,
        } => {
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            emit_sized_load(out, *size, *signed);
            writeln!(out, "    mov %rax, {}  /* volatile */", slot(*dest))
                .unwrap();
        }
        IrInstr::VolatileStore { src, val, size } => {
            writeln!(out, "    mov {}, %rcx", slot(*val)).unwrap();
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    /* volatile */").unwrap();
            emit_sized_store(out, *size);
        }
        // v4.8: SIMD (docs/design/V4.8.md §6).
        IrInstr::Simd {
            dest,
            op,
            kind,
            a,
            b,
            c,
        } => emit_simd(out, *dest, *op, *kind, *a, *b, *c),
        // v3.1.0: inline asm — passthrough to GNU `as` (docs/design/V3.1.md
        // §5.5): the template is Intel syntax, so it is wrapped
        // in `.intel_syntax noprefix` / `.att_syntax`.
        IrInstr::Asm {
            template,
            operands,
            options,
        } => {
            emit_asm_text(out, template, operands, options);
        }
        IrInstr::Store { addr, src } => {
            writeln!(out, "    mov {}, %rax", slot(*addr)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(*src)).unwrap();
            writeln!(out, "    mov %rcx, (%rax)").unwrap();
        }
        IrInstr::LoadOff { dest, base, offset } => {
            // B0a: dest = *(base + offset).
            writeln!(out, "    mov {}, %rax", slot(*base)).unwrap();
            writeln!(out, "    mov {offset}(%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::StoreOff { base, offset, src } => {
            // B0a: *(base + offset) = src.
            writeln!(out, "    mov {}, %rax", slot(*base)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(*src)).unwrap();
            writeln!(out, "    mov %rcx, {offset}(%rax)").unwrap();
        }
        IrInstr::AddrOf { dest, src } => {
            // Address of src's stack slot: `lea -off(%rbp), %rax`.
            writeln!(out, "    lea {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::FnAddr { dest, name } => {
            // v1.2: address of a thread function, for
            // `ferra_thread_spawn`.
            writeln!(out, "    lea {name}(%rip), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::VTableAddr {
            dest,
            trait_name,
            concrete,
        } => {
            // v4.0: address of the vtable for the (trait,
            // concrete type) pair (§8.2) — a rodata symbol
            // emitted below as `.quad` entries.
            let label = format!(
                "__vtable_{trait_name}_{}",
                crate::ast::type_mangle(concrete)
            );
            writeln!(out, "    lea {label}(%rip), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::StrFrom { dest, src } => {
            // Heap-allocate a length-prefixed copy of a `&str`/`String`.
            writeln!(out, "    mov {}, %rdi", slot(*src)).unwrap();
            writeln!(out, "    call ferra_string_from").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::BoxNew { dest, src } => {
            // Heap-allocate one 8-byte slot and store the value in it.
            writeln!(out, "    mov {}, %rdi", slot(*src)).unwrap();
            writeln!(out, "    call ferra_box_new").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::IndexAddr {
            dest,
            base,
            index,
            len,
        } => {
            // Bounds check first (unsigned: a negative index panics
            // too), then `&base[index]`. Array elements live in
            // consecutive temps below the base slot, so the address is
            // `slot(base) - 8 * index`.
            writeln!(out, "    mov {}, %rax", slot(*index)).unwrap();
            writeln!(out, "    cmp ${len}, %rax").unwrap();
            writeln!(out, "    jae ferra_panic_index").unwrap();
            writeln!(out, "    lea {}, %rax", slot(*base)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(*index)).unwrap();
            writeln!(out, "    shl $3, %rcx").unwrap();
            writeln!(out, "    sub %rcx, %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::StrLen { dest, src } => {
            // Length is the quad immediately before the bytes.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov -8(%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::VecNew { dest } => {
            writeln!(out, "    call ferra_vec_new").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::VecPush { vec, elem } => {
            // `ferra_vec_push` returns the (possibly moved) Vec, so
            // the variable's slot is rewritten with the result.
            writeln!(out, "    mov {}, %rdi", slot(*vec)).unwrap();
            writeln!(out, "    mov {}, %rsi", slot(*elem)).unwrap();
            writeln!(out, "    call ferra_vec_push").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*vec)).unwrap();
        }
        IrInstr::VecLen { dest, src } => {
            // Length is the header's first quad.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov (%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::VecData { dest, src } => {
            // Elements start 16 bytes past the header base.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    add $16, %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::VecIndexAddr {
            dest,
            base,
            index,
        } => {
            // Bounds check against the runtime length (unsigned: a
            // negative index panics too), then `base + 16 + index*8`.
            writeln!(out, "    mov {}, %rax", slot(*base)).unwrap();
            writeln!(out, "    mov (%rax), %rcx").unwrap();
            writeln!(out, "    mov {}, %rdx", slot(*index)).unwrap();
            writeln!(out, "    cmp %rcx, %rdx").unwrap();
            writeln!(out, "    jae ferra_panic_index").unwrap();
            writeln!(out, "    lea 16(%rax,%rdx,8), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::SliceNew {
            dest,
            data,
            len,
            start,
            end,
        } => {
            writeln!(out, "    mov {}, %rdi", slot(*data)).unwrap();
            writeln!(out, "    mov {}, %rsi", slot(*len)).unwrap();
            writeln!(out, "    mov {}, %rdx", slot(*start)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(*end)).unwrap();
            writeln!(out, "    call ferra_slice_new").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::SliceLen { dest, src } => {
            // Length is the box's second quad.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov 8(%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::SliceOfArray {
            dest,
            data,
            len,
            start,
            end,
        } => {
            writeln!(out, "    mov {}, %rdi", slot(*data)).unwrap();
            writeln!(out, "    mov {}, %rsi", slot(*len)).unwrap();
            writeln!(out, "    mov {}, %rdx", slot(*start)).unwrap();
            writeln!(out, "    mov {}, %rcx", slot(*end)).unwrap();
            writeln!(out, "    call ferra_slice_of_array").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::SliceData { dest, src } => {
            // Data pointer is the box's first quad.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov (%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::SliceIndexAddr {
            dest,
            base,
            index,
        } => {
            // Bounds check against the box's length, then
            // `*base + index*8`.
            writeln!(out, "    mov {}, %rax", slot(*base)).unwrap();
            writeln!(out, "    mov 8(%rax), %rcx").unwrap();
            writeln!(out, "    mov {}, %rdx", slot(*index)).unwrap();
            writeln!(out, "    cmp %rcx, %rdx").unwrap();
            writeln!(out, "    jae ferra_panic_index").unwrap();
            writeln!(out, "    mov (%rax), %rax").unwrap();
            writeln!(out, "    lea (%rax,%rdx,8), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::EnumNew {
            dest,
            tag,
            payload,
        } => {
            // Phase 7: a new enum box `[tag:8][payload:8]`
            // (`ferra_enum_new`: tag in %rdi, payload in %rsi).
            writeln!(out, "    mov ${tag}, %rdi").unwrap();
            writeln!(out, "    mov {}, %rsi", slot(*payload)).unwrap();
            writeln!(out, "    call ferra_enum_new").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::EnumTag { dest, src } => {
            // The tag is the box's first quad.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov (%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::EnumPayload { dest, src } => {
            // The payload is the box's second quad.
            writeln!(out, "    mov {}, %rax", slot(*src)).unwrap();
            writeln!(out, "    mov 8(%rax), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::EnumNewMulti {
            dest,
            tag,
            payloads,
        } => {
            // B0a: a new user-enum box `[tag:8][payload slots...]`
            // via `ferra_alloc` (`8 * (1 + payloads.len())` bytes).
            // Payloads are stack slots, so they survive the call.
            let size = 8 * (1 + payloads.len());
            writeln!(out, "    mov ${size}, %rdi").unwrap();
            writeln!(out, "    call ferra_alloc").unwrap();
            writeln!(out, "    test %rax, %rax").unwrap();
            writeln!(out, "    jz ferra_panic_oom").unwrap();
            writeln!(out, "    movq ${tag}, (%rax)").unwrap();
            for (i, p) in payloads.iter().enumerate() {
                let off = 8 + 8 * i;
                writeln!(out, "    mov {}, %rcx", slot(*p)).unwrap();
                writeln!(out, "    mov %rcx, {off}(%rax)").unwrap();
            }
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::StrIndex {
            dest,
            base,
            index,
        } => {
            // Phase 7: the byte at `index` of a `String`/`&str`,
            // zero-extended. Bounds check against the length prefix
            // (unsigned: a negative index panics too).
            writeln!(out, "    mov {}, %rax", slot(*base)).unwrap();
            writeln!(out, "    mov -8(%rax), %rcx").unwrap();
            writeln!(out, "    mov {}, %rdx", slot(*index)).unwrap();
            writeln!(out, "    cmp %rcx, %rdx").unwrap();
            writeln!(out, "    jae ferra_panic_index").unwrap();
            writeln!(out, "    movzbq (%rax,%rdx), %rax").unwrap();
            writeln!(out, "    mov %rax, {}", slot(*dest)).unwrap();
        }
        IrInstr::Drop { src, kind } => {
            // Free the heap value; the helper no-ops on a null pointer
            // and zeroes the slot, so a repeated drop is harmless.
            // Phase 7: an enum box is freed like any other box
            // (`ferra_drop_box` — the IR already dropped the live
            // payload first); a `Vec<String>` drops its elements
            // first (`ferra_drop_vec_string`).
            let helper = match kind {
                DropKind::String => "ferra_drop_string",
                DropKind::Box => "ferra_drop_box",
                DropKind::Vec => "ferra_drop_vec",
                DropKind::Slice => "ferra_drop_slice",
                DropKind::Enum => "ferra_drop_box",
                DropKind::VecStr => "ferra_drop_vec_string",
                // v1.2: unlocking stores 0 to the mutex box's lock
                // word (a null guard is a no-op).
                DropKind::MutexGuard => "ferra_mutex_unlock",
                // v1.3: channel handle drops (both null-safe).
                DropKind::Sender => "ferra_channel_sender_drop",
                DropKind::Receiver => "ferra_channel_receiver_drop",
                // `std::net`: closing the fd (null-safe).
                DropKind::NetSocket => "ferra_net_close",
                // v4.0: a trait object drops via its vtable
                // (the drop function, then freeing the box).
                DropKind::Dyn => "ferra_dyn_drop",
                // v4.11: a closure drops via its environment
                // drop function.
                DropKind::Closure => "ferra_closure_drop",
            };
            writeln!(out, "    mov {}, %rdi", slot(*src)).unwrap();
            writeln!(out, "    call {helper}").unwrap();
            writeln!(out, "    movq $0, {}", slot(*src)).unwrap();
        }
        IrInstr::Call { dest, name, args } => {
            emit_call(out, name, args);
            if let Some(d) = dest {
                writeln!(out, "    mov %rax, {}", slot(*d)).unwrap();
            }
        }
        IrInstr::DynCall {
            dest,
            fn_ptr,
            args,
        } => {
            // v4.0: an indirect call through a function pointer
            // (`dyn Trait` dispatch, §8.2) — the same argument
            // passing as `emit_call`, but the target comes from a
            // temp, loaded into %rax after the arguments are
            // placed (`call *%rax`).
            emit_dyn_call(out, *fn_ptr, args);
            if let Some(d) = dest {
                writeln!(out, "    mov %rax, {}", slot(*d)).unwrap();
            }
        }
        IrInstr::Print { kind, src, stderr } => {
            // v3.1.0: no stdout exists in freestanding mode —
            // halt rather than emit a write syscall.
            if freestanding {
                writeln!(out, "    hlt").unwrap();
                writeln!(out, "    jmp .Lferra_halt").unwrap();
                return;
            }
            let fd = if *stderr { 2 } else { 1 };
            let helper = match kind {
                PrintKind::Int => "ferra_write_i64",
                PrintKind::Bool => "ferra_write_bool",
                PrintKind::Str => "ferra_write_str",
            };
            writeln!(out, "    mov {}, %rdi", slot(*src)).unwrap();
            writeln!(out, "    mov ${fd}, %rsi").unwrap();
            writeln!(out, "    call {helper}").unwrap();
        }
        IrInstr::PrintLit { label, stderr } => {
            if freestanding {
                writeln!(out, "    hlt").unwrap();
                writeln!(out, "    jmp .Lferra_halt").unwrap();
                return;
            }
            let fd = if *stderr { 2 } else { 1 };
            let len = prog
                .str_len(label)
                .expect("internal error: PrintLit label not interned");
            // Inline `write(fd, label, len)` — no helper call needed.
            writeln!(out, "    mov $1, %rax").unwrap();
            writeln!(out, "    mov ${fd}, %rdi").unwrap();
            writeln!(out, "    lea {label}(%rip), %rsi").unwrap();
            writeln!(out, "    mov ${len}, %rdx").unwrap();
            writeln!(out, "    syscall").unwrap();
        }
        IrInstr::PrintNewline { stderr } => {
            if freestanding {
                writeln!(out, "    hlt").unwrap();
                writeln!(out, "    jmp .Lferra_halt").unwrap();
                return;
            }
            let fd = if *stderr { 2 } else { 1 };
            writeln!(out, "    mov $1, %rax").unwrap();
            writeln!(out, "    mov ${fd}, %rdi").unwrap();
            writeln!(out, "    lea .Lferra_nl(%rip), %rsi").unwrap();
            writeln!(out, "    mov $1, %rdx").unwrap();
            writeln!(out, "    syscall").unwrap();
        }
        IrInstr::Jump { label } => {
            writeln!(out, "    jmp .L{label}").unwrap();
        }
        IrInstr::JumpIf { cond, label } => {
            writeln!(out, "    mov {}, %rax", slot(*cond)).unwrap();
            writeln!(out, "    test %rax, %rax").unwrap();
            writeln!(out, "    jnz .L{label}").unwrap();
        }
        IrInstr::JumpIfNot { cond, label } => {
            writeln!(out, "    mov {}, %rax", slot(*cond)).unwrap();
            writeln!(out, "    test %rax, %rax").unwrap();
            writeln!(out, "    jz .L{label}").unwrap();
        }
        IrInstr::Label(l) => {
            writeln!(out, ".L{l}:").unwrap();
        }
        IrInstr::Return { src } => {
            match src {
                Some(t) => writeln!(out, "    mov {}, %rax", slot(*t)).unwrap(),
                None => writeln!(out, "    xor %eax, %eax").unwrap(),
            }
            writeln!(out, "    leave").unwrap();
            writeln!(out, "    ret").unwrap();
        }
        IrInstr::Exit { code } => {
            if freestanding {
                writeln!(out, "    hlt").unwrap();
                writeln!(out, "    jmp .Lferra_halt").unwrap();
                return;
            }
            writeln!(out, "    mov $231, %rax").unwrap();
            writeln!(out, "    mov ${code}, %rdi").unwrap();
            writeln!(out, "    syscall").unwrap();
        }
    }
}

fn emit_bin(out: &mut String, dest: Temp, op: IrBinOp, lhs: Temp, rhs: Temp) {
    let d = slot(dest);
    match op {
        IrBinOp::Add | IrBinOp::Sub | IrBinOp::Mul | IrBinOp::BitAnd | IrBinOp::BitOr
        | IrBinOp::BitXor => {
            let mnemonic = match op {
                IrBinOp::Add => "add",
                IrBinOp::Sub => "sub",
                IrBinOp::Mul => "imul",
                IrBinOp::BitAnd => "and",
                IrBinOp::BitOr => "or",
                IrBinOp::BitXor => "xor",
                _ => unreachable!(),
            };
            writeln!(out, "    mov {}, %rax", slot(lhs)).unwrap();
            writeln!(out, "    {mnemonic} {}, %rax", slot(rhs)).unwrap();
            writeln!(out, "    mov %rax, {d}").unwrap();
        }
        IrBinOp::Div | IrBinOp::Mod => {
            // Division by zero is a panic in Ferra (exit 101), not a
            // SIGFPE: check the divisor first.
            writeln!(out, "    cmpq $0, {}", slot(rhs)).unwrap();
            writeln!(out, "    je ferra_panic_divzero").unwrap();
            writeln!(out, "    mov {}, %rax", slot(lhs)).unwrap();
            writeln!(out, "    cqo").unwrap();
            writeln!(out, "    idivq {}", slot(rhs)).unwrap();
            let reg = if op == IrBinOp::Div { "%rax" } else { "%rdx" };
            writeln!(out, "    mov {reg}, {d}").unwrap();
        }
        IrBinOp::Eq | IrBinOp::Ne | IrBinOp::Lt | IrBinOp::Le | IrBinOp::Gt | IrBinOp::Ge => {
            let setcc = match op {
                IrBinOp::Eq => "sete",
                IrBinOp::Ne => "setne",
                IrBinOp::Lt => "setl",
                IrBinOp::Le => "setle",
                IrBinOp::Gt => "setg",
                IrBinOp::Ge => "setge",
                _ => unreachable!(),
            };
            writeln!(out, "    mov {}, %rax", slot(lhs)).unwrap();
            writeln!(out, "    cmp {}, %rax", slot(rhs)).unwrap();
            writeln!(out, "    {setcc} %al").unwrap();
            writeln!(out, "    movzbq %al, %rax").unwrap();
            writeln!(out, "    mov %rax, {d}").unwrap();
        }
        IrBinOp::Shl | IrBinOp::Shr => {
            let mnemonic = if op == IrBinOp::Shl { "shl" } else { "shr" };
            writeln!(out, "    mov {}, %rcx", slot(rhs)).unwrap();
            writeln!(out, "    mov {}, %rax", slot(lhs)).unwrap();
            writeln!(out, "    {mnemonic} %cl, %rax").unwrap();
            writeln!(out, "    mov %rax, {d}").unwrap();
        }
        IrBinOp::StrEq | IrBinOp::StrNe => {
            writeln!(out, "    mov {}, %rdi", slot(lhs)).unwrap();
            writeln!(out, "    mov {}, %rsi", slot(rhs)).unwrap();
            writeln!(out, "    call ferra_str_eq").unwrap();
            if op == IrBinOp::StrNe {
                writeln!(out, "    xor $1, %rax").unwrap();
            }
            writeln!(out, "    mov %rax, {d}").unwrap();
        }
        // v1.1 (DOGFOOD item 2): lexicographic comparison, -1/0/1.
        IrBinOp::StrCmp => {
            writeln!(out, "    mov {}, %rdi", slot(lhs)).unwrap();
            writeln!(out, "    mov {}, %rsi", slot(rhs)).unwrap();
            writeln!(out, "    call ferra_str_cmp").unwrap();
            writeln!(out, "    mov %rax, {d}").unwrap();
        }
        // v1.1 (floats): f64 arithmetic in %xmm0/%xmm1 (values are
        // f64 bits in the slots). Comparisons use `ucomisd`, which
        // sets PF=1 when unordered (NaN): the primary condition is
        // combined with `setnp` (so NaN comparisons are false) or
        // `setp` for `!=` (so NaN != x is true), per IEEE 754.
        IrBinOp::FAdd | IrBinOp::FSub | IrBinOp::FMul | IrBinOp::FDiv => {
            let mnemonic = match op {
                IrBinOp::FAdd => "addsd",
                IrBinOp::FSub => "subsd",
                IrBinOp::FMul => "mulsd",
                IrBinOp::FDiv => "divsd",
                _ => unreachable!(),
            };
            writeln!(out, "    movsd {}, %xmm0", slot(lhs)).unwrap();
            writeln!(out, "    movsd {}, %xmm1", slot(rhs)).unwrap();
            writeln!(out, "    {mnemonic} %xmm1, %xmm0").unwrap();
            writeln!(out, "    movsd %xmm0, {d}").unwrap();
        }
        IrBinOp::FEq | IrBinOp::FNe | IrBinOp::FLt | IrBinOp::FLe | IrBinOp::FGt
        | IrBinOp::FGe => {
            let (setcc, setpf, combine) = match op {
                IrBinOp::FEq => ("sete", "setnp", "and"),
                IrBinOp::FNe => ("setne", "setp", "or"),
                IrBinOp::FLt => ("setb", "setnp", "and"),
                IrBinOp::FLe => ("setbe", "setnp", "and"),
                IrBinOp::FGt => ("seta", "setnp", "and"),
                IrBinOp::FGe => ("setae", "setnp", "and"),
                _ => unreachable!(),
            };
            writeln!(out, "    movsd {}, %xmm0", slot(lhs)).unwrap();
            writeln!(out, "    movsd {}, %xmm1", slot(rhs)).unwrap();
            writeln!(out, "    ucomisd %xmm1, %xmm0").unwrap();
            writeln!(out, "    {setcc} %al").unwrap();
            writeln!(out, "    {setpf} %cl").unwrap();
            writeln!(out, "    {combine} %cl, %al").unwrap();
            writeln!(out, "    movzbq %al, %rax").unwrap();
            writeln!(out, "    mov %rax, {d}").unwrap();
        }
    }
}

/// Emit a call following the System V ABI: the first 6 arguments in
/// registers, the rest on the stack (with padding so %rsp stays
/// 16-byte aligned at the call).
fn emit_call(out: &mut String, name: &str, args: &[Temp]) {
    let n_stack = args.len().saturating_sub(6);
    // %rsp is 0 mod 16 here; pushing n_stack words must keep it so.
    let pad = if n_stack % 2 == 1 { 8 } else { 0 };
    if pad > 0 {
        writeln!(out, "    sub $8, %rsp").unwrap();
    }
    for arg in args.iter().skip(6).rev() {
        writeln!(out, "    mov {}, %rax", slot(*arg)).unwrap();
        writeln!(out, "    push %rax").unwrap();
    }
    for (i, arg) in args.iter().take(6).enumerate() {
        writeln!(out, "    mov {}, {}", slot(*arg), ARG_REGS[i]).unwrap();
    }
    writeln!(out, "    call {name}").unwrap();
    let cleanup = n_stack * 8 + pad;
    if cleanup > 0 {
        writeln!(out, "    add ${cleanup}, %rsp").unwrap();
    }
}

/// v4.0: an indirect call through the function pointer in the
/// `fn_ptr` temp (`dyn Trait` dispatch, §8.2) — the same
/// argument passing and stack discipline as `emit_call`, but
/// the target is loaded into %rax after the arguments are
/// placed (`call *%rax`).
fn emit_dyn_call(out: &mut String, fn_ptr: Temp, args: &[Temp]) {
    let n_stack = args.len().saturating_sub(6);
    let pad = if n_stack % 2 == 1 { 8 } else { 0 };
    if pad > 0 {
        writeln!(out, "    sub $8, %rsp").unwrap();
    }
    for arg in args.iter().skip(6).rev() {
        writeln!(out, "    mov {}, %rax", slot(*arg)).unwrap();
        writeln!(out, "    push %rax").unwrap();
    }
    for (i, arg) in args.iter().take(6).enumerate() {
        writeln!(out, "    mov {}, {}", slot(*arg), ARG_REGS[i]).unwrap();
    }
    writeln!(out, "    mov {}, %rax", slot(fn_ptr)).unwrap();
    writeln!(out, "    call *%rax").unwrap();
    let cleanup = n_stack * 8 + pad;
    if cleanup > 0 {
        writeln!(out, "    add ${cleanup}, %rsp").unwrap();
    }
}

/// v1.1 (DOGFOOD item 3): `ferra_str_lower` / `ferra_str_upper`
/// (src ptr in `%rdi`): a fresh `String` with ASCII letters mapped
/// to lower/upper case; non-ASCII bytes pass through unchanged.
fn emit_str_case(out: &mut String, lower: bool) {
    let (name, lo, hi, adj_op, pfx) = if lower {
        ("ferra_str_lower", 65, 90, "add", "sl")
    } else {
        ("ferra_str_upper", 97, 122, "sub", "su")
    };
    writeln!(out, "{name}:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # len").unwrap();
    writeln!(out, "    push %rdi                      # save src").unwrap();
    writeln!(out, "    push %rax                      # save len").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # ferra_alloc(len + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # len").unwrap();
    writeln!(out, "    pop %rsi                       # src").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # length prefix").unwrap();
    writeln!(out, "    lea 8(%rax), %r10              # dst = base + 8").unwrap();
    writeln!(out, "    mov %rsi, %r9                  # src").unwrap();
    writeln!(out, "    xor %eax, %eax                 # i = 0").unwrap();
    writeln!(out, ".L{pfx}_loop:").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    jae .L{pfx}_done").unwrap();
    writeln!(out, "    movzbq (%r9,%rax), %r8").unwrap();
    writeln!(out, "    cmp ${lo}, %r8").unwrap();
    writeln!(out, "    jb .L{pfx}_store").unwrap();
    writeln!(out, "    cmp ${hi}, %r8").unwrap();
    writeln!(out, "    ja .L{pfx}_store").unwrap();
    writeln!(out, "    {adj_op} $32, %r8").unwrap();
    writeln!(out, ".L{pfx}_store:").unwrap();
    writeln!(out, "    mov %r8b, (%r10,%rax)").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    jmp .L{pfx}_loop").unwrap();
    writeln!(out, ".L{pfx}_done:").unwrap();
    writeln!(out, "    mov %r10, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
}

/// v1.1 (DOGFOOD item 3): `ferra_char_lower` / `ferra_char_upper`
/// (code point in `%rdi`): the ASCII case mapping, or the input
/// unchanged.
fn emit_char_case(out: &mut String, lower: bool) {
    let (name, lo, hi, adj_op) = if lower {
        ("ferra_char_lower", 65, 90, "add")
    } else {
        ("ferra_char_upper", 97, 122, "sub")
    };
    writeln!(out, "{name}:").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    cmp ${lo}, %rax").unwrap();
    writeln!(out, "    jb .L{name}_done").unwrap();
    writeln!(out, "    cmp ${hi}, %rax").unwrap();
    writeln!(out, "    ja .L{name}_done").unwrap();
    writeln!(out, "    {adj_op} $32, %rax").unwrap();
    writeln!(out, ".L{name}_done:").unwrap();
    writeln!(out, "    ret").unwrap();
}

/// The minimal runtime: printing helpers, string equality, and the
/// divide-by-zero panic. All helpers take their arguments in registers
/// and may clobber caller-saved registers only.
fn emit_runtime(out: &mut String, freestanding: bool) {
    writeln!(out, "    # ---- Ferra runtime (v0.1) ----").unwrap();

    if freestanding {
    writeln!(out, "ferra_alloc:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    add $15, %rax").unwrap();
    writeln!(out, "    and $-8, %rax                  # block total, 8-aligned").unwrap();
    writeln!(out, "    cmp $16, %rax").unwrap();
    writeln!(out, "    jae .Lfa_sz").unwrap();
    writeln!(out, "    mov $16, %rax").unwrap();
    writeln!(out, ".Lfa_sz:").unwrap();
    writeln!(out, "    mov %rax, %rbx                 # rbx = total needed").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lfaa_clsbig").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx                   # exact class: total/8").unwrap();
    writeln!(out, "    jmp .Lfaa_clsdone").unwrap();
    writeln!(out, ".Lfaa_clsbig:").unwrap();
    writeln!(out, "    bsr %rax, %r10").unwrap();
    writeln!(out, "    mov %r10, %rcx").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    shr %cl, %rax").unwrap();
    writeln!(out, "    and $3, %rax").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx                 # 4 subclasses per octave above 4096").unwrap();
    writeln!(out, ".Lfaa_clsdone:").unwrap();
    writeln!(out, "    mov %rcx, %r12                 # r12 = size class").unwrap();
    writeln!(out, ".Lfa_class:").unwrap();
    writeln!(out, "    cmp $640, %r12").unwrap();
    writeln!(out, "    jae .Lfa_bump").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%r12,8), %rdx        # &bucket head").unwrap();
    writeln!(out, "    mov (%rdx), %rsi               # node").unwrap();
    writeln!(out, "    mov $64, %r9                   # scan cap per class").unwrap();
    writeln!(out, ".Lfa_scan:").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    jz .Lfa_next").unwrap();
    writeln!(out, "    mov (%rsi), %rax").unwrap();
    writeln!(out, "    btr $63, %rax                  # clear free-mark").unwrap();
    writeln!(out, "    cmp %rbx, %rax").unwrap();
    writeln!(out, "    jae .Lfa_found").unwrap();
    writeln!(out, "    dec %r9").unwrap();
    writeln!(out, "    jz .Lfa_next").unwrap();
    writeln!(out, "    lea 8(%rsi), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rsi").unwrap();
    writeln!(out, "    jmp .Lfa_scan").unwrap();
    writeln!(out, ".Lfa_next:").unwrap();
    writeln!(out, "    inc %r12").unwrap();
    writeln!(out, "    jmp .Lfa_class").unwrap();
    writeln!(out, ".Lfa_found:").unwrap();
    writeln!(out, "    mov 8(%rsi), %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rdx)               # unlink").unwrap();
    writeln!(out, "    mov (%rsi), %rax").unwrap();
    writeln!(out, "    btr $63, %rax").unwrap();
    writeln!(out, "    mov %rax, %r13").unwrap();
    writeln!(out, "    sub %rbx, %r13                 # remainder").unwrap();
    writeln!(out, "    cmp $32, %r13").unwrap();
    writeln!(out, "    jb .Lfa_whole").unwrap();
    writeln!(out, "    mov %rbx, (%rsi)               # header = needed").unwrap();
    writeln!(out, "    lea (%rsi,%rbx), %rdi          # remainder base (never live)").unwrap();
    writeln!(out, "    mov %r13, %rax").unwrap();
    writeln!(out, "    bts $63, %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)").unwrap();
    writeln!(out, "    mov %r13, %rax").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lfas_clsbig").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx                   # exact class: total/8").unwrap();
    writeln!(out, "    jmp .Lfas_clsdone").unwrap();
    writeln!(out, ".Lfas_clsbig:").unwrap();
    writeln!(out, "    bsr %rax, %r10").unwrap();
    writeln!(out, "    mov %r10, %rcx").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    shr %cl, %rax").unwrap();
    writeln!(out, "    and $3, %rax").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx                 # 4 subclasses per octave above 4096").unwrap();
    writeln!(out, ".Lfas_clsdone:").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%rcx,8), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rax").unwrap();
    writeln!(out, "    mov %rax, 8(%rdi)").unwrap();
    writeln!(out, "    mov %rdi, (%rdx)").unwrap();
    writeln!(out, "    lea 8(%rsi), %rax").unwrap();
    writeln!(out, "    jmp .Lfa_ret").unwrap();
    writeln!(out, ".Lfa_whole:").unwrap();
    writeln!(out, "    mov %r13, %rax").unwrap();
    writeln!(out, "    add %rbx, %rax                 # original block total").unwrap();
    writeln!(out, "    mov %rax, (%rsi)").unwrap();
    writeln!(out, "    lea 8(%rsi), %rax").unwrap();
    writeln!(out, "    jmp .Lfa_ret").unwrap();
    writeln!(out, ".Lfa_bump:").unwrap();
    writeln!(out, "    mov ferra_heap_cur(%rip), %rcx").unwrap();
    writeln!(out, "    mov %rcx, %rsi").unwrap();
    writeln!(out, "    add %rbx, %rcx").unwrap();
    writeln!(out, "    mov $__ferra_heap_end, %r8").unwrap();
    writeln!(out, "    cmp %r8, %rcx").unwrap();
    writeln!(out, "    ja .Lfa_oom").unwrap();
    writeln!(out, "    mov %rbx, (%rsi)").unwrap();
    writeln!(out, "    mov %rcx, ferra_heap_cur(%rip)").unwrap();
    writeln!(out, "    lea 8(%rsi), %rax").unwrap();
    writeln!(out, ".Lfa_ret:").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfa_oom:").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    jmp ferra_panic_oom").unwrap();
    } else {
    // `ferra_alloc` / `ferra_free` / `ferra_realloc`: the
    // program's own allocator — the same design as the direct
    // emitter's (`src/elf.rs`, `emit_alloc`), so the two
    // emitters share one allocation contract and one set of
    // layout assumptions. Allocator v2
    // (docs/design/ALLOC-V2.md): small blocks (total <= 4096)
    // come from size-class free lists (`ferra_buckets`) or a
    // 256 KiB bump chunk (`ferra_arena_cur` /
    // `ferra_arena_end`); larger requests take a fresh
    // page-rounded `mmap` region. Every block stores its
    // total at `[ptr - 8]`, bit 63 marking a freed block;
    // freed small blocks pass through a quarantine FIFO
    // before reuse (use-after-drop safety margin). The whole
    // allocator runs under the `ferra_alloc_lock` futex lock
    // (0 = free, 1 = locked, 2 = locked with a waiter), so
    // two threads allocating at once cannot hand out
    // overlapping blocks (docs/design/NET.md §7 Q16).
    //
    // This used to be libc `malloc` / `free` / `realloc` —
    // but a spawned thread is created with a raw `clone`
    // syscall and no `CLONE_SETTLS`, so it inherits the
    // parent's glibc TLS block, including the per-thread
    // `tcache`: two threads then free into the same tcache
    // and glibc aborts with `double free detected in tcache
    // 2` (docs/design/NET.md §7 Q15/Q16). Using the compiler's own
    // `mmap`-based allocator keeps spawned threads off libc
    // entirely — the asm emitter now calls no libc function
    // at all (the `-lc` link is kept; it is unused).
    // ferra_alloc(size in %rdi) -> %rax: never returns null
    // (an `mmap` failure panics with exit 101). Clobbers
    // rax, rcx, rdx, rsi, rdi, r8, r9, r10, r11; the lock
    // acquire preserves %rdi (the requested size).
    writeln!(out, "ferra_alloc:").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    xchg %eax, ferra_alloc_lock(%rip)").unwrap();
    writeln!(out, "    test %eax, %eax").unwrap();
    writeln!(out, "    jz .Lal_done").unwrap();
    writeln!(out, ".Lal_wait:").unwrap();
    writeln!(out, "    mov $2, %eax").unwrap();
    writeln!(out, "    xchg %eax, ferra_alloc_lock(%rip)").unwrap();
    writeln!(out, "    test %eax, %eax").unwrap();
    writeln!(out, "    jz .Lal_done").unwrap();
    writeln!(out, "    push %rdi                      # save size").unwrap();
    writeln!(out, "    lea ferra_alloc_lock(%rip), %rdi").unwrap();
    writeln!(out, "    xor %esi, %esi                 # FUTEX_WAIT").unwrap();
    writeln!(out, "    mov $2, %edx                   # expected value").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # timeout = NULL").unwrap();
    writeln!(out, "    mov $202, %eax                 # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %rdi").unwrap();
    writeln!(out, "    jmp .Lal_wait").unwrap();
    writeln!(out, ".Lal_done:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    add $15, %rax").unwrap();
    writeln!(out, "    and $-8, %rax                  # block total, 8-aligned").unwrap();
    writeln!(out, "    cmp $16, %rax").unwrap();
    writeln!(out, "    jae .Lal_sz").unwrap();
    writeln!(out, "    mov $16, %rax").unwrap();
    writeln!(out, ".Lal_sz:").unwrap();
    writeln!(out, "    mov %rax, %rbx                 # rbx = total needed").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lalloc_mmap").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lala_clsbig").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx                   # exact class: total/8").unwrap();
    writeln!(out, "    jmp .Lala_clsdone").unwrap();
    writeln!(out, ".Lala_clsbig:").unwrap();
    writeln!(out, "    bsr %rax, %r10").unwrap();
    writeln!(out, "    mov %r10, %rcx").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    shr %cl, %rax").unwrap();
    writeln!(out, "    and $3, %rax").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx                 # 4 subclasses per octave above 4096").unwrap();
    writeln!(out, ".Lala_clsdone:").unwrap();
    writeln!(out, "    mov %rcx, %r12                 # r12 = size class").unwrap();
    writeln!(out, ".Lal_class:").unwrap();
    writeln!(out, "    cmp $513, %r12").unwrap();
    writeln!(out, "    jae .Lal_bump").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%r12,8), %rdx        # &bucket head").unwrap();
    writeln!(out, "    mov (%rdx), %rsi               # node").unwrap();
    writeln!(out, "    mov $64, %r9                   # scan cap per class").unwrap();
    writeln!(out, ".Lal_scan:").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    jz .Lal_next").unwrap();
    writeln!(out, "    mov (%rsi), %rax").unwrap();
    writeln!(out, "    btr $63, %rax                  # clear free-mark").unwrap();
    writeln!(out, "    cmp %rbx, %rax").unwrap();
    writeln!(out, "    jae .Lal_found").unwrap();
    writeln!(out, "    dec %r9").unwrap();
    writeln!(out, "    jz .Lal_next").unwrap();
    writeln!(out, "    lea 8(%rsi), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rsi").unwrap();
    writeln!(out, "    jmp .Lal_scan").unwrap();
    writeln!(out, ".Lal_next:").unwrap();
    writeln!(out, "    inc %r12").unwrap();
    writeln!(out, "    jmp .Lal_class").unwrap();
    writeln!(out, ".Lal_found:").unwrap();
    writeln!(out, "    mov 8(%rsi), %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rdx)               # unlink").unwrap();
    writeln!(out, "    mov (%rsi), %rax").unwrap();
    writeln!(out, "    btr $63, %rax").unwrap();
    writeln!(out, "    mov %rax, %r13").unwrap();
    writeln!(out, "    sub %rbx, %r13                 # remainder").unwrap();
    writeln!(out, "    cmp $32, %r13").unwrap();
    writeln!(out, "    jb .Lal_whole").unwrap();
    writeln!(out, "    mov %rbx, (%rsi)               # header = needed").unwrap();
    writeln!(out, "    lea (%rsi,%rbx), %rdi          # remainder base (never live)").unwrap();
    writeln!(out, "    mov %r13, %rax").unwrap();
    writeln!(out, "    bts $63, %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)").unwrap();
    writeln!(out, "    mov %r13, %rax").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lals_clsbig").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx                   # exact class: total/8").unwrap();
    writeln!(out, "    jmp .Lals_clsdone").unwrap();
    writeln!(out, ".Lals_clsbig:").unwrap();
    writeln!(out, "    bsr %rax, %r10").unwrap();
    writeln!(out, "    mov %r10, %rcx").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    shr %cl, %rax").unwrap();
    writeln!(out, "    and $3, %rax").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx                 # 4 subclasses per octave above 4096").unwrap();
    writeln!(out, ".Lals_clsdone:").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%rcx,8), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rax").unwrap();
    writeln!(out, "    mov %rax, 8(%rdi)").unwrap();
    writeln!(out, "    mov %rdi, (%rdx)").unwrap();
    writeln!(out, "    lea 8(%rsi), %rax").unwrap();
    writeln!(out, "    jmp .Lal_ret").unwrap();
    writeln!(out, ".Lal_whole:").unwrap();
    writeln!(out, "    mov %r13, %rax").unwrap();
    writeln!(out, "    add %rbx, %rax                 # original block total").unwrap();
    writeln!(out, "    mov %rax, (%rsi)").unwrap();
    writeln!(out, "    lea 8(%rsi), %rax").unwrap();
    writeln!(out, "    jmp .Lal_ret").unwrap();
    writeln!(out, ".Lal_bump:").unwrap();
    writeln!(out, "    mov ferra_arena_cur(%rip), %rcx").unwrap();
    writeln!(out, "    mov %rcx, %rsi                 # block base").unwrap();
    writeln!(out, "    add %rbx, %rcx                 # new cur").unwrap();
    writeln!(out, "    mov ferra_arena_end(%rip), %r8").unwrap();
    writeln!(out, "    cmp %r8, %rcx").unwrap();
    writeln!(out, "    ja .Larena_refill").unwrap();
    writeln!(out, "    mov %rbx, (%rsi)").unwrap();
    writeln!(out, "    mov %rcx, ferra_arena_cur(%rip)").unwrap();
    writeln!(out, "    lea 8(%rsi), %rax").unwrap();
    writeln!(out, "    jmp .Lal_ret").unwrap();
    writeln!(out, ".Larena_refill:").unwrap();
    writeln!(out, "    mov ferra_arena_cur(%rip), %rsi").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    jz .Larena_map").unwrap();
    writeln!(out, "    mov ferra_arena_end(%rip), %rax").unwrap();
    writeln!(out, "    sub %rsi, %rax                 # chunk tail size").unwrap();
    writeln!(out, "    cmp $32, %rax").unwrap();
    writeln!(out, "    jb .Larena_map").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    bts $63, %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rsi)               # tail -> free list").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Ltail_clsbig").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx                   # exact class: total/8").unwrap();
    writeln!(out, "    jmp .Ltail_clsdone").unwrap();
    writeln!(out, ".Ltail_clsbig:").unwrap();
    writeln!(out, "    bsr %rax, %r10").unwrap();
    writeln!(out, "    mov %r10, %rcx").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    shr %cl, %rax").unwrap();
    writeln!(out, "    and $3, %rax").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx                 # 4 subclasses per octave above 4096").unwrap();
    writeln!(out, ".Ltail_clsdone:").unwrap();
    writeln!(out, "    cmp $640, %rcx").unwrap();
    writeln!(out, "    jae .Larena_map").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%rcx,8), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rax").unwrap();
    writeln!(out, "    mov %rax, 8(%rsi)").unwrap();
    writeln!(out, "    mov %rsi, (%rdx)").unwrap();
    writeln!(out, ".Larena_map:").unwrap();
    writeln!(out, "    mov $262144, %rsi              # 256 KiB chunk").unwrap();
    writeln!(out, "    xor %edi, %edi                 # addr = 0").unwrap();
    writeln!(out, "    mov $9, %eax                   # mmap").unwrap();
    writeln!(out, "    mov $3, %edx                   # PROT_READ|PROT_WRITE").unwrap();
    writeln!(out, "    mov $0x22, %r10d               # MAP_PRIVATE|MAP_ANONYMOUS").unwrap();
    writeln!(out, "    mov $-1, %r8").unwrap();
    writeln!(out, "    xor %r9d, %r9d                 # offset = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, ferra_arena_cur(%rip)").unwrap();
    writeln!(out, "    lea 262144(%rax), %rcx").unwrap();
    writeln!(out, "    mov %rcx, ferra_arena_end(%rip)").unwrap();
    writeln!(out, "    jmp .Lal_bump").unwrap();
    writeln!(out, ".Lalloc_mmap:").unwrap();
    writeln!(out, "    mov %rbx, %rax").unwrap();
    writeln!(out, "    add $4095, %rax").unwrap();
    writeln!(out, "    and $-4096, %rax               # mapped size").unwrap();
    writeln!(out, "    push %rax                      # save mapped size").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    xor %edi, %edi                 # addr = 0").unwrap();
    writeln!(out, "    mov $9, %eax                   # mmap").unwrap();
    writeln!(out, "    mov $3, %edx                   # PROT_READ|PROT_WRITE").unwrap();
    writeln!(out, "    mov $0x22, %r10d               # MAP_PRIVATE|MAP_ANONYMOUS").unwrap();
    writeln!(out, "    mov $-1, %r8").unwrap();
    writeln!(out, "    xor %r9d, %r9d                 # offset = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %rcx                       # mapped size").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)").unwrap();
    writeln!(out, "    add $8, %rax").unwrap();
    writeln!(out, ".Lal_ret:").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, ".Lalloc_unlock:").unwrap();
    writeln!(out, "    push %rax                      # save result").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    xchg %eax, ferra_alloc_lock(%rip)").unwrap();
    writeln!(out, "    cmp $2, %eax").unwrap();
    writeln!(out, "    jne .Lal_rel_done").unwrap();
    writeln!(out, "    lea ferra_alloc_lock(%rip), %rdi").unwrap();
    writeln!(out, "    mov $1, %esi                   # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %edx                   # wake 1 waiter").unwrap();
    writeln!(out, "    xor %r10d, %r10d").unwrap();
    writeln!(out, "    mov $202, %eax                 # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lal_rel_done:").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_free:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lff_done").unwrap();
    writeln!(out, "    lea -8(%rdi), %rsi             # block base").unwrap();
    writeln!(out, "    mov $__ferra_heap_start, %rax").unwrap();
    writeln!(out, "    cmp %rax, %rsi").unwrap();
    writeln!(out, "    jb .Lff_done                   # not a heap block").unwrap();
    writeln!(out, "    mov $__ferra_heap_end, %rax").unwrap();
    writeln!(out, "    cmp %rax, %rsi").unwrap();
    writeln!(out, "    jae .Lff_done").unwrap();
    writeln!(out, "    mov (%rsi), %rax               # block total").unwrap();
    writeln!(out, "    bt $63, %rax").unwrap();
    writeln!(out, "    jc .Lff_done                   # double free: ignore").unwrap();
    writeln!(out, "    cmp $16, %rax").unwrap();
    writeln!(out, "    jb .Lff_done").unwrap();
    writeln!(out, "    cmp $67108864, %rax").unwrap();
    writeln!(out, "    ja .Lff_done").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    bts $63, %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rsi)               # mark freed (payload untouched)").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, ".Lff_evict_check:").unwrap();
    writeln!(out, "    cmpq $262144, ferra_q_count(%rip)").unwrap();
    writeln!(out, "    jae .Lff_evict").unwrap();
    writeln!(out, "    mov ferra_q_bytes(%rip), %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    cmp $8388608, %rcx").unwrap();
    writeln!(out, "    jbe .Lff_enqueue").unwrap();
    writeln!(out, "    cmpq $0, ferra_q_count(%rip)").unwrap();
    writeln!(out, "    je .Lff_enqueue").unwrap();
    writeln!(out, ".Lff_evict:").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, "    push %rax").unwrap();
    writeln!(out, "    mov ferra_q_ring(%rip), %rdx").unwrap();
    writeln!(out, "    mov ferra_q_head(%rip), %rcx").unwrap();
    writeln!(out, "    mov (%rdx,%rcx,8), %rsi        # evicted block").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    and $262143, %rcx").unwrap();
    writeln!(out, "    mov %rcx, ferra_q_head(%rip)").unwrap();
    writeln!(out, "    decq ferra_q_count(%rip)").unwrap();
    writeln!(out, "    mov (%rsi), %rax").unwrap();
    writeln!(out, "    btr $63, %rax").unwrap();
    writeln!(out, "    sub %rax, ferra_q_bytes(%rip)").unwrap();
    writeln!(out, "    bsr %rax, %rcx").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lff_clsbig_evict").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx").unwrap();
    writeln!(out, "    jmp .Lff_evict_insert").unwrap();
    writeln!(out, ".Lff_clsbig_evict:").unwrap();
    writeln!(out, "    mov %rax, %r10").unwrap();
    writeln!(out, "    bsr %r10, %rcx").unwrap();
    writeln!(out, "    mov %rcx, %r10").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    mov %rax, %rdx").unwrap();
    writeln!(out, "    shr %cl, %rdx").unwrap();
    writeln!(out, "    and $3, %rdx").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rdx, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx").unwrap();
    writeln!(out, ".Lff_evict_insert:").unwrap();
    writeln!(out, "    cmp $640, %rcx").unwrap();
    writeln!(out, "    jae .Lff_evict_done").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%rcx,8), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rax").unwrap();
    writeln!(out, "    mov %rax, 8(%rsi)").unwrap();
    writeln!(out, "    mov %rsi, (%rdx)").unwrap();
    writeln!(out, ".Lff_evict_done:").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    jmp .Lff_evict_check").unwrap();
    writeln!(out, ".Lff_enqueue:").unwrap();
    writeln!(out, "    mov ferra_q_ring(%rip), %rdx").unwrap();
    writeln!(out, "    mov ferra_q_tail(%rip), %rcx").unwrap();
    writeln!(out, "    mov %rsi, (%rdx,%rcx,8)").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    and $262143, %rcx").unwrap();
    writeln!(out, "    mov %rcx, ferra_q_tail(%rip)").unwrap();
    writeln!(out, "    incq ferra_q_count(%rip)").unwrap();
    writeln!(out, "    add %rax, ferra_q_bytes(%rip)").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, ".Lff_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    } else {
    writeln!(out, "ferra_free:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lf_done").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # block total").unwrap();
    writeln!(out, "    bt $63, %rax").unwrap();
    writeln!(out, "    jc .Lf_done                    # double free: ignore").unwrap();
    writeln!(out, "    cmp $16, %rax").unwrap();
    writeln!(out, "    jb .Lf_done").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    xchg %eax, ferra_alloc_lock(%rip)").unwrap();
    writeln!(out, "    test %eax, %eax").unwrap();
    writeln!(out, "    jz .Lfl_done").unwrap();
    writeln!(out, ".Lfl_wait:").unwrap();
    writeln!(out, "    mov $2, %eax").unwrap();
    writeln!(out, "    xchg %eax, ferra_alloc_lock(%rip)").unwrap();
    writeln!(out, "    test %eax, %eax").unwrap();
    writeln!(out, "    jz .Lfl_done").unwrap();
    writeln!(out, "    push %rdi                      # save ptr").unwrap();
    writeln!(out, "    lea ferra_alloc_lock(%rip), %rdi").unwrap();
    writeln!(out, "    xor %esi, %esi                 # FUTEX_WAIT").unwrap();
    writeln!(out, "    mov $2, %edx                   # expected value").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # timeout = NULL").unwrap();
    writeln!(out, "    mov $202, %eax                 # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %rdi").unwrap();
    writeln!(out, "    jmp .Lfl_wait").unwrap();
    writeln!(out, ".Lfl_done:").unwrap();
    writeln!(out, "    lea -8(%rdi), %rsi             # block base").unwrap();
    writeln!(out, "    mov (%rsi), %rax               # block total").unwrap();
    writeln!(out, "    bt $63, %rax").unwrap();
    writeln!(out, "    jc .Lf_unlock                  # double free: ignore").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lf_munmap").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    bts $63, %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rsi)               # mark freed (payload untouched)").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, "    cmpq $0, ferra_q_ring(%rip)").unwrap();
    writeln!(out, "    jne .Lf_have_ring").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    mov %rsi, %rbx").unwrap();
    writeln!(out, "    mov %rax, %r12").unwrap();
    writeln!(out, "    mov $2097152, %rsi").unwrap();
    writeln!(out, "    xor %edi, %edi").unwrap();
    writeln!(out, "    mov $9, %eax").unwrap();
    writeln!(out, "    mov $3, %edx").unwrap();
    writeln!(out, "    mov $0x22, %r10d").unwrap();
    writeln!(out, "    mov $-1, %r8").unwrap();
    writeln!(out, "    xor %r9d, %r9d").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, ferra_q_ring(%rip)").unwrap();
    writeln!(out, "    mov %rbx, %rsi").unwrap();
    writeln!(out, "    mov %r12, %rax").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, ".Lf_have_ring:").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, ".Lf_evict_check:").unwrap();
    writeln!(out, "    cmpq $262144, ferra_q_count(%rip)").unwrap();
    writeln!(out, "    jae .Lf_evict").unwrap();
    writeln!(out, "    mov ferra_q_bytes(%rip), %rcx").unwrap();
    writeln!(out, "    add %rax, %rcx").unwrap();
    writeln!(out, "    cmp $25165824, %rcx").unwrap();
    writeln!(out, "    jbe .Lf_enqueue").unwrap();
    writeln!(out, "    cmpq $0, ferra_q_count(%rip)").unwrap();
    writeln!(out, "    je .Lf_enqueue").unwrap();
    writeln!(out, ".Lf_evict:").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, "    push %rax").unwrap();
    writeln!(out, "    mov ferra_q_ring(%rip), %rdx").unwrap();
    writeln!(out, "    mov ferra_q_head(%rip), %rcx").unwrap();
    writeln!(out, "    mov (%rdx,%rcx,8), %rsi        # evicted block").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    and $262143, %rcx").unwrap();
    writeln!(out, "    mov %rcx, ferra_q_head(%rip)").unwrap();
    writeln!(out, "    decq ferra_q_count(%rip)").unwrap();
    writeln!(out, "    mov (%rsi), %rax").unwrap();
    writeln!(out, "    btr $63, %rax").unwrap();
    writeln!(out, "    sub %rax, ferra_q_bytes(%rip)").unwrap();
    writeln!(out, "    bsr %rax, %rcx").unwrap();
    writeln!(out, "    cmp $4096, %rax").unwrap();
    writeln!(out, "    ja .Lf_clsbig_evict").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    shr $3, %rcx").unwrap();
    writeln!(out, "    jmp .Lf_evict_insert").unwrap();
    writeln!(out, ".Lf_clsbig_evict:").unwrap();
    writeln!(out, "    mov %rax, %r10").unwrap();
    writeln!(out, "    bsr %r10, %rcx").unwrap();
    writeln!(out, "    mov %rcx, %r10").unwrap();
    writeln!(out, "    sub $2, %rcx").unwrap();
    writeln!(out, "    mov %rax, %rdx").unwrap();
    writeln!(out, "    shr %cl, %rdx").unwrap();
    writeln!(out, "    and $3, %rdx").unwrap();
    writeln!(out, "    lea -12(%r10), %rcx").unwrap();
    writeln!(out, "    shl $2, %rcx").unwrap();
    writeln!(out, "    add %rdx, %rcx").unwrap();
    writeln!(out, "    add $513, %rcx").unwrap();
    writeln!(out, ".Lf_evict_insert:").unwrap();
    writeln!(out, "    cmp $640, %rcx").unwrap();
    writeln!(out, "    jae .Lf_evict_done").unwrap();
    writeln!(out, "    lea ferra_buckets(%rip), %rdx").unwrap();
    writeln!(out, "    lea (%rdx,%rcx,8), %rdx").unwrap();
    writeln!(out, "    mov (%rdx), %rax").unwrap();
    writeln!(out, "    mov %rax, 8(%rsi)").unwrap();
    writeln!(out, "    mov %rsi, (%rdx)").unwrap();
    writeln!(out, ".Lf_evict_done:").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    jmp .Lf_evict_check").unwrap();
    writeln!(out, ".Lf_enqueue:").unwrap();
    writeln!(out, "    mov ferra_q_ring(%rip), %rdx").unwrap();
    writeln!(out, "    mov ferra_q_tail(%rip), %rcx").unwrap();
    writeln!(out, "    mov %rsi, (%rdx,%rcx,8)").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    and $262143, %rcx").unwrap();
    writeln!(out, "    mov %rcx, ferra_q_tail(%rip)").unwrap();
    writeln!(out, "    incq ferra_q_count(%rip)").unwrap();
    writeln!(out, "    add %rax, ferra_q_bytes(%rip)").unwrap();
    writeln!(out, "").unwrap();
    writeln!(out, "    jmp .Lf_unlock").unwrap();
    writeln!(out, ".Lf_munmap:").unwrap();
    writeln!(out, "    mov (%rsi), %rsi               # mapped size").unwrap();
    writeln!(out, "    lea -8(%rdi), %rdi             # base").unwrap();
    writeln!(out, "    mov $11, %eax                  # munmap").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lf_unlock:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    xchg %eax, ferra_alloc_lock(%rip)").unwrap();
    writeln!(out, "    cmp $2, %eax").unwrap();
    writeln!(out, "    jne .Lfl_rel_done").unwrap();
    writeln!(out, "    lea ferra_alloc_lock(%rip), %rdi").unwrap();
    writeln!(out, "    mov $1, %esi                   # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %edx                   # wake 1 waiter").unwrap();
    writeln!(out, "    xor %r10d, %r10d").unwrap();
    writeln!(out, "    mov $202, %eax                 # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfl_rel_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lf_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_realloc:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jne .Lre_grow").unwrap();
    writeln!(out, "    mov %rsi, %rdi").unwrap();
    writeln!(out, "    jmp ferra_alloc").unwrap();
    writeln!(out, ".Lre_grow:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rcx             # old block total").unwrap();
    writeln!(out, "    btr $63, %rcx").unwrap();
    writeln!(out, "    sub $8, %rcx                   # old usable size").unwrap();
    writeln!(out, "    cmp %rsi, %rcx").unwrap();
    writeln!(out, "    jb .Lre_alloc                  # old usable < new size: grow").unwrap();
    writeln!(out, "    mov %rdi, %rax                 # fits: keep block in place").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lre_alloc:").unwrap();
    writeln!(out, "    push %rdi                      # save old ptr").unwrap();
    writeln!(out, "    push %rsi                      # save new size").unwrap();
    writeln!(out, "    mov %rsi, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    mov %rax, %r8                  # new ptr").unwrap();
    writeln!(out, "    pop %rsi                       # new size").unwrap();
    writeln!(out, "    pop %r9                        # old ptr").unwrap();
    writeln!(out, "    mov -8(%r9), %rcx              # stored size").unwrap();
    writeln!(out, "    sub $8, %rcx                   # old usable size").unwrap();
    writeln!(out, "    cmp %rsi, %rcx").unwrap();
    writeln!(out, "    jbe .Lre_copy                  # old usable <= new size").unwrap();
    writeln!(out, "    mov %rsi, %rcx                 # copy new size").unwrap();
    writeln!(out, ".Lre_copy:").unwrap();
    writeln!(out, "    mov %r9, %rsi                  # src").unwrap();
    writeln!(out, "    mov %r8, %rdi                  # dst").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    mov %r9, %rdi").unwrap();
    writeln!(out, "    push %r8").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    } else {
    // ferra_realloc(ptr in %rdi, size in %rsi) -> %rax:
    // like libc realloc, but over `ferra_alloc` /
    // `ferra_free`. Copies min(old usable size, new size)
    // bytes. A null pointer behaves like `ferra_alloc`.
    writeln!(out, "ferra_realloc:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jne .Lre_grow").unwrap();
    writeln!(out, "    mov %rsi, %rdi").unwrap();
    writeln!(out, "    jmp ferra_alloc").unwrap();
    writeln!(out, ".Lre_grow:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rcx             # old block total").unwrap();
    writeln!(out, "    btr $63, %rcx").unwrap();
    writeln!(out, "    sub $8, %rcx                   # old usable size").unwrap();
    writeln!(out, "    cmp %rsi, %rcx").unwrap();
    writeln!(out, "    jb .Lre_alloc                  # old usable < new size: grow").unwrap();
    writeln!(out, "    mov %rdi, %rax                 # fits: keep block in place").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lre_alloc:").unwrap();
    writeln!(out, "    push %rdi                      # save old ptr").unwrap();
    writeln!(out, "    push %rsi                      # save new size").unwrap();
    writeln!(out, "    mov %rsi, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    mov %rax, %r8                  # new ptr").unwrap();
    writeln!(out, "    pop %rsi                       # new size").unwrap();
    writeln!(out, "    pop %r9                        # old ptr").unwrap();
    writeln!(out, "    mov -8(%r9), %rcx              # mapped size").unwrap();
    writeln!(out, "    sub $8, %rcx                   # old usable size").unwrap();
    writeln!(out, "    cmp %rsi, %rcx").unwrap();
    writeln!(out, "    jbe .Lre_copy                  # old usable <= new size").unwrap();
    writeln!(out, "    mov %rsi, %rcx                 # copy new size").unwrap();
    writeln!(out, ".Lre_copy:").unwrap();
    writeln!(out, "    mov %r9, %rsi                  # src").unwrap();
    writeln!(out, "    mov %r8, %rdi                  # dst").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    mov %r9, %rdi").unwrap();
    writeln!(out, "    push %r8").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_write_i64(value in %rdi, fd in %rsi): print as decimal.
    // Works on the unsigned magnitude, so INT64_MIN prints correctly.
    writeln!(out, "ferra_write_i64:").unwrap();
    writeln!(out, "    mov %rsi, %r9               # save fd").unwrap();
    writeln!(out, "    lea ferra_numbuf+32(%rip), %r8  # end of buffer").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    mov %rax, %r10              # original, for the sign").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jns .Lwi64_mag").unwrap();
    writeln!(out, "    neg %rax                    # unsigned magnitude").unwrap();
    writeln!(out, ".Lwi64_mag:").unwrap();
    writeln!(out, "    mov $10, %rcx").unwrap();
    writeln!(out, ".Lwi64_loop:").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    div %rcx                    # rax = quot, rdx = rem").unwrap();
    writeln!(out, "    add $48, %dl                # '0' + digit").unwrap();
    writeln!(out, "    dec %r8").unwrap();
    writeln!(out, "    mov %dl, (%r8)").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jnz .Lwi64_loop").unwrap();
    writeln!(out, "    test %r10, %r10").unwrap();
    writeln!(out, "    jns .Lwi64_write").unwrap();
    writeln!(out, "    dec %r8").unwrap();
    writeln!(out, "    movb $45, (%r8)             # '-'").unwrap();
    writeln!(out, ".Lwi64_write:").unwrap();
    writeln!(out, "    mov %r8, %rsi").unwrap();
    writeln!(out, "    lea ferra_numbuf+32(%rip), %rdx").unwrap();
    writeln!(out, "    sub %r8, %rdx               # length").unwrap();
    writeln!(out, "    mov %r9, %rdi").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_write_bool(value in %rdi, fd in %rsi): print "true"/"false".
    writeln!(out, "ferra_write_bool:").unwrap();
    writeln!(out, "    mov %rsi, %r8").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lwb_false").unwrap();
    writeln!(out, "    lea .Lferra_true(%rip), %rsi").unwrap();
    writeln!(out, "    mov $4, %rdx").unwrap();
    writeln!(out, "    jmp .Lwb_write").unwrap();
    writeln!(out, ".Lwb_false:").unwrap();
    writeln!(out, "    lea .Lferra_false(%rip), %rsi").unwrap();
    writeln!(out, "    mov $5, %rdx").unwrap();
    writeln!(out, ".Lwb_write:").unwrap();
    writeln!(out, "    mov %r8, %rdi").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_write_str(ptr in %rdi, fd in %rsi): length is *(ptr - 8).
    writeln!(out, "ferra_write_str:").unwrap();
    writeln!(out, "    mov %rsi, %r8").unwrap();
    writeln!(out, "    mov -8(%rdi), %rdx").unwrap();
    writeln!(out, "    mov %rdi, %rsi").unwrap();
    writeln!(out, "    mov %r8, %rdi").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    // ferra_str_eq(ptr1 in %rdi, ptr2 in %rsi): 1 if the contents are
    // equal, 0 otherwise.
    writeln!(out, "ferra_str_eq:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rcx").unwrap();
    writeln!(out, "    mov -8(%rsi), %rdx").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lseq_false").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, ".Lseq_loop:").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    je .Lseq_true").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %r8").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %r9").unwrap();
    writeln!(out, "    cmp %r9, %r8").unwrap();
    writeln!(out, "    jne .Lseq_false").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    jmp .Lseq_loop").unwrap();
    writeln!(out, ".Lseq_true:").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lseq_false:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    ret").unwrap();

    // v1.1 (DOGFOOD item 2): ferra_str_cmp(ptr1 in %rdi, ptr2 in
    // %rsi): -1/0/1, lexicographic (byte-wise, shorter-is-less on a
    // common prefix).
    writeln!(out, "ferra_str_cmp:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rcx").unwrap();
    writeln!(out, "    mov -8(%rsi), %rdx").unwrap();
    writeln!(out, "    mov %rcx, %r8").unwrap();
    writeln!(out, "    cmp %rdx, %r8").unwrap();
    writeln!(out, "    jbe .Lsc_min").unwrap();
    writeln!(out, "    mov %rdx, %r8").unwrap();
    writeln!(out, ".Lsc_min:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, ".Lsc_loop:").unwrap();
    writeln!(out, "    cmp %r8, %rax").unwrap();
    writeln!(out, "    je .Lsc_len").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %r9").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %r10").unwrap();
    writeln!(out, "    cmp %r10, %r9").unwrap();
    writeln!(out, "    jne .Lsc_diff").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    jmp .Lsc_loop").unwrap();
    writeln!(out, ".Lsc_diff:").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    ja .Lsc_ret").unwrap();
    writeln!(out, "    mov $-1, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lsc_len:").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    je .Lsc_eq").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    ja .Lsc_ret").unwrap();
    writeln!(out, "    mov $-1, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lsc_eq:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, ".Lsc_ret:").unwrap();
    writeln!(out, "    ret").unwrap();

    // v1.1 (DOGFOOD item 3): `ferra_str_lower` / `ferra_str_upper`
    // (src ptr in %rdi): a fresh `String` with ASCII letters mapped
    // to lower/upper case; non-ASCII bytes pass through unchanged.
    emit_str_case(out, true);
    emit_str_case(out, false);

    // v1.1 (DOGFOOD item 3): `ferra_char_lower` /
    // `ferra_char_upper` (code point in %rdi): the ASCII case
    // mapping, or the input unchanged.
    emit_char_case(out, true);
    emit_char_case(out, false);

    if freestanding {
    writeln!(out, "ferra_panic_divzero:").unwrap();
    writeln!(out, "    lea .Lferra_divzero(%rip), %rdi").unwrap();
    writeln!(out, "    mov $26, %rsi").unwrap();
    writeln!(out, "    jmp ferra_panic_halt").unwrap();
    } else {
    // Divide-by-zero panic: message to stderr, exit 101.
    writeln!(out, "ferra_panic_divzero:").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    mov $2, %rdi").unwrap();
    writeln!(out, "    lea .Lferra_divzero(%rip), %rsi").unwrap();
    writeln!(out, "    mov ${}, %rdx", b"attempt to divide by zero\n".len()).unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    mov $101, %rdi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    // Heap helpers (Phase 5a). All of them keep %rsp 16-byte aligned
    // at the `ferra_alloc` call: at a helper's entry %rsp is 8 mod 16, so an
    // odd number of 8-byte pushes (or a `sub $8`) precedes `call`.
    //
    // ferra_string_from(src ptr in %rdi): heap-allocate a copy of a
    // `&str`/`String` — ferra_alloc(len + 8), length prefix, copied bytes —
    // and return the data pointer (same layout as a literal).
    writeln!(out, "ferra_string_from:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # len").unwrap();
    writeln!(out, "    push %rdi                      # save src").unwrap();
    writeln!(out, "    push %rax                      # save len").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # ferra_alloc(len + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # len").unwrap();
    writeln!(out, "    pop %rsi                       # src").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # length prefix").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # dst = base + 8").unwrap();
    writeln!(out, "    rep movsb                      # copy len bytes").unwrap();
    writeln!(out, "    lea 8(%rax), %rax              # return data pointer").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_box_new(value in %rdi): ferra_alloc(8), store the value, return
    // the pointer.
    writeln!(out, "ferra_box_new:").unwrap();
    writeln!(out, "    push %rdi                      # save value").unwrap();
    writeln!(out, "    mov $8, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    pop %rcx                       # value").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_drop_string(ptr in %rdi): free(ptr - 8). A null pointer is
    // a no-op (a zero-initialised `String` is never freed, but the
    // check makes the helper safe to call on any slot).
    writeln!(out, "ferra_drop_string:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lds_done").unwrap();
    writeln!(out, "    sub $8, %rdi                   # base = ptr - 8").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, ".Lds_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_drop_box(ptr in %rdi): free(ptr). A null pointer is a
    // no-op.
    writeln!(out, "ferra_drop_box:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Ldb_done").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, ".Ldb_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // Vec helpers (Phase 5b). A Vec is a heap header `[len:8]`
    // `[cap:8]` followed by one 8-byte slot per element.
    //
    // ferra_vec_new(): ferra_alloc(16), len = cap = 0, return the header.
    writeln!(out, "ferra_vec_new:").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    mov $16, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)               # len = 0").unwrap();
    writeln!(out, "    movq $0, 8(%rax)              # cap = 0").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_vec_push(vec in %rdi, elem in %rsi): append `elem`,
    // growing with `realloc` (doubling capacity, first growth to 4)
    // when full. Returns the (possibly moved) Vec.
    writeln!(out, "ferra_vec_push:").unwrap();
    writeln!(out, "    mov (%rdi), %rax              # len").unwrap();
    writeln!(out, "    mov 8(%rdi), %rcx             # cap").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    jb .Lvp_store                 # len < cap: no growth").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jnz .Lvp_double").unwrap();
    writeln!(out, "    mov $4, %rcx                  # first growth: cap 4").unwrap();
    writeln!(out, "    jmp .Lvp_gotcap").unwrap();
    writeln!(out, ".Lvp_double:").unwrap();
    writeln!(out, "    add %rcx, %rcx                # cap *= 2").unwrap();
    writeln!(out, ".Lvp_gotcap:").unwrap();
    writeln!(out, "    push %rsi                     # save elem").unwrap();
    writeln!(out, "    push %rcx                     # save new cap").unwrap();
    writeln!(out, "    push %rdi                     # save vec").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, "    shl $3, %rax                  # new_cap * 8").unwrap();
    writeln!(out, "    add $16, %rax                 # + header").unwrap();
    writeln!(out, "    mov %rax, %rsi                # realloc size").unwrap();
    writeln!(out, "    call ferra_realloc").unwrap();
    writeln!(out, "    pop %rdi                      # old vec (discard)").unwrap();
    writeln!(out, "    pop %rcx                      # new cap").unwrap();
    writeln!(out, "    pop %rsi                      # elem").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)             # cap = new cap").unwrap();
    writeln!(out, "    mov %rax, %rdi                # vec = new header").unwrap();
    writeln!(out, ".Lvp_store:").unwrap();
    writeln!(out, "    mov (%rdi), %rax              # len").unwrap();
    writeln!(out, "    mov %rsi, 16(%rdi,%rax,8)     # data[len] = elem").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)              # len += 1").unwrap();
    writeln!(out, "    mov %rdi, %rax                # return vec").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_slice_new(data in %rdi, len in %rsi, start in %rdx, end
    // in %rcx): ferra_alloc a 16-byte box `[data + start*8, end - start]`
    // and return it. Panics (exit 101) unless `start <= end <= len`.
    writeln!(out, "ferra_slice_new:").unwrap();
    writeln!(out, "    cmp %rsi, %rcx                # end > len?").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    cmp %rcx, %rdx                # start > end?").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    push %rdi                     # save data").unwrap();
    writeln!(out, "    push %rsi                     # save len").unwrap();
    writeln!(out, "    push %rdx                     # save start").unwrap();
    writeln!(out, "    push %rcx                     # save end").unwrap();
    writeln!(out, "    sub $8, %rsp                  # align for call").unwrap();
    writeln!(out, "    mov $16, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                      # end").unwrap();
    writeln!(out, "    pop %rdx                      # start").unwrap();
    writeln!(out, "    pop %rsi                      # len").unwrap();
    writeln!(out, "    pop %rdi                      # data").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rdx, %r8").unwrap();
    writeln!(out, "    shl $3, %r8                   # start * 8").unwrap();
    writeln!(out, "    add %rdi, %r8                 # data + start*8").unwrap();
    writeln!(out, "    mov %r8, (%rax)               # box[0] = data ptr").unwrap();
    writeln!(out, "    sub %rdx, %rcx                # end - start").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)             # box[1] = len").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_slice_of_array(data in %rdi, len in %rsi, start in %rdx,
    // end in %rcx): copy elements `[start, end)` of a stack array
    // into a heap box `[data_ptr:8][len:8][elems...]` and return it.
    // A stack array's elements live in temps *below* the base slot,
    // so element `i` is at `data - i*8` and is copied in ascending
    // order. Panics (exit 101) unless `start <= end <= len`.
    writeln!(out, "ferra_slice_of_array:").unwrap();
    writeln!(out, "    cmp %rsi, %rcx                # end > len?").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    cmp %rcx, %rdx                # start > end?").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, "    sub %rdx, %rax                # count = end - start").unwrap();
    writeln!(out, "    push %rdi                     # save data").unwrap();
    writeln!(out, "    push %rdx                     # save start").unwrap();
    writeln!(out, "    push %rax                     # save count").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    shl $3, %rdi                  # count * 8").unwrap();
    writeln!(out, "    add $16, %rdi                 # + header").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    pop %rcx                      # count").unwrap();
    writeln!(out, "    pop %rdx                      # start").unwrap();
    writeln!(out, "    pop %rsi                      # data").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    lea 16(%rax), %r8").unwrap();
    writeln!(out, "    mov %r8, (%rax)               # box[0] = data ptr").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)             # box[1] = len").unwrap();
    writeln!(out, "    mov %rdx, %r9").unwrap();
    writeln!(out, "    shl $3, %r9                   # start * 8").unwrap();
    writeln!(out, "    sub %r9, %rsi                 # src = &elem[start]").unwrap();
    writeln!(out, "    lea 16(%rax), %rdi            # dst = box data").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jz .Lsoa_done").unwrap();
    writeln!(out, ".Lsoa_loop:").unwrap();
    writeln!(out, "    mov (%rsi), %r10").unwrap();
    writeln!(out, "    mov %r10, (%rdi)").unwrap();
    writeln!(out, "    sub $8, %rsi                  # next stack slot down").unwrap();
    writeln!(out, "    add $8, %rdi                  # next heap slot up").unwrap();
    writeln!(out, "    dec %rcx").unwrap();
    writeln!(out, "    jnz .Lsoa_loop").unwrap();
    writeln!(out, ".Lsoa_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_drop_vec(ptr in %rdi): free the Vec header. A null
    // pointer is a no-op.
    writeln!(out, "ferra_drop_vec:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Ldv_done").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, ".Ldv_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_drop_slice(ptr in %rdi): free the slice's `[ptr, len]`
    // box only — the data it views belongs to someone else. A null
    // pointer is a no-op.
    writeln!(out, "ferra_drop_slice:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Ldslice_done").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, ".Ldslice_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // Enum / stdlib helpers (Phase 7).
    //
    // ferra_enum_new(tag in %rdi, payload in %rsi): ferra_alloc a 16-byte
    // box `[tag:8][payload:8]` and return it.
    writeln!(out, "ferra_enum_new:").unwrap();
    writeln!(out, "    push %rdi                      # save tag").unwrap();
    writeln!(out, "    push %rsi                      # save payload").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    mov $16, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rsi                       # payload").unwrap();
    writeln!(out, "    pop %rcx                       # tag").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # tag").unwrap();
    writeln!(out, "    mov %rsi, 8(%rax)              # payload").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_drop_vec_string(vec in %rdi): drop every element
    // `String`, then free the Vec header (tail-jump). A null pointer
    // is a no-op. The loop saves the counter and data pointer around
    // the `ferra_drop_string` call (caller-saved registers).
    writeln!(out, "ferra_drop_vec_string:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Ldvs_done").unwrap();
    writeln!(out, "    push %rdi                      # save vec").unwrap();
    writeln!(out, "    mov (%rdi), %rcx               # len").unwrap();
    writeln!(out, "    lea 16(%rdi), %rsi             # data").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jz .Ldvs_free").unwrap();
    writeln!(out, ".Ldvs_loop:").unwrap();
    writeln!(out, "    mov (%rsi), %rdi               # elem String").unwrap();
    writeln!(out, "    push %rcx                      # save counter").unwrap();
    writeln!(out, "    push %rsi                      # save data ptr").unwrap();
    writeln!(out, "    call ferra_drop_string").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    pop %rcx").unwrap();
    writeln!(out, "    add $8, %rsi                   # next element").unwrap();
    writeln!(out, "    dec %rcx").unwrap();
    writeln!(out, "    jnz .Ldvs_loop").unwrap();
    writeln!(out, ".Ldvs_free:").unwrap();
    writeln!(out, "    pop %rdi                       # vec").unwrap();
    writeln!(out, "    jmp ferra_drop_vec             # free the header").unwrap();
    writeln!(out, ".Ldvs_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_string_from_cstr(ptr in %rdi): like `ferra_string_from`,
    // but the source is a NUL-terminated C string (no length prefix):
    // measure it first, then ferra_alloc(len + 8) and copy.
    writeln!(out, "ferra_string_from_cstr:").unwrap();
    writeln!(out, "    xor %eax, %eax                 # len = 0").unwrap();
    writeln!(out, ".Lfsc_loop:").unwrap();
    writeln!(out, "    cmpb $0, (%rdi,%rax)").unwrap();
    writeln!(out, "    je .Lfsc_got").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    jmp .Lfsc_loop").unwrap();
    writeln!(out, ".Lfsc_got:").unwrap();
    writeln!(out, "    push %rdi                      # save src").unwrap();
    writeln!(out, "    push %rax                      # save len").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # ferra_alloc(len + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # len").unwrap();
    writeln!(out, "    pop %rsi                       # src").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # length prefix").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # dst = base + 8").unwrap();
    writeln!(out, "    rep movsb                      # copy len bytes").unwrap();
    writeln!(out, "    lea 8(%rax), %rax              # return data pointer").unwrap();
    writeln!(out, "    ret").unwrap();

    // B0b string-building helpers.
    //
    // ferra_string_from_bytes(src ptr in %rdi, len in %rsi):
    // heap-allocate a length-prefixed copy of `len` bytes at `src`
    // and return the data pointer (same layout as a literal). The
    // shared primitive behind `ferra_int_to_string`,
    // `ferra_bool_to_string` and `ferra_string_from_char`.
    writeln!(out, "ferra_string_from_bytes:").unwrap();
    writeln!(out, "    push %rdi                      # save src").unwrap();
    writeln!(out, "    push %rsi                      # save len").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 8(%rsi), %rdi              # ferra_alloc(len + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # len").unwrap();
    writeln!(out, "    pop %rsi                       # src").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # length prefix").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # dst = base + 8").unwrap();
    writeln!(out, "    rep movsb                      # copy len bytes").unwrap();
    writeln!(out, "    lea 8(%rax), %rax              # return data pointer").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_str_concat(a in %rdi, b in %rsi): a fresh `String`
    // holding `a` followed by `b`. Neither input is freed (both
    // are only borrowed) — the caller drops what it owns.
    writeln!(out, "ferra_str_concat:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # len_a + len_b").unwrap();
    writeln!(out, "    add -8(%rsi), %rax").unwrap();
    writeln!(out, "    push %rdi                      # save a").unwrap();
    writeln!(out, "    push %rsi                      # save b").unwrap();
    writeln!(out, "    push %rax                      # save total").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # ferra_alloc(total + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # total").unwrap();
    writeln!(out, "    pop %rsi                       # b").unwrap();
    writeln!(out, "    pop %rdi                       # a").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # length prefix").unwrap();
    writeln!(out, "    mov -8(%rdi), %r8              # len_a").unwrap();
    writeln!(out, "    mov -8(%rsi), %r9              # len_b").unwrap();
    writeln!(out, "    mov %rsi, %r10                 # save b").unwrap();
    writeln!(out, "    mov %rdi, %rsi                 # src = a").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # dst").unwrap();
    writeln!(out, "    mov %r8, %rcx                  # copy a").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    mov %r10, %rsi                 # src = b").unwrap();
    writeln!(out, "    mov %r9, %rcx                  # copy b").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    lea 8(%rax), %rax              # return data pointer").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_str_slice(s in %rdi, start in %rsi, end in %rdx): a
    // fresh `String` holding `s[start..end]`. The caller guarantees
    // `start <= end <= len(s)` (the IR's trim/split/affix lowering
    // only ever passes in-range bounds).
    writeln!(out, "ferra_str_slice:").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    sub %rsi, %rax                 # n = end - start").unwrap();
    writeln!(out, "    push %rdi                      # save s").unwrap();
    writeln!(out, "    push %rsi                      # save start").unwrap();
    writeln!(out, "    push %rax                      # save n").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # ferra_alloc(n + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # n").unwrap();
    writeln!(out, "    pop %rsi                       # start").unwrap();
    writeln!(out, "    pop %rdi                       # s").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # length prefix").unwrap();
    writeln!(out, "    add %rdi, %rsi                 # src = s + start").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi              # dst").unwrap();
    writeln!(out, "    rep movsb                      # copy n bytes").unwrap();
    writeln!(out, "    lea 8(%rax), %rax              # return data pointer").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.10 stdlib batch helpers (docs/design/V4.10.md),
    // mirroring `elf.rs` emit_stdlib_batch.
    writeln!(out, "    # v4.10 stdlib batch (docs/design/V4.10.md): String capacity").unwrap();
    writeln!(out, "    # (derived from the allocator block size at [data - 16]),").unwrap();
    writeln!(out, "    # amortized append, Vec mutation ops, checked slicing.").unwrap();
    writeln!(out, "ferra_str_capacity:").unwrap();
    writeln!(out, "    mov -16(%rdi), %rax").unwrap();
    writeln!(out, "    sub $16, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_string_with_capacity:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    js ferra_panic_index").unwrap();
    writeln!(out, "    push %rdi").unwrap();
    writeln!(out, "    lea 8(%rdi), %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    pop %rcx").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)").unwrap();
    writeln!(out, "    lea 8(%rax), %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_str_reserve:").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    js ferra_panic_index").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    add %rsi, %rcx").unwrap();
    writeln!(out, "    mov -16(%rdi), %rdx").unwrap();
    writeln!(out, "    sub $16, %rdx").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jbe .Lsres_done").unwrap();
    writeln!(out, "    mov %rax, %r8").unwrap();
    writeln!(out, "    add %rax, %rax").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    jae .Lsres_got").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, ".Lsres_got:").unwrap();
    writeln!(out, "    cmp $16, %rax").unwrap();
    writeln!(out, "    jae .Lsres_got2").unwrap();
    writeln!(out, "    mov $16, %rax").unwrap();
    writeln!(out, ".Lsres_got2:").unwrap();
    writeln!(out, "    push %rdi").unwrap();
    writeln!(out, "    push %r8").unwrap();
    writeln!(out, "    lea 8(%rax), %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    pop %rcx").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)").unwrap();
    writeln!(out, "    mov %rsi, %r9").unwrap();
    writeln!(out, "    lea 8(%rax), %r8").unwrap();
    writeln!(out, "    mov %r8, %rdi").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    push %r8").unwrap();
    writeln!(out, "    mov %r9, %rdi").unwrap();
    writeln!(out, "    call ferra_drop_string").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lsres_done:").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_str_append:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax").unwrap();
    writeln!(out, "    mov -8(%rsi), %rcx").unwrap();
    writeln!(out, "    mov %rax, %rdx").unwrap();
    writeln!(out, "    add %rcx, %rdx").unwrap();
    writeln!(out, "    mov -16(%rdi), %r8").unwrap();
    writeln!(out, "    sub $16, %r8").unwrap();
    writeln!(out, "    cmp %r8, %rdx").unwrap();
    writeln!(out, "    jbe .Lsapp_inplace").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, "    mov %rcx, %rsi").unwrap();
    writeln!(out, "    call ferra_str_reserve").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, ".Lsapp_inplace:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax").unwrap();
    writeln!(out, "    mov -8(%rsi), %rcx").unwrap();
    writeln!(out, "    mov %rdi, %r8").unwrap();
    writeln!(out, "    add %rax, %r8").unwrap();
    writeln!(out, "    add %rcx, %rax").unwrap();
    writeln!(out, "    mov %rax, -8(%rdi)").unwrap();
    writeln!(out, "    push %rdi").unwrap();
    writeln!(out, "    mov %r8, %rdi").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_str_append_byte:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax").unwrap();
    writeln!(out, "    mov %rax, %rdx").unwrap();
    writeln!(out, "    inc %rdx").unwrap();
    writeln!(out, "    mov -16(%rdi), %r8").unwrap();
    writeln!(out, "    sub $16, %r8").unwrap();
    writeln!(out, "    cmp %r8, %rdx").unwrap();
    writeln!(out, "    jbe .Lsab_inplace").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, "    mov $1, %rsi").unwrap();
    writeln!(out, "    call ferra_str_reserve").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, ".Lsab_inplace:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax").unwrap();
    writeln!(out, "    movb %sil, (%rdi,%rax)").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -8(%rdi)").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_str_slice_checked:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax").unwrap();
    writeln!(out, "    cmp %rax, %rdx").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    cmp %rdx, %rsi").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    jmp ferra_str_slice").unwrap();
    writeln!(out, "ferra_vec_pop:").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lvpop_none").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)").unwrap();
    writeln!(out, "    mov 16(%rdi,%rax,8), %rsi").unwrap();
    writeln!(out, "    mov $1, %rdi").unwrap();
    writeln!(out, "    jmp ferra_enum_new").unwrap();
    writeln!(out, ".Lvpop_none:").unwrap();
    writeln!(out, "    xor %edi, %edi").unwrap();
    writeln!(out, "    xor %esi, %esi").unwrap();
    writeln!(out, "    jmp ferra_enum_new").unwrap();
    writeln!(out, "ferra_vec_insert:").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    cmp %rax, %rsi").unwrap();
    writeln!(out, "    ja ferra_panic_index").unwrap();
    writeln!(out, "    mov 8(%rdi), %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    jb .Lvins_shift").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jnz .Lvins_double").unwrap();
    writeln!(out, "    mov $4, %rcx").unwrap();
    writeln!(out, "    jmp .Lvins_gotcap").unwrap();
    writeln!(out, ".Lvins_double:").unwrap();
    writeln!(out, "    add %rcx, %rcx").unwrap();
    writeln!(out, ".Lvins_gotcap:").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, "    push %rdx").unwrap();
    writeln!(out, "    push %rcx").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, "    shl $3, %rax").unwrap();
    writeln!(out, "    add $16, %rax").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    call ferra_realloc").unwrap();
    writeln!(out, "    pop %rcx").unwrap();
    writeln!(out, "    pop %rdx").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, ".Lvins_shift:").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, ".Lvins_loop:").unwrap();
    writeln!(out, "    cmp %rsi, %rax").unwrap();
    writeln!(out, "    jbe .Lvins_done").unwrap();
    writeln!(out, "    mov 8(%rdi,%rax,8), %rcx").unwrap();
    writeln!(out, "    mov %rcx, 16(%rdi,%rax,8)").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    jmp .Lvins_loop").unwrap();
    writeln!(out, ".Lvins_done:").unwrap();
    writeln!(out, "    mov %rdx, 16(%rdi,%rsi,8)").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_vec_remove:").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    cmp %rax, %rsi").unwrap();
    writeln!(out, "    jae ferra_panic_index").unwrap();
    writeln!(out, "    mov 16(%rdi,%rsi,8), %rdx").unwrap();
    writeln!(out, "    mov %rsi, %rcx").unwrap();
    writeln!(out, ".Lvrem_loop:").unwrap();
    writeln!(out, "    mov %rcx, %r8").unwrap();
    writeln!(out, "    inc %r8").unwrap();
    writeln!(out, "    cmp %rax, %r8").unwrap();
    writeln!(out, "    jae .Lvrem_done").unwrap();
    writeln!(out, "    mov 24(%rdi,%rcx,8), %r9").unwrap();
    writeln!(out, "    mov %r9, 16(%rdi,%rcx,8)").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    jmp .Lvrem_loop").unwrap();
    writeln!(out, ".Lvrem_done:").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_vec_swap_remove:").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    cmp %rax, %rsi").unwrap();
    writeln!(out, "    jae ferra_panic_index").unwrap();
    writeln!(out, "    mov 16(%rdi,%rsi,8), %rdx").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, (%rdi)").unwrap();
    writeln!(out, "    mov 16(%rdi,%rax,8), %rcx").unwrap();
    writeln!(out, "    mov %rcx, 16(%rdi,%rsi,8)").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_vec_truncate:").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    js ferra_panic_index").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    cmp %rax, %rsi").unwrap();
    writeln!(out, "    jae .Lvtr_done").unwrap();
    writeln!(out, "    test %rdx, %rdx").unwrap();
    writeln!(out, "    jz .Lvtr_setlen").unwrap();
    writeln!(out, "    push %rdi").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, "    push %rax").unwrap();
    writeln!(out, "    push %rsi").unwrap();
    writeln!(out, ".Lvtr_loop:").unwrap();
    writeln!(out, "    mov (%rsp), %rcx").unwrap();
    writeln!(out, "    cmp 8(%rsp), %rcx").unwrap();
    writeln!(out, "    jae .Lvtr_dropdone").unwrap();
    writeln!(out, "    mov 24(%rsp), %rdi").unwrap();
    writeln!(out, "    mov 16(%rdi,%rcx,8), %rdi").unwrap();
    writeln!(out, "    sub $8, %rsp").unwrap();
    writeln!(out, "    call ferra_drop_string").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    mov (%rsp), %rcx").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rsp)").unwrap();
    writeln!(out, "    jmp .Lvtr_loop").unwrap();
    writeln!(out, ".Lvtr_dropdone:").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    pop %rax").unwrap();
    writeln!(out, "    pop %rsi").unwrap();
    writeln!(out, "    pop %rdi").unwrap();
    writeln!(out, ".Lvtr_setlen:").unwrap();
    writeln!(out, "    mov %rsi, (%rdi)").unwrap();
    writeln!(out, ".Lvtr_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_vec_reserve:").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    js ferra_panic_index").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    add %rsi, %rcx").unwrap();
    writeln!(out, "    mov 8(%rdi), %rdx").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jbe .Lvres_done").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    add %rax, %rax").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    jae .Lvres_got").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, ".Lvres_got:").unwrap();
    writeln!(out, "    cmp $4, %rax").unwrap();
    writeln!(out, "    jae .Lvres_got2").unwrap();
    writeln!(out, "    mov $4, %rax").unwrap();
    writeln!(out, ".Lvres_got2:").unwrap();
    writeln!(out, "    push %rax").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    shl $3, %rsi").unwrap();
    writeln!(out, "    add $16, %rsi").unwrap();
    writeln!(out, "    call ferra_realloc").unwrap();
    writeln!(out, "    pop %rcx").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lvres_done:").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_string_from_char(c in %rdi): a one-byte `String`
    // holding the low byte of `c` (a `char` code point for ASCII).
    writeln!(out, "ferra_string_from_char:").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align + 1-byte buffer").unwrap();
    writeln!(out, "    movb %dil, (%rsp)").unwrap();
    writeln!(out, "    mov %rsp, %rdi").unwrap();
    writeln!(out, "    mov $1, %rsi").unwrap();
    writeln!(out, "    call ferra_string_from_bytes").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_int_to_string(value in %rdi): the signed decimal
    // rendering of the value as a fresh `String` (same digits as
    // `ferra_write_i64`, including INT64_MIN).
    writeln!(out, "ferra_int_to_string:").unwrap();
    writeln!(out, "    sub $40, %rsp                  # 32-byte digit buffer").unwrap();
    writeln!(out, "    lea 32(%rsp), %r8              # end of buffer").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    mov %rax, %r10                 # original, for the sign").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jns .Lits_mag").unwrap();
    writeln!(out, "    neg %rax                       # unsigned magnitude").unwrap();
    writeln!(out, ".Lits_mag:").unwrap();
    writeln!(out, "    mov $10, %rcx").unwrap();
    writeln!(out, ".Lits_loop:").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    div %rcx                       # rax = quot, rdx = rem").unwrap();
    writeln!(out, "    add $48, %dl                   # '0' + digit").unwrap();
    writeln!(out, "    dec %r8").unwrap();
    writeln!(out, "    mov %dl, (%r8)").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jnz .Lits_loop").unwrap();
    writeln!(out, "    test %r10, %r10").unwrap();
    writeln!(out, "    jns .Lits_done").unwrap();
    writeln!(out, "    dec %r8").unwrap();
    writeln!(out, "    movb $45, (%r8)                # '-'").unwrap();
    writeln!(out, ".Lits_done:").unwrap();
    writeln!(out, "    mov %r8, %rdi                  # ptr").unwrap();
    writeln!(out, "    lea 32(%rsp), %rsi             # end").unwrap();
    writeln!(out, "    sub %r8, %rsi                  # len").unwrap();
    writeln!(out, "    call ferra_string_from_bytes").unwrap();
    writeln!(out, "    add $40, %rsp").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_bool_to_string(value in %rdi): `"true"` / `"false"` as
    // a fresh `String` (tail-jumps to `ferra_string_from_bytes`).
    writeln!(out, "ferra_bool_to_string:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lbts_false").unwrap();
    writeln!(out, "    lea .Lferra_true(%rip), %rdi").unwrap();
    writeln!(out, "    mov $4, %rsi").unwrap();
    writeln!(out, "    jmp ferra_string_from_bytes").unwrap();
    writeln!(out, ".Lbts_false:").unwrap();
    writeln!(out, "    lea .Lferra_false(%rip), %rdi").unwrap();
    writeln!(out, "    mov $5, %rsi").unwrap();
    writeln!(out, "    jmp ferra_string_from_bytes").unwrap();

    // ferra_str_contains(s in %rdi, needle in %rsi): 1 if `needle`
    // occurs in `s`, else 0. An empty needle is contained
    // everywhere. Naive scan; no calls, so no stack juggling.
    writeln!(out, "ferra_str_contains:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # s_len").unwrap();
    writeln!(out, "    mov -8(%rsi), %rcx             # n_len").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jz .Lsc_true                   # empty needle").unwrap();
    writeln!(out, "    cmp %rax, %rcx").unwrap();
    writeln!(out, "    ja .Lsc_false                  # needle longer than s").unwrap();
    writeln!(out, "    mov %rax, %r8").unwrap();
    writeln!(out, "    sub %rcx, %r8                  # limit = s_len - n_len").unwrap();
    writeln!(out, "    xor %edx, %edx                 # i = 0").unwrap();
    writeln!(out, ".Lsc_outer:").unwrap();
    writeln!(out, "    cmp %r8, %rdx").unwrap();
    writeln!(out, "    ja .Lsc_false                  # i > limit").unwrap();
    writeln!(out, "    xor %r9d, %r9d                 # j = 0").unwrap();
    writeln!(out, ".Lsc_inner:").unwrap();
    writeln!(out, "    cmp %rcx, %r9").unwrap();
    writeln!(out, "    je .Lsc_true                   # j == n_len: found").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    add %r9, %rax                  # i + j").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %r10").unwrap();
    writeln!(out, "    movzbq (%rsi,%r9), %r11").unwrap();
    writeln!(out, "    cmp %r11, %r10").unwrap();
    writeln!(out, "    jne .Lsc_next").unwrap();
    writeln!(out, "    inc %r9").unwrap();
    writeln!(out, "    jmp .Lsc_inner").unwrap();
    writeln!(out, ".Lsc_next:").unwrap();
    writeln!(out, "    inc %rdx").unwrap();
    writeln!(out, "    jmp .Lsc_outer").unwrap();
    writeln!(out, ".Lsc_true:").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lsc_false:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_str_find(s in %rdi, needle in %rsi): the byte index of
    // the first occurrence of `needle` in `s`, or -1. An empty
    // needle is found at 0. Same naive scan as `contains`.
    writeln!(out, "ferra_str_find:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # s_len").unwrap();
    writeln!(out, "    mov -8(%rsi), %rcx             # n_len").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jz .Lsf_zero                   # empty needle: 0").unwrap();
    writeln!(out, "    cmp %rax, %rcx").unwrap();
    writeln!(out, "    ja .Lsf_neg                    # needle longer than s").unwrap();
    writeln!(out, "    mov %rax, %r8").unwrap();
    writeln!(out, "    sub %rcx, %r8                  # limit = s_len - n_len").unwrap();
    writeln!(out, "    xor %edx, %edx                 # i = 0").unwrap();
    writeln!(out, ".Lsf_outer:").unwrap();
    writeln!(out, "    cmp %r8, %rdx").unwrap();
    writeln!(out, "    ja .Lsf_neg                    # i > limit").unwrap();
    writeln!(out, "    xor %r9d, %r9d                 # j = 0").unwrap();
    writeln!(out, ".Lsf_inner:").unwrap();
    writeln!(out, "    cmp %rcx, %r9").unwrap();
    writeln!(out, "    je .Lsf_found                  # j == n_len: found").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    add %r9, %rax                  # i + j").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %r10").unwrap();
    writeln!(out, "    movzbq (%rsi,%r9), %r11").unwrap();
    writeln!(out, "    cmp %r11, %r10").unwrap();
    writeln!(out, "    jne .Lsf_next").unwrap();
    writeln!(out, "    inc %r9").unwrap();
    writeln!(out, "    jmp .Lsf_inner").unwrap();
    writeln!(out, ".Lsf_next:").unwrap();
    writeln!(out, "    inc %rdx").unwrap();
    writeln!(out, "    jmp .Lsf_outer").unwrap();
    writeln!(out, ".Lsf_found:").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lsf_zero:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lsf_neg:").unwrap();
    writeln!(out, "    mov $-1, %rax").unwrap();
    writeln!(out, "    ret").unwrap();

    // B0b file-writing helpers. All three return a `Result<(), String>`
    // box: `Ok` is tag 0 with an unused payload, `Err` is tag 1 with
    // a message `String` ("cannot open file" / "cannot write file" /
    // "cannot set executable").
    //
    // ferra_path_to_cstr(path in %rdi): an internal helper — a
    // ferra_alloc'd NUL-terminated copy of a `&str`/`String`, which the
    // caller frees. The `open`/`chmod` syscalls need one.
    writeln!(out, "ferra_path_to_cstr:").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # len").unwrap();
    writeln!(out, "    push %rdi                      # save path").unwrap();
    writeln!(out, "    push %rax                      # save len").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for call").unwrap();
    writeln!(out, "    lea 1(%rax), %rdi              # ferra_alloc(len + 1)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rcx                       # len").unwrap();
    writeln!(out, "    pop %rsi                       # src").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # dst = base").unwrap();
    writeln!(out, "    rep movsb                      # copy len bytes").unwrap();
    writeln!(out, "    movb $0, (%rdi)                # NUL terminator").unwrap();
    writeln!(out, "    ret").unwrap();

    if !freestanding {
    // ferra_write_to_string(path in %rdi, content in %rsi): create
    // or truncate the file and write the whole content (looping
    // over partial writes). Frame slots (from %rbp): -8 fd,
    // -16 pathbuf, -24 content, -32 len, -40 written.
    writeln!(out, "ferra_write_to_string:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # content").unwrap();
    writeln!(out, "    mov -8(%rsi), %rax             # len").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # pathbuf").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # open(pathbuf, O_WRONLY|O_CREAT|O_TRUNC, 0644)").unwrap();
    writeln!(out, "    mov $577, %esi").unwrap();
    writeln!(out, "    mov $420, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfws_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # fd").unwrap();
    writeln!(out, "    movq $0, -40(%rbp)             # written = 0").unwrap();
    writeln!(out, ".Lfws_loop:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # written").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax").unwrap();
    writeln!(out, "    jae .Lfws_done                 # written >= len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # content + written").unwrap();
    writeln!(out, "    add -40(%rbp), %rsi").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdx            # len - written").unwrap();
    writeln!(out, "    sub -40(%rbp), %rdx").unwrap();
    writeln!(out, "    mov $1, %rax                   # SYS_write").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lfws_write_err").unwrap();
    writeln!(out, "    add %rax, -40(%rbp)            # written += n").unwrap();
    writeln!(out, "    jmp .Lfws_loop").unwrap();
    writeln!(out, ".Lfws_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfws_open_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_open_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfws_write_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }


    if !freestanding {
    // ferra_append_to_string(path in %rdi, content in %rsi): create
    // if missing and append (v4.6, O_APPEND) the file and write the whole content (looping
    // over partial writes). Frame slots (from %rbp): -8 fd,
    // -16 pathbuf, -24 content, -32 len, -40 written.
    writeln!(out, "ferra_append_to_string:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # content").unwrap();
    writeln!(out, "    mov -8(%rsi), %rax             # len").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # pathbuf").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # open(pathbuf, O_WRONLY|O_CREAT|O_APPEND, 0644)").unwrap();
    writeln!(out, "    mov $1089, %esi").unwrap();
    writeln!(out, "    mov $420, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfas_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # fd").unwrap();
    writeln!(out, "    movq $0, -40(%rbp)             # written = 0").unwrap();
    writeln!(out, ".Lfas_loop:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # written").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax").unwrap();
    writeln!(out, "    jae .Lfas_done                 # written >= len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # content + written").unwrap();
    writeln!(out, "    add -40(%rbp), %rsi").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdx            # len - written").unwrap();
    writeln!(out, "    sub -40(%rbp), %rdx").unwrap();
    writeln!(out, "    mov $1, %rax                   # SYS_write").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lfas_write_err").unwrap();
    writeln!(out, "    add %rax, -40(%rbp)            # written += n").unwrap();
    writeln!(out, "    jmp .Lfas_loop").unwrap();
    writeln!(out, ".Lfas_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfas_open_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_open_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfas_write_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_write_bytes(path in %rdi, data in %rsi, len in %rdx):
    // like `ferra_write_to_string`, but `data` points at `len`
    // 8-byte slots (a `Vec<u8>`'s elements, or a `&[u8]` slice's
    // data) and the low byte of each slot is written, one byte per
    // `write` syscall. Frame slots (from %rbp): -8 fd,
    // -16 pathbuf, -24 data, -32 len, -40 i.
    writeln!(out, "ferra_write_bytes:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # data").unwrap();
    writeln!(out, "    mov %rdx, -32(%rbp)            # len").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # pathbuf").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # open(pathbuf, O_WRONLY|O_CREAT|O_TRUNC, 0644)").unwrap();
    writeln!(out, "    mov $577, %esi").unwrap();
    writeln!(out, "    mov $420, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfwb_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # fd").unwrap();
    writeln!(out, "    movq $0, -40(%rbp)             # i = 0").unwrap();
    writeln!(out, ".Lfwb_loop:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # i").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax").unwrap();
    writeln!(out, "    jae .Lfwb_done                 # i >= len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # data + i*8").unwrap();
    writeln!(out, "    mov -40(%rbp), %rcx").unwrap();
    writeln!(out, "    shl $3, %rcx").unwrap();
    writeln!(out, "    add %rcx, %rsi").unwrap();
    writeln!(out, "    mov $1, %rdx                   # count = 1").unwrap();
    writeln!(out, "    mov $1, %rax                   # SYS_write").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lfwb_write_err").unwrap();
    writeln!(out, "    addq $1, -40(%rbp)             # i += 1").unwrap();
    writeln!(out, "    jmp .Lfwb_loop").unwrap();
    writeln!(out, ".Lfwb_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfwb_open_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_open_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfwb_write_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }


    if !freestanding {
    // ferra_append_bytes(path in %rdi, data in %rsi, len in %rdx):
    // like `ferra_write_to_string`, but `data` points at `len`
    // 8-byte slots (a `Vec<u8>`'s elements, or a `&[u8]` slice's
    // data) and the low byte of each slot is written, one byte per
    // `write` syscall. Frame slots (from %rbp): -8 fd,
    // -16 pathbuf, -24 data, -32 len, -40 i.
    writeln!(out, "ferra_append_bytes:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # data").unwrap();
    writeln!(out, "    mov %rdx, -32(%rbp)            # len").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # pathbuf").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # open(pathbuf, O_WRONLY|O_CREAT|O_APPEND, 0644)").unwrap();
    writeln!(out, "    mov $1089, %esi").unwrap();
    writeln!(out, "    mov $420, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfab_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # fd").unwrap();
    writeln!(out, "    movq $0, -40(%rbp)             # i = 0").unwrap();
    writeln!(out, ".Lfab_loop:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # i").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax").unwrap();
    writeln!(out, "    jae .Lfab_done                 # i >= len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # data + i*8").unwrap();
    writeln!(out, "    mov -40(%rbp), %rcx").unwrap();
    writeln!(out, "    shl $3, %rcx").unwrap();
    writeln!(out, "    add %rcx, %rsi").unwrap();
    writeln!(out, "    mov $1, %rdx                   # count = 1").unwrap();
    writeln!(out, "    mov $1, %rax                   # SYS_write").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lfab_write_err").unwrap();
    writeln!(out, "    addq $1, -40(%rbp)             # i += 1").unwrap();
    writeln!(out, "    jmp .Lfab_loop").unwrap();
    writeln!(out, ".Lfab_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfab_open_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_open_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfab_write_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_set_executable(path in %rdi): chmod the file to 0o755
    // (SYS_chmod = 90). Frame slots (from %rbp): -8 pathbuf,
    // -16 chmod result.
    writeln!(out, "ferra_set_executable:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $16, %rsp").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # pathbuf").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    mov $493, %rsi                 # mode 0o755").unwrap();
    writeln!(out, "    mov $90, %rax                  # SYS_chmod").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # result").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfse_err").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfse_err:").unwrap();
    writeln!(out, "    lea .Lferra_chmod_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_args(): build a `Vec<String>` from the argc/argv saved by
    // `_start`. Uses callee-saved registers throughout (the loop
    // counter lives in %r14, which the helpers preserve).
    writeln!(out, "ferra_args:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for calls").unwrap();
    writeln!(out, "    call ferra_vec_new").unwrap();
    writeln!(out, "    mov %rax, %rbx                 # vec").unwrap();
    writeln!(out, "    mov ferra_argc(%rip), %r12     # argc").unwrap();
    writeln!(out, "    mov ferra_argv(%rip), %r13     # argv").unwrap();
    writeln!(out, "    xor %r14d, %r14d               # i = 0").unwrap();
    writeln!(out, ".Lfa_loop:").unwrap();
    writeln!(out, "    cmp %r12, %r14").unwrap();
    writeln!(out, "    jae .Lfa_done").unwrap();
    writeln!(out, "    mov (%r13,%r14,8), %rdi        # argv[i]").unwrap();
    writeln!(out, "    call ferra_string_from_cstr").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # elem = String").unwrap();
    writeln!(out, "    mov %rbx, %rdi                 # vec").unwrap();
    writeln!(out, "    call ferra_vec_push").unwrap();
    writeln!(out, "    mov %rax, %rbx                 # vec (may have moved)").unwrap();
    writeln!(out, "    inc %r14").unwrap();
    writeln!(out, "    jmp .Lfa_loop").unwrap();
    writeln!(out, ".Lfa_done:").unwrap();
    writeln!(out, "    mov %rbx, %rax").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_read_to_string(path: &str in %rdi): read a whole file
    // into a `Result<String, String>` box — `Ok` (tag 0) with the
    // contents, `Err` (tag 1) with "cannot open file" /
    // "cannot read file". Frame-based helper; slots (from %rbp):
    // -8 fd, -16 buf, -24 cap, -32 len, -40 path_len, -48 pathbuf,
    // -56 path. The path is copied to a NUL-terminated buffer first
    // (the `open` syscall needs one); the file buffer has an 8-byte
    // length-prefix room at its front and grows by doubling from a
    // 4096-byte capacity.
    writeln!(out, "ferra_read_to_string:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $64, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -56(%rbp)            # path").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax             # path len").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)            # path_len").unwrap();
    writeln!(out, "    lea 1(%rax), %rdi              # ferra_alloc(len + 1)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -48(%rbp)            # pathbuf").unwrap();
    writeln!(out, "    mov -56(%rbp), %rsi            # src = path").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # dst = pathbuf").unwrap();
    writeln!(out, "    mov -40(%rbp), %rcx            # len").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    movb $0, (%rdi)                # NUL terminator").unwrap();
    writeln!(out, "    mov -48(%rbp), %rdi            # open(pathbuf, O_RDONLY)").unwrap();
    writeln!(out, "    xor %esi, %esi").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfrs_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # fd").unwrap();
    writeln!(out, "    mov $4104, %rdi                # ferra_alloc(4096 + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # buf").unwrap();
    writeln!(out, "    movq $4096, -24(%rbp)          # cap = 4096").unwrap();
    writeln!(out, "    movq $0, -32(%rbp)             # len = 0").unwrap();
    writeln!(out, ".Lfrs_loop:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # len").unwrap();
    writeln!(out, "    cmp -24(%rbp), %rax").unwrap();
    writeln!(out, "    jne .Lfrs_read").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # buf").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # cap").unwrap();
    writeln!(out, "    add %rax, %rax                 # cap *= 2").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)").unwrap();
    writeln!(out, "    lea 8(%rax), %rsi              # realloc(cap*2 + 8)").unwrap();
    writeln!(out, "    call ferra_realloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # buf").unwrap();
    writeln!(out, ".Lfrs_read:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # fd").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # buf").unwrap();
    writeln!(out, "    add $8, %rsi").unwrap();
    writeln!(out, "    add -32(%rbp), %rsi            # buf + 8 + len").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdx            # cap").unwrap();
    writeln!(out, "    sub -32(%rbp), %rdx            # cap - len").unwrap();
    writeln!(out, "    xor %eax, %eax                 # SYS_read = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lfrs_done                  # EOF").unwrap();
    writeln!(out, "    js .Lfrs_read_err").unwrap();
    writeln!(out, "    add %rax, -32(%rbp)            # len += n").unwrap();
    writeln!(out, "    jmp .Lfrs_loop").unwrap();
    writeln!(out, ".Lfrs_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -48(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # buf").unwrap();
    writeln!(out, "    mov -32(%rbp), %rcx            # len").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # [buf] = len").unwrap();
    writeln!(out, "    lea 8(%rax), %rsi              # payload = buf + 8").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrs_open_err:").unwrap();
    writeln!(out, "    mov -48(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_open_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrs_read_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -48(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_read_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_read_bytes(path in %rdi) ->
    // Result<Vec<u8>, String>` — binary-safe
    // `std::fs::read_bytes`: a wrapper around
    // `ferra_read_to_string` that repacks the String's bytes
    // into a `Vec<u8>` (one 8-byte slot per byte) and drops
    // the String. An Err from `read_to_string` is returned
    // unchanged. Frame (32 bytes): -8 str, -16 vec, -24 len.
    writeln!(out, "ferra_read_bytes:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $32, %rsp").unwrap();
    writeln!(out, "    call ferra_read_to_string").unwrap();
    writeln!(out, "    mov (%rax), %rcx              # tag").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    jne .Lfrb_err                 # Err: return unchanged").unwrap();
    writeln!(out, "    mov 8(%rax), %rax             # String").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)            # str").unwrap();
    writeln!(out, "    mov -8(%rax), %rcx            # len").unwrap();
    writeln!(out, "    mov %rcx, -24(%rbp)           # len").unwrap();
    writeln!(out, "    mov %rcx, %rax                # len").unwrap();
    writeln!(out, "    shl $3, %rax                  # len * 8").unwrap();
    writeln!(out, "    add $16, %rax").unwrap();
    writeln!(out, "    mov %rax, %rdi                # ferra_alloc(16 + len*8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)           # vec").unwrap();
    writeln!(out, "    mov -24(%rbp), %rcx           # len").unwrap();
    writeln!(out, "    mov %rcx, (%rax)              # len").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)             # cap").unwrap();
    writeln!(out, "    xor %eax, %eax                # i = 0").unwrap();
    writeln!(out, ".Lfrb_copy:").unwrap();
    writeln!(out, "    cmp -24(%rbp), %rax           # len vs i").unwrap();
    writeln!(out, "    jae .Lfrb_copy_done").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi            # str").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %r8       # byte i").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi           # vec").unwrap();
    writeln!(out, "    mov %rax, %rcx                # i").unwrap();
    writeln!(out, "    shl $3, %rcx                  # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rcx                # slot addr").unwrap();
    writeln!(out, "    add $16, %rcx                 # data").unwrap();
    writeln!(out, "    mov %r8, (%rcx)               # slot i").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    jmp .Lfrb_copy").unwrap();
    writeln!(out, ".Lfrb_copy_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi            # str").unwrap();
    writeln!(out, "    call ferra_drop_string").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi           # vec").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrb_err:").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_read_up_to(path in %rdi, n in %rsi) ->
    // Result<Vec<u8>, String>` — `std::fs::read_up_to`:
    // read at most `n` bytes (stops at EOF), so it can
    // read a prefix of an unbounded file such as
    // `/dev/urandom`. Errors are the same as
    // `read_to_string`. `n <= 0` returns an empty `Vec`.
    // Frame (64 bytes): -8 fd, -16 pathbuf, -24 buf,
    // -32 len, -40 n, -48 vec, -56 path.
    writeln!(out, "ferra_read_up_to:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $64, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -40(%rbp)           # n").unwrap();
    writeln!(out, "    mov %rdi, -56(%rbp)           # path").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax           # n").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lfru_empty               # n <= 0").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi           # path").unwrap();
    writeln!(out, "    mov -8(%rdi), %rax            # len").unwrap();
    writeln!(out, "    lea 1(%rax), %rdi             # len+1").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)           # pathbuf").unwrap();
    writeln!(out, "    mov -56(%rbp), %rsi           # src = path").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi           # path").unwrap();
    writeln!(out, "    mov -8(%rdi), %rcx            # len").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi           # dst = pathbuf").unwrap();
    writeln!(out, "    rep movsb").unwrap();
    writeln!(out, "    movb $0, (%rdi)               # NUL").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi           # open(pathbuf, O_RDONLY)").unwrap();
    writeln!(out, "    xor %esi, %esi").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                  # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfru_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi           # n").unwrap();
    writeln!(out, "    call ferra_alloc              # temp byte buffer").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)           # buf").unwrap();
    writeln!(out, "    movq $0, -32(%rbp)            # len = 0").unwrap();
    writeln!(out, ".Lfru_loop:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax           # len").unwrap();
    writeln!(out, "    cmp -40(%rbp), %rax           # n vs len").unwrap();
    writeln!(out, "    jae .Lfru_done                # len >= n").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi           # buf").unwrap();
    writeln!(out, "    add -32(%rbp), %rsi           # buf+len").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdx           # n").unwrap();
    writeln!(out, "    sub -32(%rbp), %rdx           # n-len").unwrap();
    writeln!(out, "    xor %eax, %eax                # SYS_read = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfru_read_err").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lfru_done                 # EOF").unwrap();
    writeln!(out, "    add %rax, -32(%rbp)           # len += n").unwrap();
    writeln!(out, "    jmp .Lfru_loop").unwrap();
    writeln!(out, ".Lfru_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi            # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                  # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax           # len").unwrap();
    writeln!(out, "    shl $3, %rax                  # len * 8").unwrap();
    writeln!(out, "    add $16, %rax").unwrap();
    writeln!(out, "    mov %rax, %rdi                # ferra_alloc(16 + len*8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -48(%rbp)           # vec").unwrap();
    writeln!(out, "    mov -32(%rbp), %rcx           # len").unwrap();
    writeln!(out, "    mov %rcx, (%rax)              # len").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)             # cap").unwrap();
    writeln!(out, "    xor %eax, %eax                # i = 0").unwrap();
    writeln!(out, ".Lfru_copy:").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax           # len vs i").unwrap();
    writeln!(out, "    jae .Lfru_copy_done").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi           # buf").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %r8       # byte i").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi           # vec").unwrap();
    writeln!(out, "    mov %rax, %rcx                # i").unwrap();
    writeln!(out, "    shl $3, %rcx                  # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rcx                # slot addr").unwrap();
    writeln!(out, "    add $16, %rcx                 # data").unwrap();
    writeln!(out, "    mov %r8, (%rcx)               # slot i").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    jmp .Lfru_copy").unwrap();
    writeln!(out, ".Lfru_copy_done:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi           # free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi           # free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi           # vec").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfru_empty:").unwrap();
    writeln!(out, "    mov $16, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)               # len = 0").unwrap();
    writeln!(out, "    movq $0, 8(%rax)              # cap = 0").unwrap();
    writeln!(out, "    mov %rax, %rsi                # vec").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfru_open_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi           # free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_open_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                # Err payload").unwrap();
    writeln!(out, "    mov $1, %edi                  # tag 1 = Err").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfru_read_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi            # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                  # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi           # free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi           # free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_read_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                # Err payload").unwrap();
    writeln!(out, "    mov $1, %edi                  # tag 1 = Err").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_unix_now() -> i64` — `std::time::unix_now`:
    // seconds since the Unix epoch. Linux: `clock_gettime`
    // (syscall 228, CLOCK_REALTIME=0) with a 16-byte
    // timespec in the frame; 0 on failure. Frame (32 bytes):
    // the timespec lives at -16(%rbp).
    writeln!(out, "ferra_unix_now:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $32, %rsp").unwrap();
    writeln!(out, "    lea -16(%rbp), %rsi           # timespec").unwrap();
    writeln!(out, "    xor %edi, %edi                # CLOCK_REALTIME").unwrap();
    writeln!(out, "    mov $228, %rax                # clock_gettime").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lun_zero").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax           # sec").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lun_zero:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.6: `ferra_clock_nanos(kind in %rdi) -> i64` — total
    // nanoseconds from one `clock_gettime` (syscall 228):
    // kind 0 = CLOCK_REALTIME, kind 1 = CLOCK_MONOTONIC.
    // Returns sec * 1000000000 + nsec, 0 on failure.
    writeln!(out, "ferra_clock_nanos:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $32, %rsp").unwrap();
    writeln!(out, "    test %rdi, %rdi                # kind").unwrap();
    writeln!(out, "    je .Lclk_have_clock             # kind 0: %edi = 0").unwrap();
    writeln!(out, "    mov $1, %edi                   # CLOCK_MONOTONIC").unwrap();
    writeln!(out, ".Lclk_have_clock:").unwrap();
    writeln!(out, "    lea -16(%rbp), %rsi            # timespec").unwrap();
    writeln!(out, "    mov $228, %rax                 # clock_gettime").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lclk_zero").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # sec").unwrap();
    writeln!(out, "    imul $1000000000, %rax, %rax").unwrap();
    writeln!(out, "    add -8(%rbp), %rax             # + nsec").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lclk_zero:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v2.0 port (P0): `ferra_create_dir_all(path in %rdi)`:
    // mkdir -p (SYS_mkdir = 83, mode 0o755), returning a
    // `Result<(), String>` box. Intermediate prefixes are
    // created at each '/' (EEXIST there is Ok); the final
    // component treats EEXIST as Ok only when the existing
    // path is a directory (SYS_newfstatat = 262, S_ISDIR).
    // Frame slots (from %rbp): -8 pathbuf, -16 i, -24 statbuf.
    writeln!(out, "ferra_create_dir_all:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $32, %rsp").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # pathbuf").unwrap();
    writeln!(out, "    movq $0, -16(%rbp)             # i = 0").unwrap();
    writeln!(out, ".Lfcda_loop:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # i").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi             # pathbuf").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %rcx       # c = pathbuf[i]").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    je .Lfcda_final                # c == 0: end of string").unwrap();
    writeln!(out, "    cmp $0x2f, %ecx                # '/'").unwrap();
    writeln!(out, "    jne .Lfcda_next                # c != '/'").unwrap();
    writeln!(out, "    test %rax, %rax                # i == 0?").unwrap();
    writeln!(out, "    je .Lfcda_next                 # leading '/': no mkdir").unwrap();
    writeln!(out, "    movb $0, (%rsi,%rax)           # NUL-terminate the prefix").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # mkdir(pathbuf, 0o755)").unwrap();
    writeln!(out, "    mov $493, %esi").unwrap();
    writeln!(out, "    mov $83, %rax                  # SYS_mkdir").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jns .Lfcda_mkdir_ok            # >= 0: created").unwrap();
    writeln!(out, "    cmp $-17, %rax").unwrap();
    writeln!(out, "    je .Lfcda_mkdir_ok             # EEXIST: already there").unwrap();
    writeln!(out, "    jmp .Lfcda_err").unwrap();
    writeln!(out, ".Lfcda_mkdir_ok:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # restore the '/'").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi").unwrap();
    writeln!(out, "    movb $0x2f, (%rsi,%rax)").unwrap();
    writeln!(out, ".Lfcda_next:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # i += 1").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)").unwrap();
    writeln!(out, "    jmp .Lfcda_loop").unwrap();
    writeln!(out, ".Lfcda_final:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # mkdir(pathbuf, 0o755)").unwrap();
    writeln!(out, "    mov $493, %esi").unwrap();
    writeln!(out, "    mov $83, %rax                  # SYS_mkdir").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jns .Lfcda_done").unwrap();
    writeln!(out, "    cmp $-17, %rax").unwrap();
    writeln!(out, "    jne .Lfcda_err                 # not EEXIST: a real error").unwrap();
    writeln!(out, "    mov $144, %rdi                 # ferra_alloc(144)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # statbuf").unwrap();
    writeln!(out, "    mov $-100, %rdi                # AT_FDCWD").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi             # pathbuf").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdx            # statbuf").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # flags").unwrap();
    writeln!(out, "    mov $262, %rax                 # SYS_newfstatat").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfcda_stat_err             # stat failed").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdx            # mode = statbuf->st_mode").unwrap();
    writeln!(out, "    mov 24(%rdx), %eax").unwrap();
    writeln!(out, "    and $0xF000, %eax").unwrap();
    writeln!(out, "    cmp $0x4000, %eax").unwrap();
    writeln!(out, "    je .Lfcda_isdir                # S_IFDIR: Ok").unwrap();
    writeln!(out, "    jmp .Lfcda_stat_err").unwrap();
    writeln!(out, ".Lfcda_isdir:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # ferra_free(statbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    jmp .Lfcda_done").unwrap();
    writeln!(out, ".Lfcda_stat_err:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # ferra_free(statbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    jmp .Lfcda_err").unwrap();
    writeln!(out, ".Lfcda_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfcda_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_mkdir_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v2.0 port (P0): `ferra_read_dir(path in %rdi) -> %rax`:
    // list a directory's entry names (not full paths, `.` and
    // `..` excluded, filesystem order) into a `Vec<String>`,
    // via SYS_getdents64 (217) — returning a
    // `Result<Vec<String>, String>` box. A `linux_dirent64`
    // entry is `{d_ino:8, d_off:8, d_reclen:u16 @ 16,
    // d_type:u8 @ 18, d_name @ 19}`. Frame slots (from %rbp):
    // -8 fd, -16 dentbuf, -24 pathbuf, -32 n, -40 pos,
    // -48 entry, -56 reclen. The Vec lives in callee-saved
    // %rbx; the extra `sub $8` keeps the stack 16-aligned
    // for the `ferra_alloc` calls (see `ferra_args`).
    writeln!(out, "ferra_read_dir:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $64, %rsp").unwrap();
    writeln!(out, "    push %rbx                      # save the Vec holder").unwrap();
    writeln!(out, "    sub $8, %rsp                   # align for calls").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # pathbuf").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # open(pathbuf, O_RDONLY|O_DIRECTORY)").unwrap();
    writeln!(out, "    mov $65536, %esi               # O_DIRECTORY").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    mov $2, %rax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfrd_open_err").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # fd").unwrap();
    writeln!(out, "    mov $4096, %rdi                # ferra_alloc(4096)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # dentbuf").unwrap();
    writeln!(out, "    call ferra_vec_new").unwrap();
    writeln!(out, "    mov %rax, %rbx                 # vec").unwrap();
    writeln!(out, ".Lfrd_read_loop:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # fd").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # dentbuf").unwrap();
    writeln!(out, "    mov $4096, %rdx").unwrap();
    writeln!(out, "    mov $217, %rax                 # SYS_getdents64").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfrd_read_err").unwrap();
    writeln!(out, "    je .Lfrd_done                  # n == 0: end of directory").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # n").unwrap();
    writeln!(out, "    movq $0, -40(%rbp)             # pos = 0").unwrap();
    writeln!(out, ".Lfrd_parse_loop:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # pos").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax").unwrap();
    writeln!(out, "    jae .Lfrd_read_loop            # pos >= n: next batch").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # entry = dentbuf + pos").unwrap();
    writeln!(out, "    add %rax, %rsi").unwrap();
    writeln!(out, "    movzwq 16(%rsi), %rax          # d_reclen").unwrap();
    writeln!(out, "    mov %rsi, -48(%rbp)            # entry").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # reclen").unwrap();
    writeln!(out, "    lea 19(%rsi), %rdi             # d_name").unwrap();
    writeln!(out, "    cmpb $0x2e, (%rdi)             # name[0] == '.'?").unwrap();
    writeln!(out, "    jne .Lfrd_push").unwrap();
    writeln!(out, "    cmpb $0, 1(%rdi)               # name[1] == 0? (\".\")").unwrap();
    writeln!(out, "    je .Lfrd_skip").unwrap();
    writeln!(out, "    cmpb $0x2e, 1(%rdi)            # name[1] == '.'?").unwrap();
    writeln!(out, "    jne .Lfrd_push").unwrap();
    writeln!(out, "    cmpb $0, 2(%rdi)               # name[2] == 0? (\"..\")").unwrap();
    writeln!(out, "    je .Lfrd_skip").unwrap();
    writeln!(out, ".Lfrd_push:").unwrap();
    writeln!(out, "    call ferra_string_from_cstr    # rdi = name").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # elem").unwrap();
    writeln!(out, "    mov %rbx, %rdi                 # vec").unwrap();
    writeln!(out, "    call ferra_vec_push").unwrap();
    writeln!(out, "    mov %rax, %rbx                 # vec (may have moved)").unwrap();
    writeln!(out, ".Lfrd_skip:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # pos += reclen").unwrap();
    writeln!(out, "    add -56(%rbp), %rax").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)").unwrap();
    writeln!(out, "    jmp .Lfrd_parse_loop").unwrap();
    writeln!(out, ".Lfrd_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(dentbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    mov %rbx, %rsi                 # payload = vec").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrd_open_err:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_readdir_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrd_read_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # close(fd)").unwrap();
    writeln!(out, "    mov $3, %rax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(dentbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_readdir_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v2.0 port (P0): `ferra_current_dir() -> %rax`: the
    // process working directory via SYS_getcwd (79) into a
    // 4096-byte buffer, returning a `Result<String, String>`
    // box. Frame slots (from %rbp): -8 buf, -16 String.
    writeln!(out, "ferra_current_dir:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $16, %rsp").unwrap();
    writeln!(out, "    mov $4096, %rdi                # ferra_alloc(4096)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # buf").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # getcwd(buf, 4096)").unwrap();
    writeln!(out, "    mov $4096, %rsi").unwrap();
    writeln!(out, "    mov $79, %rax                  # SYS_getcwd").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfcd_err                   # NULL on failure").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # string_from_cstr(buf)").unwrap();
    writeln!(out, "    call ferra_string_from_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # String").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # payload = String").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfcd_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_getcwd_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    // v3.4 (docs/design/V3.4.md §7): `ferra_remove_file(path in
    // %rdi) -> %rax`: SYS_unlinkat (263, AT_FDCWD), returning a
    // `Result<(), String>` box. ENOENT is `Err("file not
    // found")`; any other failure is `Err("cannot remove
    // file")`. Frame slot (from %rbp): -8 pathbuf.
    writeln!(out, "ferra_remove_file:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $16, %rsp").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # pathbuf").unwrap();
    writeln!(out, "    mov $-100, %rdi                # AT_FDCWD").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi             # pathbuf").unwrap();
    writeln!(out, "    xor %edx, %edx                 # flags 0").unwrap();
    writeln!(out, "    mov $263, %rax                 # SYS_unlinkat").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jns .Lfrm_done                 # >= 0: removed").unwrap();
    writeln!(out, "    cmp $-2, %rax                  # ENOENT?").unwrap();
    writeln!(out, "    je .Lfrm_notfound").unwrap();
    writeln!(out, "    jmp .Lfrm_err").unwrap();
    writeln!(out, ".Lfrm_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrm_notfound:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_notfound_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrm_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_remove_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    // v3.4: `ferra_remove_dir(path in %rdi) -> %rax`:
    // SYS_rmdir (84), returning a `Result<(), String>` box.
    // ENOENT is `Err("file not found")`; any other failure is
    // `Err("cannot remove directory")`. Frame slot: -8 pathbuf.
    writeln!(out, "ferra_remove_dir:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $16, %rsp").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # pathbuf").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # rmdir(pathbuf)").unwrap();
    writeln!(out, "    mov $84, %rax                  # SYS_rmdir").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jns .Lfrmd_done                 # >= 0: removed").unwrap();
    writeln!(out, "    cmp $-2, %rax                  # ENOENT?").unwrap();
    writeln!(out, "    je .Lfrmd_notfound").unwrap();
    writeln!(out, "    jmp .Lfrmd_err").unwrap();
    writeln!(out, ".Lfrmd_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    xor %esi, %esi                 # payload unused").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrmd_notfound:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_notfound_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrmd_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(pathbuf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_rmdir_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // LSP port (P0): `ferra_read_stdin_line() -> %rax`: read
    // one line from stdin (fd 0), one byte per `read` syscall,
    // returning a `Result<String, String>` box. Frame slots
    // (from %rbp): -8 buf, -16 cap, -24 len. The `push %rbx`
    // dance is not needed here (no callee-saved register is
    // used); `ferra_alloc`/`ferra_free` are used, like the other
    // `--emit-asm` mirrors.
    writeln!(out, "ferra_read_stdin_line:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $64, %rsp").unwrap();
    writeln!(out, "    mov $4104, %rdi                # ferra_alloc(4096 + 8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # buf").unwrap();
    writeln!(out, "    movq $4096, -16(%rbp)          # cap").unwrap();
    writeln!(out, "    movq $0, -24(%rbp)             # len").unwrap();
    writeln!(out, ".Lfrsl_loop:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # len").unwrap();
    writeln!(out, "    cmp -16(%rbp), %rax            # cmp cap, %rax").unwrap();
    writeln!(out, "    jne .Lfrsl_read").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # buf").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # cap").unwrap();
    writeln!(out, "    add %rax, %rax                 # cap *= 2").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)").unwrap();
    writeln!(out, "    lea 8(%rax), %rsi              # size").unwrap();
    writeln!(out, "    call ferra_realloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # buf").unwrap();
    writeln!(out, ".Lfrsl_read:").unwrap();
    writeln!(out, "    xor %edi, %edi                 # fd 0").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi             # buf").unwrap();
    writeln!(out, "    add $8, %rsi").unwrap();
    writeln!(out, "    add -24(%rbp), %rsi            # buf+8+len").unwrap();
    writeln!(out, "    mov $1, %rdx").unwrap();
    writeln!(out, "    xor %eax, %eax                 # SYS_read = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfrsl_eof").unwrap();
    writeln!(out, "    js .Lfrsl_read_err").unwrap();
    writeln!(out, "    add %rax, -24(%rbp)            # len += 1").unwrap();
    writeln!(out, "    movzbq (%rsi), %rax            # byte just read").unwrap();
    writeln!(out, "    cmp $10, %al                   # '\\n'").unwrap();
    writeln!(out, "    je .Lfrsl_done").unwrap();
    writeln!(out, "    jmp .Lfrsl_loop").unwrap();
    writeln!(out, ".Lfrsl_eof:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lfrsl_ok                  # partial line is Ok, unstripped").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_stdin_eof(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrsl_done:").unwrap();
    writeln!(out, "    subq $1, -24(%rbp)             # drop the '\\n'").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfrsl_ok").unwrap();
    writeln!(out, "    mov -8(%rbp), %rsi             # buf").unwrap();
    writeln!(out, "    add $8, %rsi").unwrap();
    writeln!(out, "    add -24(%rbp), %rsi").unwrap();
    writeln!(out, "    sub $1, %rsi                   # buf+8+len-1").unwrap();
    writeln!(out, "    movzbq (%rsi), %rax").unwrap();
    writeln!(out, "    cmp $13, %al                   # '\\r'").unwrap();
    writeln!(out, "    jne .Lfrsl_ok").unwrap();
    writeln!(out, "    subq $1, -24(%rbp)             # len -= 1").unwrap();
    writeln!(out, ".Lfrsl_ok:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # buf").unwrap();
    writeln!(out, "    mov -24(%rbp), %rcx            # len").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # [buf] = len").unwrap();
    writeln!(out, "    lea 8(%rax), %rsi              # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrsl_read_err:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_stdin_read_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // LSP port (P0): `ferra_read_stdin_bytes(n: i32 in %rdi)
    // -> %rax`: read exactly `n` bytes from stdin (fd 0),
    // looping over short reads, returning a
    // `Result<String, String>` box. Frame slots (from %rbp):
    // -8 n, -16 buf, -24 len.
    writeln!(out, "ferra_read_stdin_bytes:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $32, %rsp").unwrap();
    writeln!(out, "    movslq %edi, %rdi              # sign-extend i32 n").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # n").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    js .Lfrsb_size_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # n").unwrap();
    writeln!(out, "    add $8, %rax                   # n+8").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # ferra_alloc(n+8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # buf").unwrap();
    writeln!(out, "    movq $0, -24(%rbp)             # len").unwrap();
    writeln!(out, ".Lfrsb_loop:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # len").unwrap();
    writeln!(out, "    cmp -8(%rbp), %rax             # cmp n, %rax").unwrap();
    writeln!(out, "    je .Lfrsb_done").unwrap();
    writeln!(out, "    xor %edi, %edi                 # fd 0").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # buf").unwrap();
    writeln!(out, "    add $8, %rsi").unwrap();
    writeln!(out, "    add -24(%rbp), %rsi            # buf+8+len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdx             # n").unwrap();
    writeln!(out, "    sub -24(%rbp), %rdx            # n-len").unwrap();
    writeln!(out, "    xor %eax, %eax                 # SYS_read = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfrsb_eof").unwrap();
    writeln!(out, "    js .Lfrsb_read_err").unwrap();
    writeln!(out, "    add %rax, -24(%rbp)            # len += n").unwrap();
    writeln!(out, "    jmp .Lfrsb_loop").unwrap();
    writeln!(out, ".Lfrsb_done:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # buf").unwrap();
    writeln!(out, "    mov -24(%rbp), %rcx            # len").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # [buf] = len").unwrap();
    writeln!(out, "    lea 8(%rax), %rsi              # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrsb_eof:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_stdin_eof(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrsb_read_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # ferra_free(buf)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_stdin_read_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfrsb_size_err:").unwrap();
    writeln!(out, "    lea .Lferra_stdin_size_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.7: std::io fd + std::process helpers (Linux).
    writeln!(out, "ferra_io_read_fd:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    movslq %edi, %rdi").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)").unwrap();
    writeln!(out, "    movslq %esi, %rsi").unwrap();
    writeln!(out, "    mov %rsi, -16(%rbp)").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    js .Lfio_r_size_err").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax").unwrap();
    writeln!(out, "    add $8, %rax").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)").unwrap();
    writeln!(out, ".Lfio_r_loop:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi").unwrap();
    writeln!(out, "    add $8, %rsi").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdx").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    cmp $-4, %rax").unwrap();
    writeln!(out, "    je .Lfio_r_loop").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfio_r_err").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    mov -32(%rbp), %rcx").unwrap();
    writeln!(out, "    mov %rcx, (%rax)").unwrap();
    writeln!(out, "    lea 8(%rax), %rsi").unwrap();
    writeln!(out, "    xor %edi, %edi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfio_r_err:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_io_read_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    mov $1, %rdi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfio_r_size_err:").unwrap();
    writeln!(out, "    lea .Lferra_stdin_size_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    mov $1, %rdi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_io_write_fd:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    movslq %edi, %rdi").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)").unwrap();
    writeln!(out, "    mov %rsi, -16(%rbp)").unwrap();
    writeln!(out, "    mov -8(%rsi), %rax").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)").unwrap();
    writeln!(out, "    movq $0, -32(%rbp)").unwrap();
    writeln!(out, ".Lfio_w_loop:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax").unwrap();
    writeln!(out, "    cmp -24(%rbp), %rax").unwrap();
    writeln!(out, "    jae .Lfio_w_ok").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi").unwrap();
    writeln!(out, "    add -32(%rbp), %rsi").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdx").unwrap();
    writeln!(out, "    sub -32(%rbp), %rdx").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    cmp $-4, %rax").unwrap();
    writeln!(out, "    je .Lfio_w_loop").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lfio_w_err").unwrap();
    writeln!(out, "    add %rax, -32(%rbp)").unwrap();
    writeln!(out, "    jmp .Lfio_w_loop").unwrap();
    writeln!(out, ".Lfio_w_ok:").unwrap();
    writeln!(out, "    xor %edi, %edi").unwrap();
    writeln!(out, "    xor %esi, %esi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfio_w_err:").unwrap();
    writeln!(out, "    lea .Lferra_io_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    mov $1, %rdi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_io_close_fd:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $16, %rsp").unwrap();
    writeln!(out, "    movslq %edi, %rdi").unwrap();
    writeln!(out, "    mov $3, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lfio_c_err").unwrap();
    writeln!(out, "    xor %edi, %edi").unwrap();
    writeln!(out, "    xor %esi, %esi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfio_c_err:").unwrap();
    writeln!(out, "    lea .Lferra_io_close_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    mov $1, %rdi").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_io_open:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -8(%rbp)").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax").unwrap();
    writeln!(out, "    cmp $1, %rax").unwrap();
    writeln!(out, "    je .Lfio_o_write").unwrap();
    writeln!(out, "    cmp $2, %rax").unwrap();
    writeln!(out, "    je .Lfio_o_append").unwrap();
    writeln!(out, "    xor %esi, %esi").unwrap();
    writeln!(out, "    jmp .Lfio_o_do").unwrap();
    writeln!(out, ".Lfio_o_write:").unwrap();
    writeln!(out, "    mov $577, %esi").unwrap();
    writeln!(out, "    jmp .Lfio_o_do").unwrap();
    writeln!(out, ".Lfio_o_append:").unwrap();
    writeln!(out, "    mov $1089, %esi").unwrap();
    writeln!(out, ".Lfio_o_do:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $420, %edx").unwrap();
    writeln!(out, "    mov $2, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_process_spawn:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $128, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -64(%rbp)").unwrap();
    writeln!(out, "    mov %rdx, -24(%rbp)").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)").unwrap();
    writeln!(out, "    movq $-1, -32(%rbp)").unwrap();
    writeln!(out, "    movq $-1, -40(%rbp)").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfps_fork").unwrap();
    writeln!(out, "    lea -104(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $22, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfps_fail").unwrap();
    writeln!(out, "    mov -104(%rbp), %eax").unwrap();
    writeln!(out, "    movslq %eax, %rax").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)").unwrap();
    writeln!(out, "    mov -100(%rbp), %eax").unwrap();
    writeln!(out, "    movslq %eax, %rax").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)").unwrap();
    writeln!(out, ".Lfps_fork:").unwrap();
    writeln!(out, "    mov $57, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfps_fail_close").unwrap();
    writeln!(out, "    je .Lfps_child").unwrap();
    writeln!(out, "    mov %rax, -48(%rbp)").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfps_pack").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $3, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfps_pack:").unwrap();
    writeln!(out, "    mov -48(%rbp), %rax").unwrap();
    writeln!(out, "    shl $32, %rax").unwrap();
    writeln!(out, "    mov -32(%rbp), %rcx").unwrap();
    writeln!(out, "    mov %ecx, %ecx").unwrap();
    writeln!(out, "    or %rcx, %rax").unwrap();
    writeln!(out, "    jmp .Lfps_done").unwrap();
    writeln!(out, ".Lfps_fail_close:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfps_fail").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $3, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $3, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfps_fail:").unwrap();
    writeln!(out, "    mov $-1, %rax").unwrap();
    writeln!(out, ".Lfps_done:").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -56(%rbp), %rax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfps_child:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfps_exec").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $1, %esi").unwrap();
    writeln!(out, "    mov $33, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $3, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax").unwrap();
    writeln!(out, "    cmp $2, %rax").unwrap();
    writeln!(out, "    jbe .Lfps_exec").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    mov $3, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfps_exec:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax").unwrap();
    writeln!(out, "    mov %rax, -88(%rbp)").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax").unwrap();
    writeln!(out, "    mov %rax, -80(%rbp)").unwrap();
    writeln!(out, "    movq $0, -72(%rbp)").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi").unwrap();
    writeln!(out, "    lea -88(%rbp), %rsi").unwrap();
    writeln!(out, "    mov ferra_argc(%rip), %rax").unwrap();
    writeln!(out, "    shl $3, %rax").unwrap();
    writeln!(out, "    mov ferra_argv(%rip), %rdx").unwrap();
    writeln!(out, "    add %rax, %rdx").unwrap();
    writeln!(out, "    add $8, %rdx").unwrap();
    writeln!(out, "    mov $59, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $127, %edi").unwrap();
    writeln!(out, "    mov $231, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "ferra_process_wait:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $32, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)").unwrap();
    writeln!(out, ".Lfpw_loop:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi").unwrap();
    writeln!(out, "    lea -16(%rbp), %rsi").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    xor %r10d, %r10d").unwrap();
    writeln!(out, "    mov $61, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    cmp $-4, %rax").unwrap();
    writeln!(out, "    je .Lfpw_loop").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfpw_fail").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    and $127, %rcx").unwrap();
    writeln!(out, "    jne .Lfpw_signal").unwrap();
    writeln!(out, "    shr $8, %rax").unwrap();
    writeln!(out, "    and $255, %eax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfpw_signal:").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, "    add $128, %rax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfpw_fail:").unwrap();
    writeln!(out, "    mov $-1, %rax").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_process_id:").unwrap();
    writeln!(out, "    mov $39, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_process_exit:").unwrap();
    writeln!(out, "    movslq %edi, %rdi").unwrap();
    writeln!(out, "    mov $231, %eax").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.5 (docs/design/V4.5.md §7):
    // `ferra_process_run_capture(path in %rdi, arg in %rsi,
    // capture in %rdx) -> %rax`: fork+exec with stdout+stderr
    // merged into the capture file; exit code / 128+signal /
    // -1. Frame slots mirror the direct emitter's helper.
    writeln!(out, "ferra_process_run_capture:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $96, %rsp").unwrap();
    writeln!(out, "    mov %rsi, -64(%rbp)            # arg src").unwrap();
    writeln!(out, "    mov %rdx, -72(%rbp)            # capture src").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -8(%rbp)             # pathbuf").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # argbuf").unwrap();
    writeln!(out, "    mov -72(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_path_to_cstr").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # capbuf").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # open(capbuf, 577, 0644)").unwrap();
    writeln!(out, "    mov $577, %esi").unwrap();
    writeln!(out, "    mov $420, %edx").unwrap();
    writeln!(out, "    mov $2, %eax                   # SYS_open").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfprc_fail").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # fd").unwrap();
    writeln!(out, "    mov $57, %eax                  # SYS_fork").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfprc_fail_close").unwrap();
    writeln!(out, "    je .Lfprc_child").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)            # pid").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $3, %eax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfprc_wait:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi            # pid").unwrap();
    writeln!(out, "    lea -48(%rbp), %rsi            # &status").unwrap();
    writeln!(out, "    xor %edx, %edx                 # options").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # rusage").unwrap();
    writeln!(out, "    mov $61, %eax                  # SYS_wait4").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    cmp $-4, %rax                  # EINTR").unwrap();
    writeln!(out, "    je .Lfprc_wait").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lfprc_fail").unwrap();
    writeln!(out, "    mov -48(%rbp), %rax            # status").unwrap();
    writeln!(out, "    mov %rax, %rcx").unwrap();
    writeln!(out, "    and $127, %rcx").unwrap();
    writeln!(out, "    jne .Lfprc_signal").unwrap();
    writeln!(out, "    shr $8, %rax").unwrap();
    writeln!(out, "    and $255, %eax").unwrap();
    writeln!(out, "    jmp .Lfprc_done").unwrap();
    writeln!(out, ".Lfprc_signal:").unwrap();
    writeln!(out, "    mov %rcx, %rax").unwrap();
    writeln!(out, "    add $128, %rax").unwrap();
    writeln!(out, "    jmp .Lfprc_done").unwrap();
    writeln!(out, ".Lfprc_fail_close:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $3, %eax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfprc_fail:").unwrap();
    writeln!(out, "    mov $-1, %rax").unwrap();
    writeln!(out, ".Lfprc_done:").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # result").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -56(%rbp), %rax            # result").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfprc_child:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $1, %esi").unwrap();
    writeln!(out, "    mov $33, %eax                  # SYS_dup2").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi").unwrap();
    writeln!(out, "    mov $2, %esi").unwrap();
    writeln!(out, "    mov $33, %eax                  # SYS_dup2").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # fd").unwrap();
    writeln!(out, "    cmp $2, %rax").unwrap();
    writeln!(out, "    jbe .Lfprc_exec").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    mov $3, %eax                   # SYS_close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lfprc_exec:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # pathbuf").unwrap();
    writeln!(out, "    mov %rax, -96(%rbp)            # argv[0]").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # argbuf").unwrap();
    writeln!(out, "    mov %rax, -88(%rbp)            # argv[1]").unwrap();
    writeln!(out, "    movq $0, -80(%rbp)             # argv[2]").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # path").unwrap();
    writeln!(out, "    lea -96(%rbp), %rsi            # argv").unwrap();
    writeln!(out, "    mov ferra_argc(%rip), %rax").unwrap();
    writeln!(out, "    shl $3, %rax").unwrap();
    writeln!(out, "    mov ferra_argv(%rip), %rdx").unwrap();
    writeln!(out, "    add %rax, %rdx").unwrap();
    writeln!(out, "    add $8, %rdx                   # envp").unwrap();
    writeln!(out, "    mov $59, %eax                  # SYS_execve").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $127, %edi                 # exec failed").unwrap();
    writeln!(out, "    mov $231, %eax                 # SYS_exit_group").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_panic_index:").unwrap();
    writeln!(out, "    lea .Lferra_index(%rip), %rdi").unwrap();
    writeln!(out, "    mov $20, %rsi").unwrap();
    writeln!(out, "    jmp ferra_panic_halt").unwrap();
    } else {
    // Index-out-of-bounds panic: message to stderr, exit 101.
    writeln!(out, "ferra_panic_index:").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    mov $2, %rdi").unwrap();
    writeln!(out, "    lea .Lferra_index(%rip), %rsi").unwrap();
    writeln!(out, "    mov ${}, %rdx", b"index out of bounds\n".len()).unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    mov $101, %rdi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_panic_oom:").unwrap();
    writeln!(out, "    lea .Lferra_oom(%rip), %rdi").unwrap();
    writeln!(out, "    mov $14, %rsi").unwrap();
    writeln!(out, "    jmp ferra_panic_halt").unwrap();
    } else {
    // Out-of-memory panic: message to stderr, exit 101.
    writeln!(out, "ferra_panic_oom:").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    mov $2, %rdi").unwrap();
    writeln!(out, "    lea .Lferra_oom(%rip), %rsi").unwrap();
    writeln!(out, "    mov ${}, %rdx", b"out of memory\n".len()).unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    mov $101, %rdi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_panic_chan_closed:").unwrap();
    writeln!(out, "    lea .Lferra_chan_closed(%rip), %rdi").unwrap();
    writeln!(out, "    mov $23, %rsi").unwrap();
    writeln!(out, "    jmp ferra_panic_halt").unwrap();
    } else {
    // v1.3: channel panics: message to stderr, exit 101.
    writeln!(out, "ferra_panic_chan_closed:").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    mov $2, %rdi").unwrap();
    writeln!(out, "    lea .Lferra_chan_closed(%rip), %rsi").unwrap();
    writeln!(out, "    mov ${}, %rdx", b"send on closed channel\n".len()).unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    mov $101, %rdi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_panic_chan_cap:").unwrap();
    writeln!(out, "    lea .Lferra_chan_cap(%rip), %rdi").unwrap();
    writeln!(out, "    mov $34, %rsi").unwrap();
    writeln!(out, "    jmp ferra_panic_halt").unwrap();
    } else {
    writeln!(out, "ferra_panic_chan_cap:").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    mov $2, %rdi").unwrap();
    writeln!(out, "    lea .Lferra_chan_cap(%rip), %rsi").unwrap();
    writeln!(out, "    mov ${}, %rdx", b"channel capacity must be positive\n".len()).unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    mov $101, %rdi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if freestanding {
    writeln!(out, "ferra_panic_mutex_poisoned:").unwrap();
    writeln!(out, "    lea .Lferra_mutex_poisoned(%rip), %rdi").unwrap();
    writeln!(out, "    mov $19, %rsi").unwrap();
    writeln!(out, "    jmp ferra_panic_halt").unwrap();
    } else {
    // v3.2: `Mutex` poisoning (docs/design/V3.2.md §5.2).
    writeln!(out, "ferra_panic_mutex_poisoned:").unwrap();
    writeln!(out, "    mov $1, %rax").unwrap();
    writeln!(out, "    mov $2, %rdi").unwrap();
    writeln!(out, "    lea .Lferra_mutex_poisoned(%rip), %rsi").unwrap();
    writeln!(out, "    mov ${}, %rdx", b"mutex is poisoned\n".len()).unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $231, %rax").unwrap();
    writeln!(out, "    mov $101, %rdi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if !freestanding {
    // v1.2: `ferra_mutex_new(value in %rdi) -> %rax`: ferra_alloc a
    // 24-byte box `[lock:8][value:8][poisoned:8]` (v3.2, the
    // poisoned word at offset 16), lock word 0. Mirrors
    // `ferra_box_new` (the push aligns the stack for `ferra_alloc`).
    writeln!(out, "ferra_mutex_new:").unwrap();
    writeln!(out, "    push %rdi                      # save value").unwrap();
    writeln!(out, "    mov $24, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    pop %rcx                       # value").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)               # lock = 0").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)              # value").unwrap();
    writeln!(out, "    movq $0, 16(%rax)             # poisoned = 0").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: `ferra_mutex_lock(box in %rdi) -> %rax`: a 3-state
    // futex lock (0 = free, 1 = locked, 2 = locked with a waiter),
    // the allocator-lock discipline — a contended acquirer marks
    // state 2 and FUTEX_WAITs instead of spinning (see the
    // direct-ELF `emit_mutex_lock` in elf.rs). Returns the box
    // pointer — the guard IS the box pointer, so the caller reads
    // the protected value at offset 8.
    writeln!(out, "ferra_mutex_lock:").unwrap();
    writeln!(out, "    mov $1, %eax").unwrap();
    writeln!(out, "    xchg %eax, (%rdi)").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lml_done").unwrap();
    writeln!(out, ".Lml_spin:").unwrap();
    writeln!(out, "    mov $2, %eax").unwrap();
    writeln!(out, "    xchg %eax, (%rdi)").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lml_done").unwrap();
    writeln!(out, "    xor %esi, %esi                 # FUTEX_WAIT, offset 0").unwrap();
    writeln!(out, "    mov $2, %edx                   # expected value").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # timeout = NULL").unwrap();
    writeln!(out, "    mov $202, %eax                 # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    jmp .Lml_spin").unwrap();
    writeln!(out, ".Lml_done:").unwrap();
    writeln!(out, "    mov %rdi, %rax                # return the box").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v1.2: `ferra_mutex_unlock(box in %rdi)`: release with a
    // locked exchange of 0 (a full barrier). A null pointer is a
    // no-op (a moved-from guard slot is zeroed by its `Drop`).
    writeln!(out, "ferra_mutex_unlock:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lmu_done").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    xchg %eax, (%rdi)             # old value in %eax").unwrap();
    writeln!(out, "    cmp $2, %rax").unwrap();
    writeln!(out, "    jne .Lmu_done").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 waiter").unwrap();
    writeln!(out, "    xor %r10d, %r10d").unwrap();
    writeln!(out, "    mov $202, %eax                # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lmu_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: `ferra_mutex_try_lock(box in %rdi) -> %rax`: one
    // `lock cmpxchg` attempt — the box on success, 0 on failure.
    // A plain `xchg` would clobber a 2 into a 1 and lose a waiter.
    writeln!(out, "ferra_mutex_try_lock:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lmtl_fail").unwrap();
    writeln!(out, "    mov $1, %ecx").unwrap();
    writeln!(out, "    xor %eax, %eax                # expected value 0").unwrap();
    writeln!(out, "    lock cmpxchg %ecx, (%rdi)").unwrap();
    writeln!(out, "    jne .Lmtl_fail").unwrap();
    writeln!(out, "    mov %rdi, %rax                # return the box").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lmtl_fail:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: `ferra_mutex_lock_poisoned(box in %rdi) -> %rax`: the
    // `Mutex::lock` entry point — panics when the poisoned word at
    // offset 16 is non-zero, else `ferra_mutex_lock`. Channels keep
    // calling `ferra_mutex_lock` directly.
    writeln!(out, "ferra_mutex_lock_poisoned:").unwrap();
    writeln!(out, "    mov 16(%rdi), %rax            # poisoned").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne ferra_panic_mutex_poisoned").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.0: `ferra_dyn_drop(box in %rdi)` — drop a `dyn Trait`
    // object (§8.2): a null box is a no-op; otherwise call the
    // drop function in the vtable's first slot with the data
    // pointer (`box + 8`), then free the `[vtable, data]` box.
    writeln!(out, "ferra_dyn_drop:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Ldd_done").unwrap();
    writeln!(out, "    push %rdi                     # save the box").unwrap();
    writeln!(out, "    mov (%rdi), %rax              # vtable").unwrap();
    writeln!(out, "    mov 8(%rax), %rax             # drop fn (slot 1)").unwrap();
    writeln!(out, "    mov 8(%rdi), %rdi             # data").unwrap();
    writeln!(out, "    call *%rax").unwrap();
    writeln!(out, "    pop %rdi                      # restore the box").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, ".Ldd_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.11: `ferra_closure_drop(env in %rdi)` — drop a
    // closure value: a null environment is a no-op; otherwise
    // tail-call the drop function in slot 1 with the
    // environment (it drops the move captures and frees the
    // box — docs/design/V4.11.md §5).
    writeln!(out, "ferra_closure_drop:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lcd_done").unwrap();
    writeln!(out, "    mov 8(%rdi), %rax             # drop fn").unwrap();
    writeln!(out, "    jmp *%rax").unwrap();
    writeln!(out, ".Lcd_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.0: `ferra_condvar_new() -> %rax` — allocate the
    // condition-variable box (§8.4): `[seq:8]`, the futex
    // generation counter, zeroed.
    writeln!(out, "ferra_condvar_new:").unwrap();
    writeln!(out, "    mov $8, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)               # seq = 0").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.0: `ferra_condvar_wait(cv in %rdi, mutex in %rsi) ->
    // %rax` — atomically release the mutex and wait, then
    // re-acquire it and return the mutex box (§8.4, Mesa
    // semantics). The futex wait checks the saved generation
    // counter atomically, so a notify between the unlock and
    // the wait cannot be lost.
    writeln!(out, "ferra_condvar_wait:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    mov %rdi, %r13                # cv").unwrap();
    writeln!(out, "    mov %rsi, %r12                # mutex").unwrap();
    writeln!(out, "    mov (%r13), %rbx              # seq = *cv").unwrap();
    writeln!(out, "    mov %r12, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    mov %r13, %rdi                # uaddr = cv").unwrap();
    writeln!(out, "    xor %esi, %esi                # FUTEX_WAIT").unwrap();
    writeln!(out, "    mov %rbx, %rdx                # expected = seq").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    mov $202, %eax                # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %r12, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock_poisoned").unwrap();
    writeln!(out, "    mov %r12, %rax                # return the mutex box").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.0: `ferra_condvar_notify_one(cv in %rdi)` — bump the
    // generation counter (an atomic `lock incq`, so a concurrent
    // `FUTEX_WAIT` check cannot miss it) and wake one waiter
    // (§8.4).
    writeln!(out, "ferra_condvar_notify_one:").unwrap();
    writeln!(out, "    lock incq (%rdi)").unwrap();
    writeln!(out, "    mov $1, %esi                  # FUTEX_WAKE = 1").unwrap();
    writeln!(out, "    mov $1, %edx                  # wake 1 waiter").unwrap();
    writeln!(out, "    xor %r10d, %r10d").unwrap();
    writeln!(out, "    mov $202, %eax                # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();

    // v4.0: `ferra_condvar_notify_all(cv in %rdi)` — bump the
    // generation counter and wake all waiters (§8.4).
    writeln!(out, "ferra_condvar_notify_all:").unwrap();
    writeln!(out, "    lock incq (%rdi)").unwrap();
    writeln!(out, "    mov $1, %esi                  # FUTEX_WAKE = 1").unwrap();
    writeln!(out, "    mov $0x7fffffff, %edx         # wake all waiters").unwrap();
    writeln!(out, "    xor %r10d, %r10d").unwrap();
    writeln!(out, "    mov $202, %eax                # futex").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: `ferra_mutex_is_poisoned(box in %rdi) -> %rax (0/1)`:
    // the poisoned word at offset 16. Null-safe.
    writeln!(out, "ferra_mutex_is_poisoned:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lmip_zero").unwrap();
    writeln!(out, "    mov 16(%rdi), %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lmip_zero:").unwrap();
    writeln!(out, "    xor %eax, %eax").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: `ferra_thread_sleep(ms in %rdi) -> ()`: sleep at least
    // `ms` milliseconds — `nanosleep` (syscall 35) with a `timespec`
    // on the stack, EINTR-retried with the remaining time. `ms <= 0`
    // returns at once. Frame: `[saved rbp][rbx][40 bytes]` with the
    // request at -48(%rbp) / -40(%rbp) and the remainder at
    // -32(%rbp) / -24(%rbp) (see the direct-ELF `emit_thread_sleep`
    // in elf.rs).
    writeln!(out, "ferra_thread_sleep:").unwrap();
    writeln!(out, "    test %rdi, %rdi               # ms").unwrap();
    writeln!(out, "    jle .Ltsl_early").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    push %rbx                      # save ms").unwrap();
    writeln!(out, "    sub $40, %rsp").unwrap();
    writeln!(out, "    mov %rdi, %rbx").unwrap();
    writeln!(out, "    mov %rbx, %rax").unwrap();
    writeln!(out, "    mov $1000, %rcx").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    div %rcx                      # rax = sec, rdx = rem ms").unwrap();
    writeln!(out, "    mov %rax, -48(%rbp)            # tv_sec").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    imul $1000000, %eax            # nsec").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)            # tv_nsec").unwrap();
    writeln!(out, "    movq $0, -32(%rbp)").unwrap();
    writeln!(out, "    movq $0, -24(%rbp)").unwrap();
    writeln!(out, ".Ltsl_loop:").unwrap();
    writeln!(out, "    lea -48(%rbp), %rdi           # req").unwrap();
    writeln!(out, "    lea -32(%rbp), %rsi           # rem").unwrap();
    writeln!(out, "    mov $35, %rax                 # nanosleep").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Ltsl_done").unwrap();
    writeln!(out, "    cmp $-4, %rax                 # EINTR").unwrap();
    writeln!(out, "    jne .Ltsl_done").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax").unwrap();
    writeln!(out, "    mov %rax, -48(%rbp)").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)").unwrap();
    writeln!(out, "    jmp .Ltsl_loop").unwrap();
    writeln!(out, ".Ltsl_done:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rbx").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltsl_early:").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: `ferra_thread_yield() -> ()`: `sched_yield` (syscall 24).
    writeln!(out, "ferra_thread_yield:").unwrap();
    writeln!(out, "    mov $24, %rax                 # sched_yield").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v3.2: atomics (docs/design/V3.2.md §7.1) — one 8-byte box
    // `[value:8]`, never freed. `load` is a plain `mov` (x86 TSO),
    // `store` a locked `xchg` (full barrier), `compare_exchange` a
    // single `lock cmpxchg`.
    writeln!(out, "ferra_atomic_new:").unwrap();
    writeln!(out, "    push %rdi                      # save value").unwrap();
    writeln!(out, "    mov $8, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    pop %rcx                       # value").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # value").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_atomic_load:").unwrap();
    writeln!(out, "    mov (%rdi), %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_atomic_store:").unwrap();
    writeln!(out, "    lock xchg %rsi, (%rdi)").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_atomic_compare_exchange:").unwrap();
    writeln!(out, "    mov %rsi, %rax                # expected").unwrap();
    writeln!(out, "    mov %rdx, %rcx                # desired").unwrap();
    writeln!(out, "    lock cmpxchg %rcx, (%rdi)").unwrap();
    writeln!(out, "    sete %al").unwrap();
    writeln!(out, "    movzbq %al, %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v1.2: `ferra_thread_spawn(fn_ptr in %rdi, arg in %rsi) ->
    // %rax`: clone a thread with a fresh 8 MiB ferra_alloc'd stack,
    // returning a handle box `[done:8][stack_ptr:8][result:8]`
    // (see the direct-ELF `emit_thread_spawn` in elf.rs for the
    // full design note — in particular the handle's `done` flag
    // is written by the child, not by the kernel, because the
    // kernel writes the CLONE_CHILD_SETTID word asynchronously).
    // Flags: CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND |
    // CLONE_THREAD | CLONE_SYSVSEM = 0x00050F00.
    writeln!(out, "ferra_thread_spawn:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    mov %rdi, %r12                # fn_ptr").unwrap();
    writeln!(out, "    mov %rsi, %r13                # arg").unwrap();
    writeln!(out, "    sub $8, %rsp                  # align for ferra_alloc").unwrap();
    writeln!(out, "    mov $24, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, %r14                # handle").unwrap();
    writeln!(out, "    movq $0, (%rax)               # done = 0").unwrap();
    writeln!(out, "    movq $0, 16(%rax)             # result = 0").unwrap();
    writeln!(out, "    sub $8, %rsp                  # align for ferra_alloc").unwrap();
    writeln!(out, "    mov $8388608, %rdi            # 8 MiB stack").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    add $8, %rsp").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, %rbx                # stack ptr").unwrap();
    writeln!(out, "    mov %rbx, 8(%r14)             # stack ptr").unwrap();
    // The stack top is the mapped base + the mapped size (read
    // from the block header), not `ptr + 8388608`: `ferra_alloc`
    // returns 8 bytes past the base, so adding the requested
    // size would leave the child's stack misaligned by 8 (the
    // direct emitter does the same — see `emit_thread_spawn`
    // in elf.rs). The mapped size is page-rounded, so the top
    // is 16-byte aligned, as the child expects.
    writeln!(out, "    mov -8(%rax), %rcx            # mapped size").unwrap();
    writeln!(out, "    lea -8(%rax), %rax            # base").unwrap();
    writeln!(out, "    add %rcx, %rax                # stack top").unwrap();
    writeln!(out, "    mov %rax, %rsi").unwrap();
    writeln!(out, "    mov $0x50f00, %rdi            # clone flags").unwrap();
    writeln!(out, "    xor %edx, %edx                # parent_tid = NULL").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # tls = NULL").unwrap();
    writeln!(out, "    xor %r8d, %r8d                # child_tid = NULL").unwrap();
    writeln!(out, "    mov $56, %rax                 # clone").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js ferra_panic_oom            # clone failed").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lts_child").unwrap();
    writeln!(out, "    mov %r14, %rax                # parent: return handle").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lts_child:").unwrap();
    writeln!(out, "    mov %r13, %rdi                # arg").unwrap();
    writeln!(out, "    call *%r12").unwrap();
    writeln!(out, "    mov %rax, 16(%r14)            # result").unwrap();
    writeln!(out, "    movq $1, (%r14)               # done = 1").unwrap();
    writeln!(out, "    mov %r14, %rdi                # futex uaddr = handle").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 waiter").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $60, %rax                 # exit (this thread only)").unwrap();
    writeln!(out, "    xor %edi, %edi").unwrap();
    writeln!(out, "    syscall").unwrap();
    }

    if !freestanding {
    // v1.2: `ferra_thread_join(handle in %rdi) -> %rax`:
    // FUTEX_WAIT on the handle's `done` word until the child sets
    // it, then read the result, free the stack and the handle.
    writeln!(out, "ferra_thread_join:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    mov %rdi, %r13                # handle").unwrap();
    writeln!(out, ".Ltj_loop:").unwrap();
    writeln!(out, "    mov (%r13), %rax              # done").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Ltj_done").unwrap();
    writeln!(out, "    mov %r13, %rdi                # futex uaddr").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    xor %esi, %esi                # FUTEX_WAIT").unwrap();
    writeln!(out, "    xor %edx, %edx                # val = 0").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    jmp .Ltj_loop").unwrap();
    writeln!(out, ".Ltj_done:").unwrap();
    writeln!(out, "    mov 16(%r13), %rax            # result").unwrap();
    writeln!(out, "    push %rax                      # save result").unwrap();
    writeln!(out, "    mov 8(%r13), %rdi             # stack ptr").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov %r13, %rdi                # handle").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    pop %rax                       # result").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v1.3: channels (see docs/design/V1.3.md §5). Mirrors the direct-ELF
    // helpers in elf.rs exactly — including the explicit
    // header initialisation (`ferra_alloc` memory is not
    // zeroed: freelist blocks are reused).
    //
    // ferra_channel_new(cap in %rdi) -> %rax: ferra_alloc one channel
    // box `[lock:8][cap:8][head:8][tail:8][len:8][senders:8]
    // [closed:8][empty_seq:8][full_seq:8][ring: 8*cap]`; `cap <=
    // 0` panics. The size `72 + 8 * cap` is computed in 64 bits.
    writeln!(out, "ferra_channel_new:").unwrap();
    writeln!(out, "    test %rdi, %rdi               # cap").unwrap();
    writeln!(out, "    jle ferra_panic_chan_cap").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    mov %rdi, %rbx                # cap").unwrap();
    writeln!(out, "    mov %rdi, %rax").unwrap();
    writeln!(out, "    shl $3, %rax                  # 8 * cap").unwrap();
    writeln!(out, "    add $72, %rax                 # header").unwrap();
    writeln!(out, "    mov %rax, %rdi                # size").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)               # lock = 0").unwrap();
    writeln!(out, "    mov %rbx, 8(%rax)              # cap").unwrap();
    writeln!(out, "    movq $0, 16(%rax)             # head = 0").unwrap();
    writeln!(out, "    movq $0, 24(%rax)             # tail = 0").unwrap();
    writeln!(out, "    movq $0, 32(%rax)             # len = 0").unwrap();
    writeln!(out, "    movq $1, 40(%rax)             # senders = 1").unwrap();
    writeln!(out, "    movq $0, 48(%rax)             # closed = 0").unwrap();
    writeln!(out, "    movq $0, 56(%rax)             # empty_seq = 0").unwrap();
    writeln!(out, "    movq $0, 64(%rax)             # full_seq = 0").unwrap();
    writeln!(out, "    lea 72(%rax), %r8             # ring").unwrap();
    writeln!(out, "    mov %rbx, %rcx                # cap").unwrap();
    writeln!(out, ".Lcn_zero:").unwrap();
    writeln!(out, "    movq $0, (%r8)                # ring slot = 0").unwrap();
    writeln!(out, "    add $8, %r8").unwrap();
    writeln!(out, "    dec %rcx").unwrap();
    writeln!(out, "    jnz .Lcn_zero").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_channel_send(box in %rdi, value in %rsi): enqueue
    // (blocking while the queue is full). Check order is
    // load-bearing: `closed == 1` panics first, then `len < cap`
    // enqueues. The lock is never held across the futex wait.
    writeln!(out, "ferra_channel_send:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    push %r15").unwrap();
    writeln!(out, "    mov %rdi, %r13                # box").unwrap();
    writeln!(out, "    mov %rsi, %r14                # value").unwrap();
    writeln!(out, "    mov 8(%r13), %rax             # cap").unwrap();
    writeln!(out, "    cmp $-1, %rax                 # unbounded?").unwrap();
    writeln!(out, "    je .Lcs_unbounded").unwrap();
    writeln!(out, ".Lcs_loop:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 48(%r13), %rax            # closed").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcs_closed").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    mov 8(%r13), %rcx             # cap").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    jae .Lcs_full").unwrap();
    writeln!(out, "    mov 24(%r13), %rax            # tail").unwrap();
    writeln!(out, "    mov 8(%r13), %rcx             # cap").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    div %rcx                      # rdx = tail % cap").unwrap();
    writeln!(out, "    shl $3, %rdx").unwrap();
    writeln!(out, "    add %r13, %rdx").unwrap();
    writeln!(out, "    add $72, %rdx                 # slot addr").unwrap();
    writeln!(out, "    mov %r14, (%rdx)              # ring[idx] = value").unwrap();
    writeln!(out, "    mov 24(%r13), %rax            # tail").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 24(%r13)").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 56(%r13), %rax            # empty_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 56(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%r13), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 receiver").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    // v3.2: unbounded send — allocate the node BEFORE taking the
    // lock, then link it at the tail (see the direct-ELF
    // `emit_channel_send` in elf.rs).
    writeln!(out, ".Lcs_unbounded:").unwrap();
    writeln!(out, "    mov $16, %rdi                 # node size").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, %r15                # node").unwrap();
    writeln!(out, "    movq $0, (%r15)               # next = 0").unwrap();
    writeln!(out, "    mov %r14, 8(%r15)              # value").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 48(%r13), %rax            # closed").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcs_closed").unwrap();
    writeln!(out, "    mov 24(%r13), %rax            # tail").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lcsu_empty").unwrap();
    writeln!(out, "    mov %r15, (%rax)              # tail->next = node").unwrap();
    writeln!(out, "    jmp .Lcsu_link").unwrap();
    writeln!(out, ".Lcsu_empty:").unwrap();
    writeln!(out, "    mov %r15, 16(%r13)             # head = node").unwrap();
    writeln!(out, ".Lcsu_link:").unwrap();
    writeln!(out, "    mov %r15, 24(%r13)             # tail = node").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 56(%r13), %rax            # empty_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 56(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%r13), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 receiver").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcs_full:").unwrap();
    writeln!(out, "    mov 64(%r13), %rax            # full_seq").unwrap();
    writeln!(out, "    mov %rax, %rbx                # seq").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%r13), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    xor %esi, %esi                # FUTEX_WAIT").unwrap();
    writeln!(out, "    mov %rbx, %rdx                # expected seq").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    jmp .Lcs_loop").unwrap();
    writeln!(out, ".Lcs_closed:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    jmp ferra_panic_chan_closed   # exits the process").unwrap();
    }

    if !freestanding {
    // ferra_channel_recv(box in %rdi) -> %rax: dequeue (blocking
    // while the queue is empty) and return the `Option<T>` box
    // itself (`[tag:8][payload:8]`, tag 1 = `Some`, tag 0 =
    // `None`). `len > 0` drains BEFORE the `senders == 0` close
    // check, so values sent before close are not lost.
    writeln!(out, "ferra_channel_recv:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    push %r15").unwrap();
    writeln!(out, "    mov %rdi, %r13                # box").unwrap();
    writeln!(out, "    mov 8(%r13), %rax             # cap").unwrap();
    writeln!(out, "    cmp $-1, %rax                 # unbounded?").unwrap();
    writeln!(out, "    je .Lcr_unbounded").unwrap();
    writeln!(out, ".Lcr_loop:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcr_dequeue").unwrap();
    writeln!(out, "    mov 40(%r13), %rax            # senders").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lcr_none").unwrap();
    writeln!(out, "    mov 56(%r13), %rax            # empty_seq").unwrap();
    writeln!(out, "    mov %rax, %rbx                # seq").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%r13), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    xor %esi, %esi                # FUTEX_WAIT").unwrap();
    writeln!(out, "    mov %rbx, %rdx                # expected seq").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    jmp .Lcr_loop").unwrap();
    writeln!(out, ".Lcr_dequeue:").unwrap();
    writeln!(out, "    mov 16(%r13), %rax            # head").unwrap();
    writeln!(out, "    mov 8(%r13), %rcx             # cap").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    div %rcx                      # rdx = head % cap").unwrap();
    writeln!(out, "    shl $3, %rdx").unwrap();
    writeln!(out, "    add %r13, %rdx").unwrap();
    writeln!(out, "    add $72, %rdx                 # slot addr").unwrap();
    writeln!(out, "    mov (%rdx), %r14              # v").unwrap();
    writeln!(out, "    movq $0, (%rdx)               # zero slot").unwrap();
    writeln!(out, "    mov 16(%r13), %rax            # head").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 16(%r13)").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 64(%r13), %rax            # full_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 64(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%r13), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 sender").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %r14, %rsi                # payload = v").unwrap();
    writeln!(out, "    mov $1, %rdi                  # tag = Some").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcr_none:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    xor %esi, %esi                # payload = 0").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = None").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    // v3.2: unbounded recv — pop the head node under the lock
    // (see the direct-ELF `emit_channel_recv` in elf.rs).
    writeln!(out, ".Lcr_unbounded:").unwrap();
    writeln!(out, ".Lcru_loop:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcru_dequeue").unwrap();
    writeln!(out, "    mov 40(%r13), %rax            # senders").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lcru_none").unwrap();
    writeln!(out, "    mov 56(%r13), %rax            # empty_seq").unwrap();
    writeln!(out, "    mov %rax, %rbx                # seq").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%r13), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    xor %esi, %esi                # FUTEX_WAIT").unwrap();
    writeln!(out, "    mov %rbx, %rdx                # expected seq").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    jmp .Lcru_loop").unwrap();
    writeln!(out, ".Lcru_dequeue:").unwrap();
    writeln!(out, "    mov 16(%r13), %r15            # head node").unwrap();
    writeln!(out, "    mov 8(%r15), %r14             # v").unwrap();
    writeln!(out, "    mov (%r15), %rax              # next").unwrap();
    writeln!(out, "    mov %rax, 16(%r13)             # head = next").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcru_len").unwrap();
    writeln!(out, "    movq $0, 24(%r13)             # tail = 0").unwrap();
    writeln!(out, ".Lcru_len:").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 64(%r13), %rax            # full_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 64(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%r13), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 sender").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %r15, %rdi                # node").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov %r14, %rsi                # payload = v").unwrap();
    writeln!(out, "    mov $1, %rdi                  # tag = Some").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcru_none:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    xor %esi, %esi                # payload = 0").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = None").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_channel_clone_sender(box in %rdi) -> %rax: increment
    // the sender count under the box lock and return the box. No
    // closed check: cloning after the receiver dropped is harmless.
    writeln!(out, "ferra_channel_clone_sender:").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 40(%rdi), %rax            # senders").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 40(%rdi)").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    mov %rdi, %rax                # return the box").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_channel_sender_drop(box in %rdi): decrement the sender
    // count; when the last sender drops, bump `empty_seq` and wake
    // a blocked receiver; free the box when it also observes
    // `senders == 0 && closed == 1`. A null pointer is a no-op.
    writeln!(out, "ferra_channel_sender_drop:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lcsd_done").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    mov %rdi, %rbx                # box").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 40(%rbx), %rax            # senders").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, 40(%rbx)").unwrap();
    writeln!(out, "    jne .Lcsd_unlock              # not the last sender").unwrap();
    writeln!(out, "    mov 56(%rbx), %rax            # empty_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 56(%rbx)").unwrap();
    writeln!(out, "    mov 48(%rbx), %rax            # closed").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcsd_free                # closed == 1: free").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%rbx), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 receiver").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcsd_free:").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%rbx), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 receiver").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcsd_unlock:").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcsd_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_channel_receiver_drop(box in %rdi): set `closed`,
    // bump `full_seq`, wake ALL blocked senders, and free the box
    // when it also observes `senders == 0`. A null pointer is a
    // no-op.
    writeln!(out, "ferra_channel_receiver_drop:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lcrd_done").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    mov %rdi, %rbx                # box").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    movq $1, 48(%rbx)             # closed = 1").unwrap();
    writeln!(out, "    mov 64(%rbx), %rax            # full_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 64(%rbx)").unwrap();
    writeln!(out, "    mov 40(%rbx), %rax            # senders").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcrd_wake                # senders live: no free").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%rbx), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $0x7fffffff, %rdx         # wake all senders").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcrd_wake:").unwrap();
    writeln!(out, "    mov %rbx, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%rbx), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $0x7fffffff, %rdx         # wake all senders").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcrd_done:").unwrap();
    writeln!(out, "    ret").unwrap();

    // ---------- v3.2 channel helpers ----------
    //
    // `try_send` / `try_recv` / `unbounded_channel` / `select`
    // (docs/design/V3.2.md §4, §7.2) — the same layouts and
    // algorithms as the direct-ELF `emit_channel_*` helpers in
    // elf.rs, in gas syntax.
    if !freestanding {
    // `ferra_channel_try_send(box in %rdi, value in %rsi) -> %rax
    // (0/1)`: one lock attempt — false when the bounded queue is
    // full, true after enqueueing. Panics on a closed channel,
    // exactly like `ferra_channel_send` (Q7/B8 is open).
    writeln!(out, "ferra_channel_try_send:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    push %r15").unwrap();
    writeln!(out, "    mov %rdi, %r13                # box").unwrap();
    writeln!(out, "    mov %rsi, %r14                # value").unwrap();
    writeln!(out, "    mov 8(%r13), %rax             # cap").unwrap();
    writeln!(out, "    cmp $-1, %rax                 # unbounded?").unwrap();
    writeln!(out, "    je .Lcts_unbounded").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 48(%r13), %rax            # closed").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcts_closed").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    mov 8(%r13), %rcx             # cap").unwrap();
    writeln!(out, "    cmp %rcx, %rax").unwrap();
    writeln!(out, "    je .Lcts_full").unwrap();
    writeln!(out, "    mov 16(%r13), %rbx            # head").unwrap();
    writeln!(out, "    add %rax, %rbx").unwrap();
    writeln!(out, "    cmp %rcx, %rbx").unwrap();
    writeln!(out, "    jb .Lcts_store").unwrap();
    writeln!(out, "    sub %rcx, %rbx                # wrap").unwrap();
    writeln!(out, ".Lcts_store:").unwrap();
    writeln!(out, "    mov %r14, 72(%r13, %rbx, 8)   # ring[slot] = v").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 56(%r13), %rax            # empty_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 56(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%r13), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 receiver").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $1, %rax                  # true").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcts_full:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    xor %eax, %eax                # false").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcts_closed:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    call ferra_panic_chan_closed").unwrap();
    writeln!(out, ".Lcts_unbounded:").unwrap();
    writeln!(out, "    mov $16, %rdi                 # node size").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, %r15                # node").unwrap();
    writeln!(out, "    movq $0, (%r15)               # next = 0").unwrap();
    writeln!(out, "    mov %r14, 8(%r15)              # value").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 48(%r13), %rax            # closed").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcts_closed").unwrap();
    writeln!(out, "    mov 24(%r13), %rax            # tail").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz .Lctsu_empty").unwrap();
    writeln!(out, "    mov %r15, (%rax)              # tail->next = node").unwrap();
    writeln!(out, "    jmp .Lctsu_link").unwrap();
    writeln!(out, ".Lctsu_empty:").unwrap();
    writeln!(out, "    mov %r15, 16(%r13)             # head = node").unwrap();
    writeln!(out, ".Lctsu_link:").unwrap();
    writeln!(out, "    mov %r15, 24(%r13)             # tail = node").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 56(%r13), %rax            # empty_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 56(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 56(%r13), %rdi            # futex uaddr = &empty_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 receiver").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov $1, %rax                  # true").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // `ferra_channel_try_recv(box in %rdi) -> %rax (enum box)`:
    // `Some(v)` when a value is queued, `None` when the queue is
    // empty or the channel is closed and drained — never blocks.
    writeln!(out, "ferra_channel_try_recv:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    push %r15").unwrap();
    writeln!(out, "    mov %rdi, %r13                # box").unwrap();
    writeln!(out, "    mov 8(%r13), %rax             # cap").unwrap();
    writeln!(out, "    cmp $-1, %rax                 # unbounded?").unwrap();
    writeln!(out, "    je .Lctr_unbounded").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lctr_none").unwrap();
    writeln!(out, "    mov 16(%r13), %rbx            # head").unwrap();
    writeln!(out, "    mov 72(%r13, %rbx, 8), %r14   # v = ring[head]").unwrap();
    writeln!(out, "    mov 8(%r13), %rcx             # cap").unwrap();
    writeln!(out, "    inc %rbx").unwrap();
    writeln!(out, "    cmp %rcx, %rbx").unwrap();
    writeln!(out, "    jb .Lctr_head").unwrap();
    writeln!(out, "    xor %ebx, %ebx                # wrap").unwrap();
    writeln!(out, ".Lctr_head:").unwrap();
    writeln!(out, "    mov %rbx, 16(%r13)             # head").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 64(%r13), %rax            # full_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 64(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%r13), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 sender").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %r14, %rsi                # payload = v").unwrap();
    writeln!(out, "    mov $1, %rdi                  # tag = Some").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lctr_none:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    xor %esi, %esi                # payload = 0").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = None").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lctr_unbounded:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lctru_none").unwrap();
    writeln!(out, "    mov 16(%r13), %r15            # head node").unwrap();
    writeln!(out, "    mov 8(%r15), %r14             # v").unwrap();
    writeln!(out, "    mov (%r15), %rax              # next").unwrap();
    writeln!(out, "    mov %rax, 16(%r13)             # head = next").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lctru_len").unwrap();
    writeln!(out, "    movq $0, 24(%r13)             # tail = 0").unwrap();
    writeln!(out, ".Lctru_len:").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    dec %rax").unwrap();
    writeln!(out, "    mov %rax, 32(%r13)").unwrap();
    writeln!(out, "    mov 64(%r13), %rax            # full_seq").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, 64(%r13)").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    lea 64(%r13), %rdi            # futex uaddr = &full_seq").unwrap();
    writeln!(out, "    mov $202, %rax                # futex").unwrap();
    writeln!(out, "    mov $1, %rsi                  # FUTEX_WAKE").unwrap();
    writeln!(out, "    mov $1, %rdx                  # wake 1 sender").unwrap();
    writeln!(out, "    xor %r10d, %r10d              # timeout = NULL").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %r15, %rdi                # node").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov %r14, %rsi                # payload = v").unwrap();
    writeln!(out, "    mov $1, %rdi                  # tag = Some").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lctru_none:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    xor %esi, %esi                # payload = 0").unwrap();
    writeln!(out, "    xor %edi, %edi                # tag = None").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    pop %r15").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // `ferra_channel_new_unbounded() -> %rax`: a 72-byte header
    // only (no ring buffer), `cap = -1`, `head`/`tail`/`len`/
    // `closed`/seqs 0, `senders` 1.
    writeln!(out, "ferra_channel_new_unbounded:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    mov $72, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    mov %rax, %rbx").unwrap();
    writeln!(out, "    test %rbx, %rbx").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rbx)               # lock").unwrap();
    writeln!(out, "    movq $-1, 8(%rbx)             # cap = -1").unwrap();
    writeln!(out, "    movq $0, 16(%rbx)             # head").unwrap();
    writeln!(out, "    movq $0, 24(%rbx)             # tail").unwrap();
    writeln!(out, "    movq $0, 32(%rbx)             # len").unwrap();
    writeln!(out, "    movq $1, 40(%rbx)             # senders").unwrap();
    writeln!(out, "    movq $0, 48(%rbx)             # closed").unwrap();
    writeln!(out, "    movq $0, 56(%rbx)             # empty_seq").unwrap();
    writeln!(out, "    movq $0, 64(%rbx)             # full_seq").unwrap();
    writeln!(out, "    mov %rbx, %rax").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // `ferra_channel_select2(rx1 in %rdi, rx2 in %rsi) -> %rax
    // (0/1)`: poll both boxes under their locks — a receiver is
    // ready when `len > 0` or it is closed-and-drained
    // (`senders == 0`) — else sleep 1 ms and retry. Box 1 wins
    // a tie. The IR then `try_recv`s the chosen receiver.
    writeln!(out, "ferra_channel_select2:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r13").unwrap();
    writeln!(out, "    push %r14").unwrap();
    writeln!(out, "    mov %rdi, %r13                # rx1").unwrap();
    writeln!(out, "    mov %rsi, %r14                # rx2").unwrap();
    writeln!(out, ".Lcs2_loop:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 32(%r13), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcs2_ready1").unwrap();
    writeln!(out, "    mov 40(%r13), %rax            # senders").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lcs2_ready1").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    mov %r14, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_lock").unwrap();
    writeln!(out, "    mov 32(%r14), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lcs2_ready2").unwrap();
    writeln!(out, "    mov 40(%r14), %rax            # senders").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lcs2_ready2").unwrap();
    writeln!(out, "    mov %r14, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    mov $1, %rdi                  # sleep 1 ms").unwrap();
    writeln!(out, "    call ferra_thread_sleep").unwrap();
    writeln!(out, "    jmp .Lcs2_loop").unwrap();
    writeln!(out, ".Lcs2_ready1:").unwrap();
    writeln!(out, "    mov %r13, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    xor %eax, %eax                # 0").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lcs2_ready2:").unwrap();
    writeln!(out, "    mov %r14, %rdi").unwrap();
    writeln!(out, "    call ferra_mutex_unlock").unwrap();
    writeln!(out, "    mov $1, %rax                  # 1").unwrap();
    writeln!(out, "    pop %r14").unwrap();
    writeln!(out, "    pop %r13").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    // ---------- `std::net` runtime (docs/design/NET.md §1) ----------
    //
    // Linux raw syscalls only (socket 41, connect 42, accept 43,
    // sendto 44, recvfrom 45, bind 49, listen 50, read 0, write 1,
    // close 3). Same contract as the direct-ELF emitter's
    // `emit_net_*` helpers; the differences are mechanical:
    // `ferra_alloc`/`ferra_free` are used (with a null check
    // into `ferra_panic_oom`), and frame-based helpers are
    // already 16-byte aligned for the `ferra_alloc` calls.
    }

    if !freestanding {
    // ferra_net_parse_addr(str in %rdi, out in %rsi) -> %rax =
    // address family (0 = failure, 1 = IPv4, 2 = IPv6). `out`
    // is a 24-byte caller buffer: bytes [0..16] hold the
    // address (IPv4: 4 bytes in memory order, the rest zero;
    // IPv6: 16 bytes network order) and bytes [16..24] hold
    // the port (host order). Accepts `"a.b.c.d:port"`,
    // `"localhost:port"` (= 127.0.0.1) and `"[ipv6]:port"`
    // (the bracketed form dispatches to
    // `ferra_net_parse_addr6`); no DNS. Pure register code
    // except the v6 call: no stack use, caller-saved registers
    // only (`%r11` holds `out` across the v4 path). On failure
    // `out` is garbage — callers must check `%rax` first.
    writeln!(out, "ferra_net_parse_addr:").unwrap();
    writeln!(out, "    mov -8(%rdi), %r10            # len").unwrap();
    writeln!(out, "    test %r10, %r10").unwrap();
    writeln!(out, "    je .Lpa_fail").unwrap();
    writeln!(out, "    movzbq (%rdi), %rcx").unwrap();
    writeln!(out, "    mov $0x5b, %rdx               # '['").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    je .Lpa_v6").unwrap();
    writeln!(out, "    mov %rsi, %r11                # out").unwrap();
    writeln!(out, "    mov %rdi, %rsi                # str").unwrap();
    writeln!(out, "    xor %eax, %eax                # i = 0").unwrap();
    writeln!(out, "    xor %edi, %edi                # ip = 0").unwrap();
    // "localhost" fast path: len >= 10, first 8 bytes
    // "localho", byte 8 == 't', byte 9 == ':'.
    writeln!(out, "    mov $10, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %r10                # len vs 10").unwrap();
    writeln!(out, "    jb .Lpa_ipv4").unwrap();
    writeln!(out, "    mov (%rsi), %r8").unwrap();
    writeln!(out, "    movabs $0x736f686c61636f6c, %rcx  # \"localho\"").unwrap();
    writeln!(out, "    cmp %rcx, %r8").unwrap();
    writeln!(out, "    jne .Lpa_ipv4").unwrap();
    writeln!(out, "    movzbq 8(%rsi), %rcx").unwrap();
    writeln!(out, "    mov $0x74, %rdx               # 't'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lpa_ipv4").unwrap();
    writeln!(out, "    movzbq 9(%rsi), %rcx").unwrap();
    writeln!(out, "    mov $0x3a, %rdx               # ':'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lpa_ipv4").unwrap();
    writeln!(out, "    mov $0x100007f, %rdi          # ip = 127.0.0.1").unwrap();
    writeln!(out, "    mov $10, %rax                 # i = 10").unwrap();
    writeln!(out, "    jmp .Lpa_port").unwrap();
    // IPv4: four dot-separated octets, then ':'.
    writeln!(out, ".Lpa_ipv4:").unwrap();
    writeln!(out, "    xor %edx, %edx                # octet index = 0").unwrap();
    writeln!(out, ".Lpa_octet:").unwrap();
    writeln!(out, "    mov $0, %r8                   # val = 0").unwrap();
    writeln!(out, "    mov $0, %r9                   # digits = 0").unwrap();
    writeln!(out, ".Lpa_digit:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lpa_octet_end").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %rcx").unwrap();
    writeln!(out, "    cmp $0x30, %rcx               # '0'").unwrap();
    writeln!(out, "    jb .Lpa_octet_end").unwrap();
    writeln!(out, "    cmp $0x39, %rcx               # '9'").unwrap();
    writeln!(out, "    ja .Lpa_octet_end").unwrap();
    // val = val * 10 + (c - '0'). No scratch register is free
    // here (%rdx is the octet index), so `lea` does the
    // multiply: val * 5, then double, then add the digit.
    writeln!(out, "    sub $0x30, %rcx").unwrap();
    writeln!(out, "    lea (%r8,%r8,4), %r8          # val * 5").unwrap();
    writeln!(out, "    add %r8, %r8                  # val * 10").unwrap();
    writeln!(out, "    add %rcx, %r8                 # + digit").unwrap();
    writeln!(out, "    inc %r9                       # digits++").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    cmp $3, %r9                   # digits vs 3").unwrap();
    writeln!(out, "    ja .Lpa_fail").unwrap();
    writeln!(out, "    jmp .Lpa_digit").unwrap();
    writeln!(out, ".Lpa_octet_end:").unwrap();
    // Empty octet, or an octet over 255: fail.
    writeln!(out, "    test %r9, %r9                 # digits").unwrap();
    writeln!(out, "    je .Lpa_fail").unwrap();
    writeln!(out, "    cmp $255, %r8                 # val vs 255").unwrap();
    writeln!(out, "    ja .Lpa_fail").unwrap();
    // ip |= val << (8 * octet_index).
    writeln!(out, "    mov %rdx, %rcx                # octet index").unwrap();
    writeln!(out, "    shl $3, %rcx                  # bits").unwrap();
    writeln!(out, "    shl %cl, %r8").unwrap();
    writeln!(out, "    or %r8, %rdi                  # ip").unwrap();
    // Last octet? Then expect ':'; otherwise expect '.'.
    writeln!(out, "    cmp $3, %rdx                  # index vs 3").unwrap();
    writeln!(out, "    je .Lpa_colon").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lpa_fail").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x2e, %r8                # '.'").unwrap();
    writeln!(out, "    cmp %r8, %rcx").unwrap();
    writeln!(out, "    jne .Lpa_fail").unwrap();
    writeln!(out, "    inc %rax                      # skip '.'").unwrap();
    writeln!(out, "    inc %rdx                      # octet index++").unwrap();
    writeln!(out, "    jmp .Lpa_octet").unwrap();
    writeln!(out, ".Lpa_colon:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lpa_fail").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x3a, %r8                # ':'").unwrap();
    writeln!(out, "    cmp %r8, %rcx").unwrap();
    writeln!(out, "    jne .Lpa_fail").unwrap();
    writeln!(out, "    inc %rax                      # skip ':'").unwrap();
    // Port: 1-5 digits, must reach the end, <= 65535.
    writeln!(out, ".Lpa_port:").unwrap();
    writeln!(out, "    mov $0, %r8                   # port value = 0").unwrap();
    writeln!(out, "    mov $0, %r9                   # digits = 0").unwrap();
    writeln!(out, ".Lpa_pdigit:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lpa_port_end").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %rcx").unwrap();
    writeln!(out, "    cmp $0x30, %rcx               # '0'").unwrap();
    writeln!(out, "    jb .Lpa_fail").unwrap();
    writeln!(out, "    cmp $0x39, %rcx               # '9'").unwrap();
    writeln!(out, "    ja .Lpa_fail").unwrap();
    writeln!(out, "    sub $0x30, %rcx").unwrap();
    writeln!(out, "    mov %r8, %rdx                 # val").unwrap();
    writeln!(out, "    shl $3, %rdx                  # val * 8").unwrap();
    writeln!(out, "    shl $1, %r8                   # val * 2").unwrap();
    writeln!(out, "    add %rdx, %r8                 # val * 10").unwrap();
    writeln!(out, "    add %rcx, %r8                 # + digit").unwrap();
    writeln!(out, "    inc %r9                       # digits++").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    cmp $5, %r9                   # digits vs 5").unwrap();
    writeln!(out, "    ja .Lpa_fail").unwrap();
    writeln!(out, "    jmp .Lpa_pdigit").unwrap();
    writeln!(out, ".Lpa_port_end:").unwrap();
    writeln!(out, "    test %r9, %r9                 # digits").unwrap();
    writeln!(out, "    je .Lpa_fail").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jne .Lpa_fail                 # trailing garbage").unwrap();
    writeln!(out, "    cmp $65535, %r8               # port vs 65535").unwrap();
    writeln!(out, "    ja .Lpa_fail").unwrap();
    // Success: store ip + port into out, return family 1.
    writeln!(out, "    mov %edi, (%r11)              # ip").unwrap();
    writeln!(out, "    mov %r8, 16(%r11)             # port").unwrap();
    writeln!(out, "    mov $1, %rax                  # family = 1 (IPv4)").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lpa_v6:").unwrap();
    writeln!(out, "    call ferra_net_parse_addr6").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lpa_fail:").unwrap();
    writeln!(out, "    xor %eax, %eax                # family = 0").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_parse_addr6(str in %rdi, out in %rsi)
    // -> %rax` (0 = failure, 2 = IPv6). Parses
    // `"[ipv6]:port"`: up to 8 hex groups (1-4 digits each),
    // one `::` compression, an embedded IPv4 tail, then `]`
    // and a decimal port (1-5 digits, <= 65535, end of string).
    // Writes the 16 address bytes (network order) to
    // `out[0..16]` and the port to `out[16..24]`. Leaf, no
    // calls; `%rbx` (digit count / saved index) is the one
    // callee-saved register used (pushed at entry). Registers:
    // `%r10` = len, `%rax` = index, `%r8` = groups stored,
    // `%r9` = compression position (-1 = none), `%r11` = last
    // group value, `%rcx`/`%rdx` = scratch.
    writeln!(out, "ferra_net_parse_addr6:").unwrap();
    writeln!(out, "    movq $0, (%rsi)               # zero out[0..8]").unwrap();
    writeln!(out, "    movq $0, 8(%rsi)              # zero out[8..16]").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    mov -8(%rdi), %r10            # len").unwrap();
    writeln!(out, "    mov $1, %rax                  # i = 1 (past '[')").unwrap();
    writeln!(out, "    mov $0, %r8                   # groups = 0").unwrap();
    writeln!(out, "    mov $-1, %r9                  # compress = -1").unwrap();
    writeln!(out, "    mov $2, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %r10                # len vs 2").unwrap();
    writeln!(out, "    jbe .Lp6_loop").unwrap();
    writeln!(out, "    movzbq 1(%rdi), %rcx").unwrap();
    writeln!(out, "    mov $0x3a, %rdx               # ':'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lp6_loop").unwrap();
    writeln!(out, "    movzbq 2(%rdi), %rcx").unwrap();
    writeln!(out, "    cmp %rdx, %rcx                # ':'").unwrap();
    writeln!(out, "    jne .Lp6_loop").unwrap();
    writeln!(out, "    mov $0, %r9                   # compress = 0").unwrap();
    writeln!(out, "    mov $3, %rax                  # i = 3").unwrap();
    writeln!(out, ".Lp6_loop:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_fail").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x5d, %rdx               # ']'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    je .Lp6_bracket").unwrap();
    writeln!(out, "    mov $0, %r11                  # value = 0").unwrap();
    writeln!(out, "    mov $0, %rbx                  # digits = 0").unwrap();
    writeln!(out, ".Lp6_hex:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_hex_end").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    mov %rcx, %rdx").unwrap();
    writeln!(out, "    or $0x20, %rdx                # fold case").unwrap();
    writeln!(out, "    cmp $0x30, %rdx               # '0'").unwrap();
    writeln!(out, "    jb .Lp6_hex_end").unwrap();
    writeln!(out, "    cmp $0x39, %rdx               # '9'").unwrap();
    writeln!(out, "    jbe .Lp6_hex_num").unwrap();
    writeln!(out, "    cmp $0x61, %rdx               # 'a'").unwrap();
    writeln!(out, "    jb .Lp6_hex_end").unwrap();
    writeln!(out, "    cmp $0x66, %rdx               # 'f'").unwrap();
    writeln!(out, "    ja .Lp6_hex_end").unwrap();
    writeln!(out, "    sub $0x61, %rdx               # - 'a'").unwrap();
    writeln!(out, "    add $10, %rdx                 # + 10").unwrap();
    writeln!(out, "    jmp .Lp6_hex_acc").unwrap();
    writeln!(out, ".Lp6_hex_num:").unwrap();
    writeln!(out, "    sub $0x30, %rdx               # - '0'").unwrap();
    writeln!(out, ".Lp6_hex_acc:").unwrap();
    writeln!(out, "    shl $4, %r11                  # value *= 16").unwrap();
    writeln!(out, "    add %rdx, %r11                # + digit").unwrap();
    writeln!(out, "    inc %rbx                      # digits++").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    cmp $4, %rbx                  # digits vs 4").unwrap();
    writeln!(out, "    ja .Lp6_fail").unwrap();
    writeln!(out, "    jmp .Lp6_hex").unwrap();
    writeln!(out, ".Lp6_hex_end:").unwrap();
    writeln!(out, "    test %rbx, %rbx               # digits").unwrap();
    writeln!(out, "    je .Lp6_fail").unwrap();
    writeln!(out, "    mov %r8, %rcx                 # groups").unwrap();
    writeln!(out, "    shl $1, %rcx                  # byte offset").unwrap();
    writeln!(out, "    add %rsi, %rcx                # addr").unwrap();
    writeln!(out, "    mov %r11, %rdx                # value").unwrap();
    writeln!(out, "    rol $8, %dx                   # network order").unwrap();
    writeln!(out, "    mov %dx, (%rcx)").unwrap();
    writeln!(out, "    inc %r8                       # groups++").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_fail").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x3a, %rdx               # ':'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    je .Lp6_colon").unwrap();
    writeln!(out, "    mov $0x2e, %rdx               # '.'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    je .Lp6_v4").unwrap();
    writeln!(out, "    mov $0x5d, %rdx               # ']'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    je .Lp6_bracket").unwrap();
    writeln!(out, "    jmp .Lp6_fail").unwrap();
    writeln!(out, ".Lp6_colon:").unwrap();
    writeln!(out, "    inc %rax                      # past ':'").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_fail").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x3a, %rdx               # ':'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lp6_loop").unwrap();
    writeln!(out, "    test %r9, %r9                 # compress").unwrap();
    writeln!(out, "    jns .Lp6_fail                 # second ::").unwrap();
    writeln!(out, "    mov %r8, %r9                  # compress = groups").unwrap();
    writeln!(out, "    inc %rax                      # past ':'").unwrap();
    writeln!(out, "    jmp .Lp6_loop").unwrap();
    writeln!(out, ".Lp6_v4:").unwrap();
    writeln!(out, "    cmp $255, %r11                # value vs 255").unwrap();
    writeln!(out, "    ja .Lp6_fail").unwrap();
    writeln!(out, "    mov %r8, %rcx                 # groups").unwrap();
    writeln!(out, "    dec %rcx").unwrap();
    writeln!(out, "    shl $1, %rcx                  # byte offset").unwrap();
    writeln!(out, "    add %rsi, %rcx                # addr").unwrap();
    writeln!(out, "    mov %r11b, (%rcx)             # octet 1").unwrap();
    writeln!(out, "    inc %rcx                      # addr++").unwrap();
    writeln!(out, "    mov %rcx, %r11                # write ptr").unwrap();
    writeln!(out, "    push %r9                      # save compress").unwrap();
    writeln!(out, "    mov $3, %rbx                  # 3 octets left").unwrap();
    writeln!(out, ".Lp6_v4_octet:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_v4_fail").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rdx").unwrap();
    writeln!(out, "    mov $0x2e, %rcx               # '.'").unwrap();
    writeln!(out, "    cmp %rcx, %rdx").unwrap();
    writeln!(out, "    jne .Lp6_v4_fail").unwrap();
    writeln!(out, "    inc %rax                      # past '.'").unwrap();
    writeln!(out, "    mov $0, %rdx                  # value = 0").unwrap();
    writeln!(out, "    mov $0, %r9                   # digits = 0").unwrap();
    writeln!(out, ".Lp6_v4_digit:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_v4_dend").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    cmp $0x30, %rcx               # '0'").unwrap();
    writeln!(out, "    jb .Lp6_v4_dend").unwrap();
    writeln!(out, "    cmp $0x39, %rcx               # '9'").unwrap();
    writeln!(out, "    ja .Lp6_v4_dend").unwrap();
    writeln!(out, "    sub $0x30, %rcx").unwrap();
    writeln!(out, "    lea (%rdx,%rdx,4), %rdx       # val * 5").unwrap();
    writeln!(out, "    add %rdx, %rdx                # val * 10").unwrap();
    writeln!(out, "    add %rcx, %rdx                # + digit").unwrap();
    writeln!(out, "    inc %r9                       # digits++").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    cmp $3, %r9                   # digits vs 3").unwrap();
    writeln!(out, "    ja .Lp6_v4_fail").unwrap();
    writeln!(out, "    jmp .Lp6_v4_digit").unwrap();
    writeln!(out, ".Lp6_v4_dend:").unwrap();
    writeln!(out, "    test %r9, %r9                 # digits").unwrap();
    writeln!(out, "    je .Lp6_v4_fail").unwrap();
    writeln!(out, "    cmp $255, %rdx                # value vs 255").unwrap();
    writeln!(out, "    ja .Lp6_v4_fail").unwrap();
    writeln!(out, "    mov %dl, (%r11)               # octet byte").unwrap();
    writeln!(out, "    inc %r11                      # write ptr++").unwrap();
    writeln!(out, "    dec %rbx                      # remaining--").unwrap();
    writeln!(out, "    jne .Lp6_v4_octet").unwrap();
    writeln!(out, "    pop %r9                       # restore compress").unwrap();
    writeln!(out, "    inc %r8                       # groups++ (v4 tail = 2 groups)").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_fail").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x5d, %rdx               # ']'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lp6_fail").unwrap();
    writeln!(out, "    jmp .Lp6_bracket").unwrap();
    writeln!(out, ".Lp6_v4_fail:").unwrap();
    writeln!(out, "    pop %r9                       # restore compress").unwrap();
    writeln!(out, "    jmp .Lp6_fail").unwrap();
    writeln!(out, ".Lp6_bracket:").unwrap();
    writeln!(out, "    mov %rax, %rbx                # save i").unwrap();
    writeln!(out, "    test %r9, %r9                 # compress").unwrap();
    writeln!(out, "    js .Lp6_nocompress").unwrap();
    writeln!(out, "    cmp $7, %r8                   # groups vs 7").unwrap();
    writeln!(out, "    ja .Lp6_fail").unwrap();
    writeln!(out, "    mov %r8, %rcx                 # groups").unwrap();
    writeln!(out, "    sub %r9, %rcx                 # tail groups").unwrap();
    writeln!(out, "    test %rcx, %rcx               # tail").unwrap();
    writeln!(out, "    je .Lp6_zero").unwrap();
    writeln!(out, "    shl $1, %rcx                  # byte count").unwrap();
    writeln!(out, "    mov %r8, %rdx                 # groups").unwrap();
    writeln!(out, "    shl $1, %rdx").unwrap();
    writeln!(out, "    add %rsi, %rdx                # src end").unwrap();
    writeln!(out, "    mov %rsi, %r11                # dst end").unwrap();
    writeln!(out, "    add $16, %r11").unwrap();
    writeln!(out, ".Lp6_copy:").unwrap();
    writeln!(out, "    dec %rdx                      # src--").unwrap();
    writeln!(out, "    dec %r11                      # dst--").unwrap();
    writeln!(out, "    movzbq (%rdx), %rax").unwrap();
    writeln!(out, "    mov %al, (%r11)").unwrap();
    writeln!(out, "    dec %rcx                      # count--").unwrap();
    writeln!(out, "    jne .Lp6_copy").unwrap();
    writeln!(out, ".Lp6_zero:").unwrap();
    writeln!(out, "    mov %r9, %rcx                 # compress").unwrap();
    writeln!(out, "    shl $1, %rcx").unwrap();
    writeln!(out, "    add %rsi, %rcx                # ptr").unwrap();
    writeln!(out, "    mov $8, %rdx").unwrap();
    writeln!(out, "    sub %r8, %rdx                 # 8 - groups").unwrap();
    writeln!(out, "    shl $1, %rdx                  # count").unwrap();
    writeln!(out, ".Lp6_zloop:").unwrap();
    writeln!(out, "    test %rdx, %rdx").unwrap();
    writeln!(out, "    je .Lp6_port").unwrap();
    writeln!(out, "    movb $0, (%rcx)").unwrap();
    writeln!(out, "    inc %rcx").unwrap();
    writeln!(out, "    dec %rdx").unwrap();
    writeln!(out, "    jmp .Lp6_zloop").unwrap();
    writeln!(out, ".Lp6_nocompress:").unwrap();
    writeln!(out, "    cmp $8, %r8                   # groups vs 8").unwrap();
    writeln!(out, "    jne .Lp6_fail").unwrap();
    writeln!(out, ".Lp6_port:").unwrap();
    writeln!(out, "    mov %rbx, %rax                # restore i").unwrap();
    writeln!(out, "    inc %rax                      # past ']'").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_fail").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    mov $0x3a, %rdx               # ':'").unwrap();
    writeln!(out, "    cmp %rdx, %rcx").unwrap();
    writeln!(out, "    jne .Lp6_fail").unwrap();
    writeln!(out, "    inc %rax                      # past ':'").unwrap();
    writeln!(out, "    mov $0, %r8                   # port = 0").unwrap();
    writeln!(out, "    mov $0, %r9                   # digits = 0").unwrap();
    writeln!(out, ".Lp6_pdigit:").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jae .Lp6_pend").unwrap();
    writeln!(out, "    movzbq (%rdi,%rax), %rcx").unwrap();
    writeln!(out, "    cmp $0x30, %rcx               # '0'").unwrap();
    writeln!(out, "    jb .Lp6_pend").unwrap();
    writeln!(out, "    cmp $0x39, %rcx               # '9'").unwrap();
    writeln!(out, "    ja .Lp6_pend").unwrap();
    writeln!(out, "    sub $0x30, %rcx").unwrap();
    writeln!(out, "    lea (%r8,%r8,4), %r8          # val * 5").unwrap();
    writeln!(out, "    add %r8, %r8                  # val * 10").unwrap();
    writeln!(out, "    add %rcx, %r8                 # + digit").unwrap();
    writeln!(out, "    inc %r9                       # digits++").unwrap();
    writeln!(out, "    inc %rax                      # i++").unwrap();
    writeln!(out, "    cmp $5, %r9                   # digits vs 5").unwrap();
    writeln!(out, "    ja .Lp6_fail").unwrap();
    writeln!(out, "    jmp .Lp6_pdigit").unwrap();
    writeln!(out, ".Lp6_pend:").unwrap();
    writeln!(out, "    test %r9, %r9                 # digits").unwrap();
    writeln!(out, "    je .Lp6_fail").unwrap();
    writeln!(out, "    cmp %r10, %rax                # i vs len").unwrap();
    writeln!(out, "    jne .Lp6_fail                 # trailing garbage").unwrap();
    writeln!(out, "    cmp $65535, %r8               # port vs 65535").unwrap();
    writeln!(out, "    ja .Lp6_fail").unwrap();
    writeln!(out, "    mov %r8, 16(%rsi)             # port").unwrap();
    writeln!(out, "    mov $2, %rax                  # family = 2 (IPv6)").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lp6_fail:").unwrap();
    writeln!(out, "    xor %eax, %eax                # family = 0").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_sockaddr6(addr in %rdi, port in %rsi,
    // dst in %rdx)`: build a 28-byte `sockaddr_in6` at `dst`
    // (family 10, port network order, flowinfo 0, the 16
    // address bytes from `addr`, scope id 0). No return value.
    writeln!(out, "ferra_net_sockaddr6:").unwrap();
    writeln!(out, "    movw $10, (%rdx)").unwrap();
    writeln!(out, "    mov $0, %rcx").unwrap();
    writeln!(out, "    mov %rsi, %rcx                # port").unwrap();
    writeln!(out, "    rol $8, %cx                   # host -> network order").unwrap();
    writeln!(out, "    mov %cx, 2(%rdx)").unwrap();
    writeln!(out, "    mov $0, %rcx").unwrap();
    writeln!(out, "    mov %rcx, 4(%rdx)             # flowinfo").unwrap();
    writeln!(out, "    mov (%rdi), %rcx").unwrap();
    writeln!(out, "    mov %rcx, 8(%rdx)").unwrap();
    writeln!(out, "    mov 8(%rdi), %rcx").unwrap();
    writeln!(out, "    mov %rcx, 16(%rdx)").unwrap();
    writeln!(out, "    mov $0, %rcx").unwrap();
    writeln!(out, "    mov %rcx, 24(%rdx)            # scope").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_put_ipv6(addr in %rdi, dst in %rsi)
    // -> %rax` = end pointer (one past the last byte written).
    // Writes the shortest RFC 5952 form of the 16 address
    // bytes (no brackets): the longest run of zero groups is
    // compressed to `::` (leftmost on a tie, a single zero
    // group is not compressed), other groups print as
    // lowercase hex without leading zeros. Leaf, no calls;
    // `%rbx`/`%r12` (pushed callee-saved) hold the best run.
    // Registers: `%r10` = emitted flag, `%r8` = current run
    // start / nibble shift, `%r9` = current run length /
    // printed flag, `%rcx`/`%rdx` = scratch.
    writeln!(out, "ferra_net_put_ipv6:").unwrap();
    writeln!(out, "    push %rbx").unwrap();
    writeln!(out, "    push %r12").unwrap();
    writeln!(out, "    mov $-1, %rbx                 # best_start = -1").unwrap();
    writeln!(out, "    mov $0, %r12                  # best_len = 0").unwrap();
    writeln!(out, "    mov $0, %r8                   # cur_start = 0").unwrap();
    writeln!(out, "    mov $0, %r9                   # cur_len = 0").unwrap();
    writeln!(out, "    mov $0, %rax                  # g = 0").unwrap();
    writeln!(out, ".Lpv_scan_body:").unwrap();
    writeln!(out, "    mov %rax, %rcx                # g").unwrap();
    writeln!(out, "    shl $1, %rcx").unwrap();
    writeln!(out, "    add %rdi, %rcx                # addr").unwrap();
    writeln!(out, "    movzwq (%rcx), %rdx").unwrap();
    writeln!(out, "    ror $8, %dx                   # host order").unwrap();
    writeln!(out, "    test %rdx, %rdx               # zero?").unwrap();
    writeln!(out, "    jne .Lpv_nz").unwrap();
    writeln!(out, "    test %r9, %r9                 # cur_len").unwrap();
    writeln!(out, "    jne .Lpv_ext").unwrap();
    writeln!(out, "    mov %rax, %r8                 # cur_start = g").unwrap();
    writeln!(out, ".Lpv_ext:").unwrap();
    writeln!(out, "    inc %r9                       # cur_len++").unwrap();
    writeln!(out, "    jmp .Lpv_next").unwrap();
    writeln!(out, ".Lpv_nz:").unwrap();
    writeln!(out, "    cmp %r12, %r9                 # cur_len vs best_len").unwrap();
    writeln!(out, "    jbe .Lpv_noreset").unwrap();
    writeln!(out, "    mov %r8, %rbx                 # best_start = cur_start").unwrap();
    writeln!(out, "    mov %r9, %r12                 # best_len = cur_len").unwrap();
    writeln!(out, ".Lpv_noreset:").unwrap();
    writeln!(out, "    mov $0, %r9                   # cur_len = 0").unwrap();
    writeln!(out, ".Lpv_next:").unwrap();
    writeln!(out, "    inc %rax                      # g++").unwrap();
    writeln!(out, "    mov $8, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # g vs 8").unwrap();
    writeln!(out, "    jb .Lpv_scan_body").unwrap();
    writeln!(out, "    cmp %r12, %r9                 # cur_len vs best_len").unwrap();
    writeln!(out, "    jbe .Lpv_emit").unwrap();
    writeln!(out, "    mov %r8, %rbx                 # best_start").unwrap();
    writeln!(out, "    mov %r9, %r12                 # best_len").unwrap();
    writeln!(out, ".Lpv_emit:").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %r12                # best_len vs 1").unwrap();
    writeln!(out, "    ja .Lpv_go").unwrap();
    writeln!(out, "    mov $-1, %rbx                 # best_start = -1").unwrap();
    writeln!(out, "    mov $0, %r12                  # best_len = 0").unwrap();
    writeln!(out, ".Lpv_go:").unwrap();
    writeln!(out, "    mov $0, %rax                  # g = 0").unwrap();
    writeln!(out, "    mov $0, %r10                  # emitted = 0").unwrap();
    writeln!(out, ".Lpv_loop:").unwrap();
    writeln!(out, "    mov $8, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # g vs 8").unwrap();
    writeln!(out, "    jae .Lpv_done").unwrap();
    writeln!(out, "    cmp %rbx, %rax                # g vs best_start").unwrap();
    writeln!(out, "    jb .Lpv_group").unwrap();
    writeln!(out, "    mov %rbx, %rcx                # best_start").unwrap();
    writeln!(out, "    add %r12, %rcx                # best end").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # g vs best end").unwrap();
    writeln!(out, "    jae .Lpv_group").unwrap();
    writeln!(out, "    cmp %rbx, %rax                # g vs best_start").unwrap();
    writeln!(out, "    jne .Lpv_skip").unwrap();
    writeln!(out, "    mov $0x3a, %rcx               # ':'").unwrap();
    writeln!(out, "    mov %cl, (%rsi)").unwrap();
    writeln!(out, "    inc %rsi").unwrap();
    writeln!(out, "    mov %cl, (%rsi)").unwrap();
    writeln!(out, "    inc %rsi").unwrap();
    writeln!(out, "    mov $1, %r10                  # emitted = 1").unwrap();
    writeln!(out, ".Lpv_skip:").unwrap();
    writeln!(out, "    inc %rax                      # g++").unwrap();
    writeln!(out, "    jmp .Lpv_loop").unwrap();
    writeln!(out, ".Lpv_group:").unwrap();
    writeln!(out, "    test %r10, %r10               # emitted?").unwrap();
    writeln!(out, "    je .Lpv_nosep").unwrap();
    writeln!(out, "    mov %rbx, %rcx                # best_start").unwrap();
    writeln!(out, "    add %r12, %rcx                # best end").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # g vs best end").unwrap();
    writeln!(out, "    je .Lpv_nosep                 # right after \"::\": no separator").unwrap();
    writeln!(out, "    mov $0x3a, %rcx               # ':'").unwrap();
    writeln!(out, "    mov %cl, (%rsi)").unwrap();
    writeln!(out, "    inc %rsi").unwrap();
    writeln!(out, ".Lpv_nosep:").unwrap();
    writeln!(out, "    mov $12, %r8                  # shift = 12").unwrap();
    writeln!(out, "    mov $0, %r9                   # printed = 0").unwrap();
    writeln!(out, "    mov %rax, %rcx                # g").unwrap();
    writeln!(out, "    shl $1, %rcx").unwrap();
    writeln!(out, "    add %rdi, %rcx                # addr").unwrap();
    writeln!(out, "    movzwq (%rcx), %rdx").unwrap();
    writeln!(out, "    ror $8, %dx                   # host order").unwrap();
    writeln!(out, ".Lpv_nib_body:").unwrap();
    writeln!(out, "    mov %r8, %rcx                 # shift").unwrap();
    writeln!(out, "    shr %cl, %rdx").unwrap();
    writeln!(out, "    mov $0xf, %rcx").unwrap();
    writeln!(out, "    and %rcx, %rdx                # nibble").unwrap();
    writeln!(out, "    test %rdx, %rdx               # nibble?").unwrap();
    writeln!(out, "    jne .Lpv_digit").unwrap();
    writeln!(out, "    test %r9, %r9                 # printed?").unwrap();
    writeln!(out, "    jne .Lpv_digit").unwrap();
    writeln!(out, "    test %r8, %r8                 # shift == 0?").unwrap();
    writeln!(out, "    jne .Lpv_nib_next").unwrap();
    writeln!(out, ".Lpv_digit:").unwrap();
    writeln!(out, "    mov $10, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rdx                # nibble vs 10").unwrap();
    writeln!(out, "    jae .Lpv_letter").unwrap();
    writeln!(out, "    add $0x30, %rdx               # '0' + d").unwrap();
    writeln!(out, "    jmp .Lpv_put").unwrap();
    writeln!(out, ".Lpv_letter:").unwrap();
    writeln!(out, "    sub $10, %rdx").unwrap();
    writeln!(out, "    add $0x61, %rdx               # 'a' + d - 10").unwrap();
    writeln!(out, ".Lpv_put:").unwrap();
    writeln!(out, "    mov %dl, (%rsi)").unwrap();
    writeln!(out, "    inc %rsi").unwrap();
    writeln!(out, "    mov $1, %r9                   # printed = 1").unwrap();
    writeln!(out, ".Lpv_nib_next:").unwrap();
    writeln!(out, "    mov %rax, %rcx                # g").unwrap();
    writeln!(out, "    shl $1, %rcx").unwrap();
    writeln!(out, "    add %rdi, %rcx                # addr").unwrap();
    writeln!(out, "    movzwq (%rcx), %rdx").unwrap();
    writeln!(out, "    ror $8, %dx                   # host order").unwrap();
    writeln!(out, "    sub $4, %r8                   # shift -= 4").unwrap();
    writeln!(out, "    jns .Lpv_nib_body").unwrap();
    writeln!(out, "    mov $1, %r10                  # emitted = 1").unwrap();
    writeln!(out, "    inc %rax                      # g++").unwrap();
    writeln!(out, "    jmp .Lpv_loop").unwrap();
    writeln!(out, ".Lpv_done:").unwrap();
    writeln!(out, "    mov %rsi, %rax                # end").unwrap();
    writeln!(out, "    pop %r12").unwrap();
    writeln!(out, "    pop %rbx").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_box_new(fd in %rdi) -> %rax` = a
    // 16-byte heap box `[fd:8][flags:8]`, flags zero. Used by
    // every socket constructor (bind/connect/accept/clone) so
    // the box layout is defined in one place.
    writeln!(out, "ferra_net_box_new:").unwrap();
    writeln!(out, "    push %rdi                      # save fd").unwrap();
    writeln!(out, "    mov $16, %rdi").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    pop %rcx                       # fd").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # fd").unwrap();
    writeln!(out, "    movq $0, 8(%rax)               # flags").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_sockaddr(ip in %rdi, port in %rsi, dst in %rdx):
    // fill a 16-byte `sockaddr_in` at `dst` (family AF_INET,
    // port in network order, address bytes, `sin_zero`
    // cleared). Leaf, no calls.
    writeln!(out, "ferra_net_sockaddr:").unwrap();
    writeln!(out, "    movw $2, (%rdx)               # AF_INET").unwrap();
    writeln!(out, "    mov %rsi, %rax                # port").unwrap();
    writeln!(out, "    rol $8, %ax                   # host -> network order").unwrap();
    writeln!(out, "    movw %ax, 2(%rdx)             # sin_port").unwrap();
    writeln!(out, "    mov %rdi, %rcx                # ip").unwrap();
    writeln!(out, "    mov %ecx, 4(%rdx)             # sin_addr").unwrap();
    writeln!(out, "    movq $0, 8(%rdx)              # sin_zero").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_put_u32(dst in %rdi, value in %rsi) -> %rax:
    // write `value` as decimal ASCII at `dst`, return the end
    // pointer (one past the last digit). Leaf, no calls; digits
    // are pushed on the stack and popped in order. Used to
    // format the sender address in `recv_from`.
    writeln!(out, "ferra_net_put_u32:").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    jne .Lpu_loop").unwrap();
    writeln!(out, "    movb $0x30, (%rdi)            # '0'").unwrap();
    writeln!(out, "    lea 1(%rdi), %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lpu_loop:").unwrap();
    writeln!(out, "    xor %ecx, %ecx                # digit count").unwrap();
    writeln!(out, ".Lpu_div:").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    mov %rsi, %rax                # value").unwrap();
    writeln!(out, "    mov $10, %r8").unwrap();
    writeln!(out, "    div %r8                       # rax = quot, rdx = rem").unwrap();
    writeln!(out, "    push %rdx                     # digit").unwrap();
    writeln!(out, "    inc %rcx                      # count++").unwrap();
    writeln!(out, "    mov %rax, %rsi                # quotient").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jne .Lpu_div").unwrap();
    writeln!(out, "    mov %rdi, %rax                # out cursor").unwrap();
    writeln!(out, ".Lpu_out:").unwrap();
    writeln!(out, "    test %rcx, %rcx").unwrap();
    writeln!(out, "    je .Lpu_done").unwrap();
    writeln!(out, "    pop %rdx                      # digit").unwrap();
    writeln!(out, "    add $0x30, %dl                # '0' + digit").unwrap();
    writeln!(out, "    mov %dl, (%rax)").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    dec %rcx").unwrap();
    writeln!(out, "    jmp .Lpu_out").unwrap();
    writeln!(out, ".Lpu_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_tcp_bind(addr in %rdi) -> Result<TcpListener,
    // String>: `socket` + `bind` + `listen(fd, 128)`, with
    // `SO_REUSEADDR` set so repeated test runs rebind promptly
    // (it does not allow two simultaneous binds, so the
    // bind-failure test still passes). IPv4 and IPv6 (v4.2):
    // the family from `ferra_net_parse_addr` selects
    // `AF_INET`/`AF_INET6`, the sockaddr builder and length,
    // and v6 sets `IPV6_V6ONLY` before binding. Frame (112
    // bytes): -8 addr, -16 fd, -24 family, -40 optval,
    // -64..-40 parse-out (addr at -64, port at -48),
    // -96..-68 sockaddr (28 bytes).
    writeln!(out, "ferra_net_tcp_bind:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $112, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # addr").unwrap();
    writeln!(out, "    lea -64(%rbp), %rsi            # parse-out").unwrap();
    writeln!(out, "    call ferra_net_parse_addr").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # family").unwrap();
    writeln!(out, "    test %rax, %rax                # family").unwrap();
    writeln!(out, "    je .Ltb_bad_addr").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Ltb_sock4").unwrap();
    writeln!(out, "    mov $41, %rax                  # socket").unwrap();
    writeln!(out, "    mov $10, %rdi                  # AF_INET6").unwrap();
    writeln!(out, "    jmp .Ltb_sock").unwrap();
    writeln!(out, ".Ltb_sock4:").unwrap();
    writeln!(out, "    mov $41, %rax                  # socket").unwrap();
    writeln!(out, "    mov $2, %rdi                   # AF_INET").unwrap();
    writeln!(out, ".Ltb_sock:").unwrap();
    writeln!(out, "    mov $1, %rsi                   # SOCK_STREAM").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Ltb_bind_err").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    movq $1, -40(%rbp)             # optval").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $1, %rsi                   # SOL_SOCKET").unwrap();
    writeln!(out, "    mov $2, %rdx                   # SO_REUSEADDR").unwrap();
    writeln!(out, "    lea -40(%rbp), %r10").unwrap();
    writeln!(out, "    mov $4, %r8                    # optlen").unwrap();
    writeln!(out, "    mov $54, %rax                  # setsockopt").unwrap();
    writeln!(out, "    syscall                        # result ignored").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # family").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Ltb_sockaddr").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $41, %rsi                  # IPPROTO_IPV6").unwrap();
    writeln!(out, "    mov $26, %rdx                  # IPV6_V6ONLY").unwrap();
    writeln!(out, "    lea -40(%rbp), %r10").unwrap();
    writeln!(out, "    mov $4, %r8                    # optlen").unwrap();
    writeln!(out, "    mov $54, %rax                  # setsockopt").unwrap();
    writeln!(out, "    syscall                        # result ignored").unwrap();
    writeln!(out, ".Ltb_sockaddr:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # family").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Ltb_sa4").unwrap();
    writeln!(out, "    lea -64(%rbp), %rdi            # addr").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -96(%rbp), %rdx            # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr6").unwrap();
    writeln!(out, "    mov $28, %r10                  # socklen").unwrap();
    writeln!(out, "    jmp .Ltb_bind").unwrap();
    writeln!(out, ".Ltb_sa4:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ip").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -96(%rbp), %rdx            # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr").unwrap();
    writeln!(out, "    mov $16, %r10                  # socklen").unwrap();
    writeln!(out, ".Ltb_bind:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    lea -96(%rbp), %rsi            # sockaddr").unwrap();
    writeln!(out, "    mov %r10, %rdx                 # socklen").unwrap();
    writeln!(out, "    mov $49, %rax                  # bind").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Ltb_close_err").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $128, %rsi                 # backlog").unwrap();
    writeln!(out, "    mov $50, %rax                  # listen").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Ltb_close_err").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    call ferra_net_box_new").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltb_close_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $3, %rax                   # close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Ltb_bind_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_bind_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltb_bad_addr:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_addr(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_udp_bind(addr in %rdi) -> Result<UdpSocket,
    // String>: like `ferra_net_tcp_bind` but `SOCK_DGRAM` and no
    // `listen`. Same frame layout (112 bytes).
    writeln!(out, "ferra_net_udp_bind:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $112, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # addr").unwrap();
    writeln!(out, "    lea -64(%rbp), %rsi            # parse-out").unwrap();
    writeln!(out, "    call ferra_net_parse_addr").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # family").unwrap();
    writeln!(out, "    test %rax, %rax                # family").unwrap();
    writeln!(out, "    je .Lub_bad_addr").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Lub_sock4").unwrap();
    writeln!(out, "    mov $41, %rax                  # socket").unwrap();
    writeln!(out, "    mov $10, %rdi                  # AF_INET6").unwrap();
    writeln!(out, "    jmp .Lub_sock").unwrap();
    writeln!(out, ".Lub_sock4:").unwrap();
    writeln!(out, "    mov $41, %rax                  # socket").unwrap();
    writeln!(out, "    mov $2, %rdi                   # AF_INET").unwrap();
    writeln!(out, ".Lub_sock:").unwrap();
    writeln!(out, "    mov $2, %rsi                   # SOCK_DGRAM").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lub_bind_err").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    movq $1, -40(%rbp)             # optval").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $1, %rsi                   # SOL_SOCKET").unwrap();
    writeln!(out, "    mov $2, %rdx                   # SO_REUSEADDR").unwrap();
    writeln!(out, "    lea -40(%rbp), %r10").unwrap();
    writeln!(out, "    mov $4, %r8                    # optlen").unwrap();
    writeln!(out, "    mov $54, %rax                  # setsockopt").unwrap();
    writeln!(out, "    syscall                        # result ignored").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # family").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Lub_sockaddr").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $41, %rsi                  # IPPROTO_IPV6").unwrap();
    writeln!(out, "    mov $26, %rdx                  # IPV6_V6ONLY").unwrap();
    writeln!(out, "    lea -40(%rbp), %r10").unwrap();
    writeln!(out, "    mov $4, %r8                    # optlen").unwrap();
    writeln!(out, "    mov $54, %rax                  # setsockopt").unwrap();
    writeln!(out, "    syscall                        # result ignored").unwrap();
    writeln!(out, ".Lub_sockaddr:").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # family").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Lub_sa4").unwrap();
    writeln!(out, "    lea -64(%rbp), %rdi            # addr").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -96(%rbp), %rdx            # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr6").unwrap();
    writeln!(out, "    mov $28, %r10                  # socklen").unwrap();
    writeln!(out, "    jmp .Lub_bind").unwrap();
    writeln!(out, ".Lub_sa4:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ip").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -96(%rbp), %rdx            # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr").unwrap();
    writeln!(out, "    mov $16, %r10                  # socklen").unwrap();
    writeln!(out, ".Lub_bind:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    lea -96(%rbp), %rsi            # sockaddr").unwrap();
    writeln!(out, "    mov %r10, %rdx                 # socklen").unwrap();
    writeln!(out, "    mov $49, %rax                  # bind").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lub_close_err").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    call ferra_net_box_new").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lub_close_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $3, %rax                   # close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lub_bind_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_bind_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lub_bad_addr:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_addr(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_tcp_accept(listener box in %rdi) ->
    // Result<TcpStream, String>: one blocking `accept` (no peer
    // address requested). Leaf, no frame. EAGAIN on a
    // nonblocking listener is "would block" (accept has no
    // timeout bit); anything else is the generic error.
    writeln!(out, "ferra_net_tcp_accept:").unwrap();
    writeln!(out, "    mov %rdi, %r10                 # box (EAGAIN check)").unwrap();
    writeln!(out, "    mov (%rdi), %rdi               # fd").unwrap();
    writeln!(out, "    mov $43, %rax                  # accept").unwrap();
    writeln!(out, "    xor %esi, %esi                 # no addr").unwrap();
    writeln!(out, "    xor %edx, %edx                 # no addrlen").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lta_eagain").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # fd").unwrap();
    writeln!(out, "    call ferra_net_box_new").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lta_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Lta_err").unwrap();
    writeln!(out, "    mov 8(%r10), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Lta_would_block").unwrap();
    writeln!(out, ".Lta_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_accept_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lta_would_block:").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_tcp_connect(addr in %rdi) -> Result<TcpStream,
    // String>: `socket` + `connect`. Same frame layout as the
    // bind helpers (112 bytes).
    writeln!(out, "ferra_net_tcp_connect:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $112, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # addr").unwrap();
    writeln!(out, "    lea -64(%rbp), %rsi            # parse-out").unwrap();
    writeln!(out, "    call ferra_net_parse_addr").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # family").unwrap();
    writeln!(out, "    test %rax, %rax                # family").unwrap();
    writeln!(out, "    je .Ltc_bad_addr").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Ltc_sock4").unwrap();
    writeln!(out, "    mov $41, %rax                  # socket").unwrap();
    writeln!(out, "    mov $10, %rdi                  # AF_INET6").unwrap();
    writeln!(out, "    jmp .Ltc_sock").unwrap();
    writeln!(out, ".Ltc_sock4:").unwrap();
    writeln!(out, "    mov $41, %rax                  # socket").unwrap();
    writeln!(out, "    mov $2, %rdi                   # AF_INET").unwrap();
    writeln!(out, ".Ltc_sock:").unwrap();
    writeln!(out, "    mov $1, %rsi                   # SOCK_STREAM").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Ltc_conn_err").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # family").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Ltc_sa4").unwrap();
    writeln!(out, "    lea -64(%rbp), %rdi            # addr").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -96(%rbp), %rdx            # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr6").unwrap();
    writeln!(out, "    mov $28, %r10                  # socklen").unwrap();
    writeln!(out, "    jmp .Ltc_connect").unwrap();
    writeln!(out, ".Ltc_sa4:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ip").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -96(%rbp), %rdx            # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr").unwrap();
    writeln!(out, "    mov $16, %r10                  # socklen").unwrap();
    writeln!(out, ".Ltc_connect:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    lea -96(%rbp), %rsi            # sockaddr").unwrap();
    writeln!(out, "    mov %r10, %rdx                 # socklen").unwrap();
    writeln!(out, "    mov $42, %rax                  # connect").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Ltc_close_err").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    call ferra_net_box_new").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltc_close_err:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov $3, %rax                   # close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Ltc_conn_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_connect_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltc_bad_addr:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_addr(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_tcp_read(stream box in %rdi, max in %rsi) ->
    // Result<Vec<u8>, String>: ONE `read` syscall into a `Vec`
    // of capacity `max`; the packed bytes are then expanded
    // backwards into the Vec's 8-byte slots (slot `i` = byte
    // `i`, safe since `8i >= i`). An empty `Vec` means EOF.
    // Frame (64 bytes): -8 box, -16 fd, -24 max, -32 vec,
    // -40 n, -48 data.
    writeln!(out, "ferra_net_tcp_read:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $64, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # max").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    jle .Ltr_size_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # max").unwrap();
    writeln!(out, "    shl $3, %rax                   # max * 8").unwrap();
    writeln!(out, "    add $16, %rax                  # + header").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # ferra_alloc(16 + max*8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # vec").unwrap();
    writeln!(out, "    movq $0, (%rax)                # len = 0").unwrap();
    writeln!(out, "    mov -24(%rbp), %rcx            # max").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)              # cap = max").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -32(%rbp), %rsi            # vec").unwrap();
    writeln!(out, "    add $16, %rsi                  # data").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdx            # max").unwrap();
    writeln!(out, "    xor %eax, %eax                 # SYS_read = 0").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)            # n").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Ltr_eagain").unwrap();
    writeln!(out, "    je .Ltr_done                   # n == 0: EOF, empty Vec").unwrap();
    writeln!(out, "    mov -32(%rbp), %rsi            # vec").unwrap();
    writeln!(out, "    add $16, %rsi                  # data").unwrap();
    writeln!(out, "    mov %rsi, -48(%rbp)            # data").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # n").unwrap();
    writeln!(out, "    dec %rax                       # i = n - 1").unwrap();
    writeln!(out, ".Ltr_expand:").unwrap();
    writeln!(out, "    mov -48(%rbp), %rsi            # data").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %r8        # byte i").unwrap();
    writeln!(out, "    mov %rax, %rcx                 # i").unwrap();
    writeln!(out, "    shl $3, %rcx                   # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rcx                 # slot addr").unwrap();
    writeln!(out, "    mov %r8, (%rcx)                # slot i").unwrap();
    writeln!(out, "    dec %rax                       # i--").unwrap();
    writeln!(out, "    jns .Ltr_expand").unwrap();
    writeln!(out, "    mov -40(%rbp), %rcx            # n").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # vec").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # len = n").unwrap();
    writeln!(out, ".Ltr_done:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rsi            # vec (payload)").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltr_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Ltr_read_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Ltr_would_block").unwrap();
    writeln!(out, "    test $2, %rdx                  # read timeout?").unwrap();
    writeln!(out, "    jne .Ltr_timed_out").unwrap();
    writeln!(out, ".Ltr_read_err:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(vec)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_read_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltr_would_block:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(vec)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltr_timed_out:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(vec)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_timed_out(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltr_size_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_readsize_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_tcp_write_all(stream box in %rdi, slots in %rsi,
    // len in %rdx) -> Result<(), String>: pack the `Vec<u8>`
    // slots into a temp buffer, then loop `write` until
    // everything is out (a `write` returning 0 is treated as an
    // error, so no partial write is ever visible). Frame (64
    // bytes): -8 box, -16 fd, -24 slots, -32 len, -40 packed,
    // -48 done.
    writeln!(out, "ferra_net_tcp_write_all:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $64, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # slots").unwrap();
    writeln!(out, "    mov %rdx, -32(%rbp)            # len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Ltw_ok                     # empty write").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # ferra_alloc(len)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)            # packed").unwrap();
    writeln!(out, "    xor %ecx, %ecx                 # i = 0").unwrap();
    writeln!(out, ".Ltw_pack:").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rcx            # len vs i").unwrap();
    writeln!(out, "    jae .Ltw_pack_done").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # slots").unwrap();
    writeln!(out, "    mov %rcx, %rax                 # i").unwrap();
    writeln!(out, "    shl $3, %rax                   # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rax                 # slot addr").unwrap();
    writeln!(out, "    mov (%rax), %rax               # slot").unwrap();
    writeln!(out, "    mov -40(%rbp), %rsi            # packed").unwrap();
    writeln!(out, "    mov %al, (%rsi,%rcx)").unwrap();
    writeln!(out, "    inc %rcx                       # i++").unwrap();
    writeln!(out, "    jmp .Ltw_pack").unwrap();
    writeln!(out, ".Ltw_pack_done:").unwrap();
    writeln!(out, "    movq $0, -48(%rbp)             # done = 0").unwrap();
    writeln!(out, ".Ltw_loop:").unwrap();
    writeln!(out, "    mov -48(%rbp), %rax            # done").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax            # len vs done").unwrap();
    writeln!(out, "    jae .Ltw_free_ok").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -40(%rbp), %rsi            # packed").unwrap();
    writeln!(out, "    add -48(%rbp), %rsi            # + done").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdx            # len").unwrap();
    writeln!(out, "    sub -48(%rbp), %rdx            # - done").unwrap();
    writeln!(out, "    mov $1, %rax                   # write").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Ltw_eagain").unwrap();
    writeln!(out, "    add %rax, -48(%rbp)            # done += n").unwrap();
    writeln!(out, "    jmp .Ltw_loop").unwrap();
    writeln!(out, ".Ltw_free_ok:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, ".Ltw_ok:").unwrap();
    writeln!(out, "    xor %esi, %esi                 # unit payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltw_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Ltw_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Ltw_would_block").unwrap();
    writeln!(out, "    test $4, %rdx                  # write timeout?").unwrap();
    writeln!(out, "    jne .Ltw_timed_out").unwrap();
    writeln!(out, ".Ltw_err:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltw_would_block:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Ltw_timed_out:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_timed_out(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_tcp_write_str(stream box in %rdi, str in %rsi)
    // -> Result<(), String>: like `ferra_net_tcp_write_all`,
    // but the string's bytes are already packed, so no temp
    // buffer. Frame (48 bytes): -8 box, -16 fd, -24 str,
    // -32 len, -40 done.
    writeln!(out, "ferra_net_tcp_write_str:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # str").unwrap();
    writeln!(out, "    mov -8(%rsi), %rax             # len").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # len").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lts_ok                     # empty write").unwrap();
    writeln!(out, "    movq $0, -40(%rbp)             # done = 0").unwrap();
    writeln!(out, ".Lts_loop:").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # done").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax            # len vs done").unwrap();
    writeln!(out, "    jae .Lts_ok").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # str").unwrap();
    writeln!(out, "    add -40(%rbp), %rsi            # + done").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdx            # len").unwrap();
    writeln!(out, "    sub -40(%rbp), %rdx            # - done").unwrap();
    writeln!(out, "    mov $1, %rax                   # write").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lts_eagain").unwrap();
    writeln!(out, "    add %rax, -40(%rbp)            # done += n").unwrap();
    writeln!(out, "    jmp .Lts_loop").unwrap();
    writeln!(out, ".Lts_ok:").unwrap();
    writeln!(out, "    xor %esi, %esi                 # unit payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lts_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Lts_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Lts_would_block").unwrap();
    writeln!(out, "    test $4, %rdx                  # write timeout?").unwrap();
    writeln!(out, "    jne .Lts_timed_out").unwrap();
    writeln!(out, ".Lts_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_write_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lts_would_block:").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lts_timed_out:").unwrap();
    writeln!(out, "    lea .Lferra_net_timed_out(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_udp_send_to(socket box in %rdi, slots in %rsi,
    // len in %rdx, addr in %rcx) -> Result<i32, String>: pack
    // the `Vec<u8>` slots, then loop `sendto` until everything
    // is out (a `sendto` returning 0 is an error). An empty
    // payload sends one empty datagram and returns 0. Frame
    // (160 bytes): -8 box, -16 fd, -24 slots, -32 len, -40
    // addr, -48 family, -56 socklen, -64 packed, -72 done,
    // -112..-88 parse-out (addr at -112, port at -96),
    // -144..-116 sockaddr (28 bytes).
    writeln!(out, "ferra_net_udp_send_to:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $160, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # slots").unwrap();
    writeln!(out, "    mov %rdx, -32(%rbp)            # len").unwrap();
    writeln!(out, "    mov %rcx, -40(%rbp)            # addr").unwrap();
    writeln!(out, "    mov -40(%rbp), %rdi            # addr").unwrap();
    writeln!(out, "    lea -112(%rbp), %rsi           # parse-out").unwrap();
    writeln!(out, "    call ferra_net_parse_addr").unwrap();
    writeln!(out, "    mov %rax, -48(%rbp)            # family").unwrap();
    writeln!(out, "    test %rax, %rax                # family").unwrap();
    writeln!(out, "    je .Lus_bad_addr").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -48(%rbp), %rax            # family").unwrap();
    writeln!(out, "    mov $1, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 1").unwrap();
    writeln!(out, "    je .Lus_sa4").unwrap();
    writeln!(out, "    lea -112(%rbp), %rdi           # addr").unwrap();
    writeln!(out, "    mov -96(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -144(%rbp), %rdx           # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr6").unwrap();
    writeln!(out, "    movq $28, -56(%rbp)            # socklen").unwrap();
    writeln!(out, "    jmp .Lus_sa_done").unwrap();
    writeln!(out, ".Lus_sa4:").unwrap();
    writeln!(out, "    mov -112(%rbp), %rdi           # ip").unwrap();
    writeln!(out, "    mov -96(%rbp), %rsi            # port").unwrap();
    writeln!(out, "    lea -144(%rbp), %rdx           # sockaddr").unwrap();
    writeln!(out, "    call ferra_net_sockaddr").unwrap();
    writeln!(out, "    movq $16, -56(%rbp)            # socklen").unwrap();
    writeln!(out, ".Lus_sa_done:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lus_empty                  # empty payload").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # ferra_alloc(len)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # packed").unwrap();
    writeln!(out, "    xor %ecx, %ecx                 # i = 0").unwrap();
    writeln!(out, ".Lus_pack:").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rcx            # len vs i").unwrap();
    writeln!(out, "    jae .Lus_pack_done").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # slots").unwrap();
    writeln!(out, "    mov %rcx, %rax                 # i").unwrap();
    writeln!(out, "    shl $3, %rax                   # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rax                 # slot addr").unwrap();
    writeln!(out, "    mov (%rax), %rax               # slot").unwrap();
    writeln!(out, "    mov -64(%rbp), %rsi            # packed").unwrap();
    writeln!(out, "    mov %al, (%rsi,%rcx)").unwrap();
    writeln!(out, "    inc %rcx                       # i++").unwrap();
    writeln!(out, "    jmp .Lus_pack").unwrap();
    writeln!(out, ".Lus_pack_done:").unwrap();
    writeln!(out, "    movq $0, -72(%rbp)             # done = 0").unwrap();
    writeln!(out, ".Lus_loop:").unwrap();
    writeln!(out, "    mov -72(%rbp), %rax            # done").unwrap();
    writeln!(out, "    cmp -32(%rbp), %rax            # len vs done").unwrap();
    writeln!(out, "    jae .Lus_free_ok").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -64(%rbp), %rsi            # packed").unwrap();
    writeln!(out, "    add -72(%rbp), %rsi            # + done").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdx            # len").unwrap();
    writeln!(out, "    sub -72(%rbp), %rdx            # - done").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # flags = 0").unwrap();
    writeln!(out, "    lea -144(%rbp), %r8            # sockaddr").unwrap();
    writeln!(out, "    mov -56(%rbp), %r9             # socklen").unwrap();
    writeln!(out, "    mov $44, %rax                  # sendto").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jle .Lus_eagain").unwrap();
    writeln!(out, "    add %rax, -72(%rbp)            # done += n").unwrap();
    writeln!(out, "    jmp .Lus_loop").unwrap();
    writeln!(out, ".Lus_free_ok:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -72(%rbp), %rsi            # sent (payload)").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_empty:").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # slots").unwrap();
    writeln!(out, "    xor %edx, %edx                 # len = 0").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # flags = 0").unwrap();
    writeln!(out, "    lea -144(%rbp), %r8            # sockaddr").unwrap();
    writeln!(out, "    mov -56(%rbp), %r9             # socklen").unwrap();
    writeln!(out, "    mov $44, %rax                  # sendto").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lus_empty_eagain").unwrap();
    writeln!(out, "    xor %esi, %esi                 # sent = 0").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Lus_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Lus_would_block").unwrap();
    writeln!(out, "    test $4, %rdx                  # write timeout?").unwrap();
    writeln!(out, "    jne .Lus_timed_out").unwrap();
    writeln!(out, ".Lus_err:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, ".Lus_err_no_free:").unwrap();
    writeln!(out, "    lea .Lferra_net_send_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_would_block:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_timed_out:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_timed_out(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_empty_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Lus_err_no_free").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Lus_would_block_nf").unwrap();
    writeln!(out, "    test $4, %rdx                  # write timeout?").unwrap();
    writeln!(out, "    jne .Lus_timed_out_nf").unwrap();
    writeln!(out, "    jmp .Lus_err_no_free").unwrap();
    writeln!(out, ".Lus_would_block_nf:").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_timed_out_nf:").unwrap();
    writeln!(out, "    lea .Lferra_net_timed_out(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lus_bad_addr:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_addr(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_udp_recv_from(socket box in %rdi, max in %rsi)
    // -> Result<(Vec<u8>, String), String>: one `recvfrom`;
    // the payload `Vec` is built like `ferra_net_tcp_read`
    // (datagrams longer than `max` are truncated by the
    // kernel), and the sender is formatted as `"a.b.c.d:port"`
    // from the returned `sockaddr_in`. The pair goes in the
    // 24-byte multi-slot `Result` box (`[tag][vec][sender]`).
    // Frame (128 bytes): -8 box, -16 fd, -24 max, -32 vec,
    // -40 n, -48 addrlen, -56 cursor (then sender), -64 data,
    // -80 sockaddr (16 bytes), -120 sender buffer (32 bytes).
    writeln!(out, "ferra_net_udp_recv_from:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $128, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -24(%rbp)            # max").unwrap();
    writeln!(out, "    test %rsi, %rsi").unwrap();
    writeln!(out, "    jle .Lur_size_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    mov -24(%rbp), %rax            # max").unwrap();
    writeln!(out, "    shl $3, %rax                   # max * 8").unwrap();
    writeln!(out, "    add $16, %rax                  # + header").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # ferra_alloc(16 + max*8)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # vec").unwrap();
    writeln!(out, "    movq $0, (%rax)                # len = 0").unwrap();
    writeln!(out, "    mov -24(%rbp), %rcx            # max").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)              # cap = max").unwrap();
    writeln!(out, "    movq $16, -48(%rbp)            # addrlen = 16").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    mov -32(%rbp), %rsi            # vec").unwrap();
    writeln!(out, "    add $16, %rsi                  # data").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdx            # max").unwrap();
    writeln!(out, "    xor %r10d, %r10d               # flags = 0").unwrap();
    writeln!(out, "    lea -80(%rbp), %r8             # sockaddr").unwrap();
    writeln!(out, "    lea -48(%rbp), %r9             # &addrlen").unwrap();
    writeln!(out, "    mov $45, %rax                  # recvfrom").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    mov %rax, -40(%rbp)            # n").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lur_eagain").unwrap();
    writeln!(out, "    mov -32(%rbp), %rsi            # vec").unwrap();
    writeln!(out, "    add $16, %rsi                  # data").unwrap();
    writeln!(out, "    mov %rsi, -64(%rbp)            # data").unwrap();
    writeln!(out, "    mov -40(%rbp), %rax            # n").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lur_sender                 # n == 0: empty datagram").unwrap();
    writeln!(out, "    dec %rax                       # i = n - 1").unwrap();
    writeln!(out, ".Lur_expand:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rsi            # data").unwrap();
    writeln!(out, "    movzbq (%rsi,%rax), %r8        # byte i").unwrap();
    writeln!(out, "    mov %rax, %rcx                 # i").unwrap();
    writeln!(out, "    shl $3, %rcx                   # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rcx                 # slot addr").unwrap();
    writeln!(out, "    mov %r8, (%rcx)                # slot i").unwrap();
    writeln!(out, "    dec %rax                       # i--").unwrap();
    writeln!(out, "    jns .Lur_expand").unwrap();
    writeln!(out, "    mov -40(%rbp), %rcx            # n").unwrap();
    writeln!(out, "    mov -32(%rbp), %rax            # vec").unwrap();
    writeln!(out, "    mov %rcx, (%rax)               # len = n").unwrap();
    writeln!(out, ".Lur_sender:").unwrap();
    // Format "a.b.c.d:port" into the stack buffer with
    // `ferra_net_put_u32`; the cursor lives in -56(%rbp).
    writeln!(out, "    lea -120(%rbp), %rax           # buf").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -76(%rbp), %rsi         # octet 1").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -56(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x2e, (%rax)             # '.'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -75(%rbp), %rsi         # octet 2").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -56(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x2e, (%rax)             # '.'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -74(%rbp), %rsi         # octet 3").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -56(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x2e, (%rax)             # '.'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -73(%rbp), %rsi         # octet 4").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -56(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x3a, (%rax)             # ':'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)").unwrap();
    writeln!(out, "    mov -56(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzwq -78(%rbp), %rax         # sin_port (network order)").unwrap();
    writeln!(out, "    rol $8, %ax                    # host order").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # port").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # cursor").unwrap();
    // sender = String::from the buffer (len = cursor - buf).
    writeln!(out, "    mov -56(%rbp), %rax            # end").unwrap();
    writeln!(out, "    lea -120(%rbp), %rcx           # buf").unwrap();
    writeln!(out, "    sub %rcx, %rax                 # len = end - buf").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # len").unwrap();
    writeln!(out, "    lea -120(%rbp), %rdi           # buf").unwrap();
    writeln!(out, "    call ferra_string_from_bytes").unwrap();
    writeln!(out, "    mov %rax, -56(%rbp)            # sender").unwrap();
    // Ok((vec, sender)): a 24-byte box [tag][vec][sender].
    writeln!(out, "    mov $24, %rdi                  # ferra_alloc(24)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    movq $0, (%rax)                # tag = 0").unwrap();
    writeln!(out, "    mov -32(%rbp), %rcx            # vec").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)").unwrap();
    writeln!(out, "    mov -56(%rbp), %rcx            # sender").unwrap();
    writeln!(out, "    mov %rcx, 16(%rax)").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lur_eagain:").unwrap();
    writeln!(out, "    cmp $-11, %rax                # EAGAIN?").unwrap();
    writeln!(out, "    jne .Lur_recv_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    test $1, %rdx                  # nonblocking?").unwrap();
    writeln!(out, "    jne .Lur_would_block").unwrap();
    writeln!(out, "    test $2, %rdx                  # read timeout?").unwrap();
    writeln!(out, "    jne .Lur_timed_out").unwrap();
    writeln!(out, ".Lur_recv_err:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(vec)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_recv_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lur_would_block:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(vec)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_would_block(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lur_timed_out:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(vec)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    lea .Lferra_net_timed_out(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lur_size_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_readsize_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // ferra_net_close(box in %rdi): the `DropKind::NetSocket`
    // finaliser: close the fd inside the box (never free the box
    // itself — the slot drop does that like `Mutex` boxes). A
    // null box or a negative fd is a no-op. Leaf, no frame.
    writeln!(out, "ferra_net_close:").unwrap();
    writeln!(out, "    test %rdi, %rdi").unwrap();
    writeln!(out, "    jz .Lnc_done").unwrap();
    writeln!(out, "    mov (%rdi), %rax               # fd").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lnc_done").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # fd").unwrap();
    writeln!(out, "    mov $3, %rax                   # close").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, ".Lnc_done:").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_shutdown(box in %rdi, how in %rsi) ->
    // Result<(), String>` — `shutdown(fd, how)` (0 = read, 1
    // = write, 2 = both); any other `how` is
    // `Err("invalid shutdown")`, a syscall failure is
    // `Err("shutdown failed")`. Leaf, no frame.
    writeln!(out, "ferra_net_shutdown:").unwrap();
    writeln!(out, "    test %rsi, %rsi               # how").unwrap();
    writeln!(out, "    js .Lns_invalid").unwrap();
    writeln!(out, "    mov $2, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rsi                # how vs 2").unwrap();
    writeln!(out, "    ja .Lns_invalid").unwrap();
    writeln!(out, "    mov (%rdi), %rdi               # fd").unwrap();
    writeln!(out, "    mov $48, %rax                  # shutdown").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lns_err").unwrap();
    writeln!(out, "    xor %esi, %esi                 # unit payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lns_invalid:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_shutdown(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lns_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_shutdown_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_clone(box in %rdi) -> Result<Box,
    // String>` — `dup` the fd into a fresh 16-byte box that
    // copies the old box's flags word. A `dup` failure is
    // `Err("clone failed")`. Leaf, no frame.
    writeln!(out, "ferra_net_clone:").unwrap();
    writeln!(out, "    mov %rdi, %r10                 # box").unwrap();
    writeln!(out, "    mov (%rdi), %rdi               # fd").unwrap();
    writeln!(out, "    mov $32, %rax                  # dup").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lnc_clone_err").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # new fd").unwrap();
    writeln!(out, "    call ferra_net_box_new").unwrap();
    writeln!(out, "    mov 8(%r10), %rcx              # flags").unwrap();
    writeln!(out, "    mov %rcx, 8(%rax)              # flags").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lnc_clone_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_clone_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_set_read_timeout` /
    // `ferra_net_set_write_timeout(box in %rdi, ms in %rsi)
    // -> Result<(), String>` — `setsockopt(fd, SOL_SOCKET,
    // SO_RCVTIMEO=20 / SO_SNDTIMEO=21, &timeval, 16)`. A
    // negative `ms` is `Err("invalid timeout")`, a syscall
    // failure is `Err("cannot set timeout")`. `ms == 0`
    // disables the timeout and clears the flags bit (bit 1 =
    // read, bit 2 = write); `ms > 0` sets it. Frame (48
    // bytes): -8 box, -16 ms, -32 timeval sec, -24 timeval
    // usec.
    writeln!(out, "ferra_net_set_read_timeout:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -16(%rbp)            # ms").unwrap();
    writeln!(out, "    test %rsi, %rsi                # ms").unwrap();
    writeln!(out, "    js .Lnt_invalid").unwrap();
    writeln!(out, "    mov %rsi, %rax                 # ms").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    mov $1000, %rcx").unwrap();
    writeln!(out, "    div %rcx                      # rax = sec, rdx = rem").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # sec").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    imul $1000, %rax               # usec").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # usec").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    mov $1, %rsi                   # SOL_SOCKET").unwrap();
    writeln!(out, "    mov $20, %rdx                  # SO_RCVTIMEO").unwrap();
    writeln!(out, "    lea -32(%rbp), %r10            # timeval").unwrap();
    writeln!(out, "    mov $16, %r8                   # optlen").unwrap();
    writeln!(out, "    mov $54, %rax                  # setsockopt").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lnt_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # ms").unwrap();
    writeln!(out, "    test %rax, %rax                # ms").unwrap();
    writeln!(out, "    je .Lnt_clear").unwrap();
    writeln!(out, "    or $2, %rdx                    # set bit 1").unwrap();
    writeln!(out, "    jmp .Lnt_store").unwrap();
    writeln!(out, ".Lnt_clear:").unwrap();
    writeln!(out, "    and $-3, %rdx                  # clear bit 1").unwrap();
    writeln!(out, ".Lnt_store:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov %rdx, 8(%rcx)              # flags").unwrap();
    writeln!(out, "    xor %esi, %esi                 # unit payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lnt_invalid:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_timeout(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lnt_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_set_timeout_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, "ferra_net_set_write_timeout:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov %rsi, -16(%rbp)            # ms").unwrap();
    writeln!(out, "    test %rsi, %rsi                # ms").unwrap();
    writeln!(out, "    js .Lntw_invalid").unwrap();
    writeln!(out, "    mov %rsi, %rax                 # ms").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    mov $1000, %rcx").unwrap();
    writeln!(out, "    div %rcx                      # rax = sec, rdx = rem").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # sec").unwrap();
    writeln!(out, "    mov %rdx, %rax").unwrap();
    writeln!(out, "    imul $1000, %rax               # usec").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # usec").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, %rdi").unwrap();
    writeln!(out, "    mov $1, %rsi                   # SOL_SOCKET").unwrap();
    writeln!(out, "    mov $21, %rdx                  # SO_SNDTIMEO").unwrap();
    writeln!(out, "    lea -32(%rbp), %r10            # timeval").unwrap();
    writeln!(out, "    mov $16, %r8                   # optlen").unwrap();
    writeln!(out, "    mov $54, %rax                  # setsockopt").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lntw_err").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov 8(%rcx), %rdx              # flags").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # ms").unwrap();
    writeln!(out, "    test %rax, %rax                # ms").unwrap();
    writeln!(out, "    je .Lntw_clear").unwrap();
    writeln!(out, "    or $4, %rdx                    # set bit 2").unwrap();
    writeln!(out, "    jmp .Lntw_store").unwrap();
    writeln!(out, ".Lntw_clear:").unwrap();
    writeln!(out, "    and $-5, %rdx                  # clear bit 2").unwrap();
    writeln!(out, ".Lntw_store:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rcx             # box").unwrap();
    writeln!(out, "    mov %rdx, 8(%rcx)              # flags").unwrap();
    writeln!(out, "    xor %esi, %esi                 # unit payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lntw_invalid:").unwrap();
    writeln!(out, "    lea .Lferra_net_invalid_timeout(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lntw_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_set_timeout_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_set_nonblocking(box in %rdi, enable in
    // %rsi) -> Result<(), String>` — `fcntl(fd, F_GETFL)` then
    // `fcntl(fd, F_SETFL, flags |/& ~O_NONBLOCK)`; either
    // failure is `Err("cannot set nonblocking")`. The box's
    // flags bit 0 tracks the mode. Leaf, no frame.
    writeln!(out, "ferra_net_set_nonblocking:").unwrap();
    writeln!(out, "    mov %rdi, %r10                 # box").unwrap();
    writeln!(out, "    mov %rsi, %r9                  # enable").unwrap();
    writeln!(out, "    mov (%rdi), %rdi               # fd").unwrap();
    writeln!(out, "    mov $72, %rax                  # fcntl").unwrap();
    writeln!(out, "    mov $3, %rsi                   # F_GETFL").unwrap();
    writeln!(out, "    xor %edx, %edx").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lnb_err").unwrap();
    writeln!(out, "    mov %rax, %rcx                 # flags").unwrap();
    writeln!(out, "    test %r9, %r9                  # enable?").unwrap();
    writeln!(out, "    je .Lnb_clear").unwrap();
    writeln!(out, "    or $0x800, %rcx                # O_NONBLOCK").unwrap();
    writeln!(out, "    jmp .Lnb_set").unwrap();
    writeln!(out, ".Lnb_clear:").unwrap();
    writeln!(out, "    and $-0x801, %rcx              # ~O_NONBLOCK").unwrap();
    writeln!(out, ".Lnb_set:").unwrap();
    writeln!(out, "    mov (%r10), %rdi               # fd").unwrap();
    writeln!(out, "    mov %rcx, %rdx                 # new flags").unwrap();
    writeln!(out, "    mov $4, %rsi                   # F_SETFL").unwrap();
    writeln!(out, "    mov $72, %rax                  # fcntl").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lnb_err").unwrap();
    writeln!(out, "    mov 8(%r10), %rdx              # flags").unwrap();
    writeln!(out, "    test %r9, %r9                  # enable?").unwrap();
    writeln!(out, "    je .Lnb_clrbit").unwrap();
    writeln!(out, "    or $1, %rdx                    # set bit 0").unwrap();
    writeln!(out, "    jmp .Lnb_store").unwrap();
    writeln!(out, ".Lnb_clrbit:").unwrap();
    writeln!(out, "    and $-2, %rdx                  # clear bit 0").unwrap();
    writeln!(out, ".Lnb_store:").unwrap();
    writeln!(out, "    mov %rdx, 8(%r10)              # flags").unwrap();
    writeln!(out, "    xor %esi, %esi                 # unit payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lnb_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_set_nb_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    if !freestanding {
    // v4.2: `ferra_net_local_addr(box in %rdi) ->
    // Result<String, String>` — `getsockname` into a 28-byte
    // sockaddr, then format `"a.b.c.d:port"` (v4) or
    // `"[ipv6]:port"` (v6, via `ferra_net_put_ipv6`). A
    // syscall failure is `Err("cannot get local address")`.
    // Frame (128 bytes): -8 box, -16 fd, -48 sockaddr (28
    // bytes), -56 addrlen, -64 cursor, -112..-64 buffer (48
    // bytes: the longest v6 form is 47).
    writeln!(out, "ferra_net_local_addr:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $128, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # box").unwrap();
    writeln!(out, "    mov -8(%rbp), %rax             # box").unwrap();
    writeln!(out, "    mov (%rax), %rax               # fd").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # fd").unwrap();
    writeln!(out, "    movq $28, -56(%rbp)            # addrlen").unwrap();
    writeln!(out, "    mov -16(%rbp), %rdi            # fd").unwrap();
    writeln!(out, "    lea -48(%rbp), %rsi            # sockaddr").unwrap();
    writeln!(out, "    lea -56(%rbp), %rdx            # &addrlen").unwrap();
    writeln!(out, "    mov $51, %rax                  # getsockname").unwrap();
    writeln!(out, "    syscall").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    js .Lla_err").unwrap();
    writeln!(out, "    lea -112(%rbp), %rax           # buf").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    movzwq -48(%rbp), %rax         # family").unwrap();
    writeln!(out, "    mov $2, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 2").unwrap();
    writeln!(out, "    je .Lla_v4").unwrap();
    writeln!(out, "    mov $10, %rcx").unwrap();
    writeln!(out, "    cmp %rcx, %rax                # family vs 10").unwrap();
    writeln!(out, "    je .Lla_v6").unwrap();
    writeln!(out, "    jmp .Lla_err").unwrap();
    writeln!(out, ".Lla_v4:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -44(%rbp), %rsi         # octet 1").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x2e, (%rax)             # '.'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -43(%rbp), %rsi         # octet 2").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x2e, (%rax)             # '.'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -42(%rbp), %rsi         # octet 3").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x2e, (%rax)             # '.'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzbq -41(%rbp), %rsi         # octet 4").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x3a, (%rax)             # ':'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)").unwrap();
    writeln!(out, "    jmp .Lla_port").unwrap();
    writeln!(out, ".Lla_v6:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax            # cursor").unwrap();
    writeln!(out, "    movb $0x5b, (%rax)             # '['").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)").unwrap();
    writeln!(out, "    lea -40(%rbp), %rdi            # addr").unwrap();
    writeln!(out, "    mov -64(%rbp), %rsi            # cursor").unwrap();
    writeln!(out, "    call ferra_net_put_ipv6").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax").unwrap();
    writeln!(out, "    movb $0x5d, (%rax)             # ']'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    movb $0x3a, (%rax)             # ':'").unwrap();
    writeln!(out, "    inc %rax").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)").unwrap();
    writeln!(out, ".Lla_port:").unwrap();
    writeln!(out, "    mov -64(%rbp), %rdi            # cursor").unwrap();
    writeln!(out, "    movzwq -46(%rbp), %rax         # port (network order)").unwrap();
    writeln!(out, "    rol $8, %ax                    # host order").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # port").unwrap();
    writeln!(out, "    call ferra_net_put_u32").unwrap();
    writeln!(out, "    mov %rax, -64(%rbp)            # cursor").unwrap();
    writeln!(out, "    mov -64(%rbp), %rax            # end").unwrap();
    writeln!(out, "    lea -112(%rbp), %rcx           # buf").unwrap();
    writeln!(out, "    sub %rcx, %rax                 # len = end - buf").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # len").unwrap();
    writeln!(out, "    lea -112(%rbp), %rdi           # buf").unwrap();
    writeln!(out, "    call ferra_string_from_bytes").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # payload").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lla_err:").unwrap();
    writeln!(out, "    lea .Lferra_net_local_addr_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    }

    // ferra_utf8_validate(ptr in %rdi, len in %rsi) -> %rax
    // (1 = valid UTF-8, 0 = invalid). Full validation:
    // overlong forms (C0/C1, E0 below A0, F0 below 90),
    // surrogates (ED above 9F), and code points above U+10FFFF
    // (F4 above 8F, F5+) are rejected; lone continuations and
    // truncated sequences are rejected. Leaf, no calls.
    writeln!(out, "ferra_utf8_validate:").unwrap();
    writeln!(out, "    mov %rdi, %rax                 # cursor").unwrap();
    writeln!(out, "    mov %rdi, %rcx                 # end").unwrap();
    writeln!(out, "    add %rsi, %rcx                 # end = ptr + len").unwrap();
    writeln!(out, ".Luv_loop:").unwrap();
    writeln!(out, "    cmp %rcx, %rax                 # cursor vs end").unwrap();
    writeln!(out, "    jae .Luv_valid").unwrap();
    writeln!(out, "    movzbq (%rax), %r8             # byte").unwrap();
    writeln!(out, "    inc %rax                       # cursor++").unwrap();
    writeln!(out, "    cmp $0x80, %r8                 # ASCII?").unwrap();
    writeln!(out, "    jb .Luv_loop").unwrap();
    writeln!(out, "    cmp $0xc2, %r8                 # continuation / overlong").unwrap();
    writeln!(out, "    jb .Luv_invalid").unwrap();
    writeln!(out, "    cmp $0xe0, %r8").unwrap();
    writeln!(out, "    jb .Luv_two                    # 2-byte").unwrap();
    writeln!(out, "    cmp $0xf0, %r8").unwrap();
    writeln!(out, "    jb .Luv_three                  # 3-byte").unwrap();
    writeln!(out, "    cmp $0xf4, %r8").unwrap();
    writeln!(out, "    jbe .Luv_four                  # 4-byte").unwrap();
    writeln!(out, "    jmp .Luv_invalid").unwrap();
    writeln!(out, ".Luv_two:").unwrap();
    writeln!(out, "    mov $1, %r9                    # remaining = 1").unwrap();
    writeln!(out, "    mov $0x80, %r10                # lo").unwrap();
    writeln!(out, "    mov $0xbf, %rdx                # hi").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_three:").unwrap();
    writeln!(out, "    mov $2, %r9                    # remaining = 2").unwrap();
    writeln!(out, "    mov $0x80, %r10                # lo").unwrap();
    writeln!(out, "    mov $0xbf, %rdx                # hi").unwrap();
    writeln!(out, "    cmp $0xe0, %r8                 # E0 -> [A0, BF]").unwrap();
    writeln!(out, "    je .Luv_three_e0").unwrap();
    writeln!(out, "    cmp $0xed, %r8                 # ED -> [80, 9F]").unwrap();
    writeln!(out, "    je .Luv_three_ed").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_three_e0:").unwrap();
    writeln!(out, "    mov $0xa0, %r10                # lo = 0xA0").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_three_ed:").unwrap();
    writeln!(out, "    mov $0x9f, %rdx                # hi = 0x9F").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_four:").unwrap();
    writeln!(out, "    mov $3, %r9                    # remaining = 3").unwrap();
    writeln!(out, "    mov $0x80, %r10                # lo").unwrap();
    writeln!(out, "    mov $0xbf, %rdx                # hi").unwrap();
    writeln!(out, "    cmp $0xf0, %r8                 # F0 -> [90, BF]").unwrap();
    writeln!(out, "    je .Luv_four_f0").unwrap();
    writeln!(out, "    cmp $0xf4, %r8                 # F4 -> [80, 8F]").unwrap();
    writeln!(out, "    je .Luv_four_f4").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_four_f0:").unwrap();
    writeln!(out, "    mov $0x90, %r10                # lo = 0x90").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_four_f4:").unwrap();
    writeln!(out, "    mov $0x8f, %rdx                # hi = 0x8F").unwrap();
    writeln!(out, "    jmp .Luv_second").unwrap();
    writeln!(out, ".Luv_second:").unwrap();
    writeln!(out, "    cmp %rcx, %rax                 # cursor vs end").unwrap();
    writeln!(out, "    jae .Luv_invalid").unwrap();
    writeln!(out, "    movzbq (%rax), %r8             # byte").unwrap();
    writeln!(out, "    inc %rax                       # cursor++").unwrap();
    writeln!(out, "    cmp %r10, %r8                  # byte vs lo").unwrap();
    writeln!(out, "    jb .Luv_invalid").unwrap();
    writeln!(out, "    cmp %rdx, %r8                  # byte vs hi").unwrap();
    writeln!(out, "    ja .Luv_invalid").unwrap();
    writeln!(out, "    dec %r9                        # remaining--").unwrap();
    writeln!(out, "    je .Luv_loop").unwrap();
    writeln!(out, ".Luv_rest:").unwrap();
    writeln!(out, "    cmp %rcx, %rax                 # cursor vs end").unwrap();
    writeln!(out, "    jae .Luv_invalid").unwrap();
    writeln!(out, "    movzbq (%rax), %r8             # byte").unwrap();
    writeln!(out, "    inc %rax                       # cursor++").unwrap();
    writeln!(out, "    cmp $0x80, %r8").unwrap();
    writeln!(out, "    jb .Luv_invalid").unwrap();
    writeln!(out, "    cmp $0xbf, %r8").unwrap();
    writeln!(out, "    ja .Luv_invalid").unwrap();
    writeln!(out, "    dec %r9                        # remaining--").unwrap();
    writeln!(out, "    jne .Luv_rest").unwrap();
    writeln!(out, "    jmp .Luv_loop").unwrap();
    writeln!(out, ".Luv_valid:").unwrap();
    writeln!(out, "    mov $1, %rax                   # valid").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Luv_invalid:").unwrap();
    writeln!(out, "    xor %eax, %eax                 # invalid").unwrap();
    writeln!(out, "    ret").unwrap();

    // ferra_string_from_utf8(vec in %rdi) -> Result<String,
    // String>: pack the `Vec`'s slots into a temp buffer,
    // validate it as UTF-8, then build the `String` from the
    // packed bytes (a `Vec<u8>`'s 8-byte slots cannot be reused
    // as the `String`'s packed buffer, so this repacks). The
    // `Vec` is dropped on both paths. Frame (48 bytes): -8 vec,
    // -16 len, -24 slots (then string), -32 packed.
    writeln!(out, "ferra_string_from_utf8:").unwrap();
    writeln!(out, "    push %rbp").unwrap();
    writeln!(out, "    mov %rsp, %rbp").unwrap();
    writeln!(out, "    sub $48, %rsp").unwrap();
    writeln!(out, "    mov %rdi, -8(%rbp)             # vec").unwrap();
    writeln!(out, "    mov (%rdi), %rax               # len").unwrap();
    writeln!(out, "    mov %rax, -16(%rbp)            # len").unwrap();
    writeln!(out, "    lea 16(%rdi), %rax             # slots").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # slots").unwrap();
    writeln!(out, "    mov -16(%rbp), %rax            # len").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfu_empty                  # empty input").unwrap();
    writeln!(out, "    mov %rax, %rdi                 # ferra_alloc(len)").unwrap();
    writeln!(out, "    call ferra_alloc").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    jz ferra_panic_oom").unwrap();
    writeln!(out, "    mov %rax, -32(%rbp)            # packed").unwrap();
    writeln!(out, "    xor %ecx, %ecx                 # i = 0").unwrap();
    writeln!(out, ".Lfu_pack:").unwrap();
    writeln!(out, "    cmp -16(%rbp), %rcx            # len vs i").unwrap();
    writeln!(out, "    jae .Lfu_pack_done").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # slots").unwrap();
    writeln!(out, "    mov %rcx, %rax                 # i").unwrap();
    writeln!(out, "    shl $3, %rax                   # i * 8").unwrap();
    writeln!(out, "    add %rsi, %rax                 # slot addr").unwrap();
    writeln!(out, "    mov (%rax), %rax               # slot").unwrap();
    writeln!(out, "    mov -32(%rbp), %rsi            # packed").unwrap();
    writeln!(out, "    mov %al, (%rsi,%rcx)").unwrap();
    writeln!(out, "    inc %rcx                       # i++").unwrap();
    writeln!(out, "    jmp .Lfu_pack").unwrap();
    writeln!(out, ".Lfu_pack_done:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # packed").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # len").unwrap();
    writeln!(out, "    call ferra_utf8_validate").unwrap();
    writeln!(out, "    test %rax, %rax").unwrap();
    writeln!(out, "    je .Lfu_invalid").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # packed").unwrap();
    writeln!(out, "    mov -16(%rbp), %rsi            # len").unwrap();
    writeln!(out, "    call ferra_string_from_bytes").unwrap();
    writeln!(out, "    mov %rax, -24(%rbp)            # string").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # drop vec").unwrap();
    writeln!(out, "    call ferra_drop_vec").unwrap();
    writeln!(out, "    mov -24(%rbp), %rsi            # string (payload)").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfu_empty:").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # drop vec").unwrap();
    writeln!(out, "    call ferra_drop_vec").unwrap();
    writeln!(out, "    mov -24(%rbp), %rdi            # slots").unwrap();
    writeln!(out, "    xor %esi, %esi                 # len = 0").unwrap();
    writeln!(out, "    call ferra_string_from_bytes").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # string (payload)").unwrap();
    writeln!(out, "    xor %edi, %edi                 # tag = 0 (Ok)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    writeln!(out, ".Lfu_invalid:").unwrap();
    writeln!(out, "    mov -32(%rbp), %rdi            # ferra_free(packed)").unwrap();
    writeln!(out, "    call ferra_free").unwrap();
    writeln!(out, "    mov -8(%rbp), %rdi             # drop vec").unwrap();
    writeln!(out, "    call ferra_drop_vec").unwrap();
    writeln!(out, "    lea .Lferra_net_utf8_err(%rip), %rdi").unwrap();
    writeln!(out, "    call ferra_string_from").unwrap();
    writeln!(out, "    mov %rax, %rsi                 # Err payload").unwrap();
    writeln!(out, "    mov $1, %rdi                   # tag = 1 (Err)").unwrap();
    writeln!(out, "    call ferra_enum_new").unwrap();
    writeln!(out, "    leave").unwrap();
    writeln!(out, "    ret").unwrap();
    if freestanding {
    writeln!(out, "ferra_panic_halt:").unwrap();
    writeln!(out, "    mov %rdi, __ferra_panic_info(%rip)").unwrap();
    writeln!(out, "    mov %rsi, __ferra_panic_info+8(%rip)").unwrap();
    writeln!(out, "    # file/line/col stay zero (the .data slot starts zeroed)").unwrap();
    writeln!(out, ".Lferra_halt:").unwrap();
    writeln!(out, "    hlt").unwrap();
    writeln!(out, "    jmp .Lferra_halt").unwrap();
    writeln!(out, "ferra_boot_info:").unwrap();
    writeln!(out, "    mov __ferra_boot_info(%rip), %rax").unwrap();
    writeln!(out, "    ret").unwrap();
    }
}

// (String lengths for PrintLit are resolved through
// IrProgram::str_len.)

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::lower;
    use crate::parser;

    fn asm_for(src: &str) -> String {
        let prog = parser::parse(src).unwrap();
        let ir = lower(&prog).unwrap();
        emit(&ir)
    }

    #[test]
    fn const_fn_emits_start_and_return() {
        let asm = asm_for("fn main() -> i32 { 42 }");
        assert!(asm.contains("_start:"), "{asm}");
        assert!(asm.contains("call main"), "{asm}");
        assert!(asm.contains("main:"), "{asm}");
        assert!(asm.contains("mov $42, %rax"), "{asm}");
        assert!(asm.contains("leave"), "{asm}");
        assert!(asm.contains("ret"), "{asm}");
        // exit syscall in _start
        assert!(asm.contains("mov $231, %rax"), "{asm}");
    }

    #[test]
    fn string_literals_go_to_rodata_with_length_prefix() {
        let asm = asm_for("fn main() { println!(\"hi\"); }");
        assert!(asm.contains(".section .rodata"), "{asm}");
        assert!(asm.contains(".quad 2"), "{asm}"); // "hi" is 2 bytes
        assert!(asm.contains(".byte 104, 105"), "{asm}"); // 'h', 'i'
        assert!(asm.contains("ferra_write_str"), "{asm}");
    }

    #[test]
    fn runtime_helpers_are_emitted() {
        let asm = asm_for("fn main() { println!(\"{}\", 1); }");
        for helper in ["ferra_alloc:", "ferra_free:", "ferra_realloc:", "ferra_write_i64:", "ferra_write_bool:", "ferra_write_str:", "ferra_str_eq:", "ferra_str_cmp:", "ferra_str_lower:", "ferra_str_upper:", "ferra_char_lower:", "ferra_char_upper:", "ferra_panic_divzero:", "ferra_string_from:", "ferra_box_new:", "ferra_drop_string:", "ferra_drop_box:", "ferra_panic_index:", "ferra_panic_oom:", "ferra_vec_new:", "ferra_vec_push:", "ferra_slice_new:", "ferra_slice_of_array:", "ferra_drop_vec:", "ferra_drop_slice:", "ferra_enum_new:", "ferra_drop_vec_string:", "ferra_string_from_cstr:", "ferra_args:", "ferra_read_to_string:", "ferra_read_bytes:", "ferra_read_up_to:", "ferra_unix_now:", "ferra_string_from_bytes:", "ferra_str_concat:", "ferra_str_slice:", "ferra_str_capacity:", "ferra_string_with_capacity:", "ferra_str_reserve:", "ferra_str_append:", "ferra_str_append_byte:", "ferra_str_slice_checked:", "ferra_vec_pop:", "ferra_vec_insert:", "ferra_vec_remove:", "ferra_vec_swap_remove:", "ferra_vec_truncate:", "ferra_vec_reserve:", "ferra_string_from_char:", "ferra_int_to_string:", "ferra_bool_to_string:", "ferra_str_contains:", "ferra_str_find:", "ferra_path_to_cstr:", "ferra_write_to_string:", "ferra_write_bytes:", "ferra_append_to_string:", "ferra_append_bytes:", "ferra_clock_nanos:", "ferra_set_executable:", "ferra_create_dir_all:", "ferra_read_dir:", "ferra_current_dir:", "ferra_remove_file:", "ferra_remove_dir:", "ferra_read_stdin_line:", "ferra_read_stdin_bytes:", "ferra_io_read_fd:", "ferra_io_write_fd:", "ferra_io_close_fd:", "ferra_io_open:", "ferra_process_spawn:", "ferra_process_wait:", "ferra_process_id:", "ferra_process_exit:", "ferra_process_run_capture:", "ferra_net_parse_addr:", "ferra_net_parse_addr6:", "ferra_net_sockaddr:", "ferra_net_sockaddr6:", "ferra_net_put_u32:", "ferra_net_put_ipv6:", "ferra_net_box_new:", "ferra_net_tcp_bind:", "ferra_net_udp_bind:", "ferra_net_tcp_accept:", "ferra_net_tcp_connect:", "ferra_net_tcp_read:", "ferra_net_tcp_write_all:", "ferra_net_tcp_write_str:", "ferra_net_udp_send_to:", "ferra_net_udp_recv_from:", "ferra_net_close:", "ferra_net_shutdown:", "ferra_net_clone:", "ferra_net_set_read_timeout:", "ferra_net_set_write_timeout:", "ferra_net_set_nonblocking:", "ferra_net_local_addr:", "ferra_utf8_validate:", "ferra_string_from_utf8:"] {
            assert!(asm.contains(helper), "missing {helper}\n{asm}");
        }
        // `_start` saves argc/argv for `ferra_args`.
        assert!(asm.contains("ferra_argc(%rip)"), "{asm}");
        assert!(asm.contains("ferra_argv(%rip)"), "{asm}");
    }

    #[test]
    fn floats_emit_sse() {
        // v1.1: f64 arithmetic/comparisons/casts emit SSE; negation
        // flips the sign bit (so `-0.0` is -0.0).
        let asm = asm_for(
            "fn main() { let x = 1.5 + 2.5; let y = x as i32; let z = 3 as f64; let w = -x; let b = x > 2.0; let f = 0.1f64 as f32; println!(\"{}\", x); }",
        );
        for frag in [
            "movsd",
            "addsd",
            "ucomisd",
            "cvtsi2sdq",
            "cvttsd2si",
            "cvtsd2ss",
            "cvtss2sd",
            "xorpd",
            "movabs $0x3ff8000000000000",
            "call __ferra_f64_to_string",
        ] {
            assert!(asm.contains(frag), "missing {frag}\n{asm}");
        }
    }

    #[test]
    fn phase7_enum_and_stdlib_emit_runtime_calls() {
        let asm = asm_for(
            r#"
fn run() -> Result<(), String> {
    let args = std::env::args();
    let content = std::fs::read_to_string(&args[1])?;
    let c = content[0];
    println!("{}", c);
    let r: Result<i32, String> = Ok(1);
    match r {
        Ok(v) => println!("{}", v),
        Err(e) => println!("error: {}", e),
    }
    let o: Option<i32> = Some(1);
    match o {
        Some(v) => println!("{}", v),
        None => println!("none"),
    }
    return Ok(());
}
fn main() {
    match run() {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
}
"#,
        );
        assert!(asm.contains("call ferra_enum_new"), "{asm}");
        assert!(asm.contains("call ferra_args"), "{asm}");
        assert!(asm.contains("call ferra_read_to_string"), "{asm}");
        assert!(asm.contains("call ferra_drop_vec_string"), "{asm}");
        assert!(asm.contains("movzbq"), "{asm}"); // StrIndex byte load
        // The `Err` payload literals are emitted as `.byte` lists,
        // so assert on their labels, not the text.
        assert!(asm.contains(".Lferra_open_err:"), "{asm}");
        assert!(asm.contains(".Lferra_read_err:"), "{asm}");
    }

    #[test]
    fn fs_dirs_emit_runtime_calls() {
        // v2.0 port (P0): the three new std functions emit their
        // runtime calls and their `Err` payload labels in `--emit-asm`.
        // v3.4 adds `remove_file` / `remove_dir` the same way.
        let asm = asm_for(
            r#"
fn main() {
    match std::fs::create_dir_all("/tmp/x") {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
    match std::fs::read_dir("/tmp") {
        Ok(names) => println!("{}", names.len()),
        Err(e) => println!("error: {}", e),
    }
    match std::env::current_dir() {
        Ok(d) => println!("{}", d),
        Err(e) => println!("error: {}", e),
    }
    match std::fs::remove_file("/tmp/x/f") {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
    match std::fs::remove_dir("/tmp/x") {
        Ok(()) => {},
        Err(e) => println!("error: {}", e),
    }
}
"#,
        );
        assert!(asm.contains("call ferra_create_dir_all"), "{asm}");
        assert!(asm.contains("call ferra_read_dir"), "{asm}");
        assert!(asm.contains("call ferra_current_dir"), "{asm}");
        assert!(asm.contains("call ferra_remove_file"), "{asm}");
        assert!(asm.contains("call ferra_remove_dir"), "{asm}");
        assert!(asm.contains(".Lferra_mkdir_err:"), "{asm}");
        assert!(asm.contains(".Lferra_readdir_err:"), "{asm}");
        assert!(asm.contains(".Lferra_getcwd_err:"), "{asm}");
        assert!(asm.contains(".Lferra_notfound_err:"), "{asm}");
        assert!(asm.contains(".Lferra_remove_err:"), "{asm}");
        assert!(asm.contains(".Lferra_rmdir_err:"), "{asm}");
    }

    #[test]
    fn stdin_emit_runtime_calls() {
        // LSP port (P0): the two new stdin std functions emit
        // their runtime calls and their `Err` payload labels in
        // `--emit-asm`.
        let asm = asm_for(
            r#"
fn main() {
    match std::io::read_stdin_line() {
        Ok(l) => println!("{}", l),
        Err(e) => println!("{}", e),
    }
    match std::io::read_stdin_bytes(4) {
        Ok(s) => println!("{}", s),
        Err(e) => println!("{}", e),
    }
}
"#,
        );
        assert!(asm.contains("call ferra_read_stdin_line"), "{asm}");
        assert!(asm.contains("call ferra_read_stdin_bytes"), "{asm}");
        assert!(asm.contains(".Lferra_stdin_eof:"), "{asm}");
        assert!(asm.contains(".Lferra_stdin_read_err:"), "{asm}");
        assert!(asm.contains(".Lferra_stdin_size_err:"), "{asm}");
    }

    #[test]
    fn heap_ops_emit_alloc_calls() {
        let asm = asm_for(
            "fn main() { let s = String::from(\"hi\"); let b = Box::new(1); let a = [1, 2]; println!(\"{}\", a[0]); }",
        );
        assert!(asm.contains("call ferra_string_from"), "{asm}");
        assert!(asm.contains("call ferra_box_new"), "{asm}");
        assert!(asm.contains("call ferra_alloc"), "{asm}");
        assert!(asm.contains("call ferra_free"), "{asm}");
        assert!(asm.contains("ferra_panic_index"), "{asm}");
        assert!(asm.contains("call ferra_drop_string"), "{asm}");
        assert!(asm.contains("call ferra_drop_box"), "{asm}");
    }

    #[test]
    fn vec_and_slice_ops_emit_runtime_calls() {
        let asm = asm_for(
            "fn main() { let mut v = Vec::new(); v.push(1); let w = vec![1, 2]; let s = &v; let t = &v[0..1]; let a = [1, 2]; let u = &a; println!(\"{}\", v.len()); println!(\"{}\", s[0]); println!(\"{}\", t.len()); println!(\"{}\", u[1]); }",
        );
        assert!(asm.contains("call ferra_vec_new"), "{asm}");
        assert!(asm.contains("call ferra_vec_push"), "{asm}");
        assert!(asm.contains("call ferra_slice_new"), "{asm}");
        assert!(asm.contains("call ferra_slice_of_array"), "{asm}");
        assert!(asm.contains("call ferra_realloc"), "{asm}");
        assert!(asm.contains("call ferra_drop_vec"), "{asm}");
        assert!(asm.contains("call ferra_drop_slice"), "{asm}");
        assert!(asm.contains("ferra_panic_index"), "{asm}");
    }

    #[test]
    fn seven_plus_args_use_the_stack() {
        let asm = asm_for(
            "fn f(a: i32, b: i32, c: i32, d: i32, e: i32, g: i32, h: i32) -> i32 { a + b + c + d + e + g + h }
             fn main() { println!(\"{}\", f(1, 2, 3, 4, 5, 6, 7)); }",
        );
        // 7th argument is pushed, and the callee reads it at 16(%rbp).
        assert!(asm.contains("push %rax"), "{asm}");
        assert!(asm.contains("16(%rbp), %rax"), "{asm}");
    }
}
