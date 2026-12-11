# Port v4.2.0 ("Standard library for servers") into the Ferra-written compiler

> Status: **done and verified** (2026-12-11).
> Base lineage: `ferra-src-clean/` (v4.0.0 port, local HEAD `5aed0bf` at
> end of this chunk; see §6).
> Rust compiler: v4.2.0 feature-complete (design doc
> `docs/design/V4.2.md`; `cargo test` 561/561 at the HTTP-v2 commit
> `3dc0c6f`).
> All docs in English. Nothing pushed to GitHub.
>
> Update 2026-12-11 (local HEAD `a990eb8`): the P-384/P-521 crypto
> and TLS wiring (commits `a9d0e36`, `0e34d28`) plus the `bn_mul`
> hoist are now ported — the Ferra-written compiler accepts u64
> literals above i64::MAX (§2.5), and the new packages are verified
> under port-stage3 (§0, `check_port_newpkgs.sh` 9/9). The §4
> "what remains" list is updated: RSA and P-384/P-521 are done.
>
> The Ferra-written compiler emits Linux x86-64 direct ELF only — no
> `--emit-asm`, no `--target` macOS/Windows/ARM64 (`driver.fer` header).
> So this port covers only the Linux x86-64 direct-ELF path; the
> macOS/Windows/ARM64 work in the Rust compiler has no Ferra
> counterpart. The port gate is the same as v4.0 (§0 of the v4.0 port
> doc): re-bootstrap stage-2 vs stage-3 byte-identical, fixtures
> byte-identical under the Rust compiler and port-stage3, negative
> tests producing the same errors under both compilers.

## 0. Baseline and outcome (measured in this run)

