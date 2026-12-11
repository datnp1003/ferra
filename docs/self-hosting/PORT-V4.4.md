# Ferra v4.4 — Port verification (post-quantum crypto)

> v4.4 is Ferra package code (`packages/crypto/` 0.2.0); no
> compiler change was needed in either compiler. The port rule
> therefore applies as verification: the new fixtures must
> compile and run under the Ferra-written stage-3 compiler, and
> re-bootstrap must stay byte-identical. Design:
> `docs/design/V4.4.md`.

## What was checked (2026-12-11, measured in-run)

| Check | Result |
|---|---|
| Compiler changes (Rust / Ferra-written) | none, except version strings in `ferra-src-clean/driver.fer` (4.3.1 → 4.4.0) |
| `tests/crypto_sha3.fer` under port-stage3 | output identical to `tests/crypto_sha3_expected.txt` (39 checks) |
| `tests/crypto_pqc.fer` under port-stage3 | output identical to `tests/crypto_pqc_expected.txt` (51 checks: ACVP KAT subset, round-trips, hybrid) |
| Same fixtures under Rust compiler, direct + `--emit-asm` | `crypto_sha3`, `crypto_sha3_asm`, `crypto_pqc`, `crypto_pqc_asm` pass in `tests/crypto_e2e.rs` |
| Gates under port-stage3 | fib `55`, wc `4 13 75`, threads_spawn `5050`, threads_mutex `4000`, channels_mpsc `1000`, channels_pipeline `110`, threads_alloc `22000 22000` |
| LSP harness under port-stage3 | 137/137 |
| Port e2e harness (`check_port_e2e.sh`, FERRA_BIN=port-stage3) | 150/150 (run pre-bump at 4.3.1; post-bump only version strings changed) |
| Re-bootstrap after 4.4.0 bump | stage-2 == stage-3 byte-identical (`cmp` exit 0), 5,401,152 bytes, SHA-256 `3105fe91d75d7f77e75efb0190f8dd09a50686e670ad3df117825d812a35c2a6`, reports `ferra 4.4.0` |
| Re-bootstrap before bump | also byte-identical, same size, SHA-256 `eb8b50206cca24684b7d5ba6930532791ab853132fe3592a51a4b22a213bb55e` (the 4.3.1 stage-3) |

## Notes

- The crypto package compiles under both compilers with no
  source divergence; there is no Ferra-compiler-specific crypto
  code to keep in sync.
- `ferra fmt --check` is clean on the touched `.fer` files
  (`packages/crypto/src/lib.fer`, `tests/crypto_sha3.fer`,
  `tests/crypto_pqc.fer`, `tools/pqc-interop/src/main.fer`).
