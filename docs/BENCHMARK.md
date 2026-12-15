# Ferra — Benchmark Pack

Formal, re-runnable performance measurements for Ferra, in the
style of Thagore's published benchmark pack: medians (p50) with
sample counts, machine, date, and commit recorded with every run.

> **Re-run `./bench/run.sh` before making fresh performance
> statements.** The numbers below are only valid for the commit,
> binary, and machine recorded here.

The `Benchmark` GitHub Actions workflow runs this pack every Monday and on
demand on a clean hosted Linux runner. Each run retains the raw
`bench/results.json` artifact for 90 days. Hosted-runner timings are useful
for regression signals, not absolute cross-machine comparisons; independent
results should publish the raw JSON together with the commit and machine
metadata already recorded by the runner.

## Latest run

- **Date:** 2026-12-10 22:11 UTC (2026-12-11 05:11 +07)
- **Commit:** `412ebf6` (v4.0.0 version bump)
- **Binary:** `release/ferra-4.0.0-linux-x86_64`, 5,306,344 bytes,
  SHA-256
  `02f4c925b7bad35e62cc18e172e7291b9145ddc516b758afe03c8b57c295b45a`
- **Machine:** Linux 7.0.0-56-generic x86_64, AMD EPYC 9D25
  126-Core Processor, 4 CPUs visible, 7,997 MB RAM (shared VM)
- **Gates verified with the same binary before measuring:**
  `fib` = 55, `wc` = 4 13 75
- **Raw record:** `bench/results.json`

## Measured numbers (p50)

| Measurement | Samples | p50 | Min | Max | Mean |
|---|---:|---:|---:|---:|---:|
| CLI startup (`ferra --version`) | 20 | **1.32 ms** | 1.16 ms | 2.53 ms | 1.43 ms |
| Tiny build (`ferra build bench/hello.fer`) | 8 | **3.56 ms** | 3.37 ms | 5.76 ms | 3.81 ms |
| Native runtime, fib(30) = 832040 | 12 | **11.96 ms** | 11.74 ms | 12.20 ms | 11.95 ms |
| Native runtime, `wc` on a 968,000-byte fixture (output `22000 198000 968000`) | 12 | **10.64 ms** | 10.36 ms | 11.56 ms | 10.74 ms |
| Test-driver `check` (1740 items, Rust release binary) | 1 | **0.8 s**, max RSS **133.3 MB** | — | — | — |
| `cargo test` (518 tests passed) | 1 | **46.14 s** | — | — | — |

Notes on the two single-sample rows:

- `cargo test` here includes a release rebuild: the version bump
  changed `Cargo.toml`, so the release test binary recompiled
  from scratch (the v3.3 note below describes the same pattern;
  a warm run of the same suite took 9.66 s earlier in this
  release-prep run). Neither is a cold clean-worktree figure.
- The test-driver `check` figure is the **Rust** compiler
  (release binary). The Ferra-written compiler is slower and
  heavier on the same file: clean-stage2 `check` measured 213 MB
  RSS / 3.29 s (see `docs/design/RAM-OPT.md`). Do not mix the two.
- The p50s agree with the v3.4 runs within noise on every row;
  v4.0.0 adds no measurable regression on this pack.

## Previous run (2026-12-10, 18:31 UTC)

- **Date:** 2026-12-10 18:31 UTC (2026-12-11 01:31 +07)
- **Commit:** `1aafab724537756a0eb0d8d4c7a3c67d1744ffd8`
  (v3.4.0 version bump)
- **Binary:** `release/ferra-3.4.0-linux-x86_64`, 4,951,792 bytes,
  SHA-256
  `789e1ee7e0432061190da5bb14103be06ea67ce3fbc37c01f7d659db953959b8`
- **Machine:** Linux 7.0.0-56-generic x86_64, AMD EPYC 9D25
  126-Core Processor, 4 CPUs visible, 7,997 MB RAM (shared VM)
