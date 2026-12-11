// HTTP library (docs/design/NET.md §2) + hello-server (docs/design/NET.md §3) end-to-end
// tests, driving the real `ferra` binary — no in-process harness.
// Fixture packages are built in a fresh temp dir per test; the
// hello-server tests spawn the real server and talk to it with
// `curl` (raw `TcpStream` writes for the survival cases).
//
// NOTE: the docs/design/NET.md §5.2 `--emit-asm` parity gate for
// `net_http_smoke` is covered by `net_http_smoke_fixture_asm`
// below, and the direct-emitter `net_http_smoke_fixture` runs
// un-ignored — both were blocked by pre-existing compiler bugs
// (docs/design/NET.md §7 Q15 + Q16: concurrent heap allocation in spawned
// threads corrupted memory), fixed in the Rust compiler by the
// allocator lock (direct emitter) and the `ferra_alloc`
// runtime (asm emitter). The hello-server tests below are NOT
// affected by threading either way: `curl` is an external
// client, requests are sequential, and the server's main thread
// blocks in `accept()` (no allocation) while a single handler
// runs — they pass reliably.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn ferra_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ferra")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// All tests that bind port 18080 (the smoke fixture's internal
/// server and the real hello-server) serialize on this lock, so
/// parallel test threads never fight over the port.
fn port_lock() -> std::sync::MutexGuard<'static, ()> {
    static PORT_MUTEX: Mutex<()> = Mutex::new(());
    PORT_MUTEX.lock().unwrap_or_else(|e| e.into_inner())
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "ferra-http-e2e-{}-{tag}-{n}",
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
            // `target/` build outputs are never copied.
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
/// the real `packages/http`) and run it; return (stdout, stderr,
/// exit code).
fn run_probe_fixture(fixture: &str) -> (String, String, i32) {
    run_probe_fixture_flags(fixture, false)
}

fn run_probe_fixture_asm(fixture: &str) -> (String, String, i32) {
    run_probe_fixture_flags(fixture, true)
}

fn run_probe_fixture_flags(fixture: &str, emit_asm: bool) -> (String, String, i32) {
    let dir = temp_dir("probe");
    copy_dir(&repo_root().join("packages/http"), &dir.join("http"));
    // `http` depends on `json` (V4.2.md §7), so the probe
    // needs it too.
    copy_dir(&repo_root().join("packages/json"), &dir.join("json"));
    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\nhttp = { path = \"../http\" }\n",
    )
    .unwrap();
    fs::copy(repo_root().join(fixture), probe.join("src/main.fer")).unwrap();
    let mut cmd = Command::new(ferra_bin());
    cmd.arg("build").current_dir(&probe);
    if emit_asm {
        cmd.arg("--emit-asm");
    }
    run_cmd(&mut cmd, &format!("ferra build for {fixture}"));
    let out = Command::new(probe.join("target/probe"))
        .output()
        .unwrap_or_else(|e| panic!("failed to run probe for {fixture}: {e}"));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    let code = out.status.code().unwrap_or(-1);
    let _ = fs::remove_dir_all(&dir);
    (stdout, stderr, code)
}

const EXPECTED_PARSE: &str = "GET\n/api/hello\nx=1&y=2\nHTTP/1.1\nValue\nexample.com\nbody=[]\nPOST\n/submit\nbody=[hello]\n/a\nb?c\nbad header\nbad request line\nbad content-length\nchunked body=[hello ferra]\nbad request\nbad request\nincomplete body\nincomplete request\nheaders too large\nbody too large\nincomplete body\nunsupported http version\nbad request line\n";

const EXPECTED_JSON: &str = r#"{"message":"hello, ferra"}
"a\"b\\c\nd\te\rf"
"a\u0001b"
-42
0
true
false
[1,"x",true]
s:ferra
i:42
s:a"b
i:-7
s:[]
none
none
none
none
none
s:A
s:é
i:42
i:2
s:y
none
none
"#;

#[test]
fn http_parse_fixture() {
    let (stdout, stderr, code) = run_probe_fixture("tests/http_parse.fer");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(stdout, EXPECTED_PARSE);
}

#[test]
fn http_json_fixture() {
    let (stdout, stderr, code) = run_probe_fixture("tests/http_json.fer");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(stdout, EXPECTED_JSON);
}

#[test]
fn net_http_smoke_fixture() {
    let _guard = port_lock();
    let (stdout, stderr, code) = run_probe_fixture("tests/net_http_smoke.fer");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(stdout, "ok\nok\nok\n");
}

