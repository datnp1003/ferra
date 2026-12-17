// TLS package (docs/design/V4.2.md §5, §10.4) end-to-end
// tests, driving the real `ferra` binary — no in-process
// harness. The probe packages are built in fresh temp dirs
// per test. The test certificates live in tests/tls-certs/
// (test-only keys, see tests/tls-certs/README.md).

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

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
        "ferra-tls-e2e-{}-{tag}-{n}",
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

/// Build a probe package (fixture as `src/main.fer`, depending
/// on the real `packages/tls` + `packages/crypto` +
/// `packages/dns`) and return the probe binary path.
fn build_probe(dir: &Path, fixture: &str, name: &str) -> PathBuf {
    copy_dir(&repo_root().join("packages/tls"), &dir.join("tls"));
    copy_dir(&repo_root().join("packages/crypto"), &dir.join("crypto"));
    copy_dir(&repo_root().join("packages/dns"), &dir.join("dns"));
    let probe = dir.join(name);
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\ntls = { path = \"../tls\" }\n",
    )
    .unwrap();
    fs::copy(repo_root().join(fixture), probe.join("src/main.fer")).unwrap();
    let mut cmd = Command::new(ferra_bin());
    cmd.arg("build").current_dir(&probe);
    run_cmd(&mut cmd, &format!("ferra build for {fixture}"));
    // The package name is "probe", so the binary is
    // target/probe regardless of the probe dir name.
    probe.join("target").join("probe")
}

/// Copy the test certificates into the temp dir; returns the
/// cert dir path.
fn copy_certs(dir: &Path) -> PathBuf {
    let certs = dir.join("certs");
    copy_dir(&repo_root().join("tests/tls-certs"), &certs);
    certs
}

/// A spawned child whose stdout/stderr are read by a
/// background thread into shared buffers, so the test can
/// watch for a readiness line ("listening") without opening
/// a TCP connection (a TCP probe would consume the test
/// server's single `accept()`).
struct Proc {
    child: Child,
    out: std::sync::Arc<std::sync::Mutex<String>>,
    err: std::sync::Arc<std::sync::Mutex<String>>,
}

fn spawn(cmd: &mut Command, what: &str) -> Proc {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn {what}: {e}"));
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out2 = out.clone();
    let mut so = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match so.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut g = out2.lock().unwrap();
                    g.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }
        }
    });
    let err2 = err.clone();
    let mut se = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match se.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut g = err2.lock().unwrap();
                    g.push_str(&String::from_utf8_lossy(&buf[..n]));
                }
            }
        }
    });
    Proc { child, out, err }
}

impl Proc {
    fn kill(&mut self) {
        let _ = self.child.kill();
    }
    fn wait(&mut self) {
        let _ = self.child.wait();
    }
}

