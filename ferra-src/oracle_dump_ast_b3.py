# Oracle: compares the Ferra loader+expand dump (test_loader_expand.fer -- dump) against
# Rust `ferra check --dump-ast` (post-expand) as quoted-string sequences per item.
# Run from the repo root: python3 ferra-src/oracle_dump_ast_b3.py <files...> -- also
# usable as a re-run of the B3 verification: see ferra-src/test_loader_expand.fer.
# Note: the Ferra item regex allows an optional `pub ` prefix (generated method fns
# of `pub impl` blocks print as `pub Fn`).
import re, subprocess, sys
STR_RE = re.compile(r'"((?:[^"\\]|\\.)*)"')
RUST_ITEM_RE = re.compile(r"^        (Fn|Struct|Enum|Const|Mod|Impl|Trait)\(", re.M)
FERRA_ITEM_RE = re.compile(r'^  (?:pub )?(Fn|Struct|Enum|Const|Mod|Impl|Trait) "', re.M)
def qs(text):
    return [bytes(m.group(1), "utf-8").decode("unicode_escape") for m in STR_RE.finditer(text)]
def split_items(text, item_re):
    starts = [m.start() for m in item_re.finditer(text)]
    if not starts: return []
    starts.append(len(text))
    out = []
    for i in range(len(starts)-1):
        chunk = text[starts[i]:starts[i+1]]
        m = item_re.match(chunk)
        out.append((m.group(1), qs(chunk)))
    return out
def rust_items(path):
    out = subprocess.run(["./target/debug/ferra", "check", path, "--dump-ast"], capture_output=True, text=True)
    text = out.stdout
    cut = text.find("    visibility:")
    if cut >= 0: text = text[:cut]
    return split_items(text, RUST_ITEM_RE)
def ferra_items(path):
    out = subprocess.run(["cargo", "run", "-q", "--", "run", "ferra-src/test_loader_expand.fer", "--", "dump", path], capture_output=True, text=True)
    text = out.stdout
    nl = text.find("\n")
    if nl >= 0: text = text[nl+1:]
    return split_items(text, FERRA_ITEM_RE)
files = sys.argv[1:]
matched = 0
for path in files:
    r = rust_items(path); f = ferra_items(path)
    ok = True
    if len(r) != len(f):
        print(f"DIFF  {path}: {len(r)} rust items vs {len(f)} ferra items"); ok = False
    else:
        for (rk, rs), (fk, fs) in zip(r, f):
            if rk != fk or rs != fs:
                ok = False
                print(f"DIFF  {path} item {rs[0] if rs else '?'}: rust kind {rk} vs ferra {fk}")
                for i,(x,y) in enumerate(zip(rs, fs)):
                    if x != y:
                        print(f"      first diff at string {i}: rust {x!r} vs ferra {y!r}"); break
                else:
                    print(f"      length differs: rust {len(rs)} strings vs ferra {len(fs)}")
    if ok:
        matched += 1
        print(f"MATCH {path} ({len(r)} items)")
print(f"{matched}/{len(files)} fixtures structurally match (quoted-string sequences, post-expand)")