#[test]
fn net_http_smoke_fixture_asm() {
    // docs/design/NET.md §5.2 asm parity: the same smoke fixture through
    // `--emit-asm`. Un-blocked by the allocator fix (see the
    // header note); previously it aborted ~10-40% of runs
    // with glibc heap corruption / SIGSEGV.
    let _guard = port_lock();
    let (stdout, stderr, code) = run_probe_fixture_asm("tests/net_http_smoke.fer");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert_eq!(stdout, "ok\nok\nok\n");
}

// ---------- hello-server ----------

/// A spawned hello-server; killed on drop so a failed test never
/// leaks a listener on port 18080.
struct ServerGuard {
    child: Child,
    stdout_log: Arc<Mutex<Vec<u8>>>,
    stderr_log: Arc<Mutex<Vec<u8>>>,
    dir: PathBuf,
}

impl ServerGuard {
    fn logs(&self) -> String {
        let out = String::from_utf8_lossy(&self.stdout_log.lock().unwrap()).into_owned();
        let err = String::from_utf8_lossy(&self.stderr_log.lock().unwrap()).into_owned();
        format!("--- server stdout ---\n{out}\n--- server stderr ---\n{err}")
    }
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn drain_to_log<R: Read + Send + 'static>(mut r: R, log: Arc<Mutex<Vec<u8>>>) {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match r.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => log.lock().unwrap().extend_from_slice(&buf[..n]),
            }
        }
    });
}

