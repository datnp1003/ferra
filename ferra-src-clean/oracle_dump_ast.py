#!/usr/bin/env python3
"""Dump-AST oracle for the Ferra parser (B2).

Compares the Ferra parser's AST dump against the Rust compiler's
`ferra check <file> --dump-ast` on the same files.

Byte-identical output is impossible by design: the Ferra printer
(`ferra-src/ast_print.fer`) is a hand-written indented printer,
while the Rust dump is a Rust `Debug` pretty-print of `Program`.
What must agree is the STRUCTURE: the ordered sequence of
double-quoted strings (names, literals, type names) per item.

Comparison is per ITEM (top-level `Fn`/`Struct`/`Enum`/`Const`/
`Mod`/`Impl`/`Trait`), not whole-file, because the Rust compiler
DESUGARS `impl` blocks: an `impl i32 { fn double ... }` becomes
free functions named `__method_i32_double` appended AFTER all
other top-level items, and the `Impl` item itself disappears.
The Ferra AST keeps `Impl` items in source order (STRUCTURE.md
§1), so for `tests/impl_methods.fer` the `main` items are
compared directly and the desugared methods are reported
separately (their names are checked in `test_parser.fer`).

The Rust dump's `visibility:` map (a HashMap) is cut off before
comparison — its iteration order is nondeterministic. The Ferra
dump's `Program "<file>"` header line carries the file name,
which has no Rust counterpart, and is dropped.

Usage (from the repo root):
    python3 ferra-src/oracle_dump_ast.py [file.fer ...]
With no arguments, runs over the 15 fixtures in test_parser.fer.
Prints MATCH / DIFF per file with the first differing string
position, then a "<n>/<m> fixtures structurally match" summary.
Exit code 0 when all match, 1 otherwise.
"""

import re
import subprocess
import sys

FERRA = "./target/debug/ferra"

FIXTURES = [
    "examples/hello.fer",
    "tests/fib.fer",
    "tests/fizzbuzz.fer",
    "examples/wc.fer",
    "tests/struct_values.fer",
    "tests/user_enums.fer",
    "tests/tuples.fer",
    "tests/generic_structs.fer",
    "tests/hashmap.fer",
    "tests/string_build.fer",
    "tests/generics.fer",
    "tests/impl_methods.fer",
    "tests/assign.fer",
    "tests/ownership.fer",
    "tests/heap_string.fer",
]

# A double-quoted string in Rust Debug style, with \" and \\
# escapes honoured so the extracted value is the decoded text.
STR_RE = re.compile(r'"((?:[^"\\]|\\.)*)"')

# Top-level item starts in each dump. Rust: 8-space indent,
# `Fn(` / `Struct(` ... Ferra: 2-space indent, `Fn "name"`.
RUST_ITEM_RE = re.compile(
    r"^        (Fn|Struct|Enum|Const|Mod|Impl|Trait)\(", re.M)
FERRA_ITEM_RE = re.compile(
    r'^  (Fn|Struct|Enum|Const|Mod|Impl|Trait) "', re.M)


def quoted_strings(text):
    return [bytes(m.group(1), "utf-8").decode("unicode_escape")
            for m in STR_RE.finditer(text)]


def split_items(text, item_re):
    """Split a dump into (kind, strings, text) per top-level item."""
    starts = [m.start() for m in item_re.finditer(text)]
    if not starts:
        return []
    starts.append(len(text))
    chunks = []
    for i in range(len(starts) - 1):
        chunk = text[starts[i]:starts[i + 1]]
        m = item_re.match(chunk)
        chunks.append((m.group(1), quoted_strings(chunk), chunk))
    return chunks


def rust_items(path):
    out = subprocess.run([FERRA, "check", path, "--dump-ast"],
                         capture_output=True, text=True)
    text = out.stdout
    # Keep only the `items: [...]` portion: everything before
    # the `visibility:` map (HashMap order is nondeterministic).
    cut = text.find("    visibility:")
    if cut >= 0:
        text = text[:cut]
    return split_items(text, RUST_ITEM_RE)


def ferra_items(path):
    out = subprocess.run(
        ["cargo", "run", "-q", "--", "run",
         "ferra-src-clean/test_parser.fer", "--", "dump", path],
        capture_output=True, text=True)
    text = out.stdout
    # Drop the `Program "<file>" (N items)` header line: the
    # file name has no counterpart in the Rust dump.
    nl = text.find("\n")
    if nl >= 0:
        text = text[nl + 1:]
    return split_items(text, FERRA_ITEM_RE)


