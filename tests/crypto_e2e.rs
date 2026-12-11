// Crypto package (docs/design/V4.2.md §4) end-to-end tests,
// driving the real `ferra` binary — no in-process harness.
// The probe package is built in a fresh temp dir per test.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

fn ferra_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ferra")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "ferra-crypto-e2e-{}-{tag}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ty = entry.file_type().unwrap();
        if ty.is_dir() {
            if entry.file_name() == "target" {
                continue;
            }
            copy_dir(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

fn run_cmd(cmd: &mut Command, what: &str) -> std::process::Output {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn {what}: {e}"));
    assert!(
        out.status.success(),
        "{what} failed (exit {:?}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

/// Build a probe package (fixture as `src/main.fer`, depending on
/// the real `packages/crypto`) and run it; return (stdout, stderr,
/// exit code, elapsed wall time for the probe run).
fn run_probe_fixture_flags(fixture: &str, emit_asm: bool) -> (String, String, i32, std::time::Duration) {
    let dir = temp_dir("probe");
    copy_dir(&repo_root().join("packages/crypto"), &dir.join("crypto"));
    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\ncrypto = { path = \"../crypto\" }\n",
    )
    .unwrap();
    fs::copy(repo_root().join(fixture), probe.join("src/main.fer")).unwrap();
    let mut cmd = Command::new(ferra_bin());
    cmd.arg("build").current_dir(&probe);
    if emit_asm {
        cmd.arg("--emit-asm");
    }
    run_cmd(&mut cmd, &format!("ferra build for {fixture}"));
    let start = Instant::now();
    let out = Command::new(probe.join("target/probe"))
        .output()
        .unwrap_or_else(|e| panic!("failed to run probe for {fixture}: {e}"));
    let elapsed = start.elapsed();
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let code = out.status.code().unwrap_or(-1);
    let _ = fs::remove_dir_all(&dir);
    (stdout, stderr, code, elapsed)
}

fn expected_lines() -> Vec<String> {
    vec![
        "sha256 empty OK".to_string(),
        "sha256 abc OK".to_string(),
        "sha256 56byte OK".to_string(),
        "sha256 1M a OK".to_string(),
        "sha512 empty OK".to_string(),
        "sha512 abc OK".to_string(),
        "sha512 1M a OK".to_string(),
        "sha384 empty OK".to_string(),
        "sha384 abc OK".to_string(),
        "sha384 1M a OK".to_string(),
        "hmac 1 OK".to_string(),
        "hmac 2 OK".to_string(),
        "hmac 3 OK".to_string(),
        "hkdf 1 OK".to_string(),
        "hkdf 3 OK".to_string(),
        "hkdf too large err hkdf length too large".to_string(),
        "hmac384 1 OK".to_string(),
        "hmac384 2 OK".to_string(),
        "hmac384 3 OK".to_string(),
        "hkdf384 1 OK".to_string(),
        "hkdf384 2 OK".to_string(),
        "hkdf384 too large err hkdf length too large".to_string(),
        "aes128 tc3 OK".to_string(),
        "aes128 tc4 OK".to_string(),
        "aes128 tc5 OK".to_string(),
        "aes128 tc6 OK".to_string(),
        "aes256 tc13 OK".to_string(),
        "aes256 tc14 OK".to_string(),
        "aes256 tc15 OK".to_string(),
        "aes256 tc16 OK".to_string(),
        "aes roundtrip OK".to_string(),
        "aes tamper err decryption failed".to_string(),
        "aes bad key err invalid key length".to_string(),
        "chacha 2.8.2 OK".to_string(),
        "chacha empty OK".to_string(),
        "chacha roundtrip OK".to_string(),
        "chacha tamper err decryption failed".to_string(),
        "x25519 alice_pub OK".to_string(),
        "x25519 shared_a OK".to_string(),
        "x25519 shared_b OK".to_string(),
        "x25519 iter1000 low byte 67 OK".to_string(),
        "x25519 zero err invalid shared secret".to_string(),
        "b64 hello OK".to_string(),
        "b64 decode OK".to_string(),
        "b64 bad err invalid base64".to_string(),
        "pem OK".to_string(),
        "pem bad err invalid pem".to_string(),
        "random16 len 16".to_string(),
        "random0 err invalid random length".to_string(),
        "random32 differ OK".to_string(),
    ]
}

fn expected_p256_lines() -> Vec<String> {
    vec![
        "p256_base_mult OK".to_string(),
        "p256_base_mult zero err invalid key".to_string(),
        "p256_base_mult n err invalid key".to_string(),
        "p256_point_mult 2G OK".to_string(),
        "p256_point_mult bad err invalid point".to_string(),
        "ecdsa_verify self OK".to_string(),
        "ecdsa_verify tampered OK".to_string(),
        "ecdsa_verify openssl OK".to_string(),
        "ecdsa_sign OK".to_string(),
        "ecdsa_sign zero err invalid key".to_string(),
        "ecdsa_sign short hash err invalid hash length".to_string(),
        "p256_ecdh OK".to_string(),
        "p256_ecdh bad err invalid point".to_string(),
        "ecdsa_verify sha384 OK".to_string(),
        "ecdsa_sign sha384 OK".to_string(),
    ]
}

fn assert_fixture(stdout: &str, stderr: &str, code: i32, elapsed: std::time::Duration, expected: Vec<String>) {
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        expected.len(),
        "line count: got {} lines, expected {}\nstdout: {stdout:?}",
        lines.len(),
        expected.len()
    );
    for (i, (got, want)) in lines.iter().zip(expected.iter()).enumerate() {
        assert_eq!(got, want, "line {i}: got {got:?}, want {want:?}");
    }
    // The whole fixture (including the 1000-iteration X25519
    // check and the ECDSA operations) must finish in bounded
    // time. Generous so a loaded machine does not flake; a
    // hang still fails.
    assert!(
        elapsed.as_secs() < 120,
        "fixture took too long ({elapsed:?})"
    );
}

#[test]
fn crypto_basic() {
    // docs/design/V4.2.md §4.8: every named test vector passes
    // (SHA-256, HMAC, HKDF, AES-GCM, ChaCha20-Poly1305, X25519,
    // P-256 + ECDSA, base64, PEM, random_bytes).
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_basic.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_lines());
}

#[test]
fn crypto_basic_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_basic.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_lines());
}

