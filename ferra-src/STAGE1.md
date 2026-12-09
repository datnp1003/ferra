# Stage-1: the Ferra compiler built by the Rust compiler

> B8 (driver + stage-1 compile); B9 (performance wall,
> stage-2, allocator freelist). All documentation in
> English (project convention).

## What stage-1 is

`ferra-src/stage1-ferra` is the complete Ferra compiler
(`ferra-src/main.fer` + `driver.fer` + all B1–B7 modules:
lexer, parser, AST printer, loader, expand, type checker,
borrow checker, IR lowerer + optimiser, x86-64 codegen +
ELF writer), compiled by the Rust-built `ferra` (v1.0 +
B0a/B0b/B0c). It is the B4/B10 self-hosting milestone: the
compiler compiling real programs with the same CLI as the
Rust compiler (`build` / `run` / `check`, `--dump-ast` /
`--dump-ir` / `--dump-tokens`, `--output`, `--` forwarding).

## Build command (from the repo root)

```sh
cargo run -q -- build ferra-src/main.fer --output ferra-src/stage1-ferra
```

Notes:

- The build takes about 1 s on Luna's server (Rust 1.100.1)
  and produces a ~1.8 MB static ELF binary. No `as`/`ld`/
  libc is involved (direct ELF emission, verified by the
  B7 harness with an empty `PATH`).
- `main.fer` is the entry point only: it declares
  `mod driver;` and returns `driver_run(std::env::args())`.
  The driver declares the modules it uses; every other
  module declares its own dependencies, so the loader
  reaches the whole compiler from that one `mod` line.
- The binary is kept at `ferra-src/stage1-ferra` and is NOT
  committed to git (it is a build artifact; rebuild it with
  the command above). `ferra-src/stage2-ferra` (stage-1
  compiling `main.fer`, B9) is likewise kept. Built
  fixture binaries are removed after verification, except
  these two stage binaries.
- `cargo test` stays green (175/175) — the Rust compiler
  sources (`src/*.rs`) are frozen and untouched.

## How stage-1 was verified

- `ferra-src/test_driver.fer` — 56 cases, run under the
  Rust compiler: **56 passed, 0 failed**. Run under
  stage-1: **56 passed, 0 failed** (B9 — the performance
  wall below was fixed first; `ferra-src/
  check_driver_outputs.sh` §6 builds it with stage-1 in
  ~35 s and runs it in < 1 s). Run under stage-2:
  **56 passed, 0 failed** (stage-2 build takes ~15 s).
  The full driver harness (`check_driver_outputs.sh`,
  §1–§6: driver-out binaries, CLI diffs, fixtures,
  stage-1 test-driver build+run) reports
  **22 matched, 0 mismatched**. Note: the harness needs
  `cargo` on `PATH` (§2 uses `cargo run`); without it the
  `s1-dump-tokens` comparison silently produces an empty
  Rust side and fails. Also, the driver binary must be run
  from the repo root (its file-dependent cases use
  relative paths); run from elsewhere it reports
  15 passed / 41 failed, which is a working-directory
  artifact, not a compiler bug.
- Required fixtures, built by stage-1 and executed
  (`ferra-src/check_driver_outputs.sh` §5):
  - `examples/hello.fer` → `hello, ferra`
  - `tests/fib.fer` → `55`
  - `tests/fizzbuzz.fer` → 100 lines, `1 2 Fizz ... Buzz`
  - `examples/wc.fer -- examples/wc_input.txt` → `4 13 75`
    (matches system `wc`)
- CLI parity with the Rust compiler (same harness):
  `--version` identical; `check` ok lines identical
  (including `tests/impl_methods.fer` → `parsed 9 items`,
  the desugared methods included); `--dump-ir` byte-identical
  on hello/fib; `--dump-tokens` token lines identical on
  hello; `--dump-ast` structurally identical on hello/fib
  (ordered double-quoted strings, as in
  `oracle_dump_ast.py`).
- Stage-1 error output asserted (Ferra form):
  type error `mismatched types in \`let x\`...` at
  `tests/type_errors/mismatch.fer:2:5`, borrow error
  `use of moved value \`s\` (moved at line 3)` at
  `tests/ownership_errors/use_after_move.fer:4:5`,
  parse error at `driver_cases/parse_error.fer:1:25`,
  lex error at `driver_cases/lex_error.fer:2:14`,
  missing module at `loader_cases/missing/main.fer:1:5`.

