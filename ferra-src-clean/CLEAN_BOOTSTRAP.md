# Ferra Clean Rebuild — Bootstrap Summary (B9–B10, Wave 4)

> Verified 2026-12-09 on Luna's server (Rust 1.100.1, `PATH` includes
> `$HOME/.cargo/bin`). All documentation in English (project convention).
> This file summarises the clean re-bootstrap: `clean-stage1` (built by
> the Rust compiler in Wave 3) → `clean-stage2` (built by clean-stage1)
> → `clean-stage3` (built by clean-stage2). All three stage binaries are
> **kept** in `ferra-src-clean/` — the Wave 4 task explicitly overrides
> the `REBUILD.md` note that stage-3 should be removed after the check,
> so Luna can re-verify all three independently.

## Stage binaries

| Binary | Built by | Wall time | Max RSS | Size (bytes) | `--version` |
|---|---|---|---|---|---|
| `clean-stage1` | Rust compiler (`cargo run -q -- build ferra-src-clean/main.fer`) | 1.1 s (Wave 3) | — | 1,823,710 | `ferra 1.0.0` |
| `clean-stage2` | `clean-stage1` | **116.92 s** | 2278 MB | 1,823,882 | `ferra 1.0.0` |
| `clean-stage3` | `clean-stage2` | **24.09 s** | 2278 MB | 1,823,882 | `ferra 1.0.0` |

Notes:

- `clean-stage1` is byte-identical to the incremental `ferra-src/stage1-ferra`
  (1,823,710 bytes, `cmp` exit 0, Wave 3).
- `clean-stage2` is byte-identical to the incremental `ferra-src/stage2-ferra`
  (1,823,882 bytes, `cmp` exit 0, Wave 4 — bonus check, not required).
- The stage-2 build is slow (116.92 s) because clean-stage1 was built by the
  Rust compiler, which has no freelist allocator (`STAGE1.md` B0 follow-up A);
  the stage-3 build is 4.9× faster (24.09 s) because clean-stage2 has the
  Ferra-side freelist. Both are within budget.
- `ferra-src/`, `src/*.rs`, and `ferra-logo-final.png` were not touched.
  Nothing was pushed to GitHub.

## Byte-identity (core gate — all pass)

| Comparison | Sizes | `cmp` exit code | Result |
|---|---|---|---|
| fib built by clean-stage1 vs fib built by clean-stage2 | 3712 vs 3712 bytes | 0 | **identical** |
| fib built by clean-stage2 vs fib built by clean-stage3 | 3712 vs 3712 bytes | 0 | **identical** |
| `clean-stage2` binary vs `clean-stage3` binary | 1,823,882 vs 1,823,882 bytes | 0 | **identical** |

No differing byte was found in any comparison, so there is no first-differing
offset to report. (clean-stage1 vs clean-stage2 are NOT expected to be
identical — different builders, Rust vs Ferra codegen — and they differ by
172 bytes: 1,823,710 vs 1,823,882. The same 172-byte difference holds for
the incremental pair on disk (`ferra-src/stage1-ferra` 1,823,710 vs
`ferra-src/stage2-ferra` 1,823,882); the "15 bytes" figure in `STAGE1.md`
/ `REBUILD.md` §1.3 does not match the binaries on disk. Only stage-2 vs
stage-3 is required to be identical.)

## Fixtures (built and run with clean-stage2)

| Fixture | Output | Expected |
|---|---|---|
| `examples/hello.fer` | `hello, ferra` | `hello, ferra` |
| `tests/fib.fer` | `55` | `55` |
| `tests/fizzbuzz.fer` | 100 lines, `1 2 Fizz … Fizz Buzz` | 100 lines |
| `examples/wc.fer -- examples/wc_input.txt` | `4 13 75` | `4 13 75` (matches system `wc`) |

Fixture binaries built by clean-stage2 are 3521–5481 bytes (hello 3521,
fib 3712, fizzbuzz 4236, wc 5481) — non-empty, so the B9 `write_bytes`
fix is in effect. The stage-3-built fib also prints `55`.

## Test drivers (built by clean-stage2, run from the repo root)

| Driver | Result | Expected |
|---|---|---|
| `test_lexer.fer` | **13 passed, 0 failed** | 13/13 |
| `test_parser.fer` | **32 passed, 0 failed** | 32/32 |
| `test_loader_expand.fer` | **43 passed, 0 failed** | 43/43 |
| `test_typecheck.fer` | **60 passed, 0 failed** | 60/60 |
| `test_borrowck.fer` | **50 passed, 0 failed** | 50/50 |
| `test_ir.fer` | **20 passed, 1 documented difference, 0 failed** | 20 + 1 diff |
| `test_codegen_smoke.fer` | **4 passed, 0 failed** | 4/4 |
| `test_codegen.fer` | **19 passed, 1 documented difference, 0 failed** | 19 + 1 diff |
| `test_driver.fer` | **56 passed, 0 failed** | 56/56 |

