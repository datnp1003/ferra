#!/bin/sh
# check_port_e2e.sh — P7 e2e: V2.0.md §8.1 T1–T7 + §8.2 negatives
# 1–16, Rust compiler vs Ferra-written compiler, plus v3.4
# (registry/git deps, publish, clean, incremental builds),
# v4.3.1 ([features], optional deps, cfg gating) and v4.5
# (#[test], ferra test, assert!/assert_eq!, run_capture).
#
# Usage: sh ferra-src-clean/check_port_e2e.sh
#   FERRA_BIN — Ferra-written compiler under test
#               (default ./ferra-src-clean/clean-stage1; P8 re-runs
#               it with FERRA_BIN=./ferra-src-clean/port-stage2)
#   E2E_WORK  — scratch dir (default /tmp/ferra-port-e2e)
# Requires: ./target/debug/ferra (Rust), $FERRA_BIN.
#
# Method: every fixture is built twice in mirrored dirs
# ($WORK/rust/<case> and $WORK/s1/<case>); combined stdout+stderr
# and the exit code are compared after normalising the two dir
# prefixes to @DIR@. Built binaries are executed and their stdout
# compared byte-for-byte. Lockfiles are compared with cmp.
#
# Stream note: the Ferra driver prints errors to stdout
# (println!), Rust prints them to stderr — same text, different
# stream, by design (see driver.fer header). Comparing combined
# output keeps the text comparison exact without chasing the
# stream difference.
#
# Known divergences (asserted, not diffed vs Rust):
# - `ferra run` in project mode: Rust executes the built binary
#   and prints its output; the Ferra driver cannot execute
#   (G50, no process spawning) and prints the shell-command note
#   instead. The note is asserted exactly.
# - T8 (Windows --target) is not applicable: the Ferra driver
#   has no --target (G51).
# - `ferra build` on a lib-only package resolves and writes
#   ferra.lock before failing ("has no binary targets"), in both
#   compilers; the lockfile it writes is compared too.
# - `ferra add --git`: Rust verifies the URL + ref with
#   `git ls-remote` (silent on success); the Ferra driver
#   cannot spawn git and adds the entry unverified, with a
#   note. The note and the identical manifest are asserted.
# - Git builds: the Ferra driver is cache-only, so the harness
#   copies the Rust side's git cache into the s1 home before
#   the compared build (same checkout content, same checksum).
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
RUST="$ROOT/target/debug/ferra"
S1="${FERRA_BIN:-$ROOT/ferra-src-clean/clean-stage1}"
WORK="${E2E_WORK:-/tmp/ferra-port-e2e}"
PASS=0
FAIL=0
ok() { PASS=$((PASS+1)); echo "MATCH $1"; }
bad() { FAIL=$((FAIL+1)); echo "FAIL $1"; }

[ -x "$RUST" ] || { echo "FAIL rust compiler missing: $RUST (run cargo build first)"; exit 1; }
[ -x "$S1" ] || { echo "FAIL ferra compiler missing: $S1 (build it first, or set FERRA_BIN)"; exit 1; }
rm -rf "$WORK"
mkdir -p "$WORK/rust" "$WORK/s1" "$WORK/tmp"

# norm <file>: replace both mirrored dir prefixes with @DIR@.
norm() { sed -e "s|$WORK/rust|@DIR@|g" -e "s|$WORK/s1|@DIR@|g" "$1"; }

