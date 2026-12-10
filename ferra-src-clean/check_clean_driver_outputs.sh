#!/bin/sh
# check_clean_driver_outputs.sh — clean-rebuild shell harness for the
# Ferra driver (B8), adapted from ferra-src/check_driver_outputs.sh
# (see REBUILD.md §1.4).
#
# Changes vs the original:
#   S1=./ferra-src-clean/clean-stage1
#   S1OUT=/tmp/clean_stage1_driver_out
#   test_driver.fer / test_lexer.fer paths -> the clean copies
#   /tmp scratch names prefixed `clean_` / `clean_stage1_`
# OUT is UNCHANGED (ferra-src/driver_out): the verbatim
# test_driver.fer hard-codes that path for its build cases, so the
# harness must look there. The binaries are deterministic build
# outputs — the clean run's files were verified byte-identical
# (sha256) to the incremental lineage's before this harness was
# first run. (REBUILD.md §1.4 suggests OUT=ferra-src-clean/clean_out,
# but that would make §1 look where the driver never writes.)
#
# What it does (Ferra v1.0 has no process spawning, so none of
# this can live in `test_driver.fer`):
#   1. Runs the binaries `test_driver.fer` built into
#      `ferra-src/driver_out/` and compares their stdout / exit
#      codes against the expected values (hello, fib = 55,
#      wc = 4 13 75, fizzbuzz first/last lines).
#   2. Diffs clean-stage1 CLI output against the Rust CLI where the
#      two must agree exactly: `--version`, `check` ok lines,
#      `--dump-ir` (byte-identical), `--dump-tokens` token lines
#      (identical; the stage-1 run appends the `ok:` line because
#      the pipeline continues after dumping).
#   3. Compares `--dump-ast` structurally (ordered
#      double-quoted strings, as in `oracle_dump_ast.py`):
#      byte-identical output is impossible by design — the
#      Ferra printer is hand-written, the Rust dump is Rust
#      `Debug` — so the harness compares the quoted-string
#      sequences, dropping the Ferra header line and the Rust
#      `visibility:` map (nondeterministic order).
#   4. Checks stage-1 error output contains the expected
#      Ferra-form message. NOTE: this is an assertion, not a
#      diff against the Rust CLI, because the two differ by
#      design in three places (see `driver.fer` header):
#        * type/borrow errors carry the REAL column in Ferra
#          (mismatch 2:5, unknown-var 2:13, use-after-move 4:5)
#          while Rust reports column 1;
#        * lex/parse errors print `at <file>:<line>:<col>` in
#          Ferra vs `at <line>:<col> in <file>` in Rust;
#        * a missing module names the path as constructed
#          (relative spelling, real `mod`-name column) in Ferra
#          vs a canonicalized absolute path with column 1 in Rust.
#   5. Builds the required fixtures with the clean-stage1 binary
#      and runs them (hello, fib, fizzbuzz, wc).
#   6. Builds `test_driver.fer` with the clean-stage1 binary and
#      runs the built binary from the shell (slow — stage-1
#      compiling the 1,089-item test driver takes several
#      minutes; allow ~15 minutes total for this section).
#
# Usage (from the repo root):
#   ferra-src-clean/check_clean_driver_outputs.sh
# Requires: the Rust-built `./target/debug/ferra` (or `cargo`
# on PATH), `ferra-src-clean/clean-stage1`, python3. Exit code 0
# when every check passes.

set -u
cd "$(dirname "$0")/.." || exit 1

RUST=./target/debug/ferra
S1=./ferra-src-clean/clean-stage1
OUT=ferra-src/driver_out
S1OUT=/tmp/clean_stage1_driver_out

pass=0
fail=0
ok() { echo "MATCH $1"; pass=$((pass + 1)); }
bad() { echo "FAIL $1"; fail=$((fail + 1)); }

mkdir -p "$OUT" "$S1OUT" ferra-src/codegen_out

if [ ! -x "$RUST" ]; then
    echo "building the Rust compiler first (cargo build)..."
    cargo build -q || { echo "FAIL cargo build"; exit 1; }
fi
if [ ! -x "$S1" ]; then
    echo "FAIL stage-1 binary missing: $S1 (build clean-stage1 first, see REBUILD.md §1.3)"
    exit 1
fi

