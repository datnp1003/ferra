// GUI toolkit package (docs/design/V4.3.md) end-to-end tests,
// driving the real `ferra` binary — no in-process harness.
// The probe package is built in a fresh temp dir per test,
// depending on the real `packages/ui`.
//
// Verification is pixel-exact software rendering on Linux
// (docs/design/V4.3.md §13.1): fixtures print framebuffer hashes
// and exact pixel probes, asserted here line by line. The QEMU
// desktop gate (ROADMAP §7) is blocked on FerOS-side pieces
// (display server, framebuffer driver — V4.3.md §0.1) and is not
// claimed by these tests.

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
        "ferra-ui-e2e-{}-{tag}-{n}",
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
/// the real `packages/ui` by path) and run it with `args`;
/// return stdout. The copied ui package dir is passed to the
/// fixture as an extra trailing argument when `pass_pkg` is set
/// (the desktop fixture reads themes/icons from it; icons are
/// regenerated first, since the PNGs are git-ignored).
fn run_probe_fixture(fixture: &str, emit_asm: bool, pass_pkg: bool) -> String {
    let dir = temp_dir("probe");
    let ui_copy = dir.join("ui");
    copy_dir(&repo_root().join("packages/ui"), &ui_copy);
    if pass_pkg {
        run_cmd(
            Command::new("python3")
                .arg(ui_copy.join("tools/gen_icons.py"))
                .arg(ui_copy.join("themes/icons")),
            "gen_icons.py",
        );
    }
    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\nui = { path = \"../ui\" }\n",
    )
    .unwrap();
    fs::copy(repo_root().join(fixture), probe.join("src/main.fer")).unwrap();
    let mut cmd = Command::new(ferra_bin());
    cmd.arg("build").current_dir(&probe);
    if emit_asm {
        cmd.arg("--emit-asm");
    }
    run_cmd(&mut cmd, &format!("ferra build for {fixture}"));
    let mut run = Command::new(probe.join("target/probe"));
    if pass_pkg {
        run.arg(&ui_copy);
    }
    let out = run_cmd(&mut run, &format!("run probe for {fixture}"));
    let stdout = String::from_utf8(out.stdout).unwrap();
    let _ = fs::remove_dir_all(&dir);
    stdout
}

fn assert_lines(stdout: &str, expected: &[&str]) {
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
}

#[test]
fn ui_draw() {
    let stdout = run_probe_fixture("tests/ui_draw.fer", false, false);
    assert_lines(
        &stdout,
        &[
            "scene1 hash 2518407245 fill 13130286 outline 16777215 inside 924203 corner 65280",
            "scene2 hash 425398853 tl 16711680 br 255 neg 16711680 oob 0",
            "scene3 hash 1397692527 opaque 16711680 blit_alpha 65280 half 32768 transp 0",
            "scene4 hash 405502283 in 13158600 out 657930 corner 66051",
        ],
    );
}

#[test]
fn ui_draw_asm() {
    let stdout = run_probe_fixture("tests/ui_draw.fer", true, false);
    assert_lines(
        &stdout,
        &[
            "scene1 hash 2518407245 fill 13130286 outline 16777215 inside 924203 corner 65280",
            "scene2 hash 425398853 tl 16711680 br 255 neg 16711680 oob 0",
            "scene3 hash 1397692527 opaque 16711680 blit_alpha 65280 half 32768 transp 0",
            "scene4 hash 405502283 in 13158600 out 657930 corner 66051",
        ],
    );
}

#[test]
fn ui_text() {
    let stdout = run_probe_fixture("tests/ui_text.fer", false, false);
    assert_lines(
        &stdout,
        &[
            "font bytes 760",
            "width 40 80 height 8 16",
            "text hash 434695027",
            "textbg hash 52026464 width 32",
            "clip hash 712786076",
        ],
    );
}

#[test]
fn ui_png() {
    let stdout = run_probe_fixture("tests/ui_png.fer", false, false);
    assert_lines(
        &stdout,
        &[
            "rgb ok 4x2 px0 4294901760 pxlast 4281223784 hash 316927913",
            "rgba ok 3x2 px0 4278190130 pxlast 935879730 hash 1784582989",
            "palette ok 4x1 px0 4294901760 pxlast 4278850590 hash 4021637040",
            "grey ok 4x1 px0 4278190080 pxlast 4282400832 hash 1708663929",
            "grey_alpha ok 2x1 px0 4291348680 pxlast 1077031474 hash 1764347758",
            "rgb_trns ok 2x1 px0 16711680 pxlast 4278255360 hash 3849345882",
            "filters ok 4x6 px0 4278190080 pxlast 4289346710 hash 55765237",
            "stored ok 3x2 px0 4291320366 pxlast 4291320366 hash 2615526281",
            "fixed ok 8x8 px0 4278190208 pxlast 4292006528 hash 2680178053",
            "dynamic ok 64x64 px0 4278190080 pxlast 4290822273 hash 2041790917",
            "ancillary ok 2x1 px0 4294901760 pxlast 4294901760 hash 203931761",
            "bad_sig err invalid png",
            "bad_crc err invalid png",
            "truncated err invalid png",
            "interlaced err unsupported png",
            "depth16 err unsupported png",
            "oversized err png too large",
            "unknown_critical err unsupported png",
            "bad_adler err invalid png",
            "bad_filter err invalid png",
            "bad_palette_index err invalid png",
        ],
    );
}

