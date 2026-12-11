#!/usr/bin/env python3
"""Ferra benchmark pack — measurement engine.

Measures, with wall time (time.perf_counter) and, where relevant,
max RSS (resource.getrusage of the direct child, via a helper
process so each measurement gets its own clean reading):

  - cli_startup:    `ferra --version`, 20 samples (Thagore parity)
  - tiny_build:     `ferra build bench/hello.fer`, 8 samples
  - runtime_fib30:  built fib(30) binary, 12 samples
  - runtime_wc:     built wc on a generated 1 MiB fixture, 12 samples
  - cargo_test:     `cargo test` (warm), wall time + passed count
  - test_driver_check: `ferra check ferra-src-clean/test_driver.fer`,
                    wall time + max RSS

Also verifies the correctness gates (fib = 55, wc = 4 13 75)
with the same binary being benchmarked.

Usage:  python3 bench/bench.py [--ferra PATH] [--out PATH]
Writes results JSON (default bench/results.json) and prints a
Markdown table to stdout. Exit code 0 only if every gate and
every measurement passed.

The machine is shared and timings are noisy; medians (p50) are
the reported numbers. Re-run this script before making fresh
performance statements.
"""

import argparse
import hashlib
import json
import os
import resource
import statistics
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
BENCH = REPO / "bench"

# Sample counts, matching Thagore's published pack where stated.
N_STARTUP = 20
N_BUILD = 8
N_RUNTIME = 12

# Deterministic 968,000-byte wc fixture: one fixed sentence repeated.
WC_LINE = "the quick brown fox jumps over the lazy dog\n"  # 44 bytes
WC_REPEATS = 22000  # 44 bytes * 22000 = 968,000 bytes


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git_head() -> str:
    r = subprocess.run(["git", "rev-parse", "HEAD"], cwd=REPO,
                       capture_output=True, text=True)
    return r.stdout.strip() if r.returncode == 0 else "unknown"


def machine_info() -> dict:
    cpu = "unknown"
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    mem_total_mb = None
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal"):
                mem_total_mb = int(line.split()[1]) // 1024
                break
    except OSError:
        pass
    return {
        "os": os.uname().sysname + " " + os.uname().release,
        "arch": os.uname().machine,
        "cpu": cpu,
        "cpus": os.cpu_count(),
        "mem_total_mb": mem_total_mb,
    }


def timed(cmd, cwd=None, timeout=300):
    """Run cmd, return (seconds, returncode, stdout, stderr)."""
    t0 = time.perf_counter()
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True,
                       timeout=timeout)
    return time.perf_counter() - t0, r.returncode, r.stdout, r.stderr


_RSS_HELPER = (
    "import subprocess, resource, sys, time, json; "
    "t0=time.perf_counter(); "
    "r=subprocess.run(sys.argv[1:], capture_output=True, text=True); "
    "print(json.dumps({'elapsed': time.perf_counter()-t0, "
    "'rc': r.returncode, 'stdout': r.stdout, "
    "'maxrss_kb': resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss}))"
)


def timed_with_rss(cmd, timeout=300):
    """Run cmd in a helper process so max RSS is that command's own.

    Returns (seconds, max_rss_mb, returncode, stdout)."""
    r = subprocess.run([sys.executable, "-c", _RSS_HELPER, *cmd],
                       capture_output=True, text=True, timeout=timeout)
    if r.returncode != 0:
        raise RuntimeError(f"rss helper failed for {cmd}: {r.stderr}")
    d = json.loads(r.stdout.strip().splitlines()[-1])
    return d["elapsed"], d["maxrss_kb"] / 1024.0, d["rc"], d["stdout"]