## Known differences from the Rust CLI (by design)

Documented in full in the `driver.fer` header; summary:

1. Errors print to stdout, not stderr — Ferra v1.0 has no
   `eprintln!` (BOOTSTRAP.md G-21). Message text and exit
   codes match; only the stream differs.
2. Type/borrow errors carry the REAL column (STRUCTURE.md
   §2.7 fix): mismatch `2:5`, unknown-var `2:13`,
   use-after-move `4:5` — the Rust compiler reports
   column 1 for these (its AST has no per-expression
   column).
3. Lex/parse errors print `at <file>:<line>:<col>` (the
   uniform §2.7 form); Rust prints
   `at <line>:<col> in <file>`.
4. A missing module names the path as constructed
   (relative spelling as given, real `mod`-name column);
   Rust canonicalizes to an absolute path and hardcodes
   column 1.
5. `run` builds but does NOT execute the program — Ferra
   v1.0 has no process spawning (BOOTSTRAP.md G-17).
   It prints `built <path>` plus a note with the shell
   command to run the binary (including `--` arguments).
6. `--emit-asm` / `--emit-elf` / `--direct` are unknown-flag
   errors (exit 2): direct ELF is the only backend
   (STRUCTURE.md §3.3).
7. `--dump-tokens` is new (no Rust equivalent) and the
   pipeline continues after dumping, so a `check
   --dump-tokens` run also prints the trailing `ok:` line.

## Bug found and fixed during stage-1 testing (B8)

**Loader remap dropped cast target types in submodules**
(`ferra-src/modules_loader.fer`, `loader_remap` Pass 1).
The parser stores a cast's target type in the node's `b`
slot (`parser_parser.fer` line 1741:
`AST_EXPR_CAST, ..., expr, ty, ...`), but the remap's
`b`-is-a-node-index list did not include `AST_EXPR_CAST`.
A cast in any non-root file therefore kept its file-local
type index after merging, and the type checker resolved a
wrong node as the target type. Symptoms (all stage-1 only;
the Rust CLI uses its own Rust loader, so it never showed
them):
- `error: unknown type '97' at .../castmod/main.fer:3:21`
  (the index landed on the `97` literal);
- `error: cannot cast 'i32' as 'Vec<i32>' at
  .../lexer_token.fer:254:43` (landed on a `Vec<i32>` type);
- `error: unknown type 'idx'` / `unknown type 'ok'`
  (landed on an identifier / field node).
Fix: one line — add `AST_EXPR_CAST` to the `b` list (plus a
comment recording the audit: every other kind either has
`b == -1` or was already listed; `Cast` was the only one
missing — checked against every `ast_node_new` call site).
Regression test: `ferra-src/driver_cases/castmod/`
(`util.fer` with `code as char` / `c as i32` in the
submodule) + the `check-cast-in-submodule` case in
`ferra-src/test_driver.fer` (fails pre-fix, passes
post-fix). B3 loader+expand still 43/43 after the fix.
This is a fix in the Ferra sources (`ferra-src/`), not in
the frozen Rust compiler (`src/*.rs` untouched).

## Bugs found and fixed during B9 (performance wall + stage-2)

**1. Borrow checker shadow false positive** (pre-existing,
not caused by the performance fix). `tc_info_var_ty` keys
variables by (function, name, depth) and returns the first
match, so two `let el` bindings at the same depth in
different branches of one function (a `String el` and an
`i32 el` in `borrowck_borrowck.fer`) resolved to the wrong
type, and the borrow checker reported `use of moved value
'el'` on the `i32` one. The Rust compiler accepts the file
(593 items ok). Fix: ordinal-based lookup — new
`tc_info_var_ty_by_ordinal` in `types_typecheck.fer`
(skips `f == -1` const-init entries) and
`bc_declare_unbound` in `borrowck_liveness.fer` now uses
the declaration ordinal (the var id from `BC_NEXT_VAR`,
fresh per function) first, falling back to the
name/depth lookup. Justification: typechecker and
borrowck declare vars in the same order (params first,
then statements in AST order; `let` init before binding;
`for` var after iterator; match bindings before arm body).