fn start_hello_server() -> ServerGuard {
    let dir = temp_dir("hello-server");
    copy_dir(&repo_root().join("packages/http"), &dir.join("http"));
    // `http` depends on `json` (V4.2.md §7), so the server
    // needs it too.
    copy_dir(&repo_root().join("packages/json"), &dir.join("json"));
    copy_dir(
        &repo_root().join("packages/hello-server"),
        &dir.join("hello-server"),
    );
    let pkg = dir.join("hello-server");
    run_cmd(
        Command::new(ferra_bin())
            .arg("build")
            .arg("--manifest-path")
            .arg(pkg.join("ferra.toml")),
        "ferra build hello-server",
    );
    let bin = pkg.join("target/hello-server");
    assert!(bin.is_file(), "server binary missing at {}", bin.display());
    let mut child = Command::new(&bin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn hello-server: {e}"));
    let stdout_log = Arc::new(Mutex::new(Vec::new()));
    let stderr_log = Arc::new(Mutex::new(Vec::new()));
    drain_to_log(child.stdout.take().unwrap(), stdout_log.clone());
    drain_to_log(child.stderr.take().unwrap(), stderr_log.clone());
    let guard = ServerGuard {
        child,
        stdout_log,
        stderr_log,
        dir,
    };
    // Poll until the server accepts connections (max 10 s).
    let start = Instant::now();
    loop {
        if TcpStream::connect("127.0.0.1:18080").is_ok() {
            return guard;
        }
        if start.elapsed() > Duration::from_secs(10) {
            panic!("hello-server did not start listening within 10 s\n{}", guard.logs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn curl_i(args: &[&str]) -> Vec<u8> {
    let out = Command::new("curl")
        .args(["-s", "-i", "--max-time", "5"])
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn curl: {e} (is curl installed?)"));
    assert!(
        out.status.success(),
        "curl {args:?} failed (exit {:?}): {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr),
    );
    out.stdout
}

fn golden(name: &str) -> Vec<u8> {
    fs::read(repo_root().join(format!("packages/hello-server/golden/{name}")))
        .unwrap_or_else(|e| panic!("cannot read golden {name}: {e}"))
}

fn assert_api_hello_alive() {
    let got = curl_i(&["http://127.0.0.1:18080/api/hello"]);
    let want = golden("json.txt");
    assert_eq!(got.len(), 116, "api/hello length after survival case");
    assert_eq!(got, want, "api/hello bytes after survival case");
}

#[test]
fn hello_server_golden() {
    let _guard = port_lock();
    let mut server = start_hello_server();
    let cases: [(&[&str], &str, usize); 4] = [
        (&["http://127.0.0.1:18080/"], "root.txt", 166),
        (&["http://127.0.0.1:18080/api/hello"], "json.txt", 116),
        (&["http://127.0.0.1:18080/nope"], "404.txt", 116),
        (&["-X", "POST", "http://127.0.0.1:18080/"], "405.txt", 134),
    ];
    // Two full rounds: the server must keep answering after the
    // first round (one thread per connection, Connection: close).
    for round in 1..=2 {
        for (args, golden_name, len) in &cases {
            let got = curl_i(args);
            let want = golden(golden_name);
            assert_eq!(want.len(), *len, "golden {golden_name} has wrong length");
            assert_eq!(
                got.len(),
                *len,
                "round {round} {args:?}: got {} bytes, want {len}\nserver logs:\n{}",
                got.len(),
                server.logs(),
            );
            assert_eq!(
                got, want,
                "round {round} {args:?}: response differs from golden {golden_name}\nserver logs:\n{}",
                server.logs(),
            );
        }
    }
    match server.child.try_wait() {
        Ok(None) => {}
        other => panic!("server exited early: {other:?}\n{}", server.logs()),
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn hello_server_survival() {
    let _guard = port_lock();
    let mut server = start_hello_server();
    assert_api_hello_alive();

    // (a) Empty connection: connect and close immediately.
    drop(TcpStream::connect("127.0.0.1:18080").unwrap());
    assert_api_hello_alive();

    // (b) Garbage that is not HTTP at all.
    let mut s = TcpStream::connect("127.0.0.1:18080").unwrap();
    s.write_all(b"garbage\r\n\r\n").unwrap();
    drop(s);
    assert_api_hello_alive();

    // (c) Header block over the 8192-byte cap.
    let mut s = TcpStream::connect("127.0.0.1:18080").unwrap();
    let mut big = b"GET / HTTP/1.1\r\nX-Pad: ".to_vec();
    big.extend(std::iter::repeat(b'a').take(9000));
    big.extend_from_slice(b"\r\n\r\n");
    s.write_all(&big).unwrap();
    drop(s);
    assert_api_hello_alive();

    // (d) Non-numeric Content-Length.
    let mut s = TcpStream::connect("127.0.0.1:18080").unwrap();
    s.write_all(b"POST / HTTP/1.1\r\nContent-Length: abc\r\n\r\n").unwrap();
    drop(s);
    assert_api_hello_alive();

    // (e) Disconnect mid-body (headers promise 100 bytes, 3 sent).
    let mut s = TcpStream::connect("127.0.0.1:18080").unwrap();
    s.write_all(b"POST / HTTP/1.1\r\nContent-Length: 100\r\n\r\nabc").unwrap();
    drop(s);
    assert_api_hello_alive();

    // (f) SIGPIPE case: send a valid GET, close before reading the
    // response — the server's write hits a closed socket.
    let mut s = TcpStream::connect("127.0.0.1:18080").unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    drop(s);
    std::thread::sleep(Duration::from_millis(200));
    assert_api_hello_alive();

    match server.child.try_wait() {
        Ok(None) => {}
        other => panic!("server died during survival cases: {other:?}\n{}", server.logs()),
    }
}

// ---------- hello-server-v2 (V4.2.md §6.6) ----------

fn start_hello_server_v2() -> ServerGuard {
    let dir = temp_dir("hello-server-v2");
    copy_dir(&repo_root().join("packages/http"), &dir.join("http"));
    copy_dir(&repo_root().join("packages/json"), &dir.join("json"));
    copy_dir(
        &repo_root().join("packages/hello-server-v2"),
        &dir.join("hello-server-v2"),
    );
    let pkg = dir.join("hello-server-v2");
    run_cmd(
        Command::new(ferra_bin())
            .arg("build")
            .arg("--manifest-path")
            .arg(pkg.join("ferra.toml")),
        "ferra build hello-server-v2",
    );
    let bin = pkg.join("target/hello-server-v2");
    assert!(bin.is_file(), "server binary missing at {}", bin.display());
    let mut child = Command::new(&bin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(&pkg)
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn hello-server-v2: {e}"));
    let stdout_log = Arc::new(Mutex::new(Vec::new()));
    let stderr_log = Arc::new(Mutex::new(Vec::new()));
    drain_to_log(child.stdout.take().unwrap(), stdout_log.clone());
    drain_to_log(child.stderr.take().unwrap(), stderr_log.clone());
    let guard = ServerGuard {
        child,
        stdout_log,
        stderr_log,
        dir,
    };
    let start = Instant::now();
    loop {
        if TcpStream::connect("127.0.0.1:18081").is_ok() {
            return guard;
        }
        if start.elapsed() > Duration::from_secs(10) {
            panic!(
                "hello-server-v2 did not start listening within 10 s\n{}",
                guard.logs()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn golden_v2(name: &str) -> Vec<u8> {
    fs::read(repo_root().join(format!("packages/hello-server-v2/golden/{name}")))
        .unwrap_or_else(|e| panic!("cannot read golden {name}: {e}"))
}

#[test]
fn hello_server_v2_golden() {
    let _guard = port_lock();
    let mut server = start_hello_server_v2();
    let cases: [(&[&str], &str, usize); 5] = [
        (&["http://127.0.0.1:18081/users/42"], "users.txt", 138),
        (
            &["http://127.0.0.1:18081/static/style.css"],
            "static_css.txt",
            155,
        ),
        (&["http://127.0.0.1:18081/nope"], "404.txt", 153),
        (&["-X", "POST", "http://127.0.0.1:18081/"], "405.txt", 171),
        (
            &["--path-as-is", "http://127.0.0.1:18081/static/../secret.txt"],
            "403.txt",
            153,
        ),
    ];
    for round in 1..=2 {
        for (args, golden_name, len) in &cases {
            let got = curl_i(args);
            let want = golden_v2(golden_name);
            assert_eq!(want.len(), *len, "golden {golden_name} has wrong length");
            assert_eq!(
                got.len(),
                *len,
                "round {round} {args:?}: got {} bytes, want {len}\nserver logs:\n{}",
                got.len(),
                server.logs(),
            );
            assert_eq!(
                got, want,
                "round {round} {args:?}: response differs from golden {golden_name}\nserver logs:\n{}",
                server.logs(),
            );
        }
    }
    // Chunked POST /api/echo (curl sends it chunked with
    // -H "Transfer-Encoding: chunked" + --data-binary).
    let got = Command::new("curl")
        .args(["-s", "-i", "--max-time", "5"])
        .args(["-X", "POST"])
        .args(["-H", "Transfer-Encoding: chunked"])
        .args(["--data-binary", "hello chunked"])
        .args(["http://127.0.0.1:18081/api/echo"])
        .output()
        .expect("failed to spawn curl");
    assert!(got.status.success(), "chunked echo curl failed");
    assert_eq!(got.stdout, golden_v2("echo_chunked.txt"));
    match server.child.try_wait() {
        Ok(None) => {}
        other => panic!("server exited early: {other:?}\n{}", server.logs()),
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn hello_server_v2_keepalive() {
    // Two requests on ONE connection, both 200 (V4.2.md §6.6):
    // the keep-alive golden is the exact byte stream.
    let _guard = port_lock();
    let mut server = start_hello_server_v2();
    let mut s = TcpStream::connect("127.0.0.1:18081").unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    s.write_all(b"GET /api/hello HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => break,
            Err(e) => panic!("keep-alive read failed: {e}"),
        }
        if data.len() >= golden_v2("keepalive.txt").len() {
            break;
        }
    }
    assert_eq!(data, golden_v2("keepalive.txt"), "server logs:\n{}", server.logs());
    match server.child.try_wait() {
        Ok(None) => {}
        other => panic!("server exited early: {other:?}\n{}", server.logs()),
    }
    let _ = server.child.kill();
    let _ = server.child.wait();
}

#[test]
fn fmt_check_new_files() {
    // `ferra fmt --check` on every new .fer file (exit 0 = canonical).
    let files = [
        "packages/http/src/lib.fer",
        "packages/hello-server/src/main.fer",
        "tests/http_parse.fer",
        "tests/http_json.fer",
        "tests/net_http_smoke.fer",
        "packages/regex/src/lib.fer",
        "tests/regex_basic.fer",
        "packages/json/src/lib.fer",
        "tests/json_basic.fer",
        "tests/fs_read_up_to.fer",
        "packages/crypto/src/lib.fer",
        "tests/crypto_basic.fer",
        "tests/crypto_p256.fer",
        "packages/hello-server-v2/src/main.fer",
        "tests/tls_client.fer",
        "tests/tls_server.fer",
    ];
    for f in files {
        let out = Command::new(ferra_bin())
            .arg("fmt")
            .arg("--check")
            .arg(repo_root().join(f))
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn ferra fmt: {e}"));
        assert!(
            out.status.success(),
            "ferra fmt --check {f} failed:\n{}",
            String::from_utf8_lossy(&out.stdout),
        );
    }
    // Idempotency: formatting a copy must not change it.
    for f in files {
        let dir = temp_dir("fmt");
        let copy = dir.join("f.fer");
        fs::copy(repo_root().join(f), &copy).unwrap();
        let before = fs::read(&copy).unwrap();
        run_cmd(
            Command::new(ferra_bin()).arg("fmt").arg(&copy),
            &format!("ferra fmt {f} (copy)"),
        );
        let after = fs::read(&copy).unwrap();
        assert_eq!(before, after, "ferra fmt is not idempotent for {f}");
        let _ = fs::remove_dir_all(&dir);
    }
}
