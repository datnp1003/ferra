// JSON package (docs/design/V4.2.md §3) end-to-end tests,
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
        "ferra-json-e2e-{}-{tag}-{n}",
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
/// the real `packages/json`) and run it; return (stdout, stderr,
/// exit code, elapsed wall time for the probe run).
fn run_probe_fixture_flags(fixture: &str, emit_asm: bool) -> (String, String, i32, std::time::Duration) {
    let dir = temp_dir("probe");
    copy_dir(&repo_root().join("packages/json"), &dir.join("json"));
    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\njson = { path = \"../json\" }\n",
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
    let mut lines: Vec<String> = vec![
        "root object true".to_string(),
        "len 2".to_string(),
        "a array true".to_string(),
        "a len 5".to_string(),
        "e0 i64 1 f64 1".to_string(),
        "e1 f64 2.5 i64 0".to_string(),
        "e2 str x".to_string(),
        "e3 bool true".to_string(),
        "e4 null true".to_string(),
        "c i64 -3".to_string(),
        "key0 a".to_string(),
        "key1 b".to_string(),
        "ser {\"a\":[1,2.5,\"x\",true,null],\"b\":{\"c\":-3}}".to_string(),
        "v0 0".to_string(),
        "v2 123".to_string(),
        "v3 100".to_string(),
        "v4 0.0015".to_string(),
        "v5 9223372036854775807".to_string(),
        "v6 -9223372036854775808".to_string(),
        "v8 3.14".to_string(),
        "ser2 [0,0,123,100,0.0015,9223372036854775807,-9223372036854775808,0.1,3.14]".to_string(),
        "esc len 7".to_string(),
        "esc true".to_string(),
        "dup len 1".to_string(),
        "dup val 2".to_string(),
        "dup ser {\"a\":2}".to_string(),
        "push idx 1".to_string(),
        "set idx 1".to_string(),
        "builder ser {\"items\":[1,\"hi\"],\"n\":43}".to_string(),
        "builder len 2".to_string(),
    ];
    for i in 0..20 {
        lines.push(format!("bad {i} err invalid json"));
    }
    lines.push("deep err json too deeply nested".to_string());
    lines.push("empty ser [[],{},\"\",0]".to_string());
    lines.push("kind bad -1".to_string());
    lines.push("as_string bad true".to_string());
    lines.push("len bad -1".to_string());
    lines.push("child missing -1".to_string());
    lines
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
    // The adversarial fixtures (malformed input, deep nesting)
    // must finish in bounded time: the whole fixture completes
    // well under a second.
    assert!(
        elapsed.as_secs() < 5,
        "fixture took too long ({elapsed:?}); adversarial guard failed"
    );
}

#[test]
fn json_basic() {
    // docs/design/V4.2.md §3: flat arena, RFC 8259 parsing,
    // numbers (exact i64 + f64), escapes/surrogate pairs,
    // duplicate keys last-wins, builder, and the adversarial
    // fixtures (malformed JSON never panics).
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/json_basic.fer", false);
    assert_fixture(&stdout, &stderr, code, elapsed);
}

#[test]
fn json_basic_asm() {
    // Same probe through `--emit-asm`.
    let (stdout, stderr, code, elapsed) =
        run_probe_fixture_flags("tests/json_basic.fer", true);
    assert_fixture(&stdout, &stderr, code, elapsed);
}
