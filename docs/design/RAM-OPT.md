# Ferra RAM Optimisation — Slab/Arena Allocator

> Implemented 2026-12-09 on Luna's server (Rust 1.100.1). All
> documentation in English (project convention). This step closes
> the RSS open item in `ferra-src/STAGE1.md` (B0 follow-up B) and
> the freelist-mirror open item (B0 follow-up A).

## Problem

Compiling large files with the Ferra-written compiler peaked at
~2.05 GB RSS. The live data really is ~500k small strings held
simultaneously (parsed ASTs, type tables, per-occurrence token
texts), but each one sat in its own 4 KiB `mmap` page: 500k ×
4 KiB ≈ 2 GB. The B9 freelist removed the `mmap`/`munmap`
syscall churn (stage-2 test-driver `check` 35.5 s → 10.6 s) but
not the resident set — a freed page is reused, a live page is
still a whole page per string.

## Design

A bump (slab/arena) allocator in front of the existing
page-rounded `mmap` allocator, in both emitters
(`src/elf.rs` and `ferra-src/codegen_runtime.fer` /
`ferra-src-clean/codegen_runtime.fer`, same semantics):

- Requests with `size + 8 <= 4088` are packed several-per-page
  into a bump arena: one 4 KiB page holds many small strings.
  Two writable quads in the `.rodata` tail track it —
  `ferra_arena_cur` (bump pointer into the current page) and
  `ferra_arena_end` (end of the current page), next to
  `ferra_argc` / `ferra_argv` and the B9 `ferra_freelist` /
  `ferra_freecount`. The tail grows from 32 to 48 bytes.
- Each arena block stores `size + 8` at `[ptr - 8]`. That keeps
  the existing `[ptr - 8]` header convention working
  unchanged: `ferra_realloc` still reads the usable size as
  `stored - 8`, and the value is always `< 4096`, which is how
  `ferra_free` tells an arena block from a mapped region
  (mapped sizes are page-rounded, always `>= 4096`).
- `ferra_free` is a no-op for arena blocks (stored size
  `< 4096` → return). The compiler is short-lived, so arena
  pages leak until exit — the peak RSS is the total ever
  allocated into the arena, not just the live set.
- When the current page is full, `ferra_alloc` mmaps one fresh
  4 KiB page (`arena_refill`), sets `cur = base + 8` and
  `end = base + 4096`, and retries. Blocks start 8 bytes past
  the page base.
- Larger requests use the B9 freelist / `mmap` path unchanged
  (single-page blocks cached, capped at 4096 blocks = 16 MiB
  retained; larger regions still `munmap`). The Rust emitter
  gains the freelist too (STAGE1.md B0 follow-up A), so
  stage-1 binaries get the same allocator as stage-2 binaries.
- The arena is guarded by the allocator lock (`ferra_alloc_lock`,
  2026-12-10 — see docs/design/NET.md §7 Q16), like the freelist it shares
  the lock with. The lock is a 3-state futex lock on Linux in
  both compilers (Rust: `src/elf.rs`; Ferra:
  `ferra-src-clean/codegen_runtime.fer`, ported 2026-12-10);
  `ferra_free` skips the lock for arena blocks (stored size
  < 4096). The `.rodata` tail is 56 bytes (argc/argv +
  freelist/freecount + arena cur/end + lock).
- Parser interning of per-occurrence token texts (the other
  half of the documented design) was **not** needed: the arena
  alone clears the goal with 5× margin, so it was not done.

Layout of one arena page (4096 bytes):

```text
base+0     [unused: 8 bytes — the mmap size quad is never read]
base+8     block 1 header: size+8 | block 1 payload (size bytes, 8-aligned)
...        block 2, block 3, ...
base+4096  end (ferra_arena_end)
```

## Files changed

- `src/elf.rs` — `build_rodata` (4 new quads, tail 16 → 48
  bytes), `emit_alloc` (arena + freelist + mmap), `emit_free`
  (arena no-op + freelist + munmap). `emit_realloc` unchanged
  (its `stored - 8` copy-size math is already correct for
  arena blocks).
