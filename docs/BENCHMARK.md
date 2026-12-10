# Ferra — Benchmark Pack

Formal, re-runnable performance measurements for Ferra, in the
style of Thagore's published benchmark pack: medians (p50) with
sample counts, machine, date, and commit recorded with every run.

> **Re-run `./bench/run.sh` before making fresh performance
> statements.** The numbers below are only valid for the commit,
> binary, and machine recorded here.

## Latest run

- **Date:** 2026-12-09 15:05 UTC (22:05 +07)
- **Commit:** `f79a0757ca65958ef6702accc982a4b8a66e1606`
  (installer commit; no `src/` changes since `cd7ac61`, so the
  release binary below matches this commit's compiler code)
- **Binary:** `release/ferra-2.0.0-linux-x86_64`, 3,493,152 bytes,
  SHA-256
  `868692f82dec848566fb05e02fdd4c5adbc8476c813b286633bd64c7472d528f`
- **Machine:** Linux 7.0.0-56-generic x86_64, AMD EPYC 9D25
  126-Core Processor, 4 CPUs visible, 7,997 MB RAM (shared VM)
- **Gates verified with the same binary before measuring:**
  `fib` = 55, `wc` = 4 13 75
- **Raw record:** `bench/results.json`

## Measured numbers (p50)

| Measurement | Samples | p50 | Min | Max | Mean |
|---|---:|---:|---:|---:|---:|
| CLI startup (`ferra --version`) | 20 | **1.56 ms** | 1.31 ms | 2.95 ms | 1.61 ms |
| Tiny build (`ferra build bench/hello.fer`) | 8 | **4.08 ms** | 3.23 ms | 4.81 ms | 4.04 ms |
| Native runtime, fib(30) = 832040 | 12 | **12.37 ms** | 12.00 ms | 15.27 ms | 12.85 ms |
| Native runtime, `wc` on a 968,000-byte fixture (output `22000 198000 968000`) | 12 | **11.13 ms** | 10.38 ms | 16.28 ms | 11.86 ms |
| Test-driver `check` (1201 items, Rust release binary) | 1 | **0.37 s**, max RSS **69.2 MB** | — | — | — |
| `cargo test` (326 tests passed) | 1 | **34.87 s** | — | — | — |

Notes on the two single-sample rows:

- `cargo test` was measured in a clean worktree at the recorded
  commit, so 34.87 s is a **cold** run including the full
  compile. Warm re-runs in the main repo during the same session
  finished in ~1.0–1.4 s. It was run in a clean worktree (not
  the main working tree) because the main tree had uncommitted
  in-progress changes from parallel coordinators at measurement
  time, which made the suite flaky there (210 passed / 110
  failed, then 319 passed / 1 failed, minutes apart — a moving
  tree, not a code regression).
- The test-driver `check` figure is the **Rust** compiler
  (release binary). The Ferra-written compiler is slower and
  heavier on the same file: clean-stage2 `check` measured
  213 MB RSS / 3.29 s (see `docs/design/RAM-OPT.md`). Do not mix the two.

## Run-to-run variance

The shared VM was loaded by parallel work during the day, and
the numbers moved between runs. Two earlier runs on the same
day (same script, same binary) gave:

| Measurement | Run 1 p50 | Run 2 p50 | Reported run p50 |
|---|---:|---:|---:|
| CLI startup | 1.48 ms | 3.71 ms | 1.56 ms |
| Tiny build | 4.27 ms | 8.29 ms | 4.08 ms |
| Runtime fib(30) | 12.06 ms | 15.93 ms | 12.37 ms |
| Runtime wc | 21.35 ms | 56.63 ms | 11.13 ms |

The reported run has the tightest min/max spread of the three.
Treat all of these as order-of-magnitude figures on a shared
machine, not as precise constants.

## Comparison with Thagore (for context, not apples-to-apples)

Thagore's published pack (commit `8f82706e`, 2026-03-03):
CLI startup 14.87 ms, tiny build 342.75 ms, native runtime
sample 6.08 ms. Ferra's startup (1.56 ms) and tiny build
(4.08 ms) are faster, but the machines, programs, and sample
definitions differ — Thagore's runtime sample is a different
program, and Ferra's numbers come from a shared VM. Do not
quote the comparison without the caveat.

## What is NOT measured yet

- Windows/macOS build or execution times (no runner on this host)
- LSP latency (hover/definition/completion round-trip)
- Package-mode build times (`ferra build` on a project)
- Large-program build times (beyond the test-driver `check`)
- Release build of the compiler itself (28.58 s in the v1.2.0
  prep run, 38.16 s in the v1.3.0 prep run, 50.70 s in the
  v2.0.0 prep run — different trees, not re-measured here)

## How to re-run

```sh
./bench/run.sh            # release binary if present, else debug binary
./bench/run.sh --ferra /path/to/ferra
./bench/run.sh --cargo-test-dir /path/to/clean-worktree
```

See `bench/README.md` for what each measurement does and the
rules (medians only, re-run before quoting).
