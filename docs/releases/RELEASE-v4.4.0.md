# Ferra v4.4.0 — Release Notes

> **Prepared 2026-12-11, not yet published.** Tag + release
> creation are Dat's manual steps (§5). The agent did not push
> to GitHub, did not tag, and did not create a release. Every
> number below was measured in this release run (Rust 1.100.1).

## 1. What Ferra is

Ferra is a memory-safe programming language that compiles
**straight to x86-64 machine code** — a Linux ELF executable
(and a Windows PE executable too), with no LLVM, no external
assembler or linker, and no garbage collector. It is written
in Rust, has Rust-like syntax and ownership (moves, borrows,
no null), and is deliberately simpler than Rust: no lifetime
annotations, no struct holding a reference.

- **Self-hosting:** the Ferra compiler is itself written in
  Ferra and compiles itself — stage-2 and stage-3 binaries are
  byte-identical (see §3). The Ferra-written compiler reports
  `ferra 4.4.0`, the same as the Rust compiler.
- **Packages:** `ferra.toml` manifests, path/registry/git
  dependencies, workspaces, `ferra.lock`, `ferra publish`,
  incremental builds, Cargo-style `[features]`.

Repository: https://github.com/datnp1003/ferra

## 2. Changelog — v4.3.1 → v4.4.0

Post-quantum crypto in the existing crypto package
(`packages/crypto/`, now version 0.2.0; called as `crypto::…` —
there is no `std::crypto` compiler builtin, see
`docs/design/V4.4.md` §0). No language or compiler changes
except version strings.

```ferra
// ML-KEM-768: keygen -> encapsulate -> decapsulate (k == k2)
// ML-DSA-65: keygen -> sign -> verify
crypto::ml_kem768_keygen()        // Result<(ek, dk), String>
crypto::ml_kem768_encapsulate(&ek) // Result<(k, c), String>
crypto::ml_kem768_decapsulate(&dk, &c)
crypto::ml_dsa65_keygen()         // Result<(pk, sk), String>
crypto::ml_dsa65_sign(&sk, msg, ctx)
crypto::ml_dsa65_verify(&pk, msg, ctx, &sig)  // bool
```

- **SHA3-256 / SHA3-512 / SHAKE128 / SHAKE256** (FIPS 202):
  `crypto::sha3_256`, `crypto::sha3_512`, `crypto::shake128`,
  `crypto::shake256` (extendable output, length-validated).
- **ML-KEM-768** (FIPS 203): keygen / encapsulate /
  decapsulate, seeded (`_internal`) variants for KAT, exact
  sizes ek 1184 / dk 2400 / c 1088 / K 32, modulus + hash
  input checks, implicit rejection on tampered ciphertexts.
  ML-KEM-512/1024 are not included.
- **ML-DSA-65** (FIPS 204): keygen / sign (hedged +
  deterministic) / verify with context strings, internal
  sign/verify variants, exact sizes pk 1952 / sk 4032 /
  sig 3309. ML-DSA-44/87 are not included.
- **Hybrid X25519 + ML-KEM-768 combiner API**
  (`crypto::hybrid_x25519_mlkem768_*`): client share 1216,
  server share 1120, combined secret 64 bytes
  (`K_mlkem || K_x25519`), layout following the IETF TLS
  hybrid design. **TLS negotiation is not included** —
  `packages/tls` does not yet offer a hybrid named group;
  that is the v4.4 follow-up.
- Randomness is the existing `crypto::random_bytes`
  (`/dev/urandom`, exact-length or error); seeded APIs take
  entropy explicitly for KAT and freestanding use.
- Constant-time contract and its limits are stated precisely
  in `docs/design/V4.4.md` §6 (decapsulation selection is
  branch-free; ML-DSA signing iteration count is variable, as
  in the reference implementations; no machine-level or
  zeroization guarantee is claimed).

## 3. Verified numbers (measured 2026-12-11)