- `ferra-src/codegen_runtime.fer` and
  `ferra-src-clean/codegen_runtime.fer` — `runtime_alloc`
  (arena + refill + freelist + mmap), `runtime_free` (arena
  no-op check), same semantics as the Rust emitter. The two
  files' allocator regions are identical.
- `ferra-src/codegen_codegen.fer` and
  `ferra-src-clean/codegen_codegen.fer` — `codegen_build_rodata`
  (arena quads, tail 32 → 48 bytes). Identical section in both.

Allocator lock (2026-12-10, docs/design/NET.md §7 Q16): `src/elf.rs`
(`emit_alloc_lock_acquire` / `emit_alloc_lock_release`,
`ferra_alloc_lock` quad, tail 48 → 56 bytes) and the Ferra
port in `ferra-src-clean/` only (`codegen_runtime.fer`:
`runtime_alloc_lock_acquire` / `runtime_alloc_lock_release`;
`codegen_x86.fer`: new `x86_xchg_rip` helper;
`codegen_codegen.fer`: `ferra_alloc_lock` quad, tail 48 →
56 bytes). `ferra-src/` was not touched (read-only).
Re-bootstrap: port-stage2 vs port-stage3 byte-identical
(3,518,839 bytes); repro `tests/threads_alloc.fer` 10/10
under port-stage3 (0/10 under the pre-fix port-stage2);
alloc-loop cost +15% on the Ferra side (22.31 → 25.64 ms
median), fib30 unchanged (11.59 → 11.64 ms), test-driver
`check` 5.8–6.0 s / 405 MB RSS unchanged.

No other files changed. `Cargo.toml` untouched (no crates).

## Measured numbers (this run)

Baseline ("before") is the Wave 4 measurement in
`ferra-src-clean/CLEAN_BOOTSTRAP.md` (test driver, 1091 items):
test-driver `check` 2055 MB RSS under clean-stage1 and
clean-stage2. The stale stage-2 on disk could not run the
current 1162-item driver at all (`unknown macro eprintln!`);
it peaked at 2305 MB RSS before failing.

| Measurement | Before | After |
|---|---|---|
| clean-stage2 `check ferra-src-clean/test_driver.fer` (1162 items) | 2055 MB, ~13 s | **213 MB, 3.29 s** (final re-run 3.45 s / 213 MB) |
| clean-stage3 `check` same file | 2055 MB | **213 MB, 3.32 s** |
| clean-stage1 `check` same file | 2055 MB, 46.02 s | **213 MB, 3.32 s** |
| clean-stage1 builds clean-stage2 | 116.92 s, 2278 MB | **13.22 s, 489 MB** |
| clean-stage2 builds clean-stage3 | 24.09 s, 2278 MB | **13.16 s, 489 MB** |
| stage-1 `check` (strace) | 1,101,619 mmap + 1,100,318 munmap (B9, load+expand+typecheck) | **45,940 mmap + 3,160 munmap** |
| incremental stage-2 `check ferra-src/test_driver.fer` (1091 items) | 2041 MB, 35.67 s (B9) | **152 MB, 2.58 s** |
| 100k held small strings (`/tmp/arenatest.fer`, any builder) | ~400 MB (one page each) | **15 MB** |
| 20k string/Vec/Box churn (`/tmp/churn.fer`) | ~80,000 mmap/munmap pairs (B9) | **941 mmap, 0 munmap, 11 MB** |

RSS is stable at 213 MB across repeated runs (stage-1, stage-2,
stage-3, final re-run). The 213 MB is almost all arena pages:
45,940 pages × 4 KiB ≈ 184 MB — live strings plus every
transient string ever allocated (the arena never frees).

## Verification (this run)

