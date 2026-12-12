# Ferra Dogfooding Notes

> Written 2026-12-09 while writing the first two real CLI tools in
> Ferra (`examples/grep.fer`, `examples/wordfreq.fer`) on top of
> Ferra v1.0 + the B0a/B0b/B0c gap-fill (struct/enum/tuple codegen,
> string building, `format!`, file writing, `HashMap`, `&self` on
> `Vec`, located codegen errors).
>
> This file records **only** missing features and limitations that
> were actually hit while writing those two tools, with the exact
> program and line context for each. Nothing here is invented or
> carried over from `docs/self-hosting/BOOTSTRAP.md` without being re-hit. Items are
> in priority order: what cost the most restructuring or the most
> hand-written code comes first.
>
> What worked without friction (for balance): `Result<T, String>`
> + `?` propagation, `std::fs::read_to_string`, `std::fs::write`,
> `format!`, `.split()` / `.contains()` / `.find()` / `.trim()`,
> `HashMap::new` / `.insert` / `.get` / `.contains`,
> `fn main() -> i32` exit codes, `char as i32` / `i32 as char`
> casts, `String::push(char)`, `Vec<i32>` index swaps, `for` over
> `Vec<String>`, `String == &str`, string indexing `s[i]`.

## The tools

- `examples/grep.fer` (+ `examples/grep_input.txt`) — fixed-string
  line search with `-i` / `-c` / `-n` / `--`, exit codes 0/1/2.
  Verified against system `grep`: same lines, same counts
  (`-c ferra` = 1, `-ci FERRA` = 5, `-n ferra` =
  `4:ferra compiles straight to machine code.`).
- `examples/wordfreq.fer` (+ `examples/wordfreq_input.txt`) — word
  frequency counter, top N, case-insensitive, ties by first-seen
  order. Counts verified against a system `tr`/`sort`/`uniq -c`
  pipeline (same multiset: `5 is`, `4 and`, `3 ferra/fast/safe/the`,
  `1 language/memory/compiler/compiles/code`).

Both tools build and run identically under the Rust compiler
(`./target/release/ferra`), `ferra-src-clean/clean-stage2` and
`clean-stage3`. `cargo test` stays at 175/175, `fib` = 55,
`wc` = 4 13 75.

## 1. (High) Borrow checker: a move in one branch is treated as a move on all paths — FIXED (v1.1; regression fixture v4.7)

**Hit in:** `examples/wordfreq.fer`, `count_word` (and the same
pattern in the scan loop).

The natural code moves the word into the map in one branch and
into the order list in the other:

```rust
fn count_word(m: &mut HashMap<String, i32>, words: &mut Vec<String>, w: String) {
    if m.contains(&w) {
        match m.get(&w) {
            Some(n) => { m.insert(w, n + 1); },   // moves w
            None => {},
        }
    } else {
        m.insert(w.to_string(), 1);               // uses w again
        words.push(w);                            // moves w
    }
}
```

Result (probe `/tmp/probe/p10.fer`, same shape):

```text
error: use of moved value `w` (moved at line 17) at ...:21:1
```

Minimal repro (probe `/tmp/probe/p11.fer`):

```rust
fn take(s: String) {}
fn main() {
    let args = std::env::args();
    let s = String::from("hi");
    if args.len() > 1 {
        take(s);              // moves s
    } else {
        println!("{}", s);    // ERROR: use of moved value `s`
    }
}
```

Only one branch ever executes, so the `else` use is safe — but the
checker rejects it. It does not join move-states per branch; a move
anywhere after a point poisons every later use on every path.

**Fixed:** flow-sensitive move analysis landed in v1.1 (SPEC
changelog); verified again in v4.7 in both compilers — the
minimal repro and the `count_word` shape compile and run, and
use-after-merge on a path where the value did move still
errors. Regression fixture: `tests/branch_move.fer`.

**Workaround used (at the time):** restructure so the move happens exactly once,
unconditionally, after the branch, and compute everything else with
borrows first:

```rust
fn count_word(m: &mut HashMap<String, i32>, words: &mut Vec<String>, w: String) {
    let mut n = 0;
    match m.get(&w) {
        Some(v) => { n = v + 1; },
        None => { n = 1; },
    }
    if n == 1 {
        words.push(w.to_string());   // a copy; w itself never moves here
    }
    m.insert(w, n);                  // the single unconditional move
}
```