**2. `set_executable` arity in the Ferra lowerer** (B7
porting bug). The lowerer grouped it with `write` /
`write_bytes` (2 args); Rust `src/ir.rs` has a separate
1-arg arm calling `ferra_set_executable` and returning
`Result<(), String>`. Fix in `ir_lower.fer`: separate
`set_executable` arm before the write arm.

**3. Missing reborrow arm + missing expected-type plumbing
in plain calls.** `&mut *nd` in a call argument failed
with `only variables can be borrowed in codegen v0.1`,
because `ir_lower_ref` had no Unary-Deref arm (Rust
`lower_ref` lowers the inner pointer and reborrows it,
coercing Vec to slice when the expected type is a slice).
Fix: added the Deref arm to `ir_lower_ref`. That exposed
the next gap: plain-call arguments were lowered without
the parameter type as expected, so `&mut v` passed to a
`&mut Vec<i32>` parameter failed with `cannot borrow a
'Vec<int>' as mutable`. Fix: new `ir_fn_param_ty` accessor
and the plain-call arg loop now lowers each argument with
its parameter type as expected (plus the Vec→slice coerce).
Generic calls deliberately unchanged (Rust lowers their
args plain too).

**4. `write_bytes` arity in the Ferra lowerer** (B7
porting bug, silent data loss). The lowerer called
`ir_call_runtime_2("ferra_write_bytes", path, vec)` — but
the runtime helper takes 3 args `(path, data, len)`, so
stage-1-built programs wrote 0-byte files while reporting
`Ok` (this is how the stage-1-built test driver overwrote
`driver_out/` with empty binaries). Fix in `ir_lower.fer`:
split `write_bytes` out of the write arm; extract the data
pointer and length from the bytes argument (`IR_VECDATA` /
`IR_VECLEN` for `Vec<u8>`, `IR_SLICEDATA` / `IR_SLICELEN`
for `&[u8]`, else the Rust error message) and call
`ir_call_runtime_3`. The `std::fs::write` (string) path
is unchanged — `ferra_write_to_string` really takes 2 args.

## Performance (B9 — measured, fixed)

B8 state: stage-1 `check` took 9 s for 53 items, 68 s for
210 items, and the full 1,089-item test driver did not
finish (17 min 10 s CPU, RSS flat ~2.09 GB, killed), with
~95% of wall time in sys time.

Profiling method: `--stop-after-load` / `--stop-after-expand`
/ `--stop-after-typecheck` / `--stop-after-borrowck` flags
added to `ferra-src/driver.fer` (kept; documented in the
driver help text) plus `/tmp/timeit.py` (wall/user/sys/
maxrss) and `strace -c`. Per-stage timings for
`test_lexer.fer` (53 items): load 0.89 s, +expand 0.97 s,
+typecheck 6.86 s, +borrowck 9.28 s — typecheck ≈ 63%,
borrowck ≈ 26%. `strace -c`: load alone = 118,022 mmap +
116,729 munmap; load+expand+typecheck = 1,101,619 mmap +
1,100,318 munmap. Synthetic scaling (N trivial fns):
N=10/50/100/200 → 0.08/1.18/4.43/16.03 s — quadratic.

Root cause: per-candidate `format!` copies in linear-scan
lookups (e.g. `ty_ss_intern` scans the whole string table
copying each candidate). Each copy is a heap allocation,
and the runtime allocator mmaps per allocation, so a
linear scan costs a syscall pair per candidate.

Fix 1 (Ferra side, `ferra-src/*.fer`): remove the copies —
33 `let cand = format!` comparison sites across
`types_ty.fer`, `types_typecheck.fer`, `types_exhaust.fer`,
`borrowck_liveness.fer`, `modules_loader.fer`,
`expand_expand.fer`, `ir_ir.fer`, `ir_lower.fer`,
`codegen_x86.fer`, `codegen_codegen.fer` now compare the
table entry directly (`ss[i] == s`). Results:
`test_lexer.fer` check 9.2 s → 1.78 s (typecheck
5.89 → 0.41 s, 14×; borrowck 2.42 → 0.45 s, 5.4×);
scaling now linear (N=200: 16.03 → 0.51 s, 31×; N=400:
1.04 s); full test-driver `check` **35.67 s wall
(4.98 user, 30.59 sys, RSS 2,041 MB)** — the wall budget
(< 5 min) passes with 8× margin; RSS (2.0 GB) is above the
1 GB aim (see below).