- **Gates verified with the same binary before measuring:**
  `fib` = 55, `wc` = 4 13 75
- **Raw record:** `bench/results.json`

| Measurement | Samples | p50 | Min | Max | Mean |
|---|---:|---:|---:|---:|---:|
| CLI startup (`ferra --version`) | 20 | **1.42 ms** | 1.24 ms | 1.94 ms | 1.45 ms |
| Tiny build (`ferra build bench/hello.fer`) | 8 | **3.39 ms** | 3.32 ms | 5.33 ms | 3.92 ms |
| Native runtime, fib(30) = 832040 | 12 | **11.84 ms** | 11.66 ms | 13.08 ms | 11.97 ms |
| Native runtime, `wc` on a 968,000-byte fixture (output `22000 198000 968000`) | 12 | **10.62 ms** | 10.30 ms | 11.45 ms | 10.78 ms |
| Test-driver `check` (1740 items, Rust release binary) | 1 | **0.72 s**, max RSS **124.9 MB** | — | — | — |
| `cargo test` (497 tests passed) | 1 | **8.95 s** | — | — | — |

Notes on the two single-sample rows:

- `cargo test` here is the warm in-repo run (the release test
  binary was already built by the earlier `cargo test --release`
  in this same release-prep run). The v3.3 note below explains
  why this figure moves between runs; it is not a cold
  clean-worktree figure.
- The test-driver `check` figure is the **Rust** compiler
  (release binary). The Ferra-written compiler is slower and
  heavier on the same file: clean-stage2 `check` measured 213 MB
  RSS / 3.29 s (see `docs/design/RAM-OPT.md`). Do not mix the two.
- The p50s agree with the v3.3 runs within noise on every row;
  v3.4.0 adds no measurable regression on this pack.

## Previous run (2026-12-10, 16:56 UTC)

- **Date:** 2026-12-10 16:56 UTC (23:56 +07)
- **Commit:** `080eb141ed6a693122ac0d57351f298e0127a757`
  (v3.3.0 version bump; same compiler code as the run below
  except the version strings)
- **Binary:** `target/release/ferra`, 4,769,120 bytes,
  SHA-256
  `1e2b767ffd76c8b0f521cd91293a5c4466109ee746247e970e21127476af5e07`
  (also published as the release asset
  `release/ferra-3.3.0-linux-x86_64`)
- **Machine:** Linux 7.0.0-56-generic x86_64, AMD EPYC 9D25
  126-Core Processor, 4 CPUs visible, 7,997 MB RAM (shared VM)
- **Gates verified with the same binary before measuring:**
  `fib` = 55, `wc` = 4 13 75
- **Raw record:** `bench/results.json`

| Measurement | Samples | p50 | Min | Max | Mean |
|---|---:|---:|---:|---:|---:|
| CLI startup (`ferra --version`) | 20 | **1.37 ms** | 1.17 ms | 2.40 ms | 1.47 ms |
| Tiny build (`ferra build bench/hello.fer`) | 8 | **4.35 ms** | 3.28 ms | 32.79 ms | 7.63 ms |
| Native runtime, fib(30) = 832040 | 12 | **11.91 ms** | 11.67 ms | 37.68 ms | 15.87 ms |
| Native runtime, `wc` on a 968,000-byte fixture (output `22000 198000 968000`) | 12 | **11.04 ms** | 10.41 ms | 41.20 ms | 14.48 ms |
| Test-driver `check` (1740 items, Rust release binary) | 1 | **0.76 s**, max RSS **120.5 MB** | — | — | — |
| `cargo test` (475 tests passed) | 1 | **50.55 s** | — | — | — |

Notes on the two single-sample rows:

- `cargo test` here includes a debug rebuild: the version bump
  changed `Cargo.toml`, so the debug test binary recompiled
  from scratch. The warm in-repo run 10 minutes earlier (same
  code, 3.2.0 strings) took 16.77 s. Neither is a cold
  clean-worktree figure like the 34.87 s below.