The scan loop in `run` pays the same tax: it passes
`cur.to_string()` (a fresh copy per word) instead of moving `cur`,
then reassigns `cur = String::from("")`. Cost: one extra `String`
allocation per distinct word, plus code that reads less directly
than the branched version. Any v1.1 borrow-checker work should
join move-states at branch merges — this is the single most
unnatural restriction hit during dogfooding.

## 2. (High) No ordering on `String` (`<`, `<=`, `>`, `>=`)

**Hit in:** `examples/wordfreq.fer` (sorting) and the design of any
alphabetical tool.

```rust
let a = String::from("apple");
let b = String::from("banana");
println!("{}", a < b);
```

```text
error: cannot order values of type `String`; only numbers and `char` can be compared with `<`, `<=`, `>`, `>=` at ...:9:1
```

There is also no `.sort()` on `Vec<T>`. The consequence is that
`wordfreq` cannot sort words alphabetically at all, and even sorting
by count had to go through an indirection: it sorts a `Vec<i32>` of
indexes by looking counts up in the `HashMap`, because the words
themselves cannot be compared. An alphabetical listing needs a
hand-written byte-wise comparator — one was verified to work
(probe `/tmp/probe/p6.fer`: loop over `a[i]` / `b[i]` as `char`,
`<` / `>` on `char`, then length as tiebreak), but every program
that wants sorted strings must carry its own copy of it. A
`String: Ord` (or at least `<` on strings, plus a `Vec::sort_by`
free function) would remove a whole class of boilerplate.

## 3. (High) No case conversion, no case-insensitive matching, no `char` arithmetic

**Hit in:** `examples/grep.fer`, `-i` mode (`ci_char_eq`,
`ci_match_at`, `ci_contains` — ~30 lines of hand-written code).

There is no `.to_lowercase()` / `.to_uppercase()`, no
case-insensitive `contains`, and `char` arithmetic is rejected:

```rust
let c = '5';
let d = c - '0';
```

```text
error: cannot apply `-` to values of type `char`; only numbers support arithmetic at ...:4:1
```

What does work, and is the only bridge (verified in probes
`/tmp/probe/p2.fer`, `/tmp/probe/p13.fer`): cast to `i32`, do the
arithmetic, cast back, and build strings with `String::push`:

```rust
fn lower_char(c: char) -> char {
    let mut code = c as i32;
    if code >= 65 && code <= 90 {
        code += 32;
    }
    return code as char;
}
```

`grep -i` therefore re-implements substring search from scratch
instead of reusing `.contains()`, and `wordfreq` lowercases every
word character-by-character. A `to_lowercase()` / `to_uppercase()`
(or at minimum a `char::to_ascii_lowercase`-style helper) plus a
case-insensitive `contains` would delete ~30 lines from `grep` and
the per-character loop from `wordfreq`.

## 4. (Medium) No `HashMap` iteration — fixed v1.1 (`keys()`) + v4.7 (`values()`)

**Hit in:** `examples/wordfreq.fer` — the whole output stage.

`HashMap` has `.insert` / `.get` / `.contains` / `.remove` /
`.len` but no way to enumerate entries (SPEC §8 already documents
this). To print the frequencies, `wordfreq` keeps a second,
parallel structure — `words: Vec<String>` in first-seen order —
and looks every count back up with `m.get(&w)` at print time.
That is a second source of truth that must be kept in sync by hand
(`count_word` maintains both), and every map-driven listing needs
the same sidecar `Vec`. Either iteration (insertion order, which
the map already maintains internally) or a `.keys()` returning
`Vec<String>` would remove it.

## 5. (Medium) No stderr output (`eprintln!`)

**Hit in:** both tools, every error path.

Both tools report usage errors and unreadable files with
`println!`, i.e. on **stdout** — the same stream as their real
output. `grep: cannot open file` lands in the same pipe as matched
lines, so `grep ... | wc -l` counts the error as a match. The only
thing that writes to stderr today is `panic!`, which exits 101
with a panic prefix — wrong for a usage error. This is gap G-21
from `docs/self-hosting/BOOTSTRAP.md`, re-hit: an `eprintln!` (or a stderr `print!`)
is needed before any Ferra CLI can behave like a Unix tool.