/// Wait until the process has printed `needle` on stdout
/// (up to 10s) — the readiness signal, no TCP probe.
fn wait_for_output(proc: &mut Proc, needle: &str, what: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if proc.out.lock().unwrap().contains(needle) {
            return;
        }
        match proc.child.try_wait() {
            Ok(Some(status)) => {
                panic!(
                    "{what} exited early (code {:?}) before printing {needle:?}: stdout {:?}",
                    status.code(),
                    proc.out.lock().unwrap()
                );
            }
            Ok(None) => {}
            Err(e) => panic!("{what} wait failed: {e}"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "{what} never printed {needle:?}: stdout {:?}",
        proc.out.lock().unwrap()
    );
}

/// Wait for a child to exit (up to `secs`), returning its
/// collected stdout/stderr/exit code. Kills it on timeout.
fn wait_child(mut proc: Proc, secs: u64, what: &str) -> (String, String, i32) {
    let start = Instant::now();
    loop {
        match proc.child.try_wait() {
            Ok(Some(status)) => {
                std::thread::sleep(Duration::from_millis(100));
                let out = proc.out.lock().unwrap().clone();
                let err = proc.err.lock().unwrap().clone();
                return (out, err, status.code().unwrap_or(-1));
            }
            Ok(None) => {
                if start.elapsed() > Duration::from_secs(secs) {
                    let _ = proc.child.kill();
                    let _ = proc.child.wait();
                    panic!("{what} timed out after {secs}s");
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("{what} wait failed: {e}"),
        }
    }
}

fn cert_path(certs: &Path, name: &str) -> String {
    certs.join(name).to_string_lossy().into_owned()
}

#[test]
fn tls_ferra_to_ferra() {
    // Ferra TLS client <-> Ferra TLS server (design §10.4):
    // full handshake, one round trip, clean close.
    let dir = temp_dir("ff");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let port = 18460;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg(cert_path(&certs, "server-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, "ca-cert.pem"))
                .arg("echo"),
            "tls client",
        ),
        30,
        "tls client",
    );
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(
        cout.contains("tls connected"),
        "client stdout: {cout:?}"
    );
    assert!(
        cout.contains("hello from ferra tls"),
        "client stdout: {cout:?}"
    );
    assert!(cout.contains("closed"), "client stdout: {cout:?}");
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    assert!(sout.contains("read 4 bytes"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_curl() {
    // Ferra TLS server answers curl (design §10.4): 200 +
    // the expected body, verified against the test CA.
    let dir = temp_dir("curl");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18461;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg(cert_path(&certs, "server-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let out = Command::new("curl")
        .arg("-s")
        .arg("-i")
        .arg("--cacert")
        .arg(cert_path(&certs, "ca-cert.pem"))
        .arg(format!("https://127.0.0.1:{port}/"))
        .output()
        .expect("failed to run curl");
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.status.success(),
        "curl failed (exit {:?}): {body:?}",
        out.status.code()
    );
    assert!(body.contains("HTTP/1.1 200 OK"), "curl body: {body:?}");
    assert!(
        body.contains("hello from ferra tls"),
        "curl body: {body:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_s_client() {
    // openssl s_client reports TLSv1.3 with
    // TLS_CHACHA20_POLY1305_SHA256 and verifies the chain
    // against the test CA (design §10.4). The suite is
    // restricted so the assertion is deterministic: the
    // Ferra server picks the client's first offered suite,
    // and s_client offers AES-256-GCM first by default.
    let dir = temp_dir("sclient");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18462;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg(cert_path(&certs, "server-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let mut sclient = spawn(
        Command::new("openssl")
            .arg("s_client")
            .arg("-connect")
            .arg(format!("127.0.0.1:{port}"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "ca-cert.pem"))
            .arg("-tls1_3")
            .arg("-ciphersuites")
            .arg("TLS_CHACHA20_POLY1305_SHA256")
            .stdin(Stdio::null()),
        "openssl s_client",
    );
    let (out, _err, _code) = wait_child(sclient, 15, "openssl s_client");
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.contains("TLSv1.3, Cipher is TLS_CHACHA20_POLY1305_SHA256"),
        "s_client output: {out:?}"
    );
    assert!(
        out.contains("Verify return code: 0 (ok)"),
        "s_client output: {out:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_s_client_aes128() {
    // Same as above with the AES-128-GCM-SHA256 suite.
    tls_server_answers_s_client_suite(18466, "TLS_AES_128_GCM_SHA256");
}

#[test]
fn tls_server_answers_s_client_aes256() {
    // Same as above with the AES-256-GCM-SHA384 suite.
    // This exercises the SHA-384 key schedule end to end.
    tls_server_answers_s_client_suite(18467, "TLS_AES_256_GCM_SHA384");
}

fn tls_server_answers_s_client_suite(port: u16, suite: &str) {
    let dir = temp_dir(&format!("sclient-{suite}"));
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg(cert_path(&certs, "server-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let mut sclient = spawn(
        Command::new("openssl")
            .arg("s_client")
            .arg("-connect")
            .arg(format!("127.0.0.1:{port}"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "ca-cert.pem"))
            .arg("-tls1_3")
            .arg("-ciphersuites")
            .arg(suite)
            .stdin(Stdio::null()),
        "openssl s_client",
    );
    let (out, _err, _code) = wait_child(sclient, 15, "openssl s_client");
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.contains(&format!("TLSv1.3, Cipher is {suite}")),
        "s_client output: {out:?}"
    );
    assert!(
        out.contains("Verify return code: 0 (ok)"),
        "s_client output: {out:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_curl_aes256() {
    // curl against the Ferra server with the AES-256-GCM
    // suite forced (the default curl negotiation also
    // picks AES-256-GCM first).
    let dir = temp_dir("curl-aes256");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18468;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg(cert_path(&certs, "server-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let out = Command::new("curl")
        .arg("-s")
        .arg("-i")
        .arg("--tls13-ciphers")
        .arg("TLS_AES_256_GCM_SHA384")
        .arg("--cacert")
        .arg(cert_path(&certs, "ca-cert.pem"))
        .arg(format!("https://127.0.0.1:{port}/"))
        .output()
        .expect("failed to run curl");
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.status.success(),
        "curl failed (exit {:?}): {body:?}",
        out.status.code()
    );
    assert!(body.contains("HTTP/1.1 200 OK"), "curl body: {body:?}");
    assert!(
        body.contains("hello from ferra tls"),
        "curl body: {body:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_s_client_sha384_cert() {
    // The Ferra server serves a certificate signed with
    // ecdsa-with-SHA384 (and a SHA-384 CA): s_client must
    // verify the chain. This exercises the certificate
    // signature SHA-384 path on the client side too (the
    // Ferra client test below uses the same certs).
    let dir = temp_dir("sclient-sha384");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18469;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server384-cert.pem"))
            .arg(cert_path(&certs, "server384-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let mut sclient = spawn(
        Command::new("openssl")
            .arg("s_client")
            .arg("-connect")
            .arg(format!("127.0.0.1:{port}"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "ca384-cert.pem"))
            .arg("-tls1_3")
            .stdin(Stdio::null()),
        "openssl s_client",
    );
    let (out, _err, _code) = wait_child(sclient, 15, "openssl s_client");
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.contains("Verify return code: 0 (ok)"),
        "s_client output: {out:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_talks_to_s_server() {
    // Ferra TLS client talks to a real TLS server: a local
    // openssl s_server (TLS 1.3, P-256 cert) on localhost
    // (design §10.4). The client fetches / and prints the
    // status line.
    let dir = temp_dir("sserver");
    let certs = copy_certs(&dir);
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let port = 18463;
    let mut sserver = spawn(
        Command::new("openssl")
            .arg("s_server")
            .arg("-accept")
            .arg(port.to_string())
            .arg("-cert")
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg("-key")
            .arg(cert_path(&certs, "server-key.pem"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "ca-cert.pem"))
            .arg("-tls1_3")
            .arg("-www")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
        "openssl s_server",
    );
    // s_server accepts many connections, so a TCP probe is fine.
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, "ca-cert.pem"))
                .arg("http"),
            "tls client",
        ),
        30,
        "tls client",
    );
    let _ = sserver.kill();
    let _ = sserver.wait();
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(
        cout.contains("tls connected"),
        "client stdout: {cout:?}"
    );
    assert!(
        cout.contains("status: HTTP/1.0 200 ok"),
        "client stdout: {cout:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_talks_to_s_server_p256() {
    // Same as above, but s_server is restricted to the
    // secp256r1 group, so the Ferra client must do P-256
    // ECDHE (p256_ecdh) instead of X25519.
    let dir = temp_dir("sserver-p256");
    let certs = copy_certs(&dir);
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let port = 18470;
    let mut sserver = spawn(
        Command::new("openssl")
            .arg("s_server")
            .arg("-accept")
            .arg(port.to_string())
            .arg("-cert")
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg("-key")
            .arg(cert_path(&certs, "server-key.pem"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "ca-cert.pem"))
            .arg("-tls1_3")
            .arg("-groups")
            .arg("P-256")
            .arg("-www")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
        "openssl s_server",
    );
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, "ca-cert.pem"))
                .arg("http"),
            "tls client",
        ),
        30,
        "tls client",
    );
    let _ = sserver.kill();
    let _ = sserver.wait();
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(
        cout.contains("tls connected"),
        "client stdout: {cout:?}"
    );
    assert!(
        cout.contains("status: HTTP/1.0 200 ok"),
        "client stdout: {cout:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_accepts_sha384_cert() {
    // The Ferra client against the Ferra server serving
    // the ecdsa-with-SHA384 certificate (trust anchor
    // ca384-cert.pem): the chain verifies through the
    // SHA-384 certificate signature path, and the
    // handshake completes.
    let dir = temp_dir("sha384-client");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let port = 18471;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server384-cert.pem"))
            .arg(cert_path(&certs, "server384-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, "ca384-cert.pem"))
                .arg("echo"),
            "tls client",
        ),
        30,
        "tls client",
    );
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(
        cout.contains("tls connected"),
        "client stdout: {cout:?}"
    );
    assert!(
        cout.contains("hello from ferra tls"),
        "client stdout: {cout:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_accepts_rsa_cert() {
    // RSA is supported now (design §0.1): the Ferra client
    // against the Ferra server serving the CA-signed RSA
    // test certificate (sha256WithRSAEncryption, trust
    // anchor rsa-ca-cert.pem) completes the handshake —
    // chain verified with RSASSA-PKCS1-v1_5, Certificate-
    // Verify with RSA-PSS.
    let dir = temp_dir("rsa-client");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let port = 18464;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "rsa-server-cert.pem"))
            .arg(cert_path(&certs, "rsa-server-key.pem")),
        "tls server (rsa)",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, "rsa-ca-cert.pem"))
                .arg("echo"),
            "tls client",
        ),
        30,
        "tls client",
    );
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(
        cout.contains("tls connected"),
        "client stdout: {cout:?}"
    );
    assert!(
        cout.contains("hello from ferra tls"),
        "client stdout: {cout:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_s_client_rsa() {
    // openssl s_client against the Ferra server serving the
    // RSA certificate: verifies the chain (return code 0)
    // and reports a 2048-bit server public key.
    let dir = temp_dir("rsa-sclient");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18472;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "rsa-server-cert.pem"))
            .arg(cert_path(&certs, "rsa-server-key.pem")),
        "tls server (rsa)",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let mut sclient = spawn(
        Command::new("openssl")
            .arg("s_client")
            .arg("-connect")
            .arg(format!("127.0.0.1:{port}"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "rsa-ca-cert.pem"))
            .arg("-tls1_3")
            .stdin(Stdio::null()),
        "openssl s_client",
    );
    let (out, _err, _code) = wait_child(sclient, 15, "openssl s_client");
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.contains("Verify return code: 0 (ok)"),
        "s_client output: {out:?}"
    );
    assert!(
        out.contains("Server public key is 2048 bit"),
        "s_client output: {out:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_talks_to_s_server_rsa() {
    // The Ferra client against openssl s_server with the RSA
    // certificate: the chain verifies with PKCS1-v1_5 and
    // the CertificateVerify with RSA-PSS.
    let dir = temp_dir("rsa-sserver");
    let certs = copy_certs(&dir);
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let port = 18473;
    let mut sserver = spawn(
        Command::new("openssl")
            .arg("s_server")
            .arg("-accept")
            .arg(port.to_string())
            .arg("-cert")
            .arg(cert_path(&certs, "rsa-server-cert.pem"))
            .arg("-key")
            .arg(cert_path(&certs, "rsa-server-key.pem"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "rsa-ca-cert.pem"))
            .arg("-tls1_3")
            .arg("-www")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
        "openssl s_server",
    );
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, "rsa-ca-cert.pem"))
                .arg("http"),
            "tls client",
        ),
        30,
        "tls client",
    );
    let _ = sserver.kill();
    let _ = sserver.wait();
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(
        cout.contains("tls connected"),
        "client stdout: {cout:?}"
    );
    assert!(
        cout.contains("status: HTTP/1.0 200 ok"),
        "client stdout: {cout:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_answers_curl_rsa() {
    // curl against the Ferra server serving the RSA
    // certificate (default negotiation: AES-256-GCM).
    let dir = temp_dir("rsa-curl");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18474;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "rsa-server-cert.pem"))
            .arg(cert_path(&certs, "rsa-server-key.pem")),
        "tls server (rsa)",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let out = Command::new("curl")
        .arg("-s")
        .arg("-i")
        .arg("--cacert")
        .arg(cert_path(&certs, "rsa-ca-cert.pem"))
        .arg(format!("https://127.0.0.1:{port}/"))
        .output()
        .expect("failed to run curl");
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.status.success(),
        "curl failed (exit {:?}): {body:?}",
        out.status.code()
    );
    assert!(body.contains("HTTP/1.1 200 OK"), "curl body: {body:?}");
    assert!(
        body.contains("hello from ferra tls"),
        "curl body: {body:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_rejects_tls12_client() {
    // Negative interop (design §10.4): the Ferra server
    // against a TLS 1.2-only client fails cleanly — no
    // handshake completes, no plaintext is served.
    let dir = temp_dir("tls12");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let port = 18465;
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, "server-cert.pem"))
            .arg(cert_path(&certs, "server-key.pem")),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let mut sclient = spawn(
        Command::new("openssl")
            .arg("s_client")
            .arg("-connect")
            .arg(format!("127.0.0.1:{port}"))
            .arg("-CAfile")
            .arg(cert_path(&certs, "ca-cert.pem"))
            .arg("-tls1_2")
            .stdin(Stdio::null()),
        "openssl s_client -tls1_2",
    );
    let (out, _err, _code) = wait_child(sclient, 15, "openssl s_client -tls1_2");
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.contains("no peer certificate available"),
        "s_client unexpectedly got a certificate: {out:?}"
    );
    assert!(
        out.contains("Cipher is (NONE)"),
        "s_client unexpectedly negotiated a cipher: {out:?}"
    );
    assert!(
        !out.contains("Cipher is TLS_CHACHA20_POLY1305_SHA256"),
        "s_client unexpectedly negotiated: {out:?}"
    );
    assert!(
        sout.contains("tls accept:"),
        "server stdout: {sout:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

// ---- P-384 / P-521 (design §0.1) ----

fn tls_both_ways_curve(port: u16, cert: &str, key: &str, ca: &str, tag: &str) {
    // Ferra client against the Ferra server serving a
    // P-384 or P-521 certificate: chain verified with the
    // matching curve, CertificateVerify under 0x0503 /
    // 0x0603, ECDHE on the server's preferred group.
    let dir = temp_dir(&format!("bothways-{tag}"));
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, cert))
            .arg(cert_path(&certs, key)),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, ca))
                .arg("echo"),
            "tls client",
        ),
        60,
        "tls client",
    );
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(cout.contains("tls connected"), "client stdout: {cout:?}");
    assert!(
        cout.contains("hello from ferra tls"),
        "client stdout: {cout:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_p384_both_ways() {
    tls_both_ways_curve(
        18472,
        "p384r1-server-cert.pem",
        "p384r1-server-key.pem",
        "p384r1-ca-cert.pem",
        "p384",
    );
}