| Check | Result |
|---|---|
| `cargo test` (Rust side) | **561/561 pass** at `3dc0c6f` (512 unit + 9 http + 6 tls + 4 crypto + 2 dns + 2 json + 2 regex + 17 lsp + 7 registry) |
| Local HEAD at start | `77e68c3` (Dat's 2026-12-11 decision commit; `cargo test` 561/561) |
| Local HEAD at end | `48adcc1` (elf.rs parse_addr6 fixes) + `5aed0bf` (this port) + this doc |
| Re-bootstrap | port-stage1 (5,172,692 bytes, built by Rust compiler) → port-stage2 (5,174,273 bytes, ~40 s) → port-stage3 (5,174,273 bytes, ~39 s); **stage-2 vs stage-3 byte-identical** (`cmp` exit 0); stage-3 kept at `ferra-src-clean/port-stage3`. Version still `4.1.0` (not bumped yet) |
| fib / wc | 55 / 4 13 75 under port-stage3 |
| threads spawn / mutex | 5050 / 4000 under port-stage3 |
| channels mpsc / pipeline | 1000 / 110 under port-stage3 |
| threads_alloc | `22000 22000` under port-stage3 |
| E2E harness (`check_port_e2e.sh`) | **126/126** under port-stage3 with absolute `FERRA_BIN` (106 pre-existing + 20 new v4.2 cases: 11 fixtures × build+run, minus the 2 shared build steps); note the harness resolves `FERRA_BIN` as given — a relative path fails because each case `cd`s into the mirrored tree, so pass an absolute path |
| v4.2 net fixtures under port-stage3 | All 11 build and run with the Rust-expected outputs: ipv6 echo `ping6`, shutdown `eof/done/invalid shutdown`, try_clone `listener cloned/hello/world`, timeouts `timed out/invalid timeout/write timeout ok/late`, nonblocking `accept would block/would block/nb`, local_addr 5 lines, invalid addresses 3× `invalid address`, read_bytes `6 / 0 1 2 255 254 65 / cannot open file`, read_up_to `5 / 104 101 108 108 111 / 11 / 0 / cannot open file / 16 / 32`, time_now `ok` |
| Package fixtures under port-stage3 | dns `127.0.0.1 / ::1 / example ok 198.18.38.131 / ...`, regex 46 checks, json 36 checks, crypto basic + p256, TLS Ferra client ↔ Ferra server (`tls connected / got: HTTP/1.1 200 OK ... hello from ferra tls`), HTTP v2 server (`/`, `/api/hello`, `/users/42`, `/static/style.css` 200, 404) — all via probe packages built by port-stage3 |
| `ferra fmt --check` | Clean on the new files under the Rust compiler |

## 0b. Port of the P-384/P-521 + RSA extension (2026-12-11, commit `a990eb8`)

| Check | Result |
|---|---|
| Re-bootstrap after the `ir_parse_int_lit` fix (§2.5) | port-stage1 (5,173,164 bytes, built by Rust compiler) → port-stage2 (5,174,745 bytes, ~39 s) → port-stage3 (5,174,745 bytes, ~39 s); **stage-2 vs stage-3 byte-identical** (`cmp` exit 0); stage-3 kept at `ferra-src-clean/port-stage3`. Version still `4.1.0` (not bumped yet) |
| New packages under port-stage3 (`ferra-src-clean/check_port_newpkgs.sh`) | **9/9**: crypto basic (50 lines), crypto p256 (15), crypto p384 (14), crypto rsa (14) — all build + run with the Rust-expected outputs; TLS Ferra↔Ferra P-256, P-384, P-521; Ferra server + P-384/P-521 cert answers `curl` |
| Full e2e harness (`check_port_e2e.sh`) under the new port-stage3 | **126/126** (unchanged) |
| Rust-side `cargo test --test tls_e2e` / `--test crypto_e2e` | **23/23** / **8/8** (the `bn_mul` hoist, commit `0e34d28`, fixed the 35 s client slowdown; see `docs/design/V4.2.md` §0.1 performance note) |

## 1. What the port covered

| Area (docs/design/V4.2.md) | Rust side | Ferra side |
|---|---|---|
| IPv6 in `std::net` (`parse_addr6`, `sockaddr6`, `put_ipv6`) | `src/elf.rs`, `src/codegen.rs` (commit `55663c5`) | `codegen_runtime.fer` (`runtime_net_parse_addr6`, `runtime_net_sockaddr6`, `runtime_net_put_ipv6`) |
| Socket extensions: `shutdown`, `try_clone`, `set_read_timeout`/`set_write_timeout`, `set_nonblocking`, `local_addr` | `src/typecheck.rs`, `src/borrowck.rs`, `src/ir.rs`, `src/elf.rs`, `src/codegen.rs` (`55663c5`) | `types_typecheck.fer`, `ir_lower.fer`, `borrowck_borrowck.fer`, `codegen_runtime.fer` (`runtime_net_shutdown`, `runtime_net_clone`, `runtime_net_set_timeout`, `runtime_net_set_nonblocking`, `runtime_net_local_addr`), `codegen_codegen.fer` rodata labels |
| `std::fs::read_bytes`, `std::fs::read_up_to`, `std::time::unix_now` | `src/typecheck.rs`, `src/ir.rs`, `src/analysis.rs`, `src/elf.rs`, `src/codegen.rs` (`55663c5`, `f0e1833`) | `types_typecheck.fer`, `ir_lower.fer`, `borrowck_borrowck.fer`, `analysis_analysis.fer`, `codegen_runtime.fer` (`runtime_read_bytes`, `runtime_read_up_to`, `runtime_unix_now`) |
| UDP: `UdpSocket::bind`, `send_to`, `recv_from` (v3.2 left UDP unported) | `src/typecheck.rs`, `src/ir.rs`, `src/elf.rs` (pre-existing) | `types_typecheck.fer`, `ir_lower.fer`, `borrowck_borrowck.fer`, `codegen_codegen.fer` (labels n18/n19), `codegen_runtime.fer` (`runtime_net_udp_bind`, `runtime_net_udp_send_to`, `runtime_net_udp_recv_from`) |
| EAGAIN handling in tcp_read/tcp_write_all/tcp_write_str/tcp_accept | `src/elf.rs` (`55663c5`) | `codegen_runtime.fer` (`runtime_net_eagain`, tcp_accept EAGAIN port) |
| Tuple `Result` payloads (`Result<(A, B), String>`) | `src/ir.rs` `check_enum_payload` + `EnumNewMulti` (pre-existing) | `ir_lower.fer` (`ir_ty_is_enum_payload`, `Ok`/`Err` via `EnumNewMulti`, `?` and match-arm multi-slot `LoadOff` extraction) — needed by dns/regex/json/http/tls internal helpers |
| Indexing a `String`/`&str` whose base is not a plain identifier (a `const &str`) | `src/ir.rs` `lower_index` (pre-existing, type-driven) | `ir_lower.fer` (`ir_lower_index`: const-`&str` fast path + typechecker-driven `StrIndex` fallback) — needed by `packages/crypto` base64 (`B64_ALPHABET[i]`) |
| E2E harness v4.2 cases | `tests/*.fer` fixtures + `src/main.rs` e2e fns (`55663c5`, `f0e1833`) | `ferra-src-clean/check_port_e2e.sh`, 20 new v4.2 cases (this chunk) |

**Bootstrap constraint (held throughout):** the Ferra compiler's own
source must be compilable by the pre-port stage-1, so port code is
written in plain v4.1 Ferra only — it implements v4.2 features but
never uses them. Ferra language pitfalls hit while porting (all now
in the port notes): the const table holds i32 only; integer literals
must fit i64; never take `&` of a tuple field / struct field /
match-bound variable (copy out first); `Vec<String>` has no
`is_empty()` (use `.len()`); the borrow checker rejects two `&mut`
reborrows of the same variable in one `&&` condition or one call
expression — bind to locals first; the borrow checker needs a single
return point for moved values (multiple `return out;` of the same Vec
is rejected — restructure with a flag/wrapper `if`); an `if`/`else if`
chain whose condition borrows `&*x` and whose body borrows `&mut *x`
is rejected — use separate `if`s with a `done` flag.

## 2. Bugs found during the port

### 2.1 `mov %rdi, %r10` written with swapped operands in `runtime_net_tcp_accept` (this chunk)

**Symptom.** `tests/net_nonblocking.fer` under the rebuilt stage-1
segfaulted after printing `accept would block`, instead of printing
`would block` / `nb`. Minimal repro: a spawned thread function that
binds a listener and calls `accept()` segfaulted; the same program
single-threaded passed, and `local_addr()` in a thread passed. A
ptrace debugger caught the segfault in the server thread at the
accept prologue `mov (%rdi), %rdi` with **RDI = 0x10** (and
R10 = 0x10) — the caller passed 16, not the listener box pointer.

**Diagnosis.** The ported `runtime_net_tcp_accept` opened with
`x86_rr(137, -1, X86_R10, X86_RDI)`, intending `mov %rdi, %r10`
(save the box for the EAGAIN flag check). But `x86_rr` puts its
`reg` argument in the ModRM reg field (the source for opcode
0x89) and `rm` in the rm field (the destination), exactly like
Rust's `rr` — so the call emitted `4C 89 D7` = `mov %r10, %rdi`,
clobbering `%rdi` with stale `%r10` (16 in the threaded path).
The earlier verification had mis-decoded `4C 89 D7` as
`mov %rdi, %r10`; the correct encoding of `mov %rdi, %r10` is
`49 89 FA` (via `x86_rr(137, -1, X86_RDI, X86_R10)`). The
single-threaded test passed only because stale `%r10` there
happened to hold a valid pointer.

**Fix (commit `5aed0bf`).** One operand swap in
`codegen_runtime.fer`: `x86_rr(137, -1, X86_RDI, X86_R10)`.
After the fix, `net_nonblocking`, `thr2`, `thr5`, `thr7` all pass
under the rebuilt stage-1. **Port rule added:** for `x86_rr`,
the first register argument is the ModRM reg field (source for
0x89/0x39/0x85) and the second is the rm field (destination) —
verify the direction by decoding the emitted bytes, never by
reading the argument order off the Rust call alone. The two
other `mov %rdi, %r10` sites in the same file
(`runtime_net_clone`, `runtime_net_set_nonblocking`) already
used the correct order.

### 2.2 Two `parse_addr6` encoding errors in the Rust direct-ELF emitter (commit `48adcc1`)

Found while translating `emit_net_parse_addr6` to Ferra (the asm
emitter was already correct in both spots; only the direct-ELF
emitter was wrong):
- Octet-1 store `[0x45, 0x88, 0x19]` decodes as
  `mov %r11b, (%r9)`, not `mov %r11b, (%rcx)` — REX.B=1 makes
  rm=001 → r9, and r9 holds `compress` (0 for a leading `::`),
  so the store wrote to address 0 and segfaulted. Fixed to
  `[0x44, 0x88, 0x19]`.
- Octet-loop load `[0x48, 0x0F, 0xB6, 0x0C, 0x07]` loads into
  `%rcx`, not `%rdx` (modrm 0x0C → reg=001=RCX), so the
  following `mov $0x2E, %rcx` overwrote the loaded byte and the
  `.` check compared stale `%rdx`. Fixed to
  `[0x48, 0x0F, 0xB6, 0x14, 0x07]` (modrm 0x14 → reg=010=RDX).
- Verified: `[::ffff:46.0.0.1]:18902` segfaulted before the fix;
  after it, the address parses and bind fails with
  `cannot bind address` (kernel behaviour — Python binds the
  same address with EINVAL/EADDRNOTAVAIL); `[::1]` binds OK.
  Known limitation (not fixed, by design of the parser): the
  first IPv4 octet is parsed as a hex group first and must be
  ≤ 255 as a hex value, so `[::ffff:127.0.0.1]` fails with
  `invalid address` (0x127 = 295 > 255).

### 2.3 `try_clone` symbol name and `set_nonblocking` type comparison (this chunk)

- `runtime_net_clone` emitted the symbol `"ferra_net_clone"`
  but `ir_lower` calls `ferra_net_try_clone` — `net_try_clone`
  failed with "unresolved code symbol `ferra_net_try_clone`".
  Fixed the emitted symbol name.
- `set_nonblocking` typecheck compared type ids with `at !=
  bool_ty`; `ty_bool()` creates a fresh id each call, so the
  comparison failed even though both print as `bool` ("argument
  to `set_nonblocking` has wrong type: expected `bool`, found
  `bool`"). Fixed to `!ty_match(...)`, the pattern the
  `shutdown`/timeout arms already use.

### 2.4 Tuple `Result` payloads and `const &str` indexing (this chunk)

The Ferra compiler's codegen v0.1 rejected `Result<(A, B), String>`
in user Ferra functions (the type check in `ir_lower.fer` and the
`Ok`/`Err` lowering only allowed single-slot payloads), even
though the runtime box layout already supports multi-slot
payloads (the `recv_from` builtin returns one). All ten internal
helpers in dns/regex/json/http/tls that return a tuple
`Result` failed to build under port-stage3. Fixed by porting the
Rust `check_enum_payload` rule (`ir_ty_is_enum_payload`: a tuple
is allowed when every element is a valid single-slot payload)
plus `EnumNewMulti` construction and multi-slot `LoadOff`
extraction in `?` and in match-arm binding (`Ok(v) => v`, then
destructuring — no tuple patterns inside `Ok(...)` are used).
Separately, `B64_ALPHABET[i]` (indexing a `const &str`) failed
with "cannot index a value of type `&str`" because
`ir_lower_index` only handled `String`/`&str` bases that are
plain identifiers; fixed with a const-`&str` fast path plus a
typechecker-driven `StrIndex` fallback mirroring Rust
`lower_index`. A first version of the fallback called
`ir_ty_kind` on a `-1` type (a const is not in the var table,
so `ir_base_ir_ty` returns -1) and panicked the compiler with
a bare "index out of bounds" — guarded with a `bty0 >= 0` check
so unknown types fall through to `ir_lower_index_addr` and its
proper error.

### 2.5 `ir_parse_int_lit` rejected u64 literals above i64::MAX (this chunk, commit `a990eb8`)

**Symptom.** Building the crypto package under port-stage3 failed
with `codegen: integer literal '13096744586834688815u64' is out of
range` (a SHA-512 round constant, `packages/crypto/src/lib.fer`
line 430). The Rust compiler accepts the literal; port-stage3
rejected it. The same failure blocked all four crypto fixtures
and both TLS probes under port-stage3.

**Diagnosis.** `ir_parse_int_lit` (in `ferra-src-clean/ir_lower.fer`)
returned `i32` and every caller used `v < 0` as the parse-error
signal. But a u64 value above i64::MAX has its sign bit set, so
it reads as negative in a signed comparison — and u64::MAX
itself has the bit pattern -1, colliding with the -1 error
sentinel. The typechecker was already correct (`ty_int_in_range`
compares digit strings against the type max, so it accepts the
full u64 range); only the lowering side was wrong. The codegen
was also already correct: `IR_CONST` lowers via `mov_imm64`, so
the full 64-bit bit pattern is preserved once the value reaches
it.

**Fix.** `ir_parse_int_lit` now returns `(value, ok)` — the
64-bit bit pattern in the value slot and a separate ok flag
(1/0) — mirroring Rust's `parse_int_literal` (`src/ir.rs`),
which returns `Result<i64, String>` for the same reason. All
7 callers updated to check `ok` instead of `v < 0` (the three
pattern sites, which never checked, now destructure the tuple
and use the value). The fix is written in plain v4.1 Ferra
(tuple return + destructuring), so the re-bootstrap is
self-consistent: Rust builds stage-1, stage-1 builds stage-2,
stage-2 builds stage-3, stage-2 == stage-3 byte-identical
(§0b). Verified by the new `ferra-src-clean/check_port_newpkgs.sh`
(9/9, §0b) and the unchanged `check_port_e2e.sh` (126/126).

## 3. Known divergences (asserted, not diffed vs Rust)

- **macOS/Windows/ARM64 emitters** have no Ferra counterpart (the
  Ferra compiler emits Linux x86-64 direct ELF only).
- **`analysis_analysis.fer` has no `assoc_fn_detail` entries for
  `TcpListener::bind` / `TcpStream::connect` / `UdpSocket::bind`**
  (pre-existing LSP hover gap — the Rust `analysis.rs` has none
  either for bind/connect).
- **Tuple `Result` payloads are supported for `Ok`/`Err`/`?` and
  whole-payload match binding only.** Tuple patterns inside a
  variant pattern (`Ok((a, b)) => ...`) are still not supported
  in codegen v0.1 (bind the payload, then destructure).
- **Embedded-IPv4 first-octet hex ≤ 255 parse limitation** (see
  §2.2); the v4.2 gates use `[::1]` and do not test embedded IPv4.
- **The `clean-stage1` vs `port-stage1` pair are byte-identical
  builds of the same sources; `clean-stage*` is the canonical
  clean-rebuild lineage, `port-stage*` the per-version port
  lineage.**

## 4. What remains (not in v4.2)

- Full TLS 1.3 from scratch (Dat's 2026-12-11 decision): the
  AES-GCM suites, secp256r1 ECDHE, RSA certificates and P-384/P-521
  are now done and interop-tested (§0.1 table, commits `01e8492`,
  `c6a1227`, `47ffcd3`, `753ae1d`, `a9d0e36`, `0e34d28`). Still to
  do, in order: Ed25519, X448, PSK/resumption/tickets/0-RTT,
  client certificates, ALPN, HelloRetryRequest, KeyUpdate — with
  test vectors and interop tests for each. If any part proves
  out of reach, document exactly which parts are done vs
  missing; do not ship the subset as complete.
- The TLS client slowdown fragility (see `docs/design/V4.2.md`
  §0.1 performance note): some artificial stack layouts still
  stall in the bignum loops. It does not affect the shipped
  fixtures, but the fix belongs in the compiler's register
  allocation, not in the crypto source.
- B8 is closed (send-on-closed channel panic kept, per Dat
  2026-12-11); macOS Intel channel wait/wake bug still open;
  v3.2.0 / v3.3.0 / v3.4.0 / v4.0.0 / v4.1.0 remain unpublished;
  Dat decides publish order.

## 5. Commits (local only, not pushed)

| Commit | What |
|---|---|
| `7754969` | v4.2: design doc (DNS+IPv6, regex, JSON, crypto, bounded TLS 1.3, HTTP v2) |
| `55663c5` | v4.2: Rust compiler — IPv6, socket extensions, read_bytes, unix_now |
| `0b78add` | v4.2: DNS package (packages/dns) |
| `5e464f8` | v4.2: regex package (packages/regex) |
| `f204071` | v4.2: JSON package (packages/json) |
| `f0e1833` | v4.2: crypto package (packages/crypto) + std::fs::read_up_to builtin |
| `dd09cfa` | v4.2: TLS 1.3 subset (packages/tls) + interop tests |
| `3dc0c6f` | v4.2: HTTP library v2 (keep-alive, chunked, serve_file, router, middleware) |
| `77e68c3` | Docs: Dat's 2026-12-11 decisions (full TLS 1.3 from scratch, B8 panic kept, GitHub static registry index, [features] in v3.4, FerOS Desktop custom themeable, v5.0 is complete) |
| `48adcc1` | v4.2: fix two parse_addr6 encodings in the direct-ELF emitter (§2.2) |
| `5aed0bf` | v4.2: port to the Ferra-written compiler (net v4.2 + tuple Result payloads + const str indexing; §2.1, §2.3, §2.4 fixes) |
| `a9d0e36` | v4.2: crypto — P-384 / P-521 ECDHE + ECDSA (FIPS 186-4) |
| `0e34d28` | v4.2: TLS — ECDSA P-384 / P-521 groups, schemes, certs, CertificateVerify; `bn_mul` hoist fixing the 35 s client slowdown |
| `82e141c` | v4.2 docs: mark RSA and P-384/P-521 Done in the §0.1 TLS table |
| `a990eb8` | v4.2 port: accept u64 literals above i64::MAX in the Ferra-written compiler (§2.5); `check_port_newpkgs.sh` (9/9 under port-stage3) |
| (this chunk) | v4.2 port chunk: e2e harness v4.2 cases (20) + this doc |

## 6. Version bump and release

Not done in this chunk: the version is still `4.1.0` everywhere
(`Cargo.toml`, SPEC header, README, Ferra driver version strings).
Bump to `4.2.0` only after the full-TLS-1.3 extension and final
verification, per the version-work skill — then write
`docs/releases/RELEASE-v4.2.0.md`.
