// v3.4 registry/git dependencies, `ferra publish`, `ferra clean`
// and incremental builds (docs/design/V3.4.md) — end-to-end
// tests driving the real `ferra` binary, no in-process harness.
// Every test works in a fresh temp dir with its own ferra home
// (`--ferra-home`) and its own local file-based registry, so the
// tests never touch the user's `~/.ferra` or the network.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

fn ferra_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ferra")
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "ferra-registry-e2e-{}-{tag}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(cmd: &mut Command, what: &str) -> Output {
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

fn run_expect_fail(cmd: &mut Command, what: &str) -> Output {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to spawn {what}: {e}"));
    assert!(
        !out.status.success(),
        "{what} unexpectedly succeeded:\n--- stdout ---\n{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

/// A published `shout` library (the `ferra new --lib` template
/// already has `pub fn hello()`), a fresh `app` package, and the
/// paths the tests need. The registry holds shout 0.1.0.
struct Fixture {
    dir: PathBuf,
    home: PathBuf,
    registry: PathBuf,
    app: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Fixture {
        let dir = temp_dir(tag);
        let home = dir.join("home");
        let registry = dir.join("registry");
        run(
            Command::new(ferra_bin())
                .arg("new")
                .arg("shout")
                .arg("--lib")
                .current_dir(&dir),
            "ferra new shout --lib",
        );
        run(
            Command::new(ferra_bin())
                .arg("publish")
                .arg("--registry")
                .arg(&registry)
                .arg("--manifest-path")
                .arg(dir.join("shout/ferra.toml")),
            "ferra publish shout",
        );
        run(
            Command::new(ferra_bin())
                .arg("new")
                .arg("app")
                .current_dir(&dir),
            "ferra new app",
        );
        let app = dir.join("app");
        fs::write(
            app.join("src/main.fer"),
            "fn main() {\n    println!(\"{}\", shout::hello());\n}\n",
        )
        .unwrap();
        Fixture {
            dir,
            home,
            registry,
            app,
        }
    }

    fn add_registry_dep(&self) {
        run(
            Command::new(ferra_bin())
                .arg("add")
                .arg("shout")
                .arg("--version")
                .arg("^0.1.0")
                .arg("--registry")
                .arg(&self.registry)
                .current_dir(&self.app),
            "ferra add shout (registry)",
        );
    }

    fn build(&self) -> Output {
        self.build_with(&[])
    }

    fn build_with(&self, extra: &[&str]) -> Output {
        let mut cmd = Command::new(ferra_bin());
        cmd.arg("build").arg("--ferra-home").arg(&self.home);
        for a in extra {
            cmd.arg(a);
        }
        cmd.current_dir(&self.app);
        run(&mut cmd, "ferra build")
    }

    fn run_app(&self) -> Output {
        Command::new(self.app.join("target/app"))
            .output()
            .unwrap_or_else(|e| panic!("failed to run built app: {e}"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn registry_publish_add_build_twice() {
    let fx = Fixture::new("publish-add-build");
    // The registry now holds exactly shout 0.1.0.
    assert!(fx.registry.join("index/shout").is_file());
    assert!(fx.registry.join("shout-0.1.0/src/lib.fer").is_file());

    fx.add_registry_dep();
    let manifest = fs::read_to_string(fx.app.join("ferra.toml")).unwrap();
    assert!(
        manifest.contains("shout = { version = \"^0.1.0\""),
        "manifest after add:\n{manifest}"
    );

    // First build: stale, compiles, runs.
    let first = fx.build();
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    assert!(
        first_stderr.contains("stale:"),
        "first build should report stale packages: {first_stderr}"
    );
    let bin = fx.app.join("target/app");
    assert!(bin.is_file(), "built binary missing");
    let out = fx.run_app();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello from shout\n");

    // Second build: a measured no-op — same binary bytes/mtime
    // and a `fresh` report on stderr.
    let mtime_before = fs::metadata(&bin).unwrap().modified().unwrap();
    let second = fx.build();
    let second_stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        second_stderr.contains("fresh target/app"),
        "second build should report fresh: {second_stderr}"
    );
    let mtime_after = fs::metadata(&bin).unwrap().modified().unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "second build must not rewrite the binary"
    );
}

#[test]
fn registry_offline_from_populated_cache() {
    let fx = Fixture::new("offline");
    fx.add_registry_dep();
    // Online build populates <ferra-home>/cache/registry.
    fx.build();
    assert!(fx
        .home
        .join("cache/registry/shout/0.1.0")
        .is_dir());

    // Clean the outputs, then rebuild offline from the cache.
    run(
        Command::new(ferra_bin())
            .arg("clean")
            .current_dir(&fx.app),
        "ferra clean",
    );
    let offline = fx.build_with(&["--offline"]);
    assert!(
        String::from_utf8_lossy(&offline.stderr).contains("stale:"),
        "offline rebuild should compile from the cache"
    );
    let out = fx.run_app();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello from shout\n");

    // An empty ferra home has no cache: offline must fail and say so.
    let empty_home = fx.dir.join("empty-home");
    let mut cmd = Command::new(ferra_bin());
    cmd.arg("build")
        .arg("--ferra-home")
        .arg(&empty_home)
        .arg("--offline")
        .current_dir(&fx.app);
    let failed = run_expect_fail(&mut cmd, "ferra build --offline (empty cache)");
    let err = String::from_utf8_lossy(&failed.stderr);
    assert!(
        err.contains("offline cache") && err.contains("shout"),
        "offline failure should name the package and the cache: {err}"
    );
}

#[test]
fn git_dep_add_and_build() {
    // A local git repo with a tag, used as the dep source.
    let dir = temp_dir("git-dep");
    let repo = dir.join("whisper");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("whisper")
            .arg("--lib")
            .current_dir(&dir),
        "ferra new whisper --lib",
    );
    fs::write(
        repo.join("src/lib.fer"),
        "pub fn say() -> String {\n    String::from(\"whispered\")\n}\n",
    )
    .unwrap();
    let git = |args: &[&str]| {
        run(
            Command::new("git").args(args).current_dir(&repo),
            &format!("git {args:?}"),
        )
    };
    git(&["init", "-q", "."]);
    git(&["add", "-A"]);
    git(&[
        "-c",
        "user.email=test@ferra.dev",
        "-c",
        "user.name=ferra-test",
        "commit",
        "-qm",
        "init",
    ]);
    git(&["tag", "v0.2.0"]);

    let home = dir.join("home");
    let app = dir.join("app");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("app")
            .current_dir(&dir),
        "ferra new app",
    );
    fs::write(
        app.join("src/main.fer"),
        "fn main() {\n    println!(\"{}\", whisper::say());\n}\n",
    )
    .unwrap();
    run(
        Command::new(ferra_bin())
            .arg("add")
            .arg("whisper")
            .arg("--git")
            .arg(repo.to_str().unwrap())
            .arg("--tag")
            .arg("v0.2.0")
            .current_dir(&app),
        "ferra add whisper (git)",
    );
    let manifest = fs::read_to_string(app.join("ferra.toml")).unwrap();
    assert!(
        manifest.contains("whisper = { git = "),
        "manifest after git add:\n{manifest}"
    );
    run(
        Command::new(ferra_bin())
            .arg("build")
            .arg("--ferra-home")
            .arg(&home)
            .current_dir(&app),
        "ferra build (git dep)",
    );
    let out = Command::new(app.join("target/app"))
        .output()
        .unwrap_or_else(|e| panic!("failed to run built app: {e}"));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "whispered\n");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn clean_removes_outputs() {
    let fx = Fixture::new("clean");
    fx.add_registry_dep();
    fx.build();
    assert!(fx.app.join("target/app").is_file());

    let out = run(
        Command::new(ferra_bin())
            .arg("clean")
            .current_dir(&fx.app),
        "ferra clean",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("removed") && stdout.contains("target"),
        "clean should report the removed target dir: {stdout}"
    );
    assert!(!fx.app.join("target").exists(), "target/ must be gone");
    // Sources, manifest and lockfile survive a clean.
    assert!(fx.app.join("src/main.fer").is_file());
    assert!(fx.app.join("ferra.toml").is_file());
    assert!(fx.app.join("ferra.lock").is_file());

    let out = run(
        Command::new(ferra_bin())
            .arg("clean")
            .current_dir(&fx.app),
        "ferra clean (again)",
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("nothing to clean"),
        "second clean should report nothing to clean"
    );
}

#[test]
fn publish_rejects_duplicate_and_lower_version() {
    let dir = temp_dir("publish-rules");
    let registry = dir.join("registry");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("shout")
            .arg("--lib")
            .current_dir(&dir),
        "ferra new shout --lib",
    );
    let manifest = dir.join("shout/ferra.toml");
    let mut publish = |what: &str| -> Output {
        let mut cmd = Command::new(ferra_bin());
        cmd.arg("publish")
            .arg("--registry")
            .arg(&registry)
            .arg("--manifest-path")
            .arg(&manifest);
        cmd.output()
            .unwrap_or_else(|e| panic!("failed to spawn {what}: {e}"))
    };
    let first = publish("ferra publish shout 0.1.0");
    assert!(first.status.success(), "first publish must succeed");

    // Same version again: rejected.
    let dup = publish("ferra publish shout 0.1.0 (again)");
    assert!(!dup.status.success(), "republishing 0.1.0 must fail");
    assert!(
        String::from_utf8_lossy(&dup.stderr).contains("already published"),
        "duplicate publish error: {}",
        String::from_utf8_lossy(&dup.stderr)
    );

    // A lower version is also rejected (monotonic versions).
    let mut text = fs::read_to_string(&manifest).unwrap();
    text = text.replace("version = \"0.1.0\"", "version = \"0.0.9\"");
    fs::write(&manifest, text).unwrap();
    let lower = publish("ferra publish shout 0.0.9");
    assert!(!lower.status.success(), "publishing 0.0.9 must fail");
    assert!(
        String::from_utf8_lossy(&lower.stderr).contains("not greater than"),
        "lower-version publish error: {}",
        String::from_utf8_lossy(&lower.stderr)
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn publish_dry_run_writes_nothing() {
    let dir = temp_dir("publish-dry-run");
    let registry = dir.join("registry");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("shout")
            .arg("--lib")
            .current_dir(&dir),
        "ferra new shout --lib",
    );
    let out = run(
        Command::new(ferra_bin())
            .arg("publish")
            .arg("--registry")
            .arg(&registry)
            .arg("--dry-run")
            .arg("--manifest-path")
            .arg(dir.join("shout/ferra.toml")),
        "ferra publish --dry-run",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("would publish shout 0.1.0"),
        "dry-run should print 'would publish': {stdout}"
    );
    assert!(
        !registry.exists(),
        "dry-run must not create the registry"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fmt_check_new_files() {
    // `ferra fmt --check` on the fixture sources used above
    // (exit 0 = canonical).
    let files = ["tests/fs_remove.fer"];
    for f in files {
        let out = Command::new(ferra_bin())
            .arg("fmt")
            .arg("--check")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn ferra fmt: {e}"));
        assert!(
            out.status.success(),
            "ferra fmt --check {f} failed:\n{}",
            String::from_utf8_lossy(&out.stdout),
        );
    }
}

#[test]
fn static_index_add_and_build() {
    // docs/design/STATIC-INDEX.md: `ferra add <name> --index
    // <dir>` resolves through a local static-index clone and
    // writes a pinned git dependency; a bare `ferra add <name>`
    // uses <ferra-home>/registry-index.
    let dir = temp_dir("static-index");
    let repo = dir.join("whisper");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("whisper")
            .arg("--lib")
            .current_dir(&dir),
        "ferra new whisper --lib",
    );
    fs::write(
        repo.join("src/lib.fer"),
        "pub fn say() -> String {\n    String::from(\"whispered\")\n}\n",
    )
    .unwrap();
    // Real package checksum via publish --dry-run.
    let dry = run(
        Command::new(ferra_bin())
            .arg("publish")
            .arg("--dry-run")
            .arg("--manifest-path")
            .arg(repo.join("ferra.toml")),
        "ferra publish --dry-run (checksum)",
    );
    let dry_stdout = String::from_utf8_lossy(&dry.stdout).into_owned();
    let checksum = dry_stdout
        .split("(checksum ")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .unwrap_or_else(|| panic!("no checksum in dry-run output: {dry_stdout}"))
        .to_string();
    assert_eq!(checksum.len(), 16, "checksum: {checksum}");
    let git = |args: &[&str]| {
        run(
            Command::new("git").args(args).current_dir(&repo),
            &format!("git {args:?}"),
        )
    };
    git(&["init", "-q", "."]);
    git(&["add", "-A"]);
    git(&[
        "-c",
        "user.email=test@ferra.dev",
        "-c",
        "user.name=ferra-test",
        "commit",
        "-qm",
        "init",
    ]);
    git(&["tag", "v0.1.0"]);

    // The static index fixture: index/whisper.json.
    let index = dir.join("index-clone");
    fs::create_dir_all(index.join("index")).unwrap();
    fs::write(
        index.join("index/whisper.json"),
        format!(
            "{{\n  \"name\": \"whisper\",\n  \"description\": \"Whispers.\",\n  \"versions\": [\n    {{\"version\": \"0.1.0\", \"git\": \"{}\", \"tag\": \"v0.1.0\", \"checksum\": \"{checksum}\"}}\n  ]\n}}\n",
            repo.display()
        ),
    )
    .unwrap();

    let home = dir.join("home");
    let app = dir.join("app");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("app")
            .current_dir(&dir),
        "ferra new app",
    );
    fs::write(
        app.join("src/main.fer"),
        "fn main() {\n    println!(\"{}\", whisper::say());\n}\n",
    )
    .unwrap();

    // Unknown package: clear error, manifest untouched.
    let failed = run_expect_fail(
        Command::new(ferra_bin())
            .arg("add")
            .arg("nope")
            .arg("--index")
            .arg(&index)
            .current_dir(&app),
        "ferra add nope --index",
    );
    assert!(
        String::from_utf8_lossy(&failed.stderr).contains("not found in static index"),
        "unknown-package error: {}",
        String::from_utf8_lossy(&failed.stderr)
    );

    // Resolve + add via the index, then build and run.
    let added = run(
        Command::new(ferra_bin())
            .arg("add")
            .arg("whisper")
            .arg("--index")
            .arg(&index)
            .current_dir(&app),
        "ferra add whisper --index",
    );
    let added_stdout = String::from_utf8_lossy(&added.stdout).into_owned();
    assert!(
        added_stdout.contains("static index dependency 'whisper' resolves to 0.1.0")
            && added_stdout.contains(&checksum),
        "add output: {added_stdout}"
    );
    let manifest = fs::read_to_string(app.join("ferra.toml")).unwrap();
    assert!(
        manifest.contains("whisper = { git = \"")
            && manifest.contains("tag = \"v0.1.0\"")
            && manifest.contains("version = \"^0.1.0\""),
        "manifest after index add:\n{manifest}"
    );
    run(
        Command::new(ferra_bin())
            .arg("build")
            .arg("--ferra-home")
            .arg(&home)
            .current_dir(&app),
        "ferra build (static-index dep)",
    );
    let out = Command::new(app.join("target/app"))
        .output()
        .unwrap_or_else(|e| panic!("failed to run built app: {e}"));
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "whispered\n");
    // The lockfile records the git source and the tree checksum,
    // which matches the indexed checksum.
    let lock = fs::read_to_string(app.join("ferra.lock")).unwrap();
    assert!(
        lock.contains("git+") && lock.contains(&checksum),
        "lockfile should record git source + indexed checksum:\n{lock}"
    );

    // Bare `ferra add <name>` uses <ferra-home>/registry-index
    // (FERRA_HOME selects the home for the Rust compiler).
    let app2 = dir.join("app2");
    run(
        Command::new(ferra_bin())
            .arg("new")
            .arg("app2")
            .current_dir(&dir),
        "ferra new app2",
    );
    fs::create_dir_all(home.join("registry-index/index")).unwrap();
    fs::copy(
        index.join("index/whisper.json"),
        home.join("registry-index/index/whisper.json"),
    )
    .unwrap();
    run(
        Command::new(ferra_bin())
            .arg("add")
            .arg("whisper")
            .env("FERRA_HOME", &home)
            .current_dir(&app2),
        "ferra add whisper (bare, default index)",
    );
    let manifest2 = fs::read_to_string(app2.join("ferra.toml")).unwrap();
    assert!(
        manifest2.contains("whisper = { git = \""),
        "manifest after bare add:\n{manifest2}"
    );
    let _ = fs::remove_dir_all(&dir);
}