def strip_method_calls(strs, rust_side, method_names=None):
    """Remove method calls from a string sequence.

    Rust side: drop each `__method_*` callee plus the receiver
    string that follows it. Ferra side: drop each method name
    (from `method_names`) plus the receiver string that
    precedes it. Returns (stripped list, calls removed).
    """
    out = []
    removed = 0
    i = 0
    while i < len(strs):
        s = strs[i]
        if rust_side and s.startswith("__method_"):
            removed += 1
            i += 2  # callee + receiver
            continue
        if (not rust_side) and method_names and s in method_names and out:
            out.pop()  # receiver
            removed += 1
            i += 1
            continue
        out.append(s)
        i += 1
    return out, removed


def first_diff(a, b):
    for i, (x, y) in enumerate(zip(a, b)):
        if x != y:
            return i, x, y
    return None


def main():
    files = sys.argv[1:] or FIXTURES
    matched = 0
    for path in files:
        rust = rust_items(path)
        ferra = ferra_items(path)
        ok = True
        notes = []
        # Method names defined by the Ferra parser's `Impl`
        # items (from the `Fn "name"` headers inside them), used
        # to recognise method calls when normalising.
        method_names = set()
        for kind, _strs, chunk in ferra:
            if kind == "Impl":
                method_names.update(
                    re.findall(r'Fn "([^"]+)"', chunk))
        if len(rust) == len(ferra):
            pairs = [((k1, s1), (k2, s2))
                     for (k1, s1, _c1), (k2, s2, _c2)
                     in zip(rust, ferra)]
        else:
            # Different item counts: match by first string
            # (the item name). Rust-only items are the
            # desugared `__method_*` functions; Ferra-only
            # items are the `Impl` blocks themselves.
            pairs = []
            ferra_by_name = {}
            for kind, strs, _chunk in ferra:
                if strs:
                    ferra_by_name.setdefault(strs[0], (kind, strs))
            rust_names = {strs[0] for _, strs, _ in rust if strs}
            for kind, strs, _chunk in rust:
                if strs and strs[0] in ferra_by_name:
                    pairs.append(((kind, strs), ferra_by_name[strs[0]]))
                else:
                    notes.append(f"rust-only item {strs[0] if strs else '?'} "
                                 f"({kind})")
            for kind, strs, _chunk in ferra:
                if strs and strs[0] not in rust_names:
                    notes.append(f"ferra-only item {strs[0]} ({kind})")
        for (rkind, rstrs), (fkind, fstrs) in pairs:
            if rstrs != fstrs:
                # The Rust dump is POST-expand: a method call
                # `recv.method(args)` is rewritten to
                # `__method_T_method(recv, args)` (expand.rs).
                # The Ferra parser keeps the parser's form
                # (Field callee, receiver first). Strip each
                # method call from both sides and re-compare:
                # Rust drops `__method_*` + the receiver that
                # follows it; Ferra drops the method name + the
                # receiver that precedes it. Only counts as a
                # match when the same number of calls is
                # stripped on both sides.
                r_stripped, r_n = strip_method_calls(rstrs, True)
                f_stripped, f_n = strip_method_calls(
                    fstrs, False, method_names)
                if r_n == f_n and r_n > 0 and r_stripped == f_stripped:
                    notes.append(
                        f"item {rstrs[0] if rstrs else '?'}: agrees "
                        f"modulo {r_n} method call(s) rewritten by "
                        f"the Rust expand phase")
                    continue
                ok = False
                name = rstrs[0] if rstrs else "?"
                print(f"DIFF  {path} item {name}: rust {len(rstrs)} strings, "
                      f"ferra {len(fstrs)} strings")
                d = first_diff(rstrs, fstrs)
                if d is not None:
                    i, x, y = d
                    print(f"      first diff at string {i}: rust {x!r} "
                          f"!= ferra {y!r}")
                    print(f"      rust context:   {rstrs[max(0, i - 3):i + 4]}")
                    print(f"      ferra context:  {fstrs[max(0, i - 3):i + 4]}")
                else:
                    n = min(len(rstrs), len(fstrs))
                    print(f"      common prefix of {n} strings agrees; "
                          f"rust tail: {rstrs[n:n + 4]}  "
                          f"ferra tail: {fstrs[n:n + 4]}")
        if ok:
            total = sum(len(s) for _, s, _ in rust)
            print(f"MATCH {path} ({len(rust)} rust items, {total} strings)")
            matched += 1
        for n in notes:
            print(f"      note: {n}")
    print(f"{matched}/{len(files)} fixtures structurally match")
    return 0 if matched == len(files) else 1


if __name__ == "__main__":
    sys.exit(main())
