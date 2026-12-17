# Ferra Allocator v2 — Free Lists + Quarantine (Memory Churn)

> Implemented 2026-12-16 (FerBrowser memory-churn batch).
> All documentation in English (project convention).
> Supersedes the reuse policy of `docs/design/RAM-OPT.md`;
> the header convention from that design is unchanged.

## Problem

The v1 allocator never reuses small blocks: requests with
`size + 8 <= 4088` bump-allocate inside 4 KiB arena pages and
`ferra_free` is a no-op for them, so peak RSS is the total
ever allocated, not the live set. Measured 2026-12-16 with
Ferra 4.10.1 on the dev VM (offline Wikipedia fixture,
421,856-byte HTML, `render-demo` 1280x800): parse-only peak
62.5 MiB, parse+cascade 190.6 MiB, parse+cascade+layout+paint
756.0 MiB. A live Wikipedia load (TLS handshakes, external
CSS/images) peaked around 3 GB in Stage 4 measurement. On
FerOS the shell panics on about the sixth navigation under
the 56 MiB heap cap.

Immediate reuse is not safe today: codegen drops some
moved values at scope exit (a returned `Vec` can be freed by
its producer), which the never-reuse allocator hid. FerOS
measured this directly — immediate reuse corrupts live
results (SHA-256 test vector fails), and
`tools/patch-alloc.py` in the FerOS repo works around it
with size-class free lists behind a 262,144-entry
quarantine ring. Fixing the drop semantics is the real
long-term fix and is explicitly out of scope here; the
quarantine is the load-bearing safety margin until then.

## Design

One allocator design in every emitter (direct ELF x86-64
`src/elf.rs` incl. Windows/macOS/FerOS targets, asm x86-64
hosted + freestanding `src/codegen.rs`, ARM64 macOS
`src/arm64_emit.rs`, Ferra-written compiler
`ferra-src-clean/codegen_runtime.fer`):

- Header unchanged: block total at `[ptr - 8]`, payload
  returned. Minimum block total 16, totals 8-aligned.
  Bit 63 of the header is the freed mark (set while a block
  sits in quarantine or on a free list); double-free of a
  small block is detected and ignored.
- Small blocks (total <= 4096): exact size-class free
  lists, class = total / 8 (classes 2..512). Coarser
  classes fragmented badly under varying string-concat
  sizes (measured churn peak: log2 classes 363 MiB, four
  subclasses per octave 282 MiB, exact classes 25 MiB), so
  exact fit is load-bearing. Above 4096 (freestanding /
  FerOS only; hosted large blocks mmap) classes are four
  subclasses per octave up to 640 bucket heads total.
  Allocation scans its class then larger classes, first-fit
  with a 64-node scan cap per class; a found block is split
  when the remainder is >= 32 bytes (the remainder was
  never live, so it goes straight to its free list),
  otherwise handed out whole with its real total in the
  header.
- Bump source: 256 KiB chunks (was 4 KiB pages) via
  mmap/VirtualAlloc on hosted targets, the heap region on
  freestanding/FerOS. A chunk tail of >= 32 bytes left over
  at refill is put on its free list instead of wasted.
- `ferra_free` of a small block appends it to a FIFO
  quarantine ring (262,144 entries, 2 MiB; lazily mmap'd on
  hosted targets, BSS on freestanding). The ring is external
  storage on purpose: an intrusive link would overwrite the
  freed payload, which use-after-drop reads and double-drops
  still observe (measured: Vec<String> churn segfaults).
  Blocks leave quarantine for the
  free lists only when the queue exceeds 262,144 entries
  or a byte cap (24 MiB hosted, 8 MiB freestanding/FerOS),
  whichever comes first. The count cap preserves the
  FerOS-proven delay window for small blocks; the byte cap
  bounds the quarantine's contribution to peak RSS and is
  what lets the FerOS shell recycle within its 56 MiB heap
  (the old ring held 262,144 blocks regardless of bytes).
- Large blocks (total > 4096, hosted): page-rounded mmap
  as before, munmap on free. The old exactly-4096 freelist
  is subsumed by exact class 512.
- `ferra_realloc`: if the new total fits the old block,
  return it in place; otherwise allocate-copy-free (the
  old block enters quarantine).
- Thread safety: alloc/free/realloc-internal paths run
  under the existing allocator lock. The old lock-free
  arena fast path in `ferra_free` is gone — quarantine and
  free lists are shared state.