def summarize(name, samples, unit="ms", extra=None):
    """samples: list of seconds -> summary dict in the given unit."""
    factor = 1000.0 if unit == "ms" else 1.0
    vals = sorted(s * factor for s in samples)
    out = {
        "name": name,
        "samples": len(samples),
        "unit": unit,
        "p50": round(statistics.median(vals), 3),
        "min": round(vals[0], 3),
        "max": round(vals[-1], 3),
        "mean": round(statistics.mean(vals), 3),
    }
    if extra:
        out.update(extra)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ferra", default=None,
                    help="ferra binary to benchmark "
                         "(default: target/release/ferra, "
                         "else release/ferra-2.0.0-linux-x86_64, "
                         "else target/debug/ferra)")
    ap.add_argument("--cargo-test-dir", default=str(REPO),
                    help="directory to run `cargo test` in "
                         "(default: the repo; pass a clean worktree "
                         "at the recorded commit if the working tree "
                         "has uncommitted in-progress changes)")
    ap.add_argument("--out", default=str(BENCH / "results.json"))
    args = ap.parse_args()

    if args.ferra:
        ferra = Path(args.ferra).resolve()
    else:
        rel = REPO / "release" / "ferra-2.0.0-linux-x86_64"
        dbg = REPO / "target" / "debug" / "ferra"
        tgt_rel = REPO / "target" / "release" / "ferra"
        ferra = tgt_rel if tgt_rel.exists() else (rel if rel.exists() else dbg)
    if not ferra.exists():
        print(f"ERROR: no ferra binary found at {ferra}", file=sys.stderr)
        return 2

    tmp = Path(tempfile.mkdtemp(prefix="ferra-bench-"))
    results = {
        "tool": "ferra benchmark pack v1",
        "date_utc": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "commit": git_head(),
        "binary": str(ferra),
        "binary_sha256": sha256(ferra),
        "machine": machine_info(),
        "measurements": [],
        "gates": {},
    }
    failures = []

    try:
        # --- correctness gates with the benchmarked binary ----------
        _, rc, out, _ = timed([str(ferra), "run", "tests/fib.fer"],
                              cwd=REPO)
        fib_ok = rc == 0 and out.strip().endswith("55")
        results["gates"]["fib_55"] = fib_ok
        if not fib_ok:
            failures.append(f"fib gate failed (rc={rc}, out={out!r})")

        _, rc, out, _ = timed([str(ferra), "run", "examples/wc.fer",
                               "--", "examples/wc_input.txt"], cwd=REPO)
        wc_ok = rc == 0 and "4 13 75" in out
        results["gates"]["wc_4_13_75"] = wc_ok
        if not wc_ok:
            failures.append(f"wc gate failed (rc={rc}, out={out!r})")

        # --- CLI startup -------------------------------------------
        samples = []
        for _ in range(N_STARTUP):
            dt, rc, out, _ = timed([str(ferra), "--version"])
            # Was a hardcoded "ferra 3.1.0" until v3.3; accept any
            # "ferra X.Y.Z" so the pack survives version bumps.
            if rc != 0 or not out.strip().startswith("ferra "):
                failures.append(f"--version failed (rc={rc}, out={out!r})")
                break
            samples.append(dt)
        if len(samples) == N_STARTUP:
            results["measurements"].append(
                summarize("cli_startup_version", samples))

        # --- tiny build --------------------------------------------
        samples = []
        for _ in range(N_BUILD):
            out_bin = tmp / "hello"
            if out_bin.exists():
                out_bin.unlink()
            dt, rc, out, err = timed(
                [str(ferra), "build", "bench/hello.fer",
                 "--output", str(out_bin)], cwd=REPO)
            if rc != 0 or not out_bin.exists():
                failures.append(f"tiny build failed (rc={rc}, err={err!r})")
                break
            samples.append(dt)
        if len(samples) == N_BUILD:
            results["measurements"].append(
                summarize("tiny_build_hello", samples))
            # The last built binary must actually run.
            _, rc, out, _ = timed([str(tmp / "hello")])
            if rc != 0 or "hello, ferra" not in out:
                failures.append("built hello did not run correctly")

        # --- native runtime: fib(30) -------------------------------
        fib_bin = tmp / "fib30"
        dt, rc, out, err = timed(
            [str(ferra), "build", "bench/fib30.fer",
             "--output", str(fib_bin)], cwd=REPO)
        if rc != 0 or not fib_bin.exists():
            failures.append(f"fib30 build failed (rc={rc}, err={err!r})")
        else:
            samples = []
            for _ in range(N_RUNTIME):
                dt, rc, out, _ = timed([str(fib_bin)])
                if rc != 0 or out.strip() != "832040":
                    failures.append(
                        f"fib30 run failed (rc={rc}, out={out!r})")
                    break
                samples.append(dt)
            if len(samples) == N_RUNTIME:
                results["measurements"].append(
                    summarize("runtime_fib30", samples,
                              extra={"expected_output": "832040"}))

        # --- native runtime: wc on a 1 MiB fixture -----------------
        fixture = tmp / "wc_big.txt"
        fixture.write_text(WC_LINE * WC_REPEATS)
        exp_lines = WC_REPEATS
        exp_words = WC_REPEATS * 9
        exp_bytes = len(WC_LINE) * WC_REPEATS
        expected = f"{exp_lines} {exp_words} {exp_bytes}"
        wc_bin = tmp / "wc"
        dt, rc, out, err = timed(
            [str(ferra), "build", "examples/wc.fer",
             "--output", str(wc_bin)], cwd=REPO)
        if rc != 0 or not wc_bin.exists():
            failures.append(f"wc build failed (rc={rc}, err={err!r})")
        else:
            samples = []
            for _ in range(N_RUNTIME):
                dt, rc, out, _ = timed([str(wc_bin), str(fixture)])
                if rc != 0 or out.strip() != expected:
                    failures.append(
                        f"wc run failed (rc={rc}, out={out!r}, "
                        f"expected {expected!r})")
                    break
                samples.append(dt)
            if len(samples) == N_RUNTIME:
                results["measurements"].append(
                    summarize("runtime_wc_1mb", samples,
                              extra={"fixture_bytes": exp_bytes,
                                     "expected_output": expected}))

        # --- test-driver check (wall + max RSS) --------------------
        driver = REPO / "ferra-src-clean" / "test_driver.fer"
        dt, rss, rc, check_out = timed_with_rss(
            [str(ferra), "check", str(driver)])
        if rc != 0:
            failures.append(f"test-driver check failed (rc={rc})")
        else:
            items = None
            for token in check_out.split():
                if token.isdigit():
                    items = int(token)
                    break
            results["measurements"].append({
                "name": "test_driver_check",
                "samples": 1,
                "unit": "s",
                "p50": round(dt, 2),
                "min": round(dt, 2),
                "max": round(dt, 2),
                "mean": round(dt, 2),
                "max_rss_mb": round(rss, 1),
                "items": items,
            })
        # --- cargo test (warm) -------------------------------------
        # Runs in args.cargo_test_dir, which defaults to the repo.
        # Pass a clean worktree at the recorded commit when the
        # working tree has uncommitted in-progress changes from
        # parallel work (a moving tree makes the suite flaky).
        env = dict(os.environ)
        cargo_bin = Path.home() / ".cargo" / "bin"
        env["PATH"] = f"{cargo_bin}:{env.get('PATH', '')}"
        t0 = time.perf_counter()
        r = subprocess.run(["cargo", "test"], cwd=args.cargo_test_dir,
                           env=env, capture_output=True, text=True,
                           timeout=900)
        dt = time.perf_counter() - t0
        passed = 0
        for line in r.stdout.splitlines():
            if "test result: ok." in line:
                # e.g. "test result: ok. 326 passed; 0 failed; ..."
                try:
                    passed += int(line.split("ok.")[1].split("passed")[0])
                except (IndexError, ValueError):
                    pass
        if r.returncode != 0:
            failures.append(f"cargo test failed (rc={r.returncode})")
        else:
            results["measurements"].append({
                "name": "cargo_test",
                "samples": 1,
                "unit": "s",
                "p50": round(dt, 2),
                "min": round(dt, 2),
                "max": round(dt, 2),
                "mean": round(dt, 2),
                "tests_passed": passed,
                "dir": str(args.cargo_test_dir),
            })
    finally:
        import shutil
        shutil.rmtree(tmp, ignore_errors=True)

    results["failures"] = failures
    out_path = Path(args.out)
    out_path.write_text(json.dumps(results, indent=2) + "\n")

    # --- Markdown table on stdout ----------------------------------
    print(f"# Ferra benchmark pack — {results['date_utc']}")
    print(f"commit: {results['commit']}")
    print(f"binary: {results['binary']} "
          f"(sha256 {results['binary_sha256'][:12]}…)")
    print(f"machine: {results['machine']['cpu']}, "
          f"{results['machine']['cpus']} CPUs, "
          f"{results['machine']['mem_total_mb']} MB RAM, "
          f"{results['machine']['os']}")
    print()
    print("| measurement | samples | p50 | min | max | mean | notes |")
    print("|---|---|---|---|---|---|---|")
    for m in results["measurements"]:
        notes = ""
        if "max_rss_mb" in m:
            notes += f"max RSS {m['max_rss_mb']} MB; "
        if "tests_passed" in m:
            notes += f"{m['tests_passed']} tests passed; "
        if "expected_output" in m:
            notes += f"output {m['expected_output']}; "
        if "fixture_bytes" in m:
            notes += f"fixture {m['fixture_bytes']} B; "
        print(f"| {m['name']} | {m['samples']} | {m['p50']} {m['unit']} "
              f"| {m['min']} | {m['max']} | {m['mean']} | {notes.strip()} |")
    print()
    print(f"gates: {results['gates']}")
    if failures:
        print("FAILURES:")
        for f in failures:
            print(f"  - {f}")
        return 1
    print("all gates and measurements passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
