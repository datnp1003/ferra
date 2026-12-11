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
- `rsa-ca-cert.pem` — RSA-2048 test CA (CN=Test RSA CA),
  self-signed with sha256WithRSAEncryption.
  `rsa-ca-key.pem` is NOT committed (not needed by the
  tests).
- `rsa-server-cert.pem` / `rsa-server-key.pem` — RSA-2048
  test server certificate (CN=localhost, SAN
  DNS:localhost + DNS:example.com + IP:127.0.0.1), signed
  by the RSA test CA with sha256WithRSAEncryption, for
  the RSA interop tests (Ferra client/server and
  openssl/curl in both directions). Validity
  2026-12-11 → 2027-12-11.
- `ca384-cert.pem` — second test CA (ECDSA P-256,
  CN=Test CA SHA384), self-signed with ecdsa-with-SHA384.
  `ca384-key.pem` is NOT committed (not needed by the tests).
- `server384-cert.pem` / `server384-key.pem` — test server
  certificate (ECDSA P-256, CN=localhost, SAN DNS:localhost
  + DNS:example.com + IP:127.0.0.1), signed by the SHA-384
  CA with ecdsa-with-SHA384, for the certificate-signature
  SHA-384 path (`cert_verify_sig` with sig_alg_ecdsa = 2).
  Validity 2026-12-11 → 2027-12-11.

Generated with `openssl` (see `docs/design/V4.2.md` §10.4).
The server private key is committed because the Ferra TLS test
server must load it; it signs nothing but test handshakes.