## 6. (Medium) `ferra run` prints `built <path>` to stdout

**Hit in:** every verification run of both tools.

`ferra run examples/grep.fer -- ...` prints `built examples/grep`
on stdout before the program's own output. For a CLI whose stdout
is meant to be piped (`... | wc -l`, `... | sort`), that line is
corruption — the caller has to `ferra build` and run the binary
directly to get clean output. The `built ...` notice belongs on
stderr (or behind a `--quiet` flag).

## 7. (Low) `return` is not an expression, so it cannot be a bare match-arm body

**Hit in:** `examples/grep.fer:157`, `examples/wordfreq.fer:170`
(the `main` functions).

```rust
match run(&pattern, &file, ignore_case, count_only, show_numbers) {
    Ok(code) => return code,
    ...
}
```

```text
error: expected expression, found 'return' at 157:21
```

The fix is a one-line wrap — `Ok(code) => { return code; },` —
and `wc.fer` already shows the block form, but the error is
confusing: `return` is fine as a statement everywhere else, and
nothing in the `match` documentation says arm bodies must be
expressions-or-blocks. Accepting `return` (and other statements)
as an arm body, or improving the error message, would remove the
stumbling block.

## 8. (Low) No `.lines()`; `split("\n")` yields a trailing empty piece

**Hit in:** `examples/grep.fer`, `run` (the line loop).

A file ending in `\n` splits into a trailing `""` piece that is
not a real line, so `grep` needs an explicit skip:

```rust
if lineno == total && line.is_empty() {
    break;
}
```

A `.lines()` method (or `split` documented to drop the trailing
empty piece) would remove this edge case from every line-oriented
tool. Note the empty-line handling is otherwise correct: an empty
line in the middle of the file is a real line and is kept.

## 9. (Low) No obvious way to copy a `String` (`.to_string()` is the clone)

**Hit in:** `examples/wordfreq.fer`, `count_word` and the scan loop.

Duplicating a `String` requires `w.to_string()`, which reads as a
formatting conversion, not a copy — there is no `.clone()`. It
works (verified: `words.push(w.to_string())` then `m.insert(w, n)`
on the original), but it is non-obvious, and it is the only reason
`count_word` and the scan loop can satisfy the borrow checker
(see item 1). A `.clone()` method (or documenting `.to_string()`
as the copy operation) would make the intent clear.

## 10. (Low) No regex — `grep` is fixed-string only

**Hit in:** the design of `examples/grep.fer`.

There is no regex engine (SPEC: none in v1), so the tool matches
fixed substrings only: no `foo|bar`, no `^Ferra`, no `*.fer`. This
is a deliberate v1 scope limit, not a bug, and the tool is honest
about it in its header — but it caps what a "grep-like" tool can
do. Any future regex (or even glob) support would be a new stdlib
feature, not a fix.

## Appendix: unreproduced one-off (not a confirmed bug)

While probing, the very first `ferra run` of a probe program
(`/tmp/probe/p3.fer`, which used `.split("\n")`) failed with
`error: no method 'split' for this type`, and the identical command
then passed on every rerun (3/3) with the correct output. It was
not reproducible and no cause was found; it is recorded here only
so the observation is not lost. Do not treat it as a confirmed bug
or chase it without a reproducer.

## Step 4 (2026-12-09): two more real CLI tools

Two more tools, written on Ferra v1.2 (Rust compiler
`./target/release/ferra`, `cargo test` 197/197):

- `examples/srep.fer` (+ `examples/srep_input.txt`) — fixed-string
  search & replace over a whole file: `srep [-i] <old> <new>
  <file>`, stdout mode or `-i` in-place with a replacement count,
  exit 0/2. Verified: `ferra FERRA` replaces exactly the 4
  lowercase occurrences (1 on line 2, 3 on line 5), `Ferra` is
  untouched, no-match prints the file unchanged (exit 0), empty
  search string / missing file / bad usage exit 2, `-i` rewrites
  the file and reports `srep: replaced 4 occurrences`, empty file
  is a no-op (exit 0).
