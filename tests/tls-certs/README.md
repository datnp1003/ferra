# TLS test certificates (test-only)

These certificates and keys are generated for the Ferra v4.2 TLS
tests only. They are **not** real credentials and must never be
used outside the test suite.

- `ca-cert.pem` — test CA (ECDSA P-256, CN=Test CA), self-signed.
  `ca-key.pem` is NOT committed (the CA key is not needed by the
  tests); the CA cert alone is the trust anchor.
- `server-cert.pem` / `server-key.pem` — test server certificate
  (ECDSA P-256, CN=localhost, SAN DNS:localhost + DNS:example.com),
  signed by the test CA, validity 2026-12-11 → 2027-12-11.
- `rsa-cert.pem` / `rsa-key.pem` — RSA-2048 test certificate
  (CN=localhost, SAN DNS:localhost), self-signed, for the
  negative interop test (Ferra TLS rejects RSA certificates
  with `"unsupported certificate"`).

Generated with `openssl` (see `docs/design/V4.2.md` §10.4).
The server private key is committed because the Ferra TLS test
server must load it; it signs nothing but test handshakes.