Fix 2 — allocator freelist (Ferra side,
`codegen_runtime.fer` + `codegen_codegen.fer`): single-page
(4096-byte) blocks are cached in a singly-linked list
rooted at the new writable `ferra_freelist` quad
(`ferra_freecount` counts them, capped at 4096 blocks =
16 MiB retained; both quads live in the writable tail of
`.rodata` next to `ferra_argc`/`ferra_argv`). `ferra_alloc`
pops the head when `size + 8 <= 4096` (restoring the size
quad 4096 that the next-pointer overwrote); `ferra_free`
pushes exactly-4096-byte regions instead of munmapping
them (null is a no-op, larger regions still munmap).
Single-threaded programs only. Results for binaries built
by the new stage-1 (i.e. stage-2 and later): stage-2
`check` of the test driver 35.53 s → **10.59 s**
(sys 30.63 → 7.16 s); stage-2 building `main.fer`
(stage-3) 87.33 s → **19.54 s**; stage-2 building the test
driver 84.88 s → **15.01 s**; a 20,000-iteration
string/Vec/Box churn program does **3 mmap calls and 0
munmaps** (was ~80,000 mmap/munmap pairs) with the
correct result. (At B9 time stage-1 itself kept the old
allocator — it is built by the Rust compiler, which had
no freelist yet — so stage-1's own timings were unchanged
by Fix 2. The RAM optimisation later added the freelist
and the arena to the Rust emitter too; see `RAM-OPT.md`.)

RSS (fixed by the RAM optimisation — see `RAM-OPT.md`): the
test-driver `check` peaked at ~2.05 GB RSS under stage-2
because the live data really is ~500k small strings held
simultaneously (parsed ASTs, type tables, per-occurrence
token texts), one 4 KiB page each in the page-rounded
layout. A slab/arena allocator (several small strings per
4 KiB page, `ferra_free` a no-op for arena blocks) cut it to
**213 MB** (stage-2 `check` of the 1162-item clean test
driver, 3.29 s) with no parser interning. The freelist
removed the syscall churn but not the resident set; the
arena removes the resident set too.

## Stage-2 (B9 — done)

- Stage-1 builds `ferra-src/main.fer` into
  `ferra-src/stage2-ferra` (87.47 s under the pre-freelist
  stage-1; 19.54 s when stage-2 rebuilds it as stage-3).
  Stage-2 reports `ferra 1.0.0`.
- Fixtures built by stage-2 and executed: hello →
  `hello, ferra`; fib → `55`; fizzbuzz → 100 lines
  (`1 2 Fizz ...`); wc → `4 13 75`. The fib binary built
  by stage-1 and by stage-2 are **byte-identical**.
- Stage-2 builds the test driver and the built binary
  runs **56/56**; its `driver_out/` files are real
  binaries (3.3–5.5 KB), not the 0-byte files the
  pre-fix stage-1 build produced (Bug 4 above).
- Stage-2 builds `main.fer` into `ferra-src/stage3-ferra`,
  and **stage-2 and stage-3 are byte-identical**
  (1,823,882 bytes, `cmp` exit 0) — the B5 self-hosting
  determinism gate. (Stage-1 and stage-2 differ: they were
  built by different compilers — the Rust codegen vs the
  Ferra codegen — and stage-1 is 15 bytes smaller; the
  first differing byte is in the ELF program-header
  `p_filesz`. Only stage-2 vs stage-3 is expected to be
  identical.)
- `stage3-ferra` is a verification artifact and is removed
  after the check; `stage1-ferra` and `stage2-ferra` are
  kept.

## B0 follow-up (Rust compiler change — DONE in the RAM
optimisation, see `RAM-OPT.md`)

