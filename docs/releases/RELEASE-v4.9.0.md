# Ferra v4.9.0

Ferra v4.9.0 focuses on generated-code quality while preserving the
language surface introduced in v4.8. It adds a shared optimisation pipeline
to both the Rust bootstrap compiler and the self-hosted Ferra compiler.

## Highlights

- Constant folding and propagation, copy propagation and algebraic
  simplification.
- Dead-code and unreachable-code elimination, jump threading and improved
  panic-block layout.
- Inlining for small functions and bounds-check elimination when safety can
  be proven.
- Loop-invariant code motion, stack-slot copy-back elimination and loop
  rotation.
- Full support for the v4.8 128-bit SIMD vector types: `f32x4`, `f64x2`,
  `i32x4` and `i64x2` on the SSE2 baseline.
- Matching optimisation passes in the bootstrap and self-hosted compilers,
  with reproducible stage-2 and stage-3 bootstrap output.
- A fix for multi-slot dereference loads and stores used by SIMD values.

## Scope

This release does not add profile-guided optimisation, a full register
allocator, code-generation peepholes, AVX2, NEON or automatic vectorisation.
These remain explicit future work.

## Documentation

- [v4.9 design and measurements](../design/V4.9.md)
- [v4.9 self-hosting port](../self-hosting/PORT-V4.9.md)
- [v4.8 SIMD design](../design/V4.8.md)
- [Language specification](../SPEC.md)

## Installation

```sh
curl -fsSL -o install.sh \
  https://raw.githubusercontent.com/ferra-lang/ferra/main/tooling/install.sh
sh install.sh --version v4.9.0
```

The release contains a static Linux x86-64 compiler binary and
`checksums.txt`. The installer verifies the published SHA-256 checksum.