- The test-driver `check` figure is the **Rust** compiler
  (release binary). The driver has grown from 1201 items (2026-12-09
  run) to 1740 items (v3.2 fixtures), which explains the RSS
  growth from 69.2 MB to 120.4 MB. The Ferra-written compiler
  is slower and heavier on the same file: clean-stage2 `check`
  measured 213 MB RSS / 3.29 s (see `docs/design/RAM-OPT.md`).
  Do not mix the two.
- This run's max values (tiny build 32.79 ms, fib(30) 37.68 ms,
  wc 41.20 ms) are outliers from shared-VM load during the run;
  the p50s agree with the tighter run 10 minutes earlier (1.44 /
  4.01 / 11.87 / 10.80 ms) within noise. Treat all of these as
  order-of-magnitude figures on a shared machine, not as precise
  constants.

## Previous run (2026-12-10, 16:47 UTC)

- **Date:** 2026-12-10 16:47 UTC (23:47 +07)
- **Commit:** `e9110d7f61c60b8a7eac3cb2752ed538864d4043`
  (v3.3 harness/bench fixes; includes the B1 Intel macOS fix
  `daf33d6` — version strings still 3.2.0)
- **Binary:** `target/release/ferra`, 4,769,200 bytes,
  SHA-256
  `3f317e22355355def1675015652634571a7e606cd4f3490394bfbb341852cc67`
- **Machine:** Linux 7.0.0-56-generic x86_64, AMD EPYC 9D25
  126-Core Processor, 4 CPUs visible, 7,997 MB RAM (shared VM)
- **Gates verified with the same binary before measuring:**
  `fib` = 55, `wc` = 4 13 75

| Measurement | Samples | p50 | Min | Max | Mean |
|---|---:|---:|---:|---:|---:|
| CLI startup (`ferra --version`) | 20 | **1.44 ms** | 1.24 ms | 2.34 ms | 1.46 ms |
| Tiny build (`ferra build bench/hello.fer`) | 8 | **4.01 ms** | 3.26 ms | 4.90 ms | 4.03 ms |
| Native runtime, fib(30) = 832040 | 12 | **11.87 ms** | 11.65 ms | 12.36 ms | 11.90 ms |
| Native runtime, `wc` on a 968,000-byte fixture (output `22000 198000 968000`) | 12 | **10.80 ms** | 10.49 ms | 11.40 ms | 10.80 ms |
| Test-driver `check` (1740 items, Rust release binary) | 1 | **0.69 s**, max RSS **120.4 MB** | — | — | — |
| `cargo test` (475 tests passed) | 1 | **16.77 s** | — | — | — |

This run has the tightest min/max spread of the day; the
latest run above agrees with it on every p50 within noise.

## Previous run (2026-12-09)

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

| Measurement | Samples | p50 | Min | Max | Mean |
|---|---:|---:|---:|---:|---:|
| CLI startup (`ferra --version`) | 20 | **1.56 ms** | 1.31 ms | 2.95 ms | 1.61 ms |
| Tiny build (`ferra build bench/hello.fer`) | 8 | **4.08 ms** | 3.23 ms | 4.81 ms | 4.04 ms |
| Native runtime, fib(30) = 832040 | 12 | **12.37 ms** | 12.00 ms | 15.27 ms | 12.85 ms |
| Native runtime, `wc` on a 968,000-byte fixture (output `22000 198000 968000`) | 12 | **11.13 ms** | 10.38 ms | 16.28 ms | 11.86 ms |
| Test-driver `check` (1201 items, Rust release binary) | 1 | **0.37 s**, max RSS **69.2 MB** | — | — | — |
| `cargo test` (326 tests passed) | 1 | **34.87 s** | — | — | — |

Notes on the two single-sample rows (previous run):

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