#[test]
fn tls_p521_both_ways() {
    tls_both_ways_curve(
        18473,
        "p521r1-server-cert.pem",
        "p521r1-server-key.pem",
        "p521r1-ca-cert.pem",
        "p521",
    );
}

fn tls_server_answers_s_client_group(
    port: u16,
    cert: &str,
    key: &str,
    ca: &str,
    group: &str,
    temp_label: &str,
    tag: &str,
) {
    // openssl s_client against the Ferra server, forced to
    // the named group: the server must do ECDHE on that
    // group (Server/Peer Temp Key line) and the chain must
    // verify (return code 0).
    let dir = temp_dir(&format!("sclient-{tag}"));
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, cert))
            .arg(cert_path(&certs, key)),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let mut sclient = spawn(
        Command::new("openssl")
            .arg("s_client")
            .arg("-connect")
            .arg(format!("127.0.0.1:{port}"))
            .arg("-CAfile")
            .arg(cert_path(&certs, ca))
            .arg("-tls1_3")
            .arg("-groups")
            .arg(group)
            .stdin(Stdio::null()),
        "openssl s_client",
    );
    let (out, _err, _code) = wait_child(sclient, 30, "openssl s_client");
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    // OpenSSL < 3.5 prints "Server Temp Key", 3.5+ prints
    // "Peer Temp Key" for the same negotiated group.
    let temp = format!("Temp Key: ECDH, {temp_label}");
    assert!(
        out.contains(&format!("Server {temp}")) || out.contains(&format!("Peer {temp}")),
        "s_client output: {out:?}"
    );
    assert!(
        out.contains("Verify return code: 0 (ok)"),
        "s_client output: {out:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_p384_answers_s_client_p384() {
    tls_server_answers_s_client_group(
        18474,
        "p384r1-server-cert.pem",
        "p384r1-server-key.pem",
        "p384r1-ca-cert.pem",
        "P-384",
        "secp384r1, 384 bits",
        "p384",
    );
}