`src/*.rs` was frozen in B9, so the two Rust-side mirrors
of the Ferra-side fixes were documented here for a B0 pass.
Both are now done: `src/elf.rs` has the freelist mirror (A)
and the slab/arena mirror, and the stage binaries were
re-bootstrapped (clean-stage2 vs clean-stage3 byte-identical,
test-driver `check` 213 MB RSS).

**A. Freelist mirror in `src/elf.rs`** (gives stage-1
itself the Fix 2 speedup). Exact minimal change:
1. In `build_rodata` (~line 445, after the `ferra_argv`
   insert): add
   `self.data.insert("ferra_freelist".to_string(), argc_off + 16);`
   `self.data.insert("ferra_freecount".to_string(), argc_off + 24);`
   and extend the zero tail from `&[0u8; 16]` to
   `&[0u8; 32]`. (The single segment is R+W+X, so the
   quads are writable at runtime, as `ferra_argc` is.)
2. In `emit_alloc` (~line 1132), prepend the fast path
   (all helpers already exist in `src/elf.rs`:
   `mov_imm32_reg`, `load_rip`, `store_rip`, `CC_JA`,
   `CC_JE`): `mov %rdi, %rax; add $8, %rax;
   mov $4096, %rcx; cmp %rcx, %rax; ja alloc_mmap;
   mov ferra_freelist(%rip), %rcx; test %rcx, %rcx;
   je alloc_mmap; mov (%rcx), %rax;
   mov %rax, ferra_freelist(%rip);
   mov ferra_freecount(%rip), %rdx; sub $1, %rdx;
   mov %rdx, ferra_freecount(%rip);
   mov $4096, %rdx; mov %rdx, (%rcx);
   mov %rcx, %rax; add $8, %rax; ret;` then the label
   `alloc_mmap:` and the existing mmap body unchanged
   (it re-derives everything from `%rdi`, so the fast
   path's clobbered `%rax/%rcx/%rdx` are harmless).
3. In `emit_free` (~line 1158), after the null check and
   `mov -8(%rdi), %rsi`: `mov $4096, %rcx;
   cmp %rcx, %rsi; jne free_munmap;
   mov ferra_freecount(%rip), %rcx; mov $4096, %rdx;
   cmp %rdx, %rcx; jae free_munmap;
   mov %rdi, %rax; sub $8, %rax;
   mov ferra_freelist(%rip), %rcx; mov %rcx, (%rax);
   mov %rax, ferra_freelist(%rip);
   mov ferra_freecount(%rip), %rcx; add $1, %rcx;
   mov %rcx, ferra_freecount(%rip); ret;` then the label
   `free_munmap:` and the existing munmap body unchanged.
   The `ferra_freelist` / `ferra_freecount` / `alloc_mmap` /
   `free_munmap` names must not collide with existing
   symbols (they do not, as of this writing).
   Repro/validation (done in the RAM optimisation):
   stage-1 rebuilt with the Rust change, `cargo test`
   212/212, clean-stage2 vs clean-stage3 byte-identical,
   stage-1 `check` of the test driver 3.32 s / 213 MB RSS.
   (The `check_driver_outputs.sh` 22/22 expectation from B9
   no longer holds — see `RAM-OPT.md`: the clean harness is
   19/22 and the incremental harness 13/22, all mismatches
   pre-existing version drift, none from the allocator.)
   Note the Ferra-side allocator (`codegen_runtime.fer`)
   and this Rust mirror must stay in sync: both emit the
   same runtime semantics.
**B. RSS below 1 GB (DONE in the RAM optimisation).**
The slab/arena allocator (several small strings per 4 KiB
page, with `ferra_free` a no-op for arena blocks) cut the
test-driver `check` from 2055 MB to **213 MB RSS**, with no
parser interning — the arena alone cleared the goal, so
interning was not done. Full design + measured numbers in
`RAM-OPT.md`.

## What stage-1 does NOT yet do (B10)

- The B1–B7 test drivers were verified under the Rust
  compiler (B1 13/13, B2 32/32, B3 43/43, B4 60/60,
  B5 50/50, B6 20 passed + 1 documented hashmap difference,
  B7 16/16 output match); re-running them under stage-1 is
  future work, not a B9 gate. (Stage-2 re-verification of
  the drivers is likewise future work; the drivers
  exercise the same Ferra modules stage-2 is built from.)