#[test]
fn ui_png_asm() {
    let stdout = run_probe_fixture("tests/ui_png.fer", true, false);
    assert!(stdout.contains("dynamic ok 64x64"), "stdout: {stdout}");
    assert!(stdout.contains("bad_adler err invalid png"), "stdout: {stdout}");
}

#[test]
fn ui_widgets() {
    let stdout = run_probe_fixture("tests/ui_widgets.fer", false, false);
    assert_lines(
        &stdout,
        &[
            "row 8 98 188 8",
            "col 60 10 40 44",
            "widgets hash 4293848321",
            "click button true pressed 1",
            "released pressed 0",
            "click list true selected 1",
            "click menu true highlighted 1",
            "click input true",
            "typed hi",
            "enter true",
            "scroll max 84",
            "scroll min 0",
            "click empty -1 focus -1",
            "dragged 370 70",
            "click close true bit 1",
            "widgets2 hash 475257089",
            "label Label",
        ],
    );
}

#[test]
fn ui_controls() {
    // v4.11 widgets: checkbox toggle, radio group
    // exclusivity, slider click/drag/clamp, progress clamp,
    // tab page switching (click + programmatic), pixel
    // probes and framebuffer hashes.
    let stdout = run_probe_fixture("tests/ui_controls.fer", false, false);
    assert_lines(
        &stdout,
        &[
            "controls hash 1058050529",
            "px check true progress true thumb true",
            "tabs init 0 true false",
            "check off false",
            "check on true",
            "radio true false true true",
            "slider click 50",
            "slider drag max 100",
            "slider drag min 0",
            "slider set clamp 100",
            "progress clamp 200",
            "tab click true 1 false true",
            "tab select 0 true false",
            "controls2 hash 966326152",
        ],
    );
}

#[test]
fn ui_desktop() {
    // Three themes, icon decode, click-changes-screen, launcher,
    // drag, close — the Linux software-rendering equivalent of
    // the ROADMAP §7 QEMU gate (blocked on FerOS, V4.3.md §13.4).
    let stdout = run_probe_fixture("tests/ui_desktop.fer", false, true);
    assert_lines(
        &stdout,
        &[
            "theme ferra.theme name ferra",
            "ferra hash 4231997658",
            "theme windows.theme name windows",
            "windows hash 3646977834",
            "theme macos.theme name macos",
            "macos hash 2975591033",
            "icon ok 32x32 px 4294112761",
            "click hit true changed true label Clicks: 1",
            "launcher hash 1361403219",
            "launcher entry app 1",
            "dragged 170 100",
            "close hit -1 win visible false",
            "closed hash 1170989733",
        ],
    );
}

#[test]
fn ui_registry_publish() {
    // ROADMAP §7 gate: the toolkit is a ferra package with a
    // registry dependency (v3.4) and a published version.
    // Publish ui 0.1.0 to a local registry, then build a probe
    // that depends on it by version (not path) and run it.
    let dir = temp_dir("registry");
    let home = dir.join("home");
    let registry = dir.join("registry");
    let ui_copy = dir.join("ui");
    copy_dir(&repo_root().join("packages/ui"), &ui_copy);
    run_cmd(
        Command::new(ferra_bin())
            .arg("publish")
            .arg("--registry")
            .arg(&registry)
            .arg("--manifest-path")
            .arg(ui_copy.join("ferra.toml")),
        "ferra publish ui",
    );
    assert!(registry.join("index/ui").is_file());
    assert!(registry.join("ui-0.1.0/src/lib.fer").is_file());

    let probe = dir.join("probe");
    fs::create_dir_all(probe.join("src")).unwrap();
    fs::write(
        probe.join("ferra.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\nui = { version = \"^0.1.0\" }\n",
    )
    .unwrap();
    fs::write(
        probe.join("src/main.fer"),
        "fn main() {\n    let mut fb = ui::fb::fb_new(8, 8);\n    ui::fb::fb_clear(&mut fb, ui::fb::rgb(200, 90, 46));\n    println!(\"ui registry px {}\", ui::fb::fb_get(&fb, 0, 0));\n}\n",
    )
    .unwrap();
    run_cmd(
        Command::new(ferra_bin())
            .arg("build")
            .arg("--ferra-home")
            .arg(&home)
            .arg("--registry")
            .arg(&registry)
            .current_dir(&probe),
        "ferra build (registry dep)",
    );
    let out = run_cmd(
        &mut Command::new(probe.join("target/probe")),
        "run registry probe",
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "ui registry px 13130286"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fmt_check_ui_files() {
    // `ferra fmt --check` on every new .fer file (exit 0 =
    // canonical), plus idempotence on copies.
    let files = [
        "packages/ui/src/lib.fer",
        "packages/ui/src/fb.fer",
        "packages/ui/src/font.fer",
        "packages/ui/src/png.fer",
        "packages/ui/src/theme.fer",
        "packages/ui/src/widget.fer",
        "packages/ui/src/desktop.fer",
        "packages/ui-demo/src/main.fer",
        "tests/ui_draw.fer",
        "tests/ui_text.fer",
        "tests/ui_png.fer",
        "tests/ui_widgets.fer",
        "tests/ui_controls.fer",
        "tests/ui_desktop.fer",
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
            String::from_utf8_lossy(&out.stdout)
        );
        let dir = temp_dir("fmt");
        let copy = dir.join("copy.fer");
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