Build times under clean-stage2 ranged from 0.17 s (`test_codegen_smoke`)
to 20.02 s (`test_driver`, 2308 MB max RSS). The documented difference in
`test_ir` / `test_codegen` is the same one as in the incremental lineage:
HashMap `djb2` (Ferra lowerer) vs FNV-1a (Rust lowerer) — see `REBUILD.md`
§5.4. It is by design and does not affect the stage-2/stage-3 gate.

Full test-driver check under clean-stage2:

- `clean-stage2 check ferra-src-clean/test_driver.fer` →
  `ok: parsed 1091 items, typechecked ok, borrowchecked ok`,
  **13.04 s wall, 2055 MB max RSS** — gate (< 5 min wall, < 4 GB RSS)
  passes with wide margin. (For comparison: 46.02 s / 2055 MB under
  clean-stage1 in Wave 3; ~35.7 s / 2041 MB under incremental stage-2.)

## Shell harnesses

- `check_clean_driver_outputs.sh` → **22 matched, 0 mismatched**
  (includes §6: test_driver built by clean-stage1 runs 56/56).
  Note: this harness is hard-coded to `clean-stage1` (see its header);
  the clean-stage2 driver verification above is the separate B10 run.
- `check_clean_codegen_outputs.sh` → **16 matched, 0 mismatched**
  (empty-`PATH` execution, Rust-built vs Ferra-built binaries
  byte-identical stdout/stderr/exit code).

## Rust compiler

- `cargo test` → **175 passed, 0 failed** (0.25 s), verified at the end
  of Wave 4. `src/*.rs` untouched.

## Re-verification (how to repeat)

From the repo root (`workspace/work/ferra-lang`):

```sh
./ferra-src-clean/clean-stage2 --version          # ferra 1.0.0
./ferra-src-clean/clean-stage3 --version          # ferra 1.0.0
cmp ferra-src-clean/clean-stage2 ferra-src-clean/clean-stage3   # exit 0
./ferra-src-clean/clean-stage2 build tests/fib.fer --output /tmp/fib2
./ferra-src-clean/clean-stage3 build tests/fib.fer --output /tmp/fib3
cmp /tmp/fib2 /tmp/fib3                            # exit 0
./ferra-src-clean/clean-stage2 build ferra-src-clean/test_driver.fer --output /tmp/td2
/tmp/td2                                           # DRIVER: 56 passed, 0 failed
```

## Remaining open items (not fixed in this wave)

1. **RSS ~2.05 GB — FIXED by the RAM optimisation
   (`RAM-OPT.md`, 2026-12-09).** A slab/arena allocator in
   both emitters (`src/elf.rs`, `codegen_runtime.fer`) packs
   several small strings per 4 KiB page. The clean test-driver
   `check` (1162 items) now peaks at **213 MB RSS** (stage-1,
   stage-2 and stage-3 all 213 MB), down from 2055 MB, with
   no parser interning. Re-bootstrap verified: clean-stage2
   vs clean-stage3 byte-identical (2,081,489 bytes, `cmp`
   exit 0), fib 55 from both, wc 4 13 75, test driver 56/56.
2. **HashMap djb2 vs FNV-1a** (`REBUILD.md` §5.4). The Ferra lowerer
   hashes with djb2 (seed 5381, `ir_lower.fer:6310`) because the FNV-1a
   offset basis and prime are `i64` and do not fit this IR's `i32`
   `Const`. Observable behaviour is identical; only `--dump-ir` output
   differs from the Rust oracle. Switching to FNV-1a needs `i64`
   constants (a B0 follow-up) and is a separate scheduled change.
   Do not "fix" it during the rebuild.
3. **One `let cand = format!` hit in `ir_ir.fer:1248`**
   (`REBUILD.md` §6.1 Wave 3 note). It is inside `ir_program_str_len`,
   which has **no callers** in either lineage (verified by grep in
   Wave 4), so it is a dead helper, not one of the B9 hot-path interning
   scans (those compare `ss[i] == s` directly). Present identically in
   the original `ferra-src/ir_ir.fer:1248`; the verbatim copy is correct.
   Left as-is; "fixing" it would diverge from the source.
4. **B10 clean-checkout repeatability sub-item not performed.**
   Deleting `clean-stage1/2/3` and rebuilding from B8 was deliberately
   not run in Wave 4 because it requires deleting the stage binaries
   this wave was instructed to keep. The rebuild path itself is proven
   (Wave 3 built clean-stage1 from scratch; Wave 4 built clean-stage2/3).
5. **Rust-side freelist mirror — DONE in the RAM optimisation
   (`RAM-OPT.md`, 2026-12-09).** `src/elf.rs` now has the
   freelist (`STAGE1.md` B0 follow-up A) and the slab/arena
   allocator, mirroring `codegen_runtime.fer`, so stage-1
   binaries get the same allocator as stage-2 binaries
   (stage-1 test-driver `check` 3.32 s / 213 MB, was 46.02 s /
   2055 MB).