- `examples/sortuniq.fer` (+ `examples/sortuniq_input.txt`) —
  sort the lines of a file: `sortuniq [-r] [-u] [-i] [--] <file>`,
  byte-wise, stable, exit 0/2. Verified: default output is
  byte-identical to system `sort` (C locale); `-u`, `-i`, `-r`,
  `-i -u`, `-r -u` all match the outputs documented in the file
  header; missing file exits 2, empty file prints nothing (exit 0).

Both tools build and run identically under all three compilers —
the Rust compiler, `ferra-src-clean/clean-stage2` and
`ferra-src-clean/port-stage2` — with byte-identical stdout,
stderr and exit codes on every case above (default, `-u`,
`-i`, `-r`, flag combinations, no-match, empty old string,
missing file, bad usage, empty file, `-i` in-place file and
report). Gates re-run after writing them: `cargo test` 197/197,
`fib` = 55, `wc` = 4 13 75, `traits.fer` output unchanged
(`21, (3,4), 42, (6,8), 42, (2,4), HELLO, 2, 10`),
`floats.fer` output matches its header (ending `-0`, `1e-9`;
`err 1.5` on stderr as documented), `threads_spawn` = 5050,
`threads_mutex` = 4000.

Verification note (a testing trap, not a language gap): the
first `srep_input.txt` carried header comments that themselves
contained the search word `ferra`, so `-i` reported 5
replacements instead of the intended 4. Test fixtures for a
search tool must not contain the search string in their own
comments; the fixture was rewritten as plain text.

## 11. (High) The three compilers are not at the same version, so a tool that must build under all three can only use the v1.0 subset

**Hit in:** both step-4 tools, at the first `clean-stage2` build.

The first draft of `srep.fer` used `eprintln!` and of
`sortuniq.fer` used `.lines()`, `String < String` and
`.to_lowercase()` — all v1.1 features of the Rust compiler.
`clean-stage2` rejected them outright:

```text
error: unknown macro `eprintln!` at examples/srep.fer:64:9
```

`clean-stage2` is the v1.0 Ferra-written compiler (`ferra
1.0.0`); `port-stage2` is the v1.1 port and accepts the v1.1
features. So items 2, 3, 5 and 8 below were already fixed in
the Rust compiler — but a dogfood tool that has to build under
all three compilers still pays the full v1.0 tax: hand-written
byte-wise string comparison (`str_less`, same shape as the
probe in item 2), hand-written `lower_char` through `char as
i32` / `i32 as char` casts, `.split("\n")` with the
trailing-empty-piece skip from `grep.fer`, and errors on stdout
with `println!`. Until the Ferra-written compiler is re-ported
past v1.0 (or `clean-stage2` is rebuilt from a newer Rust
compiler), every shared tool is stuck at the v1.0 feature set,
and the v1.1/v1.2 stdlib improvements are unusable in dogfood
code. Either the bootstrap needs a regular re-port cadence, or
the "build under all three" requirement needs relaxing for
tools that deliberately use newer features.

## 12. (Medium) A `for` loop variable borrows its element — it cannot be moved out of the loop

**Hit in:** `examples/sortuniq.fer`, building the `lines` vec
from the `.split("\n")` pieces.

```rust
for piece in pieces {
    lines.push(piece);   // move the element into `lines`
}
```

```text
error: cannot move the loop variable `piece` out of the `for` loop; it borrows an element of the collection at examples/sortuniq.fer:115:1
```

In Rust, `for x in vec` moves each element out by value; in
Ferra the loop variable only borrows the element, so consuming
a `Vec<String>` element-by-element in a `for` loop is
impossible. The workaround is a copy — `lines.push(piece.to_string())`
— one extra allocation per line, or an index-based `while`
loop with explicit indexing. The error message is at least
clear about what happened, but the semantics differ from Rust
in a way that bites exactly when building a second collection
out of a first, which is a routine shape. Either `for` over an
owned `Vec` should move elements (Rust semantics), or the
difference needs documenting in SPEC §6 — right now nothing
says the loop variable is a borrow.

## 13. (Low, re-confirmation) Items 2, 3, 5 and 8 are fixed in the Rust compiler but still bite in shared tools

