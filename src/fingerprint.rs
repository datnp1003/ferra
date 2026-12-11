// Incremental builds — v3.4 (docs/design/V3.4.md §6).
//
// One fingerprint file per package, under
// `<target>/.fingerprints/<normalized-name>.fp`, containing one
// line: `<hex> <compiler-version> <target-triple>`. A build is
// fresh when every package's fingerprint matches its stored
// file and every expected output binary exists.

use crate::registry::package_fingerprint;
use std::fs;
use std::path::{Path, PathBuf};

/// The `.fingerprints` directory inside a project's `target/`.
pub fn fingerprints_dir(target_dir: &Path) -> PathBuf {
    target_dir.join(".fingerprints")
}

/// The fingerprint file for one package.
pub fn fingerprint_path(target_dir: &Path, normalized_name: &str) -> PathBuf {
    fingerprints_dir(target_dir).join(format!("{normalized_name}.fp"))
}

/// The stored fingerprint line for one package.
pub fn fingerprint_line(hex: &str, compiler_version: &str, target: &str) -> String {
    format!("{hex} {compiler_version} {target}\n")
}

/// Compute a package's fingerprint hex (§4).
pub fn compute_fingerprint(
    pkg_dir: &Path,
    compiler_version: &str,
    target: &str,
) -> Result<String, String> {
    package_fingerprint(pkg_dir, compiler_version, target)
}

/// Write the fingerprint file for one package. Creates
/// `.fingerprints/` as needed. Returns `Ok(true)` when the file
/// changed, `Ok(false)` when it already held this line.
pub fn write_fingerprint(
    target_dir: &Path,
    normalized_name: &str,
    hex: &str,
    compiler_version: &str,
    target: &str,
) -> Result<bool, String> {
    let dir = fingerprints_dir(target_dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("error: cannot create {}: {e}", dir.display()))?;
    let path = fingerprint_path(target_dir, normalized_name);
    let line = fingerprint_line(hex, compiler_version, target);
    if let Ok(existing) = fs::read_to_string(&path) {
        if existing == line {
            return Ok(false);
        }
    }
    fs::write(&path, &line)
        .map_err(|e| format!("error: cannot write {}: {e}", path.display()))?;
    Ok(true)
}

/// Is the stored fingerprint for one package current?
pub fn fingerprint_is_current(
    target_dir: &Path,
    normalized_name: &str,
    hex: &str,
    compiler_version: &str,
    target: &str,
) -> bool {
    match fs::read_to_string(fingerprint_path(target_dir, normalized_name)) {
        Ok(existing) => existing == fingerprint_line(hex, compiler_version, target),
        Err(_) => false,
    }
}

/// Check freshness for a whole build: every (package dir,
/// normalized name) pair must have a current fingerprint, and
/// every expected output binary must exist. Returns the list of
/// stale package names (empty = fresh).
pub fn stale_packages(
    target_dir: &Path,
    packages: &[(PathBuf, String)],
    compiler_version: &str,
    target: &str,
    outputs: &[PathBuf],
) -> Vec<String> {
    let mut stale = Vec::new();
    for (dir, name) in packages {
        match compute_fingerprint(dir, compiler_version, target) {
            Ok(hex) => {
                if !fingerprint_is_current(target_dir, name, &hex, compiler_version, target) {
                    stale.push(name.clone());
                }
            }
            Err(_) => stale.push(name.clone()),
        }
    }
    if stale.is_empty() {
        for out in outputs {
            if !out.exists() {
                // A missing binary invalidates the whole build;
                // report the root package as stale so the caller
                // has a name to print.
                if let Some((_, name)) = packages.last() {
                    stale.push(name.clone());
                }
                break;
            }
        }
    }
    stale
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ferra-fp-{tag}-{}", std::process::id()))
    }

    #[test]
    fn write_and_current_round_trip() {
        let base = tmp("roundtrip");
        let _ = fs::remove_dir_all(&base);
        let target = base.join("target");
        let pkg = base.join("pkg");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(pkg.join("ferra.toml"), "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(pkg.join("src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        let hex = compute_fingerprint(&pkg, "3.4.0", "linux-x86_64").unwrap();
        assert!(!fingerprint_is_current(&target, "pkg", &hex, "3.4.0", "linux-x86_64"));
        assert!(write_fingerprint(&target, "pkg", &hex, "3.4.0", "linux-x86_64").unwrap());
        assert!(fingerprint_is_current(&target, "pkg", &hex, "3.4.0", "linux-x86_64"));
        assert!(!write_fingerprint(&target, "pkg", &hex, "3.4.0", "linux-x86_64").unwrap());
        // Another target triple is not current.
        assert!(!fingerprint_is_current(&target, "pkg", &hex, "3.4.0", "windows-x86_64"));
        // A source change makes it stale.
        fs::write(pkg.join("src/lib.fer"), "pub fn f() -> i32 { 2 }\n").unwrap();
        let hex2 = compute_fingerprint(&pkg, "3.4.0", "linux-x86_64").unwrap();
        assert_ne!(hex, hex2);
        assert!(!fingerprint_is_current(&target, "pkg", &hex2, "3.4.0", "linux-x86_64"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn stale_packages_reports_names() {
        let base = tmp("stale");
        let _ = fs::remove_dir_all(&base);
        let target = base.join("target");
        fs::create_dir_all(target.join("bin")).unwrap();
        let pkg = base.join("pkg");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(pkg.join("ferra.toml"), "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(pkg.join("src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        let out = target.join("bin/pkg");
        let pkgs = vec![(pkg.clone(), "pkg".to_string())];
        // No fingerprint yet: stale.
        assert_eq!(
            stale_packages(&target, &pkgs, "3.4.0", "linux-x86_64", &[out.clone()]),
            vec!["pkg".to_string()]
        );
        let hex = compute_fingerprint(&pkg, "3.4.0", "linux-x86_64").unwrap();
        write_fingerprint(&target, "pkg", &hex, "3.4.0", "linux-x86_64").unwrap();
        // Fingerprint current but the binary is missing: still stale.
        assert_eq!(
            stale_packages(&target, &pkgs, "3.4.0", "linux-x86_64", &[out.clone()]),
            vec!["pkg".to_string()]
        );
        fs::write(&out, "binary").unwrap();
        assert!(stale_packages(&target, &pkgs, "3.4.0", "linux-x86_64", &[out]).is_empty());
        let _ = fs::remove_dir_all(&base);
    }
}
