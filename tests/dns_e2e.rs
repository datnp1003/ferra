// DNS package (docs/design/V4.2.md §1.3) end-to-end tests,
// driving the real `ferra` binary — no in-process harness.
// The probe package is built in a fresh temp dir per test.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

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
        "ferra-dns-e2e-{}-{tag}-{n}",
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
/// the real `packages/dns`) and run it; return (stdout, stderr,
/// exit code).
fn run_probe_fixture(fixture: &str) -> (String, String, i32) {
    run_probe_fixture_flags(fixture, false)
}

fn run_probe_fixture_flags(fixture: &str, emit_asm: bool) -> (String, String, i32) {
    let dir = temp_dir("probe");
    copy_dir(&repo_root().join("packages/dns"), &dir.join("dns"));
    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\ndns = { path = \"../dns\" }\n",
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

#[test]
fn dns_lookup() {
    // docs/design/V4.2.md §1.3: /etc/hosts first
    // (localhost -> 127.0.0.1 + ::1), a real nameserver
    // lookup for example.com (UDP send blocked in the
    // sandbox, so this exercises the DNS-over-TCP
    // fallback), invalid hostname and NXDOMAIN errors,
    // and join_host_port for v4/v6.
    let (stdout, stderr, code) = run_probe_fixture("tests/dns_lookup.fer");
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 7, "stdout: {stdout:?}");
    assert_eq!(lines[0], "127.0.0.1");
    assert_eq!(lines[1], "::1");
    assert!(
        lines[2].starts_with("example ok "),
        "stdout: {stdout:?}"
    );
    let addr = &lines[2]["example ok ".len()..];
    assert!(
        addr.contains('.') || addr.contains(':'),
        "example.com address looks wrong: {addr:?}"
    );
    assert_eq!(lines[3], "empty invalid hostname");
    assert_eq!(lines[4], "badchars invalid hostname");
    assert_eq!(lines[5], "127.0.0.1:80");
    assert_eq!(lines[6], "[::1]:80");
}

#[test]
fn dns_lookup_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code) = run_probe_fixture_flags("tests/dns_lookup.fer", true);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 7, "stdout: {stdout:?}");
    assert_eq!(lines[0], "127.0.0.1");
    assert_eq!(lines[1], "::1");
    assert!(lines[2].starts_with("example ok "), "stdout: {stdout:?}");
    assert_eq!(lines[3], "empty invalid hostname");
    assert_eq!(lines[4], "badchars invalid hostname");
    assert_eq!(lines[5], "127.0.0.1:80");
    assert_eq!(lines[6], "[::1]:80");
}
