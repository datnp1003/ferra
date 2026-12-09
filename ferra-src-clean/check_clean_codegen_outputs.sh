#!/bin/sh
# check_clean_codegen_outputs.sh — clean-rebuild companion harness for
# ferra-src-clean/test_codegen.fer (B8).
#
# Adapted from ferra-src/check_codegen_outputs.sh (see REBUILD.md §1.4).
# Changes vs the original: the Ferra test driver path is the clean copy
# (ferra-src-clean/test_codegen.fer); RUST_OUT is /tmp/clean_cg_rust_out.
# FERRA_OUT is UNCHANGED (ferra-src/codegen_out): the verbatim
# test_codegen.fer hard-codes that path (line 170), so the harness must
# look there. The binaries are deterministic build outputs — the clean
# run's files were verified byte-identical (sha256) to the incremental
# lineage's before this harness was first run.
#
# Ferra v1.0 has no process spawning (BOOTSTRAP.md G-17),
# so the Ferra driver cannot run the binaries it builds.
# This script does the execution half: it builds each
# fixture with the frozen Rust compiler, runs both the
# Rust-built binary and the Ferra-built binary from
# ferra-src/codegen_out/ (with an empty PATH, proving no
# `as`/`ld`/libc is involved), and diffs stdout and exit
# codes byte-for-byte.
#
# Usage (from the repo root):
#   mkdir -p ferra-src/codegen_out
#   ./target/debug/ferra run ferra-src-clean/test_codegen.fer
#   sh ferra-src-clean/check_clean_codegen_outputs.sh
set -u
cd "$(dirname "$0")/.." || exit 1
FERRA=./target/debug/ferra
FERRA_OUT=ferra-src/codegen_out
RUST_OUT=/tmp/clean_cg_rust_out
mkdir -p "$RUST_OUT"
pass=0
fail=0
run_one() {
    src="$1"; stem="$2"; arg="$3"
    "$FERRA" build "$src" --output "$RUST_OUT/$stem" >/dev/null 2>&1 || { echo "FAIL $stem: rust build failed"; fail=$((fail+1)); return; }
    # `timeout 10` bounds each run: a miscompiled binary that
    # loops forever must fail fast (rc 124) instead of hanging
    # the harness (this caught the B6 optimiser back-edge bug).
    if [ -n "$arg" ]; then
        timeout 10 env -i PATH= "$RUST_OUT/$stem" "$arg" > /tmp/clean_cg_rust_stdout.txt 2>/tmp/clean_cg_rust_stderr.txt; rc1=$?
        timeout 10 env -i PATH= "$FERRA_OUT/$stem" "$arg" > /tmp/clean_cg_ferra_stdout.txt 2>/tmp/clean_cg_ferra_stderr.txt; rc2=$?
    else
        timeout 10 env -i PATH= "$RUST_OUT/$stem" > /tmp/clean_cg_rust_stdout.txt 2>/tmp/clean_cg_rust_stderr.txt; rc1=$?
        timeout 10 env -i PATH= "$FERRA_OUT/$stem" > /tmp/clean_cg_ferra_stdout.txt 2>/tmp/clean_cg_ferra_stderr.txt; rc2=$?
    fi
    if [ "$rc1" != "$rc2" ]; then echo "FAIL $stem: exit code rust=$rc1 ferra=$rc2"; fail=$((fail+1)); return; fi
    if ! cmp -s /tmp/clean_cg_rust_stdout.txt /tmp/clean_cg_ferra_stdout.txt; then echo "FAIL $stem: stdout differs"; fail=$((fail+1)); return; fi
    if ! cmp -s /tmp/clean_cg_rust_stderr.txt /tmp/clean_cg_ferra_stderr.txt; then echo "FAIL $stem: stderr differs"; fail=$((fail+1)); return; fi
    echo "MATCH $stem (exit $rc1)"
    pass=$((pass+1))
}
run_one examples/hello.fer hello ""
run_one tests/fib.fer fib ""
run_one tests/fizzbuzz.fer fizzbuzz ""
run_one examples/wc.fer wc examples/wc_input.txt
run_one tests/struct_values.fer struct_values ""
run_one tests/user_enums.fer user_enums ""
run_one tests/tuples.fer tuples ""
run_one tests/generic_structs.fer generic_structs ""
run_one tests/hashmap.fer hashmap ""
run_one tests/string_build.fer string_build ""
run_one tests/impl_methods.fer impl_methods ""
run_one tests/generics.fer generics ""
run_one tests/ownership.fer ownership ""
run_one tests/heap_string.fer heap_string ""
run_one tests/heap_vec.fer heap_vec ""
run_one tests/heap_box.fer heap_box ""
echo "OUTPUT-COMPARE: $pass matched, $fail mismatched"
[ "$fail" -gt 0 ] && exit 1
exit 0