- `cargo test`: **212 passed, 0 failed**.
- Bootstrap (clean lineage, per the `bootstrap` skill):
  clean-stage1 2,081,701 bytes (`ferra 1.2.0`), clean-stage2 =
  clean-stage3 = 2,081,489 bytes, `cmp` exit 0; fib built by
  stage-2 and stage-3 both **55** and byte-identical;
  wc **4 13 75**; test driver built by stage-2 runs **56/56**.
- Bootstrap (incremental lineage): stage1 1,839,793 bytes,
  stage2 = stage3 = 1,829,226 bytes, `cmp` exit 0; fib 55
  byte-identical; wc 4 13 75; test driver 54/56 — the same 2
  `--dump-ir` oracle failures as the stale stage-2 (pre-existing,
  HashMap djb2 vs FNV-1a; see below).
- Traits under stage-2: `21, (3, 4), 42, (6, 8), 42, (2, 4),
  HELLO, 2, 10`. Floats under stage-2: correct (same output as
  the Rust compiler).
- Threads / channels (Rust compiler only — the Ferra-written
  compiler does not support v1.2/v1.3 yet): spawn **5050**,
  mutex **4000**, parallel 5050, detach ok; channels basic 15,
  bounded 6, close 10/20/30/done/none, mpsc **1000** (4×250),
  nested 42, pipeline **110**, strings hello/ferra, vec 3/6.
- `check_clean_codegen_outputs.sh`: **16 matched, 0 mismatched**
  (empty-`PATH`, Rust-built vs Ferra-built binaries).
- `check_clean_driver_outputs.sh`: **19 matched, 3 mismatched**
  — all 3 pre-existing, none caused by this step (see below).
- `ferra-src/check_driver_outputs.sh`: **13 matched, 9 mismatched**
  — all 9 pre-existing, byte-identical results with the stale
  stage-1/stage-2 (see below).

## Pre-existing mismatches (not caused by this step)

Verified by running the same checks against the stale stage
binaries backed up before the rebuild (`/tmp/stale-stages/`):

1. `s1-version` (both harnesses): the Rust compiler reports
   `ferra 1.3.0`, the Ferra drivers report `ferra 1.2.0`
   (`driver.fer` was never bumped for v1.3). The stale stage-1
   reported `ferra 1.0.0`, so this check failed before too.
   Fixing it is a version-bump task, out of scope here.
2. `s1-dump-ir` hello/fib (clean harness): the Ferra lowerer
   builds float literals via runtime int→float conversion
   chains, the Rust lowerer constant-folds them to
   `f64(0x...)`. Documented v1.1-port difference
   (`docs/self-hosting/PORT-V1.1.md`); the stale stage-1 differs even more (no
   `__ferra_f64_to_string` prelude at all).
3. `s1-check-ok` ×3, `s1-dump-ast` ×2, `s1-test-driver`
   (incremental harness only): the old `ferra-src/` lineage's
   Ferra compiler is v1.0-era — no float prelude (item counts
   differ by 1: "parsed 1 items" vs "parsed 2 items"), a
   minimal `--dump-ast` printer (4 quoted strings vs 306),
   and the same 54/56 driver result. Identical with the stale
   binaries; the incremental lineage's stage-1 vs Rust CLI
   parity drifted as the Rust compiler moved to v1.3 while the
   old lineage stayed v1.0-era.
4. The incremental test driver's 2 `--dump-ir` oracle failures
   (hello/fib) are the documented HashMap djb2 vs FNV-1a
   difference (`CLEAN_BOOTSTRAP.md` open item 2); the stale
   stage-2 fails the same 2 cases.

## Notes

- One transient reading during validation: the first run of the
  100k-string test program reported 263 MB max RSS; the same
  binary then measured 15 MB in 8 consecutive runs (and 15 MB
  when built by stage-1 and stage-2 as well). Cause unknown,
  not reproduced; the gate numbers above (213 MB) were
  reproduced across many runs.
- Stage binaries now report `ferra 1.2.0` (were `ferra 1.0.0`);
  the Rust compiler reports `ferra 1.3.0` (see mismatch 1).
- Nothing was pushed to GitHub. Local commit only.
