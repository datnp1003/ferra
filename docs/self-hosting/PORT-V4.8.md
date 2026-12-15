# Port v4.8.0 SIMD to the Ferra-written compiler

Stage 2 of v4.8.0 (Dat approved 2026-12-15): the explicit SIMD
vector types from stage 1 (`docs/design/V4.8.md`, SPEC §4.3,
Rust commit `cb8aa75`) ported to `ferra-src-clean/`, mirroring
the Rust design exactly in the flat-arena representation.
`driver.fer` version string bumped to 4.8.0 (all three
occurrences).

## What was ported, by file

- `types_ty.fer` — SIMD name/lane helpers
  (`ty_is_simd_name`, `ty_simd_lanes`, `ty_simd_lane_ty`, …);
  vector types are `Copy`. They stay out of
  `ty_is_single_slot`, so single-slot containers and thread
  boundaries reject them.
- `types_typecheck.fer` — `Send`/`Sync`; resolve-time
  rejection in `Vec`/`Box`/`Option`/`Result`/arrays/raw
  pointers (HashMap values, `Mutex`, channels and
  `JoinHandle` reject via the existing restrictions);
  redefinition of the four names rejected; SIMD consts
  rejected; lane-wise `+ - * / & | ^`, unary `-`, compound
  assignment; comparison/`%`/shift/`&&`/`||`/`!` rejected
  with the same messages and hints as the Rust checker;
  `splat`/`new`/`load` associated functions and
  `extract`/`insert`/`reduce_add`/`cmp_*`/`any`/`all`/
  `select`/`store` methods with arity/lane/data checks.
- `modules_loader.fer` — the four names are builtin types in
  the module rewriter.
- `ir_ir.fer` — `IR_TY_SIMD` (kind code in slot `a`) and one
  instruction `IR_SIMD` whose row packs
  `[op, kind, a, b, c]` into the five payload slots; SimdKind
  and SimdOp codes in Rust enum order; 16-byte / 2-slot size;
  IR printer renders the Rust `simd {Op} {kind} t{a} t{b} t{c}`
  form.
- `ir_lower.fer` — type lowering plus backstop rejections;
  multi-slot parameter/return ABI (by pointer / hidden
  out-pointer, as for two-field structs); operators, unary
  negation, compound assignment; associated-function and
  method lowering with bounds-checked `extract`/`insert`
  index and `load`/`store` range (panic block: hosted prints
  `index out of bounds`, exit 101; freestanding calls
  `ferra_panic_halt`); `load`/`store` gather/scatter over the
  8-byte element slots of `&[lane]`/`&Vec<lane>`; match
  binding on a vector; equality backstop. Deref load/store
  through `Ptr` now move all slots (see "Divergence" below).
- `codegen_codegen.fer` — direct x86-64 SSE2 emission
  mirroring `src/elf.rs::emit_simd`: float/integer arithmetic
  (`i32x4` multiply via `pmuludq` decomposition, `i64x2`
  multiply/compare and integer divide scalarized, divide
  checks jump to `ferra_panic_divzero`), bitwise ops, sign-bit
  float negation, IEEE-correct float compare predicates,
  `pcmpeqd`/`pcmpgtd` for `i32x4`, splat/extract/insert,
  shuffle-tree `reduce_add`, `movmsk*`/`pmovmskb` `any`/`all`,
  `pand`/`pandn`/`por` select, gather/scatter load/store.
- `analysis_analysis.fer` — LSP: builtin method completion and
  hover for the 13 vector methods, signature help for the 12
  `splat`/`new`/`load` associated functions, semantic-token
  `type` classification for the four names.
- Formatter: no code change (type names and `f32x4::splat(…)`
  are ordinary identifiers/paths, as in stage 1); verified
  with `fmt --check`.

Not applicable to the Ferra-written compiler: it is a direct
ELF emitter only (no `--emit-asm` backend — the flag is an
unknown-flag error) and supports only `linux-x86_64`,
`freestanding-x86_64` and `feros-x86_64`, so there is no
asm-emitter or macOS ARM64/NEON handling to port; unsupported
targets are rejected before codegen as before.

## Divergence found

`*rp = vector` through `&mut f32x4` (and reading `*r`): the
Rust compiler's `lower_store`/deref path moves only one slot
for multi-slot values (pre-existing, also affects structs),
so stage 1 silently corrupts the other half. The Ferra port
moves all slots and is correct; the edge test therefore
differs between the two compilers on that one case
(Rust `16 0`, Ferra `32 8` for `*rp = i32x4::splat(8)` then
`reduce_add`/`extract(0)`). The Rust side was left untouched
in this stage; fixing it is a follow-up decision.

## Measured 2026-12-15

- `ferra check ferra-src-clean/main.fer` (Rust compiler):
  ok, 2298 items.
- Bootstrap: stage1 built by the Rust compiler
  (5,956,536 bytes, SHA-256
  `b35230b8cdb047378d1335c1de399fef8ee57798208996b6d314c41643473dad`);
  stage1 builds stage2, stage2 builds stage3;
  **stage2 == stage3 byte-identical** (`cmp`), 5,982,616
  bytes, SHA-256
  `ca15999e4dfd76d0cb852cdabdf8d91d0c983d21f3916c95719c0c901b1a6c55`.
  All three report `ferra 4.8.0`. Stage binaries kept as
  `ferra-src-clean/port-stage{1,2,3}` (git-ignored).
- Gates under stage3: fib `55` (binary byte-identical to the
  stage2-built fib), wc `4 13 75`.
- `tests/simd_basic.fer` output identical under the Rust
  compiler (direct and `--emit-asm`) and stage3.
- Negative fixtures under stage3 (`simd_neg_eq`,
  `simd_neg_lane`, `simd_neg_mismatch`, `simd_neg_vec`):
  rejected, exit 1, same messages as stage 1. Panic fixtures
  (`simd_panic_divzero`, `simd_panic_extract`,
  `simd_panic_load`): exit 101 with `attempt to divide by
  zero` / `index out of bounds`.
- Edge program (struct-field compound assignment, tuple
  element method, `&f64x2` receiver, generic function
  instantiated with `i32x4`, match binding, slice load, Vec
  store, temporary chaining, mask chain, `-0.0` negation):
  identical under stage1 and stage3; identical to the Rust
  compiler except the deref-store divergence above.
- LSP under stage3: completion on an `f32x4` local lists the
  13 vector methods; hover on `reduce_add` shows
  `fn f32x4::reduce_add(&self) -> f32`; signature help inside
  `f32x4::splat(` shows `fn f32x4::splat(x: f32) -> f32x4`.
- `fmt --check` clean on `tests/simd_basic.fer`, the
  negative/panic fixtures and `bench/simd_dot.fer` (Rust and
  stage3).
- `cargo test` (Rust sources untouched by this stage, so the
  stage-1 numbers stand): unit 553/553; integration dns 2,
  http 9, json 2, lsp 17, regex 2, registry 7, tls 23, ui 9
  passed; crypto 10/12 — `crypto_basic`/`crypto_basic_asm`
  OOM on this host, the documented pre-existing environment
  issue, not a regression.

## Limits (unchanged from stage 1)

SSE2 baseline only, no CPUID check; AVX2/256-bit, NEON and
auto-vectorization deferred; no shuffles/swizzles, FMA,
vector conversions or horizontal ops other than `reduce_add`;
`load`/`store` gather/scatter because Ferra elements occupy
8-byte slots; `i64x2` multiply/compare and integer divide
scalarized. The Ferra-written compiler remains direct-ELF
only (no `--emit-asm`) with no macOS/Windows target.