#[test]
fn crypto_p256() {
    // docs/design/V4.2.md §4.6/§4.8: P-256 + ECDSA (openssl as
    // oracle; RFC 6979 deterministic nonce). This runs as a
    // separate probe process from crypto_basic: the two fixtures
    // together allocate more than a single probe comfortably
    // holds (the X25519 1000-iteration loop plus the ECDSA
    // scalar mults and the Fermat mod-n inverse).
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_p256.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_p256_lines());
}

fn expected_rsa_lines() -> Vec<String> {
    vec![
        "modexp 3^5 mod 7 OK".to_string(),
        "modexp 2^16 mod 65537 OK".to_string(),
        "modexp 0^5 mod 7 OK".to_string(),
        "modexp 5^0 mod 7 OK".to_string(),
        "modexp even err even modulus".to_string(),
        "rsa_parse_public_key OK".to_string(),
        "rsa_parse_public_key short err OK".to_string(),
        "rsa_verify_pkcs1v15 OK".to_string(),
        "rsa_verify_pkcs1v15 tampered OK".to_string(),
        "rsa_verify_pkcs1v15 wrong hash OK".to_string(),
        "rsa_verify_pss OK".to_string(),
        "rsa_verify_pss tampered OK".to_string(),
        "rsa_parse_private_key OK".to_string(),
        "rsa_sign_pss self-verify OK".to_string(),
    ]
}

#[test]
fn crypto_p256_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_p256.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_p256_lines());
}

fn expected_p384_lines() -> Vec<String> {
    vec![
        "p384_base_mult 1 OK".to_string(),
        "p384_base_mult 0 err invalid scalar".to_string(),
        "p384_base_mult n err invalid scalar".to_string(),
        "p384_ecdh OK".to_string(),
        "p384_ecdh sym OK".to_string(),
        "p384_ecdh bad point err invalid point".to_string(),
        "ecdsa_p384_verify openssl OK".to_string(),
        "ecdsa_p384_verify tampered OK".to_string(),
        "ecdsa_p384_sign self-verify OK".to_string(),
        "p521_base_mult 1 OK".to_string(),
        "p521_base_mult 0 err invalid scalar".to_string(),
        "p521_ecdh OK".to_string(),
        "ecdsa_p521_verify openssl OK".to_string(),
        "ecdsa_p521_sign self-verify OK".to_string(),
    ]
}

#[test]
fn crypto_rsa() {
    // docs/design/V4.2.md §4.8: RSA (RFC 8017) — bignum
    // modexp, SPKI/PKCS#8 parsing, RSASSA-PKCS1-v1_5 and
    // RSASSA-PSS verification, PSS signing (CRT), all with
    // openssl as oracle. Runs as a separate probe process:
    // the 2048-bit Montgomery exponentiations are heavy
    // enough to keep apart from the other fixtures.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_rsa.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_rsa_lines());
}

#[test]
fn crypto_rsa_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_rsa.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_rsa_lines());
}

#[test]
fn crypto_p384() {
    // docs/design/V4.2.md §4.8: P-384 / P-521 (FIPS 186-4)
    // — base mult, ECDH, ECDSA verify/sign, all with
    // openssl as oracle. Separate probe process: the
    // Montgomery scalar multiplications are heavy enough
    // to keep apart from the other fixtures.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_p384.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_p384_lines());
}

#[test]
fn crypto_p384_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_p384.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_p384_lines());
}

fn expected_sha3_lines() -> Vec<String> {
    // Generated from tests/crypto_sha3.fer check names; every
    // expected digest was recomputed with Python hashlib.
    include_str!("crypto_sha3_expected.txt")
        .lines()
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn crypto_sha3() {
    // docs/design/V4.4.md §2/§8: SHA3-256 + SHAKE128/256
    // (FIPS 202) known answers, rate boundaries, long output.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_sha3.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_sha3_lines());
}

#[test]
fn crypto_sha3_asm() {
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_sha3.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_sha3_lines());
}

fn expected_pqc_lines() -> Vec<String> {
    include_str!("crypto_pqc_expected.txt")
        .lines()
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn crypto_pqc() {
    // docs/design/V4.4.md §8: ML-KEM-768 + ML-DSA-65 NIST
    // ACVP KAT subset (vsId 42), randomized round-trips,
    // adversarial cases, hybrid X25519+ML-KEM.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_pqc.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_pqc_lines());
}

#[test]
fn crypto_pqc_asm() {
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/crypto_pqc.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed, expected_pqc_lines());
}