# --- 1. Binaries built by test_driver.fer (Rust ferra run) ---
if [ ! -x "$OUT/hello" ] || [ ! -x "$OUT/fib" ] || [ ! -x "$OUT/wc" ]; then
    echo "building test_driver outputs first (cargo run -q -- run ferra-src-clean/test_driver.fer)..."
    cargo run -q -- run ferra-src-clean/test_driver.fer > /tmp/clean_driver_harness_run.txt 2>&1 || { echo "FAIL test_driver run"; tail -n 20 /tmp/clean_driver_harness_run.txt; exit 1; }
fi

run_one() {
    # run_one <binary> <expected-stdout> <name> [args...]
    bin=$1; want=$2; name=$3; shift 3
    got=$("$bin" "$@" 2>/tmp/clean_harness_stderr.txt); rc=$?
    if [ "$rc" != "0" ]; then bad "$name: exit $rc"; return; fi
    if [ "$got" != "$want" ]; then bad "$name: stdout '$got' != '$want'"; return; fi
    if [ -s /tmp/clean_harness_stderr.txt ]; then bad "$name: unexpected stderr"; return; fi
    ok "$name"
}

run_one "$OUT/hello" "hello, ferra" "driver-out-hello"
run_one "$OUT/fib" "55" "driver-out-fib"
run_one "$OUT/wc" "4 13 75" "driver-out-wc" examples/wc_input.txt
# fizzbuzz via the stage-1 binary below (driver_out has no fizzbuzz).

# --- 2. Stage-1 vs Rust CLI: exact-match cases ---
if [ "$("$S1" --version)" = "$("$RUST" --version)" ]; then ok "s1-version"; else bad "s1-version"; fi

for f in examples/hello.fer tests/fib.fer tests/impl_methods.fer; do
    if [ "$("$S1" check "$f" 2>&1)" = "$("$RUST" check "$f" 2>&1)" ]; then ok "s1-check-ok $f"; else bad "s1-check-ok $f"; fi
done

for f in examples/hello.fer tests/fib.fer; do
    if "$S1" check "$f" --dump-ir > /tmp/clean_harness_s1_ir.txt 2>&1 && "$RUST" check "$f" --dump-ir > /tmp/clean_harness_rust_ir.txt 2>&1 && cmp -s /tmp/clean_harness_s1_ir.txt /tmp/clean_harness_rust_ir.txt; then
        ok "s1-dump-ir $f"
    else
        bad "s1-dump-ir $f"
    fi
done

# --dump-tokens: token lines must be identical; the stage-1 run
# appends the trailing `ok:` line (pipeline continues), the
# test_lexer dump does not, so compare the token lines only.
"$S1" check examples/hello.fer --dump-tokens > /tmp/clean_harness_s1_tok.txt 2>&1
cargo run -q -- run ferra-src-clean/test_lexer.fer -- examples/hello.fer 2>/dev/null | grep -v '^built ' > /tmp/clean_harness_rust_tok.txt
grep -v '^ok: ' /tmp/clean_harness_s1_tok.txt > /tmp/clean_harness_s1_tok_only.txt
if cmp -s /tmp/clean_harness_s1_tok_only.txt /tmp/clean_harness_rust_tok.txt; then ok "s1-dump-tokens hello"; else bad "s1-dump-tokens hello"; fi

# --- 3. --dump-ast: structural comparison (quoted strings) ---
python3 - "$S1" "$RUST" <<'PYEOF'
import re, subprocess, sys
s1, rust = sys.argv[1], sys.argv[2]
def quoted(text):
    return re.findall(r'"(?:[^"\\]|\\.)*"', text)
def check(path):
    a = subprocess.run([s1, "check", path, "--dump-ast"], capture_output=True, text=True).stdout
    b = subprocess.run([rust, "check", path, "--dump-ast"], capture_output=True, text=True).stdout
    # Drop the Ferra header line (no Rust counterpart).
    a_lines = [ln for ln in a.splitlines() if not ln.startswith("Program ")]
    a_q = quoted("\n".join(a_lines))
    # Cut the Rust visibility map (nondeterministic order).
    b = b.split("visibility:")[0]
    b_q = quoted(b)
    if a_q == b_q:
        print(f"MATCH s1-dump-ast {path}")
        return 0
    print(f"FAIL s1-dump-ast {path}: {len(a_q)} vs {len(b_q)} quoted strings")
    for i, (x, y) in enumerate(zip(a_q, b_q)):
        if x != y:
            print(f"  first diff at {i}: ferra {x} vs rust {y}")
            break
    return 1