# run_case <name> <reldir> -- <ferra args...>
# Run both compilers with the same args, cwd = <reldir> inside
# each mirrored tree; compare combined output + exit code.
run_case() {
    _name=$1; _rel=$2; shift 2
    [ "$1" = "--" ] && shift
    (cd "$WORK/rust/$_rel" && "$RUST" "$@" >"$WORK/tmp/r.out" 2>&1; echo $? >"$WORK/tmp/r.code")
    (cd "$WORK/s1/$_rel" && "$S1" "$@" >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
    norm "$WORK/tmp/r.out" >"$WORK/tmp/r.norm"
    norm "$WORK/tmp/s.out" >"$WORK/tmp/s.norm"
    if cmp -s "$WORK/tmp/r.code" "$WORK/tmp/s.code" && cmp -s "$WORK/tmp/r.norm" "$WORK/tmp/s.norm"; then
        ok "$_name"
    else
        bad "$_name"
        echo "--- rust (code $(cat "$WORK/tmp/r.code")):"; head -8 "$WORK/tmp/r.norm"
        echo "--- s1 (code $(cat "$WORK/tmp/s.code")):"; head -8 "$WORK/tmp/s.norm"
    fi
}

# run_case_noloc <name> <reldir> -- <args...>: like run_case
# but strips the trailing error location before comparing, so
# the MESSAGE text must match exactly while the location may
# differ. Locations differ by design in three documented ways:
# - typecheck errors: Rust reports the current item's start
#   (1:1); the Ferra driver reports the real call-site column
#   (P5 notes, "Ferra convention is real columns");
# - loader errors: Rust uses paths relative to the package dir
#   (src/main.fer); the Ferra loader records absolute paths;
# - parse errors: Rust renders `at <line>:<col> in <file>`,
#   Ferra renders `at <file>:<line>:<col>` (test_driver.fer
#   header documents the format difference).
run_case_noloc() {
    _name=$1; _rel=$2; shift 2
    [ "$1" = "--" ] && shift
    (cd "$WORK/rust/$_rel" && "$RUST" "$@" >"$WORK/tmp/r.out" 2>&1; echo $? >"$WORK/tmp/r.code")
    (cd "$WORK/s1/$_rel" && "$S1" "$@" >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
    norm "$WORK/tmp/r.out" | sed -E -e 's/ at [^ ]+:[0-9]+:[0-9]+$//' -e 's/ at [0-9]+:[0-9]+ in [^ ]+$//' >"$WORK/tmp/r.norm"
    norm "$WORK/tmp/s.out" | sed -E -e 's/ at [^ ]+:[0-9]+:[0-9]+$//' -e 's/ at [0-9]+:[0-9]+ in [^ ]+$//' >"$WORK/tmp/s.norm"
    if cmp -s "$WORK/tmp/r.code" "$WORK/tmp/s.code" && cmp -s "$WORK/tmp/r.norm" "$WORK/tmp/s.norm"; then
        ok "$_name"
    else
        bad "$_name"
        echo "--- rust (code $(cat "$WORK/tmp/r.code")):"; head -8 "$WORK/tmp/r.norm"
        echo "--- s1 (code $(cat "$WORK/tmp/s.code")):"; head -8 "$WORK/tmp/s.norm"
    fi
}

# run_bin <name> <relbin> [args...]: execute the binary built by
# each compiler (same relative path in both trees) and compare
# stdout + exit code byte-for-byte.
run_bin() {
    _name=$1; _bin=$2; shift 2
    "$WORK/rust/$_bin" "$@" >"$WORK/tmp/r.out" 2>&1; echo $? >"$WORK/tmp/r.code"
    "$WORK/s1/$_bin" "$@" >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code"
    if cmp -s "$WORK/tmp/r.code" "$WORK/tmp/s.code" && cmp -s "$WORK/tmp/r.out" "$WORK/tmp/s.out"; then
        ok "$_name"
    else
        bad "$_name"
        echo "--- rust bin:"; cat "$WORK/tmp/r.out" | head -5
        echo "--- s1 bin:"; cat "$WORK/tmp/s.out" | head -5
    fi
}

# cmp_lock <name> <reldir>: the two ferra.lock files must be
# byte-identical (no absolute paths in lockfiles).
cmp_lock() {
    if cmp -s "$WORK/rust/$1/ferra.lock" "$WORK/s1/$1/ferra.lock"; then ok "$2-lockfile"; else
        bad "$2-lockfile"; diff "$WORK/rust/$1/ferra.lock" "$WORK/s1/$1/ferra.lock" | head -10
    fi
}

# cp_fixture <src-dir> <name>: copy a checked-in fixture into
# both mirrored trees.
cp_fixture() {
    cp -r "$ROOT/tests/packages/$1" "$WORK/rust/$2"
    cp -r "$ROOT/tests/packages/$1" "$WORK/s1/$2"
}

# mkpkg <dir> <name> <version> <deps-or-empty> <lib-or-empty> <bin-or-empty>
# Write a package dir. Bodies are passed as files: use mkpkg_file
# below for bodies with newlines; this helper takes single-line
# bodies via printf %b (callers pass \n escapes).
mkpkg() {
    _d=$1; _n=$2; _v=$3; _deps=$4; _lib=$5; _bin=$6
    mkdir -p "$_d/src"
    {
        printf '[package]\nname = "%s"\nversion = "%s"\n' "$_n" "$_v"
        [ -n "$_deps" ] && printf '\n%b' "$_deps"
        [ -n "$_lib" ] && printf '\n[lib]\n'
    } >"$_d/ferra.toml"
    [ -n "$_lib" ] && printf '%b' "$_lib" >"$_d/src/lib.fer"
    [ -n "$_bin" ] && printf '%b' "$_bin" >"$_d/src/main.fer"
}

# mirror <name>: copy $WORK/rust/<name> to $WORK/s1/<name>.
mirror() { cp -r "$WORK/rust/$1" "$WORK/s1/$1"; }

# ---------- §8.1 T1: text-utils CLI ----------
cp_fixture t1-text-utils t1
run_case t1-build t1/app -- build
cmp_lock t1/app t1
run_bin t1-output t1/app/target/app
run_case t1-second-build t1/app -- build
run_case t1-check t1/app -- check
run_case t1-locked t1/app -- build --locked
# --locked rebuild must be byte-identical (deterministic rebuild).
cp "$WORK/s1/t1/app/target/app" "$WORK/tmp/app.before"
(cd "$WORK/s1/t1/app" && "$S1" build --locked >/dev/null 2>&1)
if cmp -s "$WORK/tmp/app.before" "$WORK/s1/t1/app/target/app"; then ok "t1-locked-rebuild-identical"; else bad "t1-locked-rebuild-identical"; fi
# `ferra run`: Rust prints 42; the Ferra driver prints the note.
(cd "$WORK/s1/t1/app" && "$S1" run >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
if [ "$(cat "$WORK/tmp/s.code")" = "0" ] && grep -q "note: the Ferra driver cannot execute the built program.*run it from the shell: target/app$" "$WORK/tmp/s.out"; then
    ok "t1-run-note"
else
    bad "t1-run-note"; cat "$WORK/tmp/s.out"
fi

# ---------- §8.1 T2: diamond ----------
cp_fixture t2-diamond t2
run_case t2-build t2/a -- build
run_bin t2-output t2/a/target/a
if [ "$(grep -c 'name = "d"' "$WORK/s1/t2/a/ferra.lock")" = "1" ]; then ok "t2-one-d-in-lockfile"; else bad "t2-one-d-in-lockfile"; fi
cmp_lock t2/a t2

# ---------- §8.1 T3: workspace ----------
cp_fixture t3-workspace t3
run_case t3-virtual-no-p t3 -- build
run_case t3-p-wc t3 -- build -p wc
run_bin t3-wc-output t3/target/wc
run_case t3-workspace t3 -- build --workspace
run_case t3-check-workspace t3 -- check --workspace
cmp_lock t3 t3
# Workspace lockfile is deterministic across rebuilds.
cp "$WORK/s1/t3/ferra.lock" "$WORK/tmp/lock1"
rm "$WORK/s1/t3/ferra.lock"
(cd "$WORK/s1/t3" && "$S1" build --workspace >/dev/null 2>&1)
if cmp -s "$WORK/tmp/lock1" "$WORK/s1/t3/ferra.lock"; then ok "t3-lockfile-deterministic"; else bad "t3-lockfile-deterministic"; diff "$WORK/tmp/lock1" "$WORK/s1/t3/ferra.lock"; fi

# ---------- §8.1 T4: name collisions ----------
cp_fixture t4-collisions t4
run_case t4-build t4/app -- build
run_bin t4-output t4/app/target/app
cmp_lock t4/app t4

# ---------- §8.1 T5: multi-bin ----------
cp_fixture t5-multibin t5
run_case t5-build t5/tool -- build
run_bin t5-tool-a t5/tool/target/tool-a
run_bin t5-tool-b t5/tool/target/tool-b
run_case t5-run-no-bin t5/tool -- run
(cd "$WORK/s1/t5/tool" && "$S1" run --bin tool-b >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
if [ "$(cat "$WORK/tmp/s.code")" = "0" ] && grep -q "run it from the shell: target/tool-b$" "$WORK/tmp/s.out"; then
    ok "t5-run-bin-note"
else
    bad "t5-run-bin-note"; cat "$WORK/tmp/s.out"
fi
run_case t5-check t5/tool -- check

# ---------- §8.1 T6: new / init / add ----------
# Run the whole flow under each compiler in a fresh dir, then
# compare per-command outputs + exit codes and the source trees.
t6_run() {
    # <side> <dir> <tag> -- <ferra args...>
    _side=$1; _dir=$2; _tag=$3; shift 3
    [ "$1" = "--" ] && shift
    if [ "$_side" = "rust" ]; then _bin="$RUST"; else _bin="$S1"; fi
    (cd "$WORK/$_side/t6/$_dir" && "$_bin" "$@" >"$WORK/tmp/t6-$_side-$_tag.out" 2>&1; echo $? >"$WORK/tmp/t6-$_side-$_tag.code")
}
mkdir -p "$WORK/rust/t6" "$WORK/s1/t6" "$WORK/rust/t6/empty" "$WORK/s1/t6/empty"
for _side in rust s1; do
    t6_run "$_side" . new -- new hello
    t6_run "$_side" . new-lib -- new --lib my-lib
    t6_run "$_side" hello add -- add my-lib --path ../my-lib
    t6_run "$_side" hello build -- build
    t6_run "$_side" empty init -- init
done
_t6_ok=1
for _tag in new new-lib add build init; do
    if ! cmp -s "$WORK/tmp/t6-rust-$_tag.out" "$WORK/tmp/t6-s1-$_tag.out" || ! cmp -s "$WORK/tmp/t6-rust-$_tag.code" "$WORK/tmp/t6-s1-$_tag.code"; then
        _t6_ok=0; echo "t6 $_tag differs:"; diff "$WORK/tmp/t6-rust-$_tag.out" "$WORK/tmp/t6-s1-$_tag.out" | head -6
    fi
done
if [ "$_t6_ok" = "1" ]; then ok "t6-outputs"; else bad "t6-outputs"; fi
# Source trees (excluding target/ and ferra.lock) must match.
if diff -r --exclude=target --exclude=ferra.lock "$WORK/rust/t6/hello" "$WORK/s1/t6/hello" >/dev/null 2>&1 \
    && diff -r --exclude=target --exclude=ferra.lock "$WORK/rust/t6/my-lib" "$WORK/s1/t6/my-lib" >/dev/null 2>&1 \
    && diff -r --exclude=target --exclude=ferra.lock "$WORK/rust/t6/empty" "$WORK/s1/t6/empty" >/dev/null 2>&1; then
    ok "t6-trees"
else
    bad "t6-trees"; diff -r --exclude=target --exclude=ferra.lock "$WORK/rust/t6" "$WORK/s1/t6" | head -10
fi
# The new package builds and runs under both compilers.
run_bin t6-hello-output t6/hello/target/hello
# `ferra add` preserved the rest of hello/ferra.toml: the
# dependency line is the only addition (checked via diff -r
# above: the files are identical, and the line is present).
if grep -q 'my-lib = { path = "../my-lib" }' "$WORK/s1/t6/hello/ferra.toml"; then ok "t6-add-line"; else bad "t6-add-line"; fi

# ---------- §8.1 T7: lockfile behaviour ----------
cp_fixture t1-text-utils t7
# Delete the lockfile, --locked must fail (not-found).
run_case t7-locked-no-lockfile t7/app -- build --locked
# Regenerate, bump the dep 0.1.0 -> 0.1.1, --locked must fail (stale).
(cd "$WORK/rust/t7/app" && "$RUST" build >/dev/null 2>&1)
(cd "$WORK/s1/t7/app" && "$S1" build >/dev/null 2>&1)
sed -i 's/version = "0.1.0"/version = "0.1.1"/' "$WORK/rust/t7/text-utils/ferra.toml" "$WORK/s1/t7/text-utils/ferra.toml"
run_case t7-locked-stale t7/app -- build --locked
run_case t7-rebuild t7/app -- build
run_case t7-locked-ok t7/app -- build --locked
cmp_lock t7/app t7
# Lockfile format: sorted, version = 1, path+ sources.
if grep -q '^version = 1$' "$WORK/s1/t7/app/ferra.lock" \
    && grep -F 'source = "path+."' "$WORK/s1/t7/app/ferra.lock" \
    && grep -F 'source = "path+../text-utils"' "$WORK/s1/t7/app/ferra.lock"; then
    ok "t7-lockfile-format"
else
    bad "t7-lockfile-format"; cat "$WORK/s1/t7/app/ferra.lock"
fi

# ---------- §8.2 negatives 1–6, 13, 14 (resolve / manifest) ----------
# Each fixture is generated in both trees, then `ferra build`
# (or check) is compared Rust-vs-S1 exactly.
gen_neg() { # <name>: create $WORK/rust/<name> and $WORK/s1/<name>
    mkdir -p "$WORK/rust/$1" "$WORK/s1/$1"
}
# 1. Version mismatch: app requires ^0.2.0, disk has 0.1.0.
gen_neg neg1
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg1/text-utils" "text-utils" "0.1.0" "" 'pub fn double(x: i32) -> i32 { x * 2 }\n' ""
    mkpkg "$WORK/$_side/neg1/app" "app" "0.1.0" '[dependencies]\ntext-utils = { path = "../text-utils", version = "^0.2.0" }\n' "" 'fn main() { println!("{}", text_utils::double(21)); }\n'
done
run_case neg1-version-mismatch neg1/app -- build
# 2. Version conflict: b wants d ^0.1.0, c wants d ^0.2.0.
gen_neg neg2
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg2/d" "d" "0.1.0" "" 'pub fn value() -> i32 { 7 }\n' ""
    mkpkg "$WORK/$_side/neg2/b" "b" "0.1.0" '[dependencies]\nd = { path = "../d", version = "^0.1.0" }\n' 'pub fn get() -> i32 { d::value() }\n' ""
    mkpkg "$WORK/$_side/neg2/c" "c" "0.1.0" '[dependencies]\nd = { path = "../d", version = "^0.2.0" }\n' 'pub fn get() -> i32 { d::value() }\n' ""
    mkpkg "$WORK/$_side/neg2/a" "a" "0.1.0" '[dependencies]\nb = { path = "../b" }\nc = { path = "../c" }\n' "" 'fn main() { println!("{}", b::get()); }\n'
done
run_case neg2-version-conflict neg2/a -- build
# 3. Missing manifest: dep is a bare dir of .fer files.
gen_neg neg3
for _side in rust s1; do
    mkdir -p "$WORK/$_side/neg3/plain/src"
    printf 'pub fn x() -> i32 { 1 }\n' >"$WORK/$_side/neg3/plain/src/lib.fer"
    mkpkg "$WORK/$_side/neg3/app" "app" "0.1.0" '[dependencies]\nplain = { path = "../plain" }\n' "" 'fn main() {}\n'
done
run_case neg3-missing-manifest neg3/app -- build
# 4. Missing path: dep dir does not exist.
gen_neg neg4
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg4/app" "app" "0.1.0" '[dependencies]\nghost = { path = "../ghost" }\n' "" 'fn main() {}\n'
done
run_case neg4-missing-path neg4/app -- build
# 5. Circular package dependency a -> b -> a.
gen_neg neg5
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg5/a" "a" "0.1.0" '[dependencies]\nb = { path = "../b" }\n' "" 'fn main() {}\n'
    mkpkg "$WORK/$_side/neg5/b" "b" "0.1.0" '[dependencies]\na = { path = "../a" }\n' 'pub fn f() -> i32 { 1 }\n' ""
done
run_case neg5-circular neg5/a -- build
# 6. Same name, different paths: two dirs both named d.
gen_neg neg6
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg6/d1" "d" "0.1.0" "" 'pub fn value() -> i32 { 7 }\n' ""
    mkpkg "$WORK/$_side/neg6/d2" "d" "0.1.0" "" 'pub fn value() -> i32 { 8 }\n' ""
    mkpkg "$WORK/$_side/neg6/e" "e" "0.1.0" '[dependencies]\nd = { path = "../d2" }\n' 'pub fn get() -> i32 { d::value() }\n' ""
    mkpkg "$WORK/$_side/neg6/app" "app" "0.1.0" '[dependencies]\nd = { path = "../d1" }\ne = { path = "../e" }\n' "" 'fn main() {}\n'
done
run_case neg6-same-name-diff-paths neg6/app -- build
# 13. Bad manifests (six variants; `ferra check` in the dir).
gen_neg neg13a
for _side in rust s1; do
    mkdir -p "$WORK/$_side/neg13a/app/src"
    printf '[package]\nname = "app"\nversion = "0.1.0"\nfoo = "bar"\n' >"$WORK/$_side/neg13a/app/ferra.toml"
    printf 'fn main() {}\n' >"$WORK/$_side/neg13a/app/src/main.fer"
done
run_case neg13a-unknown-field neg13a/app -- check
gen_neg neg13b
for _side in rust s1; do
    mkdir -p "$WORK/$_side/neg13b/app/src"
    printf '[package]\nname = "app"\nversion = "0.1.0"\n\n[weird]\nx = 1\n' >"$WORK/$_side/neg13b/app/ferra.toml"
    printf 'fn main() {}\n' >"$WORK/$_side/neg13b/app/src/main.fer"
done
run_case neg13b-unknown-section neg13b/app -- check
gen_neg neg13c
for _side in rust s1; do
    mkdir -p "$WORK/$_side/neg13c/app/src"
    printf '[package]\nname = "app"\nname = "app2"\nversion = "0.1.0"\n' >"$WORK/$_side/neg13c/app/ferra.toml"
    printf 'fn main() {}\n' >"$WORK/$_side/neg13c/app/src/main.fer"
done
run_case neg13c-duplicate-key neg13c/app -- check
gen_neg neg13d
for _side in rust s1; do
    mkdir -p "$WORK/$_side/neg13d/app/src"
    printf '[package]\nname = "app"\nversion = "abc"\n' >"$WORK/$_side/neg13d/app/ferra.toml"
    printf 'fn main() {}\n' >"$WORK/$_side/neg13d/app/src/main.fer"
done
run_case neg13d-bad-version neg13d/app -- check
gen_neg neg13e
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg13e/text-utils" "text-utils" "0.1.0" "" 'pub fn double(x: i32) -> i32 { x * 2 }\n' ""
    mkpkg "$WORK/$_side/neg13e/app" "app" "0.1.0" '[dependencies]\ntext-utils = { path = "../text-utils", version = "~1.2.3" }\n' "" 'fn main() {}\n'
done
run_case neg13e-tilde-req neg13e/app -- check
gen_neg neg13f
for _side in rust s1; do
    mkdir -p "$WORK/$_side/neg13f/app/src"
    printf '[package]\nname = "app"\nversion = "0.1.0-alpha"\n' >"$WORK/$_side/neg13f/app/ferra.toml"
    printf 'fn main() {}\n' >"$WORK/$_side/neg13f/app/src/main.fer"
done
run_case neg13f-prerelease neg13f/app -- check
# 14. Duplicate normalized name: text-utils + text_utils.
gen_neg neg14
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg14/text-utils" "text-utils" "0.1.0" "" 'pub fn double(x: i32) -> i32 { x * 2 }\n' ""
    mkpkg "$WORK/$_side/neg14/text_utils" "text_utils" "0.1.0" "" 'pub fn double(x: i32) -> i32 { x * 2 }\n' ""
    mkpkg "$WORK/$_side/neg14/app" "app" "0.1.0" '[dependencies]\ntext-utils = { path = "../text-utils" }\ntext_utils = { path = "../text_utils" }\n' "" 'fn main() {}\n'
done
run_case neg14-dup-normalized neg14/app -- build
# 15. --locked with a stale lockfile: covered by T7
# (t7-locked-stale above).
# 16. No manifest in project mode: empty temp dir.
gen_neg neg16
run_case neg16-no-manifest neg16 -- build

# ---------- §8.2 negatives 7–12 (typecheck / loader) ----------
# 7. Private cross-package access.
gen_neg neg7
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg7/text-utils" "text-utils" "0.1.0" "" 'pub fn double(x: i32) -> i32 { x * 2 }\nfn secret() -> i32 { 1 }\n' ""
    mkpkg "$WORK/$_side/neg7/app" "app" "0.1.0" '[dependencies]\ntext-utils = { path = "../text-utils" }\n' "" 'fn main() { println!("{}", text_utils::secret()); }\n'
done
run_case_noloc neg7-private neg7/app -- check
# 8. Transitive dependency not visible.
gen_neg neg8
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg8/d" "d" "0.1.0" "" 'pub fn value() -> i32 { 7 }\n' ""
    mkpkg "$WORK/$_side/neg8/b" "b" "0.1.0" '[dependencies]\nd = { path = "../d" }\n' 'pub fn get() -> i32 { d::value() }\n' ""
    mkpkg "$WORK/$_side/neg8/app" "app" "0.1.0" '[dependencies]\nb = { path = "../b" }\n' "" 'fn main() { println!("{}", d::value()); }\n'
done
run_case_noloc neg8-not-a-dependency neg8/app -- check
# 9. Bare name does not leak across packages (hint).
gen_neg neg9
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg9/text-utils" "text-utils" "0.1.0" "" 'pub fn double(x: i32) -> i32 { x * 2 }\n' ""
    mkpkg "$WORK/$_side/neg9/app" "app" "0.1.0" '[dependencies]\ntext-utils = { path = "../text-utils" }\n' "" 'fn main() { println!("{}", double(21)); }\n'
done
run_case_noloc neg9-bare-name-hint neg9/app -- check
# 10. Ambiguous bare name: two modules define helper.
gen_neg neg10
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg10/app" "app" "0.1.0" "" "" 'mod cli;\nmod net;\nfn main() { println!("{}", helper()); }\n'
    printf 'pub fn helper() -> i32 { 1 }\n' >"$WORK/$_side/neg10/app/src/cli.fer"
    printf 'pub fn helper() -> i32 { 2 }\n' >"$WORK/$_side/neg10/app/src/net.fer"
done
run_case_noloc neg10-ambiguous neg10/app -- check
# 11. Module escapes its package.
gen_neg neg11
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg11/app" "app" "0.1.0" "" "" 'mod ../../outside;\nfn main() {}\n'
    printf 'pub fn f() -> i32 { 1 }\n' >"$WORK/$_side/neg11/outside.fer"
done
run_case_noloc neg11-module-escapes neg11/app -- check
# 12. Library defines fn main.
gen_neg neg12
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg12/text-utils" "text-utils" "0.1.0" "" 'fn main() {}\npub fn f() -> i32 { 1 }\n' ""
done
run_case_noloc neg12-lib-main neg12/text-utils -- check

# 11s. Module escapes via SYMLINK (the true §8.2 case 11,
# Rust `project_module_outside_package_is_error`): Rust rejects
# it; the Ferra loader is lexical and cannot see through
# symlinks (G22 blind spot, documented) — it loads the module
# and checks ok. Assert the divergence exactly as documented.
gen_neg neg11s
for _side in rust s1; do
    mkpkg "$WORK/$_side/neg11s/app" "app" "0.1.0" "" "" 'mod other;\nfn main() { println!("{}", other::f()); }\n'
    printf 'pub fn f() -> i32 { 1 }\n' >"$WORK/$_side/neg11s/outside.fer"
    ln -s ../../outside.fer "$WORK/$_side/neg11s/app/src/other.fer"
done
(cd "$WORK/rust/neg11s/app" && "$RUST" check >"$WORK/tmp/r.out" 2>&1; echo $? >"$WORK/tmp/r.code")
(cd "$WORK/s1/neg11s/app" && "$S1" check >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
if [ "$(cat "$WORK/tmp/r.code")" != "0" ] && grep -q "resolves outside the package directory" "$WORK/tmp/r.out" && [ "$(cat "$WORK/tmp/s.code")" = "0" ]; then
    ok "neg11-symlink-divergence"
else
    bad "neg11-symlink-divergence"
    echo "--- rust (code $(cat "$WORK/tmp/r.code")):"; head -5 "$WORK/tmp/r.out"
    echo "--- s1 (code $(cat "$WORK/tmp/s.code")):"; head -5 "$WORK/tmp/s.out"
fi

# ---------- v3.4: registry / git deps, publish, clean, incremental ----------
# Fixtures under $WORK/<side>/v34/. All --ferra-home / --registry
# args are RELATIVE (../../home, ../../reg) so both sides run
# the same command line; the Rust compiler's default home is
# $HOME/.ferra and the Ferra driver's is ./.ferra, so every
# build passes --ferra-home explicitly (a bare `ferra build`
# would otherwise write into the real user home on the Rust
# side and ./.ferra on the Ferra side).
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v34/shout/src" "$WORK/$_side/v34/app/src"
    printf '[package]\nname = "shout"\nversion = "0.2.0"\ndescription = "shout lib"\n\n[lib]\n' >"$WORK/$_side/v34/shout/ferra.toml"
    printf 'pub fn shout() -> i32 { 42 }\n' >"$WORK/$_side/v34/shout/src/lib.fer"
    printf '[package]\nname = "app"\nversion = "0.1.0"\n' >"$WORK/$_side/v34/app/ferra.toml"
    printf 'fn main() { println!("{}", shout::shout()); }\n' >"$WORK/$_side/v34/app/src/main.fer"
done
run_case v34-publish v34/app -- publish --manifest-path ../shout/ferra.toml --registry ../../reg
run_case v34-add-registry v34/app -- add shout --version ^0.2.0 --registry ../../reg
# The add wrote the registry line into both manifests.
if grep -q 'shout = { version = "^0.2.0", registry = "../../reg" }' "$WORK/s1/v34/app/ferra.toml"; then ok "v34-add-line"; else bad "v34-add-line"; fi
run_case v34-build v34/app -- build --ferra-home ../../home
cmp_lock v34/app v34
run_bin v34-output v34/app/target/app
run_case v34-second-build v34/app -- build --ferra-home ../../home
run_case v34-offline v34/app -- build --offline --ferra-home ../../home
run_case v34-offline-empty v34/app -- build --offline --ferra-home ../../empty-home
# Publish --dry-run of a newer version writes nothing.
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v34/shout3/src"
    sed 's/version = "0.2.0"/version = "0.3.0"/' "$WORK/$_side/v34/shout/ferra.toml" >"$WORK/$_side/v34/shout3/ferra.toml"
    cp "$WORK/$_side/v34/shout/src/lib.fer" "$WORK/$_side/v34/shout3/src/lib.fer"
done
run_case v34-publish-dry-run v34/app -- publish --manifest-path ../shout3/ferra.toml --registry ../../reg --dry-run
if [ ! -d "$WORK/s1/v34/reg/shout-0.3.0" ] && [ ! -d "$WORK/rust/v34/reg/shout-0.3.0" ]; then ok "v34-dry-run-writes-nothing"; else bad "v34-dry-run-writes-nothing"; fi

# ---------- v3.4: git dependencies ----------
# A local git repo per side (same content; commit hashes may
# differ — the lockfile records the ref, not the hash).
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v34/whisper/src" "$WORK/$_side/v34/app2/src"
    printf '[package]\nname = "whisper"\nversion = "0.2.0"\n\n[lib]\n' >"$WORK/$_side/v34/whisper/ferra.toml"
    printf 'pub fn say() -> i32 { 7 }\n' >"$WORK/$_side/v34/whisper/src/lib.fer"
    printf '[package]\nname = "app2"\nversion = "0.1.0"\n' >"$WORK/$_side/v34/app2/ferra.toml"
    printf 'fn main() { println!("{}", whisper::say()); }\n' >"$WORK/$_side/v34/app2/src/main.fer"
    (cd "$WORK/$_side/v34/whisper" && git init -q && git add -A && git -c user.email=test@example.com -c user.name=test commit -qm "whisper 0.2.0" && git tag v0.2.0)
done
# `ferra add --git`: asserted divergence — Rust verifies with
# `git ls-remote` (silent); the Ferra driver cannot spawn git
# and adds the entry unverified, with a note.
(cd "$WORK/rust/v34/app2" && "$RUST" add whisper --git ../whisper --tag v0.2.0 >"$WORK/tmp/r.out" 2>&1; echo $? >"$WORK/tmp/r.code")
(cd "$WORK/s1/v34/app2" && "$S1" add whisper --git ../whisper --tag v0.2.0 >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
if [ "$(cat "$WORK/tmp/r.code")" = "0" ] && [ "$(cat "$WORK/tmp/s.code")" = "0" ] \
    && grep -q "added dependency 'whisper' to ferra.toml" "$WORK/tmp/r.out" \
    && grep -q "note: git dependency '../whisper' added without remote verification; 'ferra build' will verify it" "$WORK/tmp/s.out" \
    && grep -q "added dependency 'whisper' to ferra.toml" "$WORK/tmp/s.out" \
    && cmp -s "$WORK/rust/v34/app2/ferra.toml" "$WORK/s1/v34/app2/ferra.toml"; then
    ok "v34-git-add-divergence"
else
    bad "v34-git-add-divergence"
    echo "--- rust:"; cat "$WORK/tmp/r.out"; echo "--- s1:"; cat "$WORK/tmp/s.out"
    diff "$WORK/rust/v34/app2/ferra.toml" "$WORK/s1/v34/app2/ferra.toml"
fi
# The Rust build populates its git cache; the Ferra driver is
# cache-only, so copy the checkout into the s1 home, then
# remove both targets so the compared build starts clean.
# NOTE: from v34/app2, `../../home` is $WORK/<side>/home
# (app2 is three levels below $WORK), so the cache lives
# under $WORK/rust/home, not $WORK/rust/v34/home.
(cd "$WORK/rust/v34/app2" && "$RUST" build --ferra-home ../../home >/dev/null 2>&1)
if [ -d "$WORK/rust/home/cache/git" ]; then
    mkdir -p "$WORK/s1/home/cache/git"
    cp -r "$WORK/rust/home/cache/git/." "$WORK/s1/home/cache/git/"
    ok "v34-git-cache-populated"
else
    bad "v34-git-cache-populated"
fi
rm -rf "$WORK/rust/v34/app2/target" "$WORK/s1/v34/app2/target"
# The populate build also wrote the rust lockfile; remove it
# too, so the compared build writes it (and prints
# "ferra.lock updated") on both sides.
rm -f "$WORK/rust/v34/app2/ferra.lock"
run_case v34-git-build v34/app2 -- build --ferra-home ../../home
cmp_lock v34/app2 v34-git
run_bin v34-git-output v34/app2/target/app2
run_case v34-git-second-build v34/app2 -- build --ferra-home ../../home
run_case v34-git-offline v34/app2 -- build --offline --ferra-home ../../home

# ---------- v3.4: clean ----------
run_case v34-clean v34/app -- clean
run_case v34-clean-again v34/app -- clean
run_case v34-clean-cache v34/app -- clean --cache --ferra-home ../../home
# The cache is gone: a build must re-fetch from the registry.
run_case v34-rebuild-after-clean v34/app -- build --ferra-home ../../home

# ---------- v4.0: async/dyn/assoc/defaults/generic trait methods/Condvar/impl Trait ----------
# The 10 fixtures from tests/ (the same programs the Rust e2e
# tests in src/main.rs run): each is built by both compilers
# and the built binary is executed; stdout + exit code must
# match byte-for-byte. Negative cases use `check` with the
# location stripped (the two compilers report different
# columns for the same error — the port convention).
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v40"
    for _f in async_basic async_two async_sleep dyn_basic dyn_mut traits_assoc traits_default traits_generic_method condvar_basic impl_trait_basic; do
        cp "$ROOT/tests/$_f.fer" "$WORK/$_side/v40/$_f.fer"
    done
done
for _f in async_basic async_two async_sleep dyn_basic dyn_mut traits_assoc traits_default traits_generic_method condvar_basic impl_trait_basic; do
    run_case "v40-$_f-build" v40 -- build "$_f.fer" --output "$_f"
    run_bin "v40-$_f-run" "v40/$_f"
done
# Negatives (one per feature area; same programs as the Rust
# e2e_v40_*_negative tests in src/main.rs).
for _side in rust s1; do
    cat >"$WORK/$_side/v40/neg-await.fer" <<'EOF'
async fn f() -> i32 { return 1; }
fn main() { let x = f().await; println!("{}", x); }
EOF
    cat >"$WORK/$_side/v40/neg-dyn-objsafe.fer" <<'EOF'
trait T { fn m(self) -> i32; }
fn f(x: dyn T) -> i32 { return x.m(); }
fn main() { println!("x"); }
EOF
    cat >"$WORK/$_side/v40/neg-dyn-spawn.fer" <<'EOF'
trait Show { fn show(&self) -> i32; }
impl Show for i32 { fn show(&self) -> i32 { return *self + 0; } }
fn take(d: dyn Show) -> i32 { return d.show(); }
fn main() { let d: dyn Show = 1; let h = std::thread::spawn(take, d); println!("{}", h.join()); }
EOF
    cat >"$WORK/$_side/v40/neg-cv-wait.fer" <<'EOF'
fn main() { let cv = Condvar::new(); let g = cv.wait(42); println!("x"); }
EOF
    cat >"$WORK/$_side/v40/neg-impl-param.fer" <<'EOF'
trait Show { fn show(&self) -> i32; }
fn f(x: impl Show) -> i32 { return x.show(); }
fn main() { println!("x"); }
EOF
done
run_case_noloc v40-neg-await v40 -- check neg-await.fer
run_case_noloc v40-neg-dyn-objsafe v40 -- check neg-dyn-objsafe.fer
run_case_noloc v40-neg-dyn-spawn v40 -- check neg-dyn-spawn.fer
run_case_noloc v40-neg-cv-wait v40 -- check neg-cv-wait.fer
run_case_noloc v40-neg-impl-param v40 -- check neg-impl-param.fer

# ---------- v4.2: net extensions (IPv6, shutdown, try_clone, timeouts, nonblocking, local_addr, read_bytes, read_up_to, unix_now) ----------
# The 11 fixtures from tests/ (the same programs the Rust e2e
# tests in src/main.rs run): each is built by both compilers
# and the built binary is executed; stdout + exit code must
# match byte-for-byte.
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v42"
    for _f in net_ipv6_echo net_shutdown net_try_clone net_timeouts net_nonblocking net_local_addr net_addr_invalid fs_read_bytes fs_read_up_to time_now; do
        cp "$ROOT/tests/$_f.fer" "$WORK/$_side/v42/$_f.fer"
    done
done
for _f in net_ipv6_echo net_shutdown net_try_clone net_timeouts net_nonblocking net_local_addr net_addr_invalid fs_read_bytes fs_read_up_to time_now; do
    run_case "v42-$_f-build" v42 -- build "$_f.fer" --output "$_f"
    run_bin "v42-$_f-run" "v42/$_f"
done

# ---------- v4.3.1: [features] (docs/design/V4.3.1.md) ----------
# Checked-in T6 features fixture: default build (optional dep
# absent), --features secure (dep:tls on), --locked exactness,
# unknown feature error, --no-default-features, --all-features.
cp_fixture t6-features feat
run_case feat-default-build feat/app -- build
cmp_lock feat/app feat-default
run_bin feat-default-output feat/app/target/app
run_case feat-secure-build feat/app -- build --features secure
cmp_lock feat/app feat-secure
run_bin feat-secure-output feat/app/target/app
run_case feat-locked-ok feat/app -- build --locked --features secure
run_case feat-locked-mismatch feat/app -- build --locked
run_case feat-unknown feat/app -- build --features nope
run_case feat-no-default feat/app -- build --no-default-features
cmp_lock feat/app feat-no-default
run_bin feat-no-default-output feat/app/target/app
run_case feat-all feat/app -- build --all-features
cmp_lock feat/app feat-all
run_bin feat-all-output feat/app/target/app
run_case feat-all-plus-no-default feat/app -- build --all-features --no-default-features
# Single-file cfg: --features is the enabled set.
for _side in rust s1; do
    mkdir -p "$WORK/$_side/feat-single"
    cat >"$WORK/$_side/feat-single/single.fer" <<'EOF'
#[cfg(feature = "x")]
fn v() -> i32 { 1 }
#[cfg(not(feature = "x"))]
fn v() -> i32 { 2 }
fn main() { println!("{}", v()); }
EOF
done
run_case feat-single-default feat-single -- build single.fer --output single
run_bin feat-single-default-output feat-single/single
run_case feat-single-x feat-single -- build single.fer --features x --output single
run_bin feat-single-x-output feat-single/single
run_case feat-single-no-default-flag feat-single -- build single.fer --no-default-features
# ferra add with feature keys (path dep validated pre-edit).
for _side in rust s1; do
    mkdir -p "$WORK/$_side/feat-add/app/src" "$WORK/$_side/feat-add/lib/src"
    printf '[package]\nname = "app"\nversion = "0.1.0"\n' >"$WORK/$_side/feat-add/app/ferra.toml"
    printf 'fn main() {}\n' >"$WORK/$_side/feat-add/app/src/main.fer"
    printf '[package]\nname = "lib"\nversion = "0.1.0"\n\n[lib]\n\n[features]\nx = []\n' >"$WORK/$_side/feat-add/lib/ferra.toml"
    printf 'pub fn f() -> i32 { 1 }\n' >"$WORK/$_side/feat-add/lib/src/lib.fer"
done
run_case feat-add-unknown feat-add/app -- add lib --path ../lib --features nope
run_case feat-add feat-add/app -- add lib --path ../lib --features x --no-default-features --optional
if cmp -s "$WORK/rust/feat-add/app/ferra.toml" "$WORK/s1/feat-add/app/ferra.toml"; then ok "feat-add-manifest"; else bad "feat-add-manifest"; diff "$WORK/rust/feat-add/app/ferra.toml" "$WORK/s1/feat-add/app/ferra.toml"; fi


# ---------- v4.5: unit tests (docs/design/V4.5.md) ----------
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v45-single"
    cp "$ROOT/tests/test_pass.fer" "$WORK/$_side/v45-single/pass.fer"
    cp "$ROOT/tests/test_fail.fer" "$WORK/$_side/v45-single/fail.fer"
    cp "$ROOT/tests/test_none.fer" "$WORK/$_side/v45-single/none.fer"
    cp "$ROOT/tests/test_compile_error.fer" "$WORK/$_side/v45-single/err.fer"
    cp "$ROOT/tests/test_excluded.fer" "$WORK/$_side/v45-single/excluded.fer"
    cp "$ROOT/tests/process_capture.fer" "$WORK/$_side/v45-single/capture.fer"
    printf '#[test]\nfn bad(x: i32) {}\nfn main() {}\n' >"$WORK/$_side/v45-single/badattr.fer"
    printf '#[test]\nstruct S { x: i32 }\nfn main() {}\n' >"$WORK/$_side/v45-single/badkind.fer"
done
run_case v45-test-pass v45-single -- test pass.fer
run_case v45-test-filter v45-single -- test pass.fer adds
run_case v45-test-fail v45-single -- test fail.fer
run_case v45-test-none v45-single -- test none.fer
# Diagnostic locations differ in format between the compilers
# (pre-existing); compare message + exit code only.
run_case_noloc v45-test-compile-error v45-single -- test err.fer
run_case v45-check-excludes-test v45-single -- check err.fer
run_case_noloc v45-test-badattr v45-single -- test badattr.fer
run_case_noloc v45-test-badkind v45-single -- test badkind.fer
run_case v45-test-usage-output v45-single -- test pass.fer --output x
run_case v45-test-usage-dashdash v45-single -- test pass.fer -- arg
run_case v45-test-usage-many v45-single -- test pass.fer a b
run_case v45-test-missing v45-single -- test missing.fer
# Normal build exclusion: failing test + marker string absent.
run_case v45-build-excluded v45-single -- build excluded.fer --output excluded
run_bin v45-excluded-output v45-single/excluded
if grep -q FERRA_TEST_MARKER_STRING "$WORK/s1/v45-single/excluded"; then bad "v45-marker-absent"; else ok "v45-marker-absent"; fi
# std::process::run_capture in a normal program.
run_case v45-build-capture v45-single -- build capture.fer --output capture
(cd "$WORK/rust/v45-single" && ./capture >"$WORK/tmp/r.out" 2>&1; echo $? >"$WORK/tmp/r.code")
(cd "$WORK/s1/v45-single" && ./capture >"$WORK/tmp/s.out" 2>&1; echo $? >"$WORK/tmp/s.code")
if cmp -s "$WORK/tmp/r.code" "$WORK/tmp/s.code" && cmp -s "$WORK/tmp/r.out" "$WORK/tmp/s.out" && cmp -s "$WORK/rust/v45-single/capture.txt" "$WORK/s1/v45-single/capture.txt"; then ok "v45-run-capture"; else bad "v45-run-capture"; cat "$WORK/tmp/r.out" "$WORK/tmp/s.out"; fi
# Package: lib + module + bin tests, cfg-gated test, --bin, filter.
for _side in rust s1; do
    mkdir -p "$WORK/$_side/v45-pkg/src"
    cat >"$WORK/$_side/v45-pkg/ferra.toml" <<'EOF'
[package]
name = "app"
version = "0.1.0"
edition = "1"

[features]
default = []
extra = []

[lib]

[[bin]]
name = "app"
path = "src/main.fer"

[dependencies]
EOF
    cat >"$WORK/$_side/v45-pkg/src/lib.fer" <<'EOF'
mod util;

pub fn add(a: i32, b: i32) -> i32 {
    return a + b;
}

#[test]
fn lib_adds() {
    assert_eq!(add(2, 3), 5);
}

#[cfg(feature = "extra")]
#[test]
fn gated() {
    assert!(true);
}
EOF
    printf '#[test]\nfn util_works() {\n    assert_eq!(1 + 1, 2);\n}\n' >"$WORK/$_side/v45-pkg/src/util.fer"
    cat >"$WORK/$_side/v45-pkg/src/main.fer" <<'EOF'
fn main() {
    println!("{}", app::add(2, 3));
}

#[test]
fn bin_runs() {
    assert!(true);
}
EOF
done
run_case v45-pkg-test v45-pkg -- test
cmp_lock v45-pkg v45-pkg
run_case v45-pkg-test-features v45-pkg -- test --features extra
run_case v45-pkg-test-bin v45-pkg -- test --bin app
run_case v45-pkg-test-filter v45-pkg -- test lib
run_case v45-pkg-build v45-pkg -- build
run_bin v45-pkg-output v45-pkg/target/app
if ls "$WORK/s1/v45-pkg/target" | grep -q ferra-test; then bad "v45-harness-cleaned"; else ok "v45-harness-cleaned"; fi


echo "E2E: $PASS passed, $FAIL failed"
if [ "$FAIL" -gt 0 ]; then exit 1; fi
exit 0