#[test]
fn tls_server_p521_answers_s_client_p521() {
    tls_server_answers_s_client_group(
        18475,
        "p521r1-server-cert.pem",
        "p521r1-server-key.pem",
        "p521r1-ca-cert.pem",
        "P-521",
        "secp521r1, 521 bits",
        "p521",
    );
}

fn tls_client_talks_to_s_server_group(
    port: u16,
    cert: &str,
    key: &str,
    ca: &str,
    group: &str,
    tag: &str,
) {
    // Ferra client against openssl s_server with the named
    // group forced: the client must do ECDHE on that group
    // and verify the chain + CertificateVerify (0x0503 /
    // 0x0603) with the matching curve.
    let dir = temp_dir(&format!("sserver-{tag}"));
    let certs = copy_certs(&dir);
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let mut sserver = spawn(
        Command::new("openssl")
            .arg("s_server")
            .arg("-accept")
            .arg(port.to_string())
            .arg("-cert")
            .arg(cert_path(&certs, cert))
            .arg("-key")
            .arg(cert_path(&certs, key))
            .arg("-CAfile")
            .arg(cert_path(&certs, ca))
            .arg("-tls1_3")
            .arg("-groups")
            .arg(group)
            .arg("-www")
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
        "openssl s_server",
    );
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(&client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(&certs, ca))
                .arg("http"),
            "tls client",
        ),
        60,
        "tls client",
    );
    let _ = sserver.kill();
    let _ = sserver.wait();
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    assert!(cout.contains("tls connected"), "client stdout: {cout:?}");
    assert!(
        cout.contains("status: HTTP/1.0 200 ok"),
        "client stdout: {cout:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_p384_talks_to_s_server() {
    tls_client_talks_to_s_server_group(
        18476,
        "p384r1-server-cert.pem",
        "p384r1-server-key.pem",
        "p384r1-ca-cert.pem",
        "P-384",
        "p384",
    );
}

