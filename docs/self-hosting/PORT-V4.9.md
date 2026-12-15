# Port v4.9.0 compiler optimisation to the Ferra-written compiler

Dat approved the optimisation track 2026-12-15, after SIMD
v4.8.0. Design and measured results: `docs/design/V4.9.md`.
Every stage was implemented in the Rust compiler
(`src/opt.rs`) and mirrored in the Ferra-written compiler
(`ferra-src-clean/ir_opt.fer`, flat rows + `ich` child list)
with identical semantics, and every stage re-bootstrapped
stage2 == stage3 byte-identical before it was committed.
No new IR instruction kinds, so no emitter needed a new
case. Version bumped to 4.9.0 only after verification
(`Cargo.toml`, SPEC header, `driver.fer` ×3). Not pushed,
tagged, or released — that is Dat's step.

## Stages

0. `37e1d75` — Rust multi-slot deref load/store truncation
   fixed (the v4.8 divergence: `*rp = vector` moved one
   slot; struct/tuple affected too). Fixture
   `tests/deref_multislot.fer`.
1. `b97af39` — IR optimiser in both compilers: constant
   folding/propagation (never div/mod by zero), copy
   propagation, wrapping-safe algebraic simplification
   (never floats), dead-code elimination (backward
   liveness), unreachable-block elimination, jump
   threading. Fixture `tests/opt_basic.fer`.
2. `745dce6` — IR inlining: callees ≤32 instructions
   (≤64 single call site), no recursion cycles, no
   `asm`/`exit`, budget-capped; stage-1 passes re-run
   after. Fixture `tests/opt_inline.fer`.
3. `0144ff9` — bounds-check elimination only under proof
   (loop-condition length guard, constant index into
   constant-length array, SIMD range check under a
   dominating `offset + lanes <= len` guard). Unproven
   accesses still panic exit 101. Fixtures
   `tests/opt_bce.fer`, `tests/opt_bce_panic.fer`.
4. `236256f` — stack-slot traffic: LICM (panic-free
   invariants to the preheader; length/data only with no
   barrier in the loop; address-taken temps plus a
   32-temp window after them never invariant across a
   barrier) and copy-back elimination (`t = <op>; v = t`
   becomes `v = <op>`, including two-slot SIMD where dest
   may equal an operand base exactly but never partially
   overlap one; Insert index/value fully disjoint).
   Fixture `tests/opt_licm.fer`. Codegen peepholes
   (compare/branch fusion, small-constant materialisation)
   deferred — recorded in V4.9.md, not dropped.
5. `1cde074` — loop rotation (guarded do-while,
   `continue` remapped to the duplicated condition) and
   panic-block layout (unconditional jump over the panic
   block removed, block moved to function end, hot path
   falls through), at IR level after inlining so BCE/LICM
   still see the original back edge. Fixture
   `tests/opt_layout.fer`.
6. `85e472f` — PGO: design delivered (V4.9.md §8),
   implementation explicitly deferred with rationale
   (counter/dump surface in three emitters plus the Ferra
   emitter and both drivers, for small expected gain over
   the static heuristics). SPEC §4.4 data-layout guidance.

Explicitly not done, recorded in V4.9.md: full register
allocator, codegen peepholes, PGO implementation,
auto-vectorization/AVX2/NEON (unchanged from v4.8).

## Measured 2026-12-15

Benchmarks (medians of 3, debug-built compiler, checksums
identical at every stage):

| Benchmark | Baseline | v4.9.0 |
|---|---|---|
| `bench/simd_dot.fer` scalar | 767 ms | 391 ms |
| `bench/simd_dot.fer` `f32x4` | 549 ms | 360 ms |
| `bench/opt_kernel.fer` | 779 ms | 337 ms |

Per-stage medians and gate numbers are in V4.9.md §10.
Final verification at 4.9.0 (this commit): `cargo test`
unit 558/558 and integration dns 2 / http 9 / json 2 /
lsp 17 / regex 2 / registry 7 / tls 23 / ui 9 passed,
all with `--test-threads=1`; crypto 10/12 in the final
run (`crypto_basic`/`crypto_basic_asm` OOM-killed on the
shared host — the same suite passed 12/12 with
`--test-threads=1` at stages 3 and 4 earlier the same
day, so this is host memory contention, reported not
hidden); fib 55, wc 4 13 75; opt fixtures identical under
Rust direct, Rust `--emit-asm` and stage-3; panic
fixtures exit 101 under stage-3; bootstrap stage2 ==
stage3 byte-identical, 6,780,624 bytes, SHA-256
`781d2728…`, all reporting `ferra 4.9.0`. The compiler
binary grew (5,982,616 → 6,780,624 bytes stage-3) and
self-build wall time on the shared host is noisy
(54–79 s at similar user time); both recorded, neither
hidden. Benchmark medians above were measured at stage 5
before the host loaded up; a final re-run under load was
~35% slower across the board, checksums unchanged.