No new repro needed: items 2 (no `String` ordering), 3 (no
case conversion / char arithmetic), 5 (no `eprintln!`) and 8
(no `.lines()`) are all fixed in Ferra v1.1/v1.2 as far as the
Rust compiler goes — `sortuniq`'s first draft used all four
and ran correctly under `./target/release/ferra`. They are
re-listed here only because item 11 forces the step-4 tools
back onto the v1.0 workarounds for every one of them, so the
fixes do not yet reduce real dogfood code. The day
`clean-stage2` is re-ported, both tools can drop ~60 lines of
hand-written comparator / case-folding / line-splitting code
and switch their errors to stderr. (`ferra run` printing
`built ...` on stdout, item 6, was also re-hit during
verification — all output comparisons were done with `ferra
build` + direct binary runs to keep stdout clean.)

## 14. (v2.0 dogfood) First real package: `wc` as a binary + `text-utils` library

Ported `examples/wc.fer` to the package layout as proof of the
v2.0 package manager (`packages/wc/` binary depending on
`packages/text-utils/`; `packages/diamond/` is the A→B, A→C,
B→D, C→D fixture as a workspace). The counting logic moved
verbatim into the library as `pub fn count_lines(s: &str) ->
i32` and `pub fn count_words(s: &str) -> i32` (plus
`is_whitespace` and `double`); the binary keeps the arg
handling, file reading and output format and calls
`text_utils::count_lines(&content)` /
`text_utils::count_words(&content)`.

Verified output is byte-identical to the single-file original
on every input tried: `examples/wc_input.txt` → `4 13 75`,
`examples/wc.fer` itself → `46 203 1324`, a file with no
trailing newline → `0 4 17`, an empty file → `0 0 0`; the
`usage: wc <file>` and `error: cannot open file` paths also
match. The diamond workspace builds with `ferra build -p a`
and `--workspace`, prints `7` then `7`, and its `ferra.lock`
contains exactly one `d` entry. No restructuring was needed:
`&str` parameters, `String` indexing and the `for i in
0..s.len()` loop all work unchanged across the package
boundary, and `ferra build` in the package prints the lockfile
line only on the first build.

Re-hit while verifying: item 6 (`ferra run` prints `built
target/wc` to stdout, polluting the program's stdout) — all
output comparisons were again done with `ferra build` + direct
binary runs. Nothing else bit: no new limitation was found by
this port. (The one known v2.0 limitation that did *not* bite
here: cross-package inherent methods on builtin targets are
not callable — `wc` uses free functions, so it never met it.)

## 15. (High) Pushing to a Vec field of a struct does not persist (v4.3 GUI toolkit, 2026-12-11) — FIXED (v4.7)

Hit writing `packages/ui` (the v4.3 GUI toolkit arena). Direct
push to a struct's Vec field loses the header update, owned or
behind `&mut`:

```ferra
struct S { v: Vec<i32>, n: i32 }
fn add(s: &mut S, x: i32) { s.v.push(x); s.n = x; }
// after add(&mut s, 7): s.v.len() is still 0, s.n is 7.
// A later s.v.push(9) on the owned struct segfaults.
```

Index assignment into a Vec field (`s.v[i] = x`, `fb.px[i] = c`)
works, and routing the push through a `&mut Vec<T>` parameter
persists correctly:

```ferra
fn push_col(v: &mut Vec<i32>, x: i32) { v.push(x); }
push_col(&mut s.v, 3); // persists
```

**Fixed in v4.7** (both compilers): `Vec::push` lowering now
writes the possibly-moved Vec header back to field/index/deref
places. Regression fixture: `tests/field_vec_push.fer`. The
workarounds below are no longer needed (left in place; removing
them is optional cleanup).

This is why `packages/json` builds its arena columns as locals
and only assigns them into the struct wholesale at the end. The
toolkit routes every arena push through `ui_push_i32(&mut
ui.kinds, kind)`-style helpers. Related, same session: a
`&[u8]` parameter can be forwarded to a helper at most once
(slices move), so `png_decode` copies its input into an owned
`Vec<u8>` first. A compiler fix for the field-push header
write-back is future work; the workaround is complete.
