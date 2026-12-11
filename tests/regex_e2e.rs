// Regex package (docs/design/V4.2.md §2) end-to-end tests,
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
        "ferra-regex-e2e-{}-{tag}-{n}",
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
/// the real `packages/regex`) and run it; return (stdout, stderr,
/// exit code, elapsed wall time for the probe run).
fn run_probe_fixture_flags(fixture: &str, emit_asm: bool) -> (String, String, i32, std::time::Duration) {
    let dir = temp_dir("probe");
    copy_dir(&repo_root().join("packages/regex"), &dir.join("regex"));
    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\nregex = { path = \"../regex\" }\n",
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

fn expected_lines() -> Vec<&'static str> {
    vec![
        "find hello 4 9",
        "match hello true",
        "match bye false",
        "caps 0 4 0 2 2 4",
        "alt 1 2",
        "altfirst 0 1",
        "altlong 0 2",
        "qmark ab 0 2",
        "qmark aab 1 3",
        "qmark b 0 1",
        "anchor 0 5",
        "anchor no false",
        "dot nl -1 -1",
        "dot ok 0 3",
        "negclass 0 2",
        "class 3 6",
        "digit 3 6",
        "word 2 10",
        "star empty 0 0",
        "star greedy 0 3",
        "plus no false",
        "plus yes 1 4",
        "brace23 0 3",
        "brace few -1 -1",
        "brace exact 0 2",
        "brace02 0 2",
        "brace02 empty 0 0",
        "grouprep 0 4",
        "grouprep caps 0 4 2 4",
        "noncap 0 4",
        "noncap len 2",
        "nested 0 2 0 2 0 1 1 2",
        "nonpart 0 1 -1 -1 0 1",
        "redos false",
        "redos2 true",
        "err empty empty pattern",
        "err paren unbalanced parenthesis",
        "err close unbalanced parenthesis",
        "err bracket unbalanced bracket",
        "err starstar invalid repetition",
        "err leadstar invalid repetition",
        "err escape invalid escape",
        "err range repetition out of range",
        "err 21 invalid repetition",
        "err 1x invalid repetition",
        "err za unbalanced bracket",
        "litbrace 1 4",
        "escdot 0 3",
        "escdot no false",
        "clone 0 5",
        "caret false",
        "dollar false",
        "classclose 1 3",
        "nondigit 2 4",
    ]
}

fn assert_fixture(stdout: &str, stderr: &str, code: i32, elapsed: std::time::Duration) {
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    let expected = expected_lines();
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
    // The ReDoS case ((a+)+$ on 30 a's + 'b') must finish in
    // bounded time: the whole fixture, including both ReDoS runs,
    // completes well under a second.
    assert!(
        elapsed.as_secs() < 5,
        "fixture took too long ({elapsed:?}); ReDoS guard failed"
    );
}

#[test]
fn regex_basic() {
    // docs/design/V4.2.md §2: Thompson NFA + Pike VM, byte
    // classes, anchors, alternation (leftmost-first), groups,
    // {m,n} unrolling, compile errors, and the ReDoS fixture.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/regex_basic.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed);
}

#[test]
fn regex_basic_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/regex_basic.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed);
}