- Windows/macOS/FerOS/ARM64 paths mirror the same design
  (VirtualAlloc chunks on Windows, `_mmap` on macOS);
  Windows and macOS are structural-tested only on this
  host, not execution-tested.

Allocator state (zero-initialised): `ferra_argc`,
`ferra_argv`, `ferra_buckets` (640 quads = 5120 bytes),
`ferra_arena_cur`, `ferra_arena_end`, `ferra_alloc_lock`,
`ferra_q_ring`, `ferra_q_head`, `ferra_q_tail`,
`ferra_q_count`, `ferra_q_bytes` — a 5200-byte writable
tail (`MAC_DATA_QUADS_BYTES` / `MAC64_DATA_QUADS_BYTES`
updated to match; the Intel Mach-O `__DATA` segment is
now two pages). Freestanding `.data` carries the same
state at fixed offsets with the 2 MiB ring buffer as the
first BSS object, before the stack reservation.

## FerOS interaction

- Freestanding programs now carry this allocator, so FerOS
`tools/patch-alloc.py` no longer replaces the allocator
when it sees `ferra_buckets`; it only applies heap sizing
(and quarantine-ring resizing when a non-default ring is
requested, e.g. sshd: count cap, wrap mask and BSS ring
buffer move together). The old replacement path stays for
programs built with an older compiler.

## Known limits

- Quarantine is a workaround, not a fix: a use-after-drop
  whose window exceeds the quarantine caps can still
  corrupt. The caps match the only measured-safe window
  (FerOS, 262,144 entries).
- Free-list blocks and bump chunks are retained for the
  life of the process (no return of chunk pages to the
  OS), so peak RSS is live + quarantine + retained free
  blocks, bounded by the high-water live set plus caps,
  not by total churn.
- No per-thread caches; allocation is lock-serialised as
  before.
- Large-block double-free is still undetected (munmap
  path), as before.

## Measured (2026-12-16, dev VM, shared host)

Peak RSS via `resource.getrusage(RUSAGE_CHILDREN).ru_maxrss`,
same method before (Ferra 4.10.1 release binary) and after:

- Offline Wikipedia fixture (421,856-byte HTML,
  `render-demo` 1280x800): **756.0 MiB -> 169.2 MiB**
  (4.5x lower). Output PNG byte-identical (93,166 bytes,
  MD5 d55521df74ffc93caba4945b0ea7332f); same element/box/
  text-run counts.
- Live Wikipedia (`fetch-demo`
  https://en.wikipedia.org/wiki/Web_browser, 2 stylesheets,
  13 images): **302.7 MiB** peak after, 159,239-byte PNG
  (same PNG size as the Stage 4 run). The Stage 4 baseline
  was ~3 GB; it was not re-run in this batch because the
  shared VM had ~1.2 GiB available with four workers
  active, so the live before/after is prior-measurement vs
  same-method-after, while the fixture pair above is
  same-method both sides.
- Churn microbenchmarks (direct ELF): combined Vec+String
  churn peak ~2,094 MiB before -> 26.6 MiB after;
  Vec-only 20.5 MiB, String-only 26.0 MiB, same-size small
  blocks 17.9 MiB, all outputs correct.
- Exact-class evidence: log2 classes 363.4 MiB and
  four-subclasses-per-octave 281.5 MiB on string-concat
  churn vs 25.2 MiB exact (see Design).
- `cargo test` (debug, `-j1`): bin suite **565/565 pass**
  (incl. allocator thread tests, ARM64/Mach-O structural
  tests). `tests/http_e2e` 8/9: `fmt_check_new_files`
  fails on `packages/crypto/src/lib.fer`, committed at
  3ee2f15 and untouched by this change (pre-existing).
- fib = 55 (direct and `--emit-asm`), wc = `4 13 75`,
  threads_spawn = 5050, threads_mutex = 4000.
- Bootstrap: stage1 (Rust compiler) -> stage2 -> stage3,
  stage2 == stage3 byte-identical (`cmp`), 6,744,040
  bytes, SHA-256
  ab506fe9130dc654448eba001c035c261b515c20a993aff59e06e163e5b76299.
  fib built by stage2/stage3 byte-identical, prints 55;
  wc built by stage2 prints `4 13 75`.
- FerOS shell QEMU gate: see FerBrowser PLAN.md Stage 6
  update (navigation count + screenshot recorded there).
