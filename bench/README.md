# Ferra benchmark pack

Formal, re-runnable performance measurements for Ferra, in the
style of Thagore's published benchmark pack: medians (p50) with
sample counts, machine, date, and commit recorded with every run.

## How to run

```sh
./bench/run.sh            # uses release/ferra-2.0.0-linux-x86_64 if present
./bench/run.sh --ferra /path/to/ferra   # benchmark a different binary
```

The script writes `bench/results.json` (machine-readable record)
and prints a Markdown table. Exit code 0 only if every gate and
every measurement passed. Built binaries and fixtures live in a
temp dir and are cleaned up afterwards; nothing is written into
the repo except `bench/results.json`.

## What it measures

| Measurement | Command | Samples | Unit |
|---|---|---|---|
| `cli_startup_version` | `ferra --version` | 20 | ms |
| `tiny_build_hello` | `ferra build bench/hello.fer` | 8 | ms |
| `runtime_fib30` | built `fib(30)` binary (expected `832040`) | 12 | ms |
| `runtime_wc_1mb` | built `wc` on a generated 968,000-byte fixture | 12 | ms |
| `test_driver_check` | `ferra check ferra-src-clean/test_driver.fer` | 1 | s + max RSS MB |
| `cargo_test` | `cargo test` (warm) | 1 | s |

Wall time is `time.perf_counter()` around the child process;
max RSS is the child's own `resource.getrusage` maximum, read
via a helper process so each measurement gets a clean reading.
Correctness gates (`fib` = 55, `wc` = 4 13 75) are verified
with the same binary before measuring.

## Rules

- The reported numbers are medians (p50). The machine is shared
  and timings are noisy; do not quote a single run.
- **Re-run this script before making fresh performance
  statements.** The numbers in `docs/BENCHMARK.md` are only valid for
  the commit, binary, and machine recorded there.
- Sample counts follow Thagore's published pack where stated
  (20 startup, 8 tiny build, 12 runtime).