| Check | Result |
|---|---|
| `cargo test --release -- --test-threads=1` | **611 passed** = 528 unit + 83 integration (crypto 12, tls 23, lsp_sessions 17, http 9, ui 9, registry 7, dns 2, json 2, regex 2) |
| SHA3/SHAKE fixture | 39 checks (empty/abc, rate boundaries 135–169, 200/500-byte SHAKE), expected values recomputed with Python `hashlib`; direct + `--emit-asm` + port-stage3 |
| ML-KEM/ML-DSA KAT | NIST ACVP vsId 42 subset: ML-KEM-768 keyGen tg2 tc26, encap tg2 tc26, decap tg5 tc86+tc87; ML-DSA-65 keyGen tg2 tc26, sigGen tg3 tc30 (deterministic) + tg4 tc40 (hedged), sigVer tg2 tc20/tc16 — all pass (`tests/crypto_pqc.fer`, 51 checks with round-trips/adversarial/hybrid; direct + `--emit-asm` + port-stage3) |
| Interop | pqcrypto 1.0.0 (compiled PQClean; host OpenSSL 3.0.13 has no ML-KEM/ML-DSA): Ferra encapsulate → reference decapsulate OK, reference encapsulate → Ferra decapsulate OK, Ferra sign → reference verify OK, reference sign → Ferra verify OK (`tools/pqc_interop.py`) |
| Gates (Rust + port-stage3) | fib `55`, wc `4 13 75`, package wc `4 13 75`, threads_spawn `5050`, threads_mutex `4000`, channels_mpsc `1000`, channels_pipeline `110`, threads_alloc `22000 22000` (also `--emit-asm`) |
| LSP / port e2e harnesses | LSP 137/137 under port-stage3; port e2e 150/150 (pre-bump; only version strings changed after) |
| Re-bootstrap | stage-2 == stage-3 byte-identical (`cmp` exit 0), 5,401,152 bytes, SHA-256 `3105fe91d75d7f77e75efb0190f8dd09a50686e670ad3df117825d812a35c2a6` |
| Release binary | `release/ferra-4.4.0-linux-x86_64`, 6,012,576 bytes, SHA-256 `1cce8f0045f21b46e4f05c602300e88b5bdd66be0edf7d8a0df0d8899a6a4182`, `--version` → `ferra 4.4.0` |
| `ferra fmt --check` | clean on touched `.fer` files |

## 4. Deviations and open items

- Only ML-KEM-768 and ML-DSA-65 (not 512/1024, not 44/87).
- Full hybrid TLS 1.3 negotiation is a follow-up; the hybrid
  combiner API exists and is tested, but no TLS handshake
  negotiates it yet.
- No SPHINCS+/Falcon/Classic McEliece, no PQC package
  signing, no HashML-DSA, no X.509/PKCS#8 encodings of the
  new keys (raw FIPS byte encodings only).
- Constant-time limits per design §6: variable signing
  iterations, SampleInBall/ExpandS/hint-packing data-dependent
  behaviour, no compiler/machine-level guarantee, no
  secret zeroization.
- Earlier open items are unchanged (real-hardware execution
  for Windows/macOS, UDP `send_to`, real VS Code, FerOS
  display server for the GUI/QEMU gate; several earlier
  versions still unpublished — Dat decides publish order).

## 5. Dat's manual publish steps

The agent does not push, tag, or create releases. To publish:

1. Push the local commits to GitHub (`main`), text files only
   (binaries under `release/` and stage binaries are
   git-ignored; the logo PNG/ICO still need manual upload if
   not already present).
2. Create tag `v4.4.0` at the pushed head.
3. Create the GitHub release `v4.4.0` and upload
   `release/ferra-4.4.0-linux-x86_64` plus
   `release/ferra-4.4.0-SHA256SUMS` as assets.
4. Optionally announce; suggested one-liner: "Ferra 4.4.0 —
   post-quantum crypto: SHA3/SHAKE, ML-KEM-768, ML-DSA-65 and
   a hybrid X25519+ML-KEM combiner in `packages/crypto`,
   ACVP-KAT and PQClean-interop verified."