rc = 0
for f in ["examples/hello.fer", "tests/fib.fer"]:
    rc += check(f)
sys.exit(rc)
PYEOF
if [ "$?" = "0" ]; then pass=$((pass + 2)); else fail=$((fail + 2)); fi

# --- 4. Stage-1 error output (Ferra form, asserted not diffed) ---
expect_err() {
    # expect_err <file> <substring> <name>
    out=$("$S1" check "$1" 2>&1); rc=$?
    case "$out" in
        *"$2"*) if [ "$rc" = "1" ]; then ok "$3"; else bad "$3: exit $rc"; fi ;;
        *) bad "$3: got '$out'" ;;
    esac
}
expect_err tests/type_errors/mismatch.fer "error: mismatched types in \`let x\`: expected \`i32\`, found \`&str\` at tests/type_errors/mismatch.fer:2:5" "s1-err-mismatch"
expect_err tests/ownership_errors/use_after_move.fer "error: use of moved value \`s\` (moved at line 3) at tests/ownership_errors/use_after_move.fer:4:5" "s1-err-use-after-move"
expect_err ferra-src/driver_cases/parse_error.fer "error: expected expression, found ';' at ferra-src/driver_cases/parse_error.fer:1:25" "s1-err-parse"
expect_err ferra-src/driver_cases/lex_error.fer "error: unterminated string at ferra-src/driver_cases/lex_error.fer:2:14" "s1-err-lex"
expect_err ferra-src/loader_cases/missing/main.fer "error: cannot find module \`nope\` (looked for ferra-src/loader_cases/missing/nope.fer) at ferra-src/loader_cases/missing/main.fer:1:5" "s1-err-missing-module"

# --- 5. Stage-1 builds the required fixtures, then runs them ---
"$S1" build examples/hello.fer --output "$S1OUT/hello" > /dev/null 2>&1
"$S1" build tests/fib.fer --output "$S1OUT/fib" > /dev/null 2>&1
"$S1" build tests/fizzbuzz.fer --output "$S1OUT/fizzbuzz" > /dev/null 2>&1
"$S1" build examples/wc.fer --output "$S1OUT/wc" > /dev/null 2>&1
run_one "$S1OUT/hello" "hello, ferra" "s1-fixture-hello"
run_one "$S1OUT/fib" "55" "s1-fixture-fib"
run_one "$S1OUT/wc" "4 13 75" "s1-fixture-wc" examples/wc_input.txt
fb_lines=$("$S1OUT/fizzbuzz" | wc -l)
fb_first=$("$S1OUT/fizzbuzz" | head -n 3 | tr '\n' ' ')
if [ "$fb_lines" = "100" ] && [ "$fb_first" = "1 2 Fizz " ]; then ok "s1-fixture-fizzbuzz"; else bad "s1-fixture-fizzbuzz: $fb_lines lines, first '$fb_first'"; fi

# --- 6. test_driver.fer under stage-1 (slow) ---
# NOTE: stage-1 `run` only BUILDS (the Ferra driver cannot
# execute programs), so build with stage-1 and then execute
# the built binary from the shell.
echo "building test_driver.fer with stage-1 (this takes several minutes)..."
timeout 900 "$S1" build ferra-src-clean/test_driver.fer --output /tmp/clean_stage1_test_driver > /tmp/clean_harness_s1_driver_build.txt 2>&1
if [ "$?" != "0" ]; then
    bad "s1-test-driver-build"; cat /tmp/clean_harness_s1_driver_build.txt
else
    echo "running the stage-1-built test_driver (this takes a few minutes)..."
    timeout 600 /tmp/clean_stage1_test_driver > /tmp/clean_harness_s1_driver.txt 2>&1
    rc=$?
    if [ "$rc" = "0" ] && grep -q "DRIVER: 94 passed, 0 failed" /tmp/clean_harness_s1_driver.txt; then
        ok "s1-test-driver-94-94"
    else
        bad "s1-test-driver (rc=$rc)"; tail -n 10 /tmp/clean_harness_s1_driver.txt
    fi
fi

echo "DRIVER-HARNESS: $pass matched, $fail mismatched"
[ "$fail" -gt 0 ] && exit 1
exit 0