#[test]
fn tls_client_p521_talks_to_s_server() {
    tls_client_talks_to_s_server_group(
        18477,
        "p521r1-server-cert.pem",
        "p521r1-server-key.pem",
        "p521r1-ca-cert.pem",
        "P-521",
        "p521",
    );
}

fn tls_server_answers_curl_curve(port: u16, cert: &str, key: &str, ca: &str, tag: &str) {
    // curl against the Ferra server serving a P-384 /
    // P-521 certificate.
    let dir = temp_dir(&format!("curl-{tag}"));
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let mut server = spawn(
        Command::new(&server_bin)
            .arg(port.to_string())
            .arg(cert_path(&certs, cert))
            .arg(cert_path(&certs, key)),
        "tls server",
    );
    wait_for_output(&mut server, "listening", "tls server");
    let out = Command::new("curl")
        .arg("-s")
        .arg("-i")
        .arg("--cacert")
        .arg(cert_path(&certs, ca))
        .arg(format!("https://127.0.0.1:{port}/"))
        .output()
        .expect("failed to run curl");
    let body = String::from_utf8_lossy(&out.stdout).into_owned();
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server");
    assert!(
        out.status.success(),
        "curl failed (exit {:?}): {body:?}",
        out.status.code()
    );
    assert!(body.contains("HTTP/1.1 200 OK"), "curl body: {body:?}");
    assert!(
        body.contains("hello from ferra tls"),
        "curl body: {body:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_server_p384_answers_curl() {
    tls_server_answers_curl_curve(
        18478,
        "p384r1-server-cert.pem",
        "p384r1-server-key.pem",
        "p384r1-ca-cert.pem",
        "p384",
    );
}

#[test]
fn tls_server_p521_answers_curl() {
    tls_server_answers_curl_curve(
        18479,
        "p521r1-server-cert.pem",
        "p521r1-server-key.pem",
        "p521r1-ca-cert.pem",
        "p521",
    );
}

// ---- Long certificate chains (chain cap 10) ----

/// Run one Ferra-server/Ferra-client pair where the server
/// presents `chain_file` (a PEM bundle, leaf first) and the
/// client trusts `ca_file`; returns (client stdout, server
/// stdout). Used for the long-chain cases below, where the
/// client may reject the chain (the server then fails
/// reading the client Finished and exits).
fn tls_chain_case(
    server_bin: &Path,
    client_bin: &Path,
    certs: &Path,
    port: u16,
    chain_file: &str,
    ca_file: &str,
) -> (String, String) {
    let mut server = spawn(
        Command::new(server_bin)
            .arg(port.to_string())
            .arg(cert_path(certs, chain_file))
            .arg(cert_path(certs, "chain-server-key.pem")),
        "tls server (chain)",
    );
    wait_for_output(&mut server, "listening", "tls server (chain)");
    let (cout, _cerr, ccode) = wait_child(
        spawn(
            Command::new(client_bin)
                .arg(port.to_string())
                .arg("localhost")
                .arg(cert_path(certs, ca_file))
                .arg("echo"),
            "tls client (chain)",
        ),
        30,
        "tls client (chain)",
    );
    let (sout, _serr, _scode) = wait_child(server, 10, "tls server (chain)");
    assert_eq!(ccode, 0, "client stderr: {_cerr}");
    (cout, sout)
}

#[test]
fn tls_client_accepts_five_cert_chain() {
    // Regression: the client used to reject presented
    // chains longer than 3 certificates, which broke real
    // cross-signed chains (example.com presents 4). The
    // fixture presents 5: leaf <- CA1 <- CA2 <- CA3 <-
    // root, with the root as trust anchor.
    let dir = temp_dir("chain5");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");
    let (cout, sout) = tls_chain_case(
        &server_bin,
        &client_bin,
        &certs,
        18480,
        "chain-server-chain.pem",
        "chain-root-cert.pem",
    );
    assert!(cout.contains("tls connected"), "client stdout: {cout:?}");
    assert!(
        cout.contains("hello from ferra tls"),
        "client stdout: {cout:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");

    // Cross-signed root (the example.com shape): the
    // presented root has the trust anchor's subject and
    // key but was issued by an unrelated CA that is not
    // trusted. Validation terminates at the presented
    // root instead of demanding its issuer.
    let (cout, sout) = tls_chain_case(
        &server_bin,
        &client_bin,
        &certs,
        18484,
        "chain-cross-server-chain.pem",
        "chain-root-cert.pem",
    );
    assert!(cout.contains("tls connected"), "client stdout: {cout:?}");
    assert!(
        cout.contains("hello from ferra tls"),
        "client stdout: {cout:?}"
    );
    assert!(sout.contains("tls accepted"), "server stdout: {sout:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tls_client_rejects_bad_long_chains() {
    // Raising the cap must not weaken validation: an
    // expired leaf, a chain that does not lead to the
    // trusted root, and a chain over the cap (11 presented
    // certificates) are all still rejected.
    let dir = temp_dir("chain-bad");
    let certs = copy_certs(&dir);
    let server_bin = build_probe(&dir, "tests/tls_server.fer", "tls-server");
    let client_bin = build_probe(&dir, "tests/tls_client.fer", "tls-client");

    // Expired leaf (validity 2020-2021), otherwise the
    // same 5-cert chain and trust anchor.
    let (cout, _sout) = tls_chain_case(
        &server_bin,
        &client_bin,
        &certs,
        18481,
        "chain-expired-server-chain.pem",
        "chain-root-cert.pem",
    );
    assert!(
        cout.contains("tls connect: certificate expired"),
        "client stdout: {cout:?}"
    );
    assert!(!cout.contains("tls connected"), "client stdout: {cout:?}");

    // Wrong root: the unrelated other CA does not anchor
    // this chain.
    let (cout, _sout) = tls_chain_case(
        &server_bin,
        &client_bin,
        &certs,
        18482,
        "chain-server-chain.pem",
        "chain-other-ca-cert.pem",
    );
    assert!(
        cout.contains("tls connect: tls handshake failed"),
        "client stdout: {cout:?}"
    );
    assert!(!cout.contains("tls connected"), "client stdout: {cout:?}");

    // Oversized: 11 presented certificates (the 5-cert
    // chain plus 6 repeats of CA1) exceed the cap of 10
    // and are rejected before chain validation.
    let chain = fs::read_to_string(certs.join("chain-server-chain.pem")).unwrap();
    let ca1 = fs::read_to_string(certs.join("chain-ca1-cert.pem")).unwrap();
    let mut oversized = chain;
    for _ in 0..6 {
        oversized.push_str(&ca1);
    }
    fs::write(certs.join("chain-oversized.pem"), oversized).unwrap();
    let (cout, _sout) = tls_chain_case(
        &server_bin,
        &client_bin,
        &certs,
        18483,
        "chain-oversized.pem",
        "chain-root-cert.pem",
    );
    assert!(
        cout.contains("tls connect: certificate chain too long"),
        "client stdout: {cout:?}"
    );
    assert!(!cout.contains("tls connected"), "client stdout: {cout:?}");
    let _ = fs::remove_dir_all(&dir);
}
