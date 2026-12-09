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
> carried over from `BOOTSTRAP.md` without being re-hit. Items are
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

## 1. (High) Borrow checker: a move in one branch is treated as a move on all paths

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

**Workaround used:** restructure so the move happens exactly once,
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

## 4. (Medium) No `HashMap` iteration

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
from `BOOTSTRAP.md`, re-hit: an `eprintln!` (or a stderr `print!`)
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
