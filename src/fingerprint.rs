// Incremental builds — v3.4 (docs/design/V3.4.md §6).
//
// One fingerprint file per package, under
// `<target>/.fingerprints/<normalized-name>.fp`, containing one
// line: `<hex> <compiler-version> <target-triple> <features>`.
// A build is fresh when every package's fingerprint matches its
// stored file and every expected output binary exists. v4.3.1:
// the enabled feature set is mixed into the hash and recorded as
// the fourth field (`-` when empty), so changing `--features`
// makes the package stale (docs/design/V4.3.1.md §8).

use crate::registry::{fnv1a_hex, package_fingerprint};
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

/// The feature field of a fingerprint line: the sorted enabled
/// features comma-joined, or `-` when the set is empty.
pub fn features_field(features: &[String]) -> String {
    if features.is_empty() {
        "-".to_string()
    } else {
        let mut sorted = features.to_vec();
        sorted.sort();
        sorted.join(",")
    }
}

/// The stored fingerprint line for one package.
pub fn fingerprint_line(
    hex: &str,
    compiler_version: &str,
    target: &str,
    features: &[String],
) -> String {
    format!("{hex} {compiler_version} {target} {}\n", features_field(features))
}

/// Compute a package's fingerprint hex (§4), with the v4.3.1
/// enabled feature set mixed in: the same sources built with
/// different features fingerprint differently.
pub fn compute_fingerprint(
    pkg_dir: &Path,
    compiler_version: &str,
    target: &str,
    features: &[String],
) -> Result<String, String> {
    let mut base = package_fingerprint(pkg_dir, compiler_version, target)?;
    // `[windows] icon` is not a source file: mix its bytes in so replacing
    // the .ico makes the package stale (windows targets only).
    if target.starts_with("windows") {
        let icon = crate::manifest::parse_manifest_file(&pkg_dir.join("ferra.toml"))
            .ok()
            .and_then(|m| m.windows_icon)
            .and_then(|i| fs::read(pkg_dir.join(i)).ok());
        if let Some(b) = icon {
            base = fnv1a_hex(format!("{base}\0icon\0{}", fnv1a_hex(&b)).as_bytes());
        }
    }
    if features.is_empty() {
        return Ok(base);
    }
    Ok(fnv1a_hex(
        format!("{base}\0features\0{}", features_field(features)).as_bytes(),
    ))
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
    features: &[String],
) -> Result<bool, String> {
    let dir = fingerprints_dir(target_dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("error: cannot create {}: {e}", dir.display()))?;
    let path = fingerprint_path(target_dir, normalized_name);
    let line = fingerprint_line(hex, compiler_version, target, features);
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
    features: &[String],
) -> bool {
    match fs::read_to_string(fingerprint_path(target_dir, normalized_name)) {
        Ok(existing) => existing == fingerprint_line(hex, compiler_version, target, features),
        Err(_) => false,
    }
}

/// Check freshness for a whole build: every (package dir,
/// normalized name, enabled features) triple must have a current
/// fingerprint, and every expected output binary must exist.
/// Returns the list of stale package names (empty = fresh).
pub fn stale_packages(
    target_dir: &Path,
    packages: &[(PathBuf, String, Vec<String>)],
    compiler_version: &str,
    target: &str,
    outputs: &[PathBuf],
) -> Vec<String> {
    let mut stale = Vec::new();
    for (dir, name, features) in packages {
        match compute_fingerprint(dir, compiler_version, target, features) {
            Ok(hex) => {
                if !fingerprint_is_current(target_dir, name, &hex, compiler_version, target, features) {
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
                if let Some((_, name, _)) = packages.last() {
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
        let hex = compute_fingerprint(&pkg, "3.4.0", "linux-x86_64", &[]).unwrap();
        assert!(!fingerprint_is_current(&target, "pkg", &hex, "3.4.0", "linux-x86_64", &[]));
        assert!(write_fingerprint(&target, "pkg", &hex, "3.4.0", "linux-x86_64", &[]).unwrap());
        assert!(fingerprint_is_current(&target, "pkg", &hex, "3.4.0", "linux-x86_64", &[]));
        assert!(!write_fingerprint(&target, "pkg", &hex, "3.4.0", "linux-x86_64", &[]).unwrap());
        // Another target triple is not current.
        assert!(!fingerprint_is_current(&target, "pkg", &hex, "3.4.0", "windows-x86_64", &[]));
        // A source change makes it stale.
        fs::write(pkg.join("src/lib.fer"), "pub fn f() -> i32 { 2 }\n").unwrap();
        let hex2 = compute_fingerprint(&pkg, "3.4.0", "linux-x86_64", &[]).unwrap();
        assert_ne!(hex, hex2);
        assert!(!fingerprint_is_current(&target, "pkg", &hex2, "3.4.0", "linux-x86_64", &[]));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fingerprint_changes_with_features() {
        // v4.3.1 §8: same sources, different enabled features ->
        // different fingerprint, and the stored line records them.
        let base = tmp("features");
        let _ = fs::remove_dir_all(&base);
        let target = base.join("target");
        let pkg = base.join("pkg");
        fs::create_dir_all(pkg.join("src")).unwrap();
        fs::write(pkg.join("ferra.toml"), "[package]\nname = \"pkg\"\nversion = \"0.1.0\"\n").unwrap();
        fs::write(pkg.join("src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        let none: Vec<String> = Vec::new();
        let tls = vec!["tls".to_string()];
        let hex_none = compute_fingerprint(&pkg, "4.3.1", "linux-x86_64", &none).unwrap();
        let hex_tls = compute_fingerprint(&pkg, "4.3.1", "linux-x86_64", &tls).unwrap();
        assert_ne!(hex_none, hex_tls);
        write_fingerprint(&target, "pkg", &hex_none, "4.3.1", "linux-x86_64", &none).unwrap();
        assert!(fingerprint_is_current(&target, "pkg", &hex_none, "4.3.1", "linux-x86_64", &none));
        // The tls build is stale against the no-features record...
        assert!(!fingerprint_is_current(&target, "pkg", &hex_tls, "4.3.1", "linux-x86_64", &tls));
        // ...and vice versa after recording tls.
        write_fingerprint(&target, "pkg", &hex_tls, "4.3.1", "linux-x86_64", &tls).unwrap();
        assert!(fingerprint_is_current(&target, "pkg", &hex_tls, "4.3.1", "linux-x86_64", &tls));
        assert!(!fingerprint_is_current(&target, "pkg", &hex_none, "4.3.1", "linux-x86_64", &none));
        let line = fs::read_to_string(fingerprint_path(&target, "pkg")).unwrap();
        assert!(line.ends_with(" tls\n"), "{line}");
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
        let pkgs = vec![(pkg.clone(), "pkg".to_string(), Vec::new())];
        // No fingerprint yet: stale.
        assert_eq!(
            stale_packages(&target, &pkgs, "3.4.0", "linux-x86_64", &[out.clone()]),
            vec!["pkg".to_string()]
        );
        let hex = compute_fingerprint(&pkg, "3.4.0", "linux-x86_64", &[]).unwrap();
        write_fingerprint(&target, "pkg", &hex, "3.4.0", "linux-x86_64", &[]).unwrap();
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
