# Ferra v4.10.1 — Release Notes

> **Prepared 2026-12-16, not yet published.** Tag + release creation
> are Dat's manual steps. The agent did not push to GitHub, did not
> tag, and did not create a release. The numbers below were all
> measured in this run. v4.10.1 is a bug-fix patch on top of the
> (also not yet released) v4.10.0 stdlib batch; see
> `docs/design/V4.10.md` and `docs/self-hosting/PORT-V4.10.md` for
> that batch.

## 1. The bug

Taking a reference to a `String` field of a struct and passing it
as a function argument miscompiled:

```ferra
struct User {
    name: String,
    age: i32,
}

fn show(s: &String) {
    println!("{}", s.len());
}

fn main() {
    let u = User { name: String::from("hello"), age: 42 };
    show(&u.name); // printed 42, not 5
}
```

The callee saw a garbage length — the value of the neighbouring
field — and cloning or printing the string read out of bounds
(OOM abort / segfault depending on layout). The git package and
the FerBot libraries both hit this independently on Ferra
4.9/4.10; the workaround was to clone the field into a local
first (`let n = u.name.clone(); show(&n);`).

## 2. Root cause and fix

A `String` value is a single-slot heap pointer to its bytes, with
the length stored at `ptr - 8`. By convention a `&String` /
`&str` value **is** that heap pointer: `&local_string`, `&v[i]`
for a `Vec<String>`, and `&temporary` all lower to the pointer
itself. The field case in IR lowering (`lower_ref` in
`src/ir.rs`, `ir_lower_ref` in `ferra-src-clean/ir_lower.fer`)
was the exception: it passed the address of the field's stack
slot (or `ptr + offset` for a field behind a `&T`), so the
callee read the slot next to the field as the string length.

The fix loads the field value and returns it as a `&str`,
mirroring the other borrow forms, in both compilers. The same
representation bug in the trait-method fallback receiver path
(`&self` on a lowered `String` temp took the temp's address) is
fixed the same way. This covers `&s.name`, `&mut s.name`,
nested fields (`&o.inner.name`), tuple fields (`&t.0`), fields
behind a reference (`fn f(u: &User) { show(&u.name); }`), and
trait methods on a String field (`u.name.shout()`).

No language or API change: programs that used the
clone-into-local workaround keep working unchanged and can drop
the clone.

Regression fixture: `tests/ref_string_field.fer`, asserted by
`e2e_ref_string_field` in `src/main.rs` under both the direct
ELF emitter and `--emit-asm`, and built/run under the
Ferra-written stage-2 compiler during re-bootstrap verification.

## 3. Verified numbers (2026-12-16)

- Reproduction before the fix: the fixture printed garbage
  lengths (e.g. `show 42` for a 5-byte string whose neighbouring
  field was 42) and aborted with `out of memory` (exit 101).
  After the fix it prints the expected output identically under
  the Rust compiler (direct ELF and `--emit-asm`) and under the
  Ferra-written stage-1 and stage-2 compilers.
- `cargo test` (serial, `--test-threads=1`): bin suite
  565 passed / 0 failed (564 before + the new
  `e2e_ref_string_field`). Integration suites: dns 2, json 2,
  lsp 17, regex 2, registry 8, tls 25, ui 9 passed; http 8/9 —
  `fmt_check_new_files` fails on `packages/crypto/src/lib.fer`
  not being `ferra fmt`-clean (the parallel crypto team's
  commit `3ee2f15`, not this change); crypto 10/12 —
  `crypto_basic` / `crypto_basic_asm` OOM-killed on this shared
  host, the same pre-existing failure recorded for the v4.9.0
  and v4.10.0 runs (a lone retry of `crypto_basic` also OOM'd).
- `tests/fib.fer` prints 55 and `examples/wc.fer` prints
  `4 13 75`, under both the Rust compiler and stage-2.
- Re-bootstrap: stage-1 (Rust-built) builds stage-2, stage-2
  builds stage-3; `cmp` stage-2 vs stage-3 byte-identical,
  6,699,256 bytes, SHA-256
  `f3430240d7aaefddd19e67df874899b750d23d708ab39031df01d9ad11249845`.
  Rust compiler, stage-1, stage-2 and stage-3 all report
  `ferra 4.10.1`.

## 4. Manual publish steps (Dat)

```sh
git tag v4.10.1
git push origin main v4.10.1
# then create the GitHub release for v4.10.1
```

Both compilers report `ferra 4.10.1` (`--version`).
