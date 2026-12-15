// Ferra registry + git dependencies, publishing, and the
// per-user cache — v3.4 (docs/design/V3.4.md).
//
// The registry client speaks a local file-based registry only
// (a directory with `index/<name>` files and `<name>-<version>/`
// package trees). `http(s)://` registry URLs are rejected with
// a clear error until a remote fetch exists. Git dependencies
// are cloned with the `git` CLI into the cache. No Rust crates:
// the checksum is FNV-1a 64-bit (docs/design/V3.4.md §4).
//
// The static package index (docs/design/STATIC-INDEX.md) is the
// public counterpart: a git repository with one JSON file per
// package (`index/<name>.json`) mapping versions to git URLs,
// tags and checksums. `ferra add <name>` resolves through a local
// clone of that index and writes a pinned git dependency; the
// git-dependency machinery below does the fetching.

use crate::json;
use crate::manifest::{parse_manifest_file, Manifest, Version, VersionReq};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// FNV-1a 64-bit offset basis / prime (docs/design/V3.4.md §4).
const FNV_OFFSET: u64 = 14695981039346656037;
const FNV_PRIME: u64 = 1099511628211;

/// FNV-1a 64-bit over bytes.
pub fn fnv1a(data: &[u8]) -> u64 {
    let mut h = FNV_OFFSET;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// FNV-1a 64-bit, rendered as 16 lowercase hex characters.
pub fn fnv1a_hex(data: &[u8]) -> String {
    format!("{:016x}", fnv1a(data))
}

/// Feed one byte slice into a running FNV-1a state.
pub fn fnv1a_feed(mut h: u64, data: &[u8]) -> u64 {
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

/// The per-user Ferra directory (docs/design/V3.4.md §8.1):
/// `$FERRA_HOME` when set, else `$HOME/.ferra`.
pub fn ferra_home() -> PathBuf {
    if let Ok(h) = std::env::var("FERRA_HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h).join(".ferra");
        }
    }
    PathBuf::from(".ferra")
}

/// The ferra home, with an explicit `--ferra-home` flag winning
/// over the environment default.
pub fn ferra_home_with(flag: Option<&str>) -> PathBuf {
    match flag {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => ferra_home(),
    }
}

/// `<ferra-home>/registry` — the default local registry (§2).
pub fn default_registry(home: &Path) -> PathBuf {
    home.join("registry")
}

/// `<ferra-home>/cache` (§8.1).
pub fn cache_dir(home: &Path) -> PathBuf {
    home.join("cache")
}

/// The registry cache dir for one package version (§8.1).
pub fn registry_cache_dir(home: &Path, name: &str, version: &Version) -> PathBuf {
    cache_dir(home)
        .join("registry")
        .join(name)
        .join(version.to_string())
}

/// The git cache dir for one (url, ref) pair (§8.1): the FNV-1a
/// hex of `"<url>@<ref>"`.
pub fn git_cache_dir(home: &Path, url: &str, git_ref: &str) -> PathBuf {
    cache_dir(home)
        .join("git")
        .join(fnv1a_hex(format!("{url}@{git_ref}").as_bytes()))
}

/// Resolve a registry spec (§2, §3.4) to a local directory: a
/// plain path, or a `file://` URL with the prefix stripped.
/// `http(s)://` URLs are an error (remote registries are not
/// supported yet).
pub fn registry_dir(spec: &str) -> Result<PathBuf, String> {
    if let Some(rest) = spec.strip_prefix("file://") {
        return Ok(PathBuf::from(rest));
    }
    if spec.starts_with("http://") || spec.starts_with("https://") {
        return Err(format!(
            "error: remote registry '{spec}' is not supported yet; use a local file-based registry (a path or file:// URL)"
        ));
    }
    Ok(PathBuf::from(spec))
}

/// One line of a registry index file (§2): `<version>
/// <checksum> <dirname>`.
#[derive(Debug, Clone)]
pub struct IndexEntry {
    pub version: Version,
    pub checksum: String,
    pub dirname: String,
}

/// Read the index for a package (`<registry>/index/<name>`).
/// A missing index file means the package is not in the
/// registry (empty list, not an error — the caller reports
/// "not found" with the requirement).
pub fn read_index(registry: &Path, name: &str) -> Result<Vec<IndexEntry>, String> {
    let path = registry.join("index").join(name);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "error: cannot read registry index {}: {e}",
                path.display()
            ))
        }
    };
    let mut out = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(format!(
                "error: invalid registry index {}:{}: expected '<version> <checksum> <dirname>'",
                path.display(),
                idx + 1
            ));
        }
        let version = Version::parse(parts[0], &path, idx + 1).map_err(|e| {
            format!(
                "error: invalid registry index {}:{}: {e}",
                path.display(),
                idx + 1
            )
        })?;
        out.push(IndexEntry {
            version,
            checksum: parts[1].to_string(),
            dirname: parts[2].to_string(),
        });
    }
    out.sort_by(|a, b| a.version.cmp(&b.version));
    Ok(out)
}

/// Render an index file (lines sorted by version ascending).
pub fn index_text(entries: &[IndexEntry]) -> String {
    let mut sorted: Vec<&IndexEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.version.cmp(&b.version));
    let mut out = String::new();
    for e in sorted {
        out.push_str(&format!("{} {} {}\n", e.version, e.checksum, e.dirname));
    }
    out
}

/// The highest version in the index satisfying `req` (or any
/// version when `req` is `None`). `None` when nothing matches.
pub fn pick_version<'a>(
    entries: &'a [IndexEntry],
    req: Option<&VersionReq>,
) -> Option<&'a IndexEntry> {
    entries
        .iter()
        .filter(|e| match req {
            Some(r) => r.satisfies(&e.version),
            None => true,
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

/// `<ferra-home>/registry-index` — the default static-index
/// clone `ferra add <name>` resolves through
/// (docs/design/STATIC-INDEX.md §3).
pub fn default_index(home: &Path) -> PathBuf {
    home.join("registry-index")
}

/// Resolve a static-index spec to a local directory: a plain
/// path, or a `file://` URL with the prefix stripped. The index
/// is a git clone on disk; `http(s)://` specs are an error
/// (clone the index repository first).
pub fn index_dir(spec: &str) -> Result<PathBuf, String> {
    if let Some(rest) = spec.strip_prefix("file://") {
        return Ok(PathBuf::from(rest));
    }
    if spec.starts_with("http://") || spec.starts_with("https://") {
        return Err(format!(
            "error: static index '{spec}' is a URL; clone the index repository and pass its local path with --index"
        ));
    }
    Ok(PathBuf::from(spec))
}

/// One version of a package in the static index
/// (docs/design/STATIC-INDEX.md §2).
#[derive(Debug, Clone)]
pub struct StaticIndexVersion {
    pub version: Version,
    pub git: String,
    pub tag: String,
    pub checksum: String,
}

/// Read the static-index entry for a package
/// (`<index>/index/<name>.json`). A missing file means the
/// package is not in the index (empty list, not an error — the
/// caller reports "not found"). Malformed entries are errors
/// naming the file and the offending field; the index's own
/// validator (`tools/validate_index.py` in the index repo) is
/// stricter, this reader only checks what resolution relies on.
pub fn read_static_index(
    index: &Path,
    name: &str,
) -> Result<Vec<StaticIndexVersion>, String> {
    let path = index.join("index").join(format!("{name}.json"));
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "error: cannot read static index {}: {e}",
                path.display()
            ))
        }
    };
    parse_static_index(&text, &path, name)
}

/// Parse one static-index JSON document (split from
/// `read_static_index` so tests need no files).
pub fn parse_static_index(
    text: &str,
    path: &Path,
    name: &str,
) -> Result<Vec<StaticIndexVersion>, String> {
    let bad = |what: String| -> String {
        format!("error: invalid static index {}: {what}", path.display())
    };
    let doc = json::parse(text).map_err(|e| bad(e))?;
    match doc.get("name").and_then(|v| v.as_str()) {
        Some(n) if n == name => {}
        Some(n) => {
            return Err(bad(format!(
                "entry is for package '{n}', not '{name}'"
            )))
        }
        None => return Err(bad("missing string field 'name'".to_string())),
    }
    let versions = doc
        .get("versions")
        .and_then(|v| v.as_arr())
        .ok_or_else(|| bad("missing array field 'versions'".to_string()))?;
    if versions.is_empty() {
        return Err(bad("'versions' is empty".to_string()));
    }
    let mut out: Vec<StaticIndexVersion> = Vec::new();
    for (i, entry) in versions.iter().enumerate() {
        let field = |key: &str| -> Result<String, String> {
            entry
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .ok_or_else(|| {
                    bad(format!("versions[{i}] missing string field '{key}'"))
                })
        };
        let version_text = field("version")?;
        let version = Version::parse(&version_text, path, 1)
            .map_err(|_| bad(format!("versions[{i}] version '{version_text}' is not semver")))?;
        if out.iter().any(|e: &StaticIndexVersion| e.version == version) {
            return Err(bad(format!("duplicate version {version}")));
        }
        let checksum = field("checksum")?;
        if checksum.len() != 16
            || !checksum
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(bad(format!(
                "versions[{i}] checksum '{checksum}' must be 16 lowercase hex characters"
            )));
        }
        out.push(StaticIndexVersion {
            version,
            git: field("git")?,
            tag: field("tag")?,
            checksum,
        });
    }
    out.sort_by(|a, b| a.version.cmp(&b.version));
    Ok(out)
}

/// The highest static-index version satisfying `req` (or any
/// version when `req` is `None`). `None` when nothing matches.
pub fn pick_static_version<'a>(
    entries: &'a [StaticIndexVersion],
    req: Option<&VersionReq>,
) -> Option<&'a StaticIndexVersion> {
    entries
        .iter()
        .filter(|e| match req {
            Some(r) => r.satisfies(&e.version),
            None => true,
        })
        .max_by(|a, b| a.version.cmp(&b.version))
}

/// Collect the files of a package tree for hashing: (relative
/// path with `/` separators, absolute path), sorted by relative
/// path. Skips `target/`, `.git`, and hidden files/directories.
/// When `source_only` is set, only `ferra.toml` and `*.fer`
/// files are collected (the fingerprint set, §6.1).
pub fn collect_tree_files(dir: &Path, source_only: bool) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    collect_tree_files_into(dir, dir, source_only, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn collect_tree_files_into(
    root: &Path,
    dir: &Path,
    source_only: bool,
    out: &mut Vec<(String, PathBuf)>,
) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "target" || name == ".git" {
            continue;
        }
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let ty = entry.file_type().ok();
        if ty.map(|t| t.is_dir()).unwrap_or(false) {
            collect_tree_files_into(root, &path, source_only, out);
        } else if ty.map(|t| t.is_file()).unwrap_or(false) {
            if source_only {
                let is_manifest = rel == "ferra.toml";
                let is_fer = rel.ends_with(".fer");
                if !is_manifest && !is_fer {
                    continue;
                }
            }
            out.push((rel, path));
        }
    }
}

/// The package checksum (§4): FNV-1a over the sorted file list
/// (relative path bytes, one `0` byte, file bytes, one `0` byte
/// per file), over every file in the tree except `target/`,
/// `.git`, and hidden entries.
pub fn package_checksum(dir: &Path) -> Result<String, String> {
    let mut h = FNV_OFFSET;
    for (rel, path) in collect_tree_files(dir, false) {
        h = fnv1a_feed(h, rel.as_bytes());
        h = fnv1a_feed(h, &[0]);
        let bytes = fs::read(&path).map_err(|e| {
            format!("error: cannot read {}: {e}", path.display())
        })?;
        h = fnv1a_feed(h, &bytes);
        h = fnv1a_feed(h, &[0]);
    }
    Ok(format!("{h:016x}"))
}

/// The package fingerprint (§4, §6.1): the checksum of the
/// source set (`ferra.toml` + `*.fer`), mixed with the compiler
/// version and target triple.
pub fn package_fingerprint(
    dir: &Path,
    compiler_version: &str,
    target: &str,
) -> Result<String, String> {
    let mut h = fnv1a_feed(
        FNV_OFFSET,
        format!("ferra {compiler_version} {target}").as_bytes(),
    );
    h = fnv1a_feed(h, &[0]);
    for (rel, path) in collect_tree_files(dir, true) {
        h = fnv1a_feed(h, rel.as_bytes());
        h = fnv1a_feed(h, &[0]);
        let bytes = fs::read(&path).map_err(|e| {
            format!("error: cannot read {}: {e}", path.display())
        })?;
        h = fnv1a_feed(h, &bytes);
        h = fnv1a_feed(h, &[0]);
    }
    Ok(format!("{h:016x}"))
}

/// Recursively copy a directory tree, skipping `target/`,
/// `.git`, and hidden entries. Creates `dst` as needed.
pub fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst)
        .map_err(|e| format!("error: cannot create {}: {e}", dst.display()))?;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("error: cannot read {}: {e}", src.display()))?;
    let mut entries: Vec<_> = entries.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "target" || name == ".git" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let ty = entry.file_type().map_err(|e| {
            format!("error: cannot stat {}: {e}", from.display())
        })?;
        if ty.is_dir() {
            copy_tree(&from, &to)?;
        } else if ty.is_file() {
            fs::copy(&from, &to).map_err(|e| {
                format!("error: cannot copy {} to {}: {e}", from.display(), to.display())
            })?;
        }
    }
    Ok(())
}

/// Fetch a registry package into the cache (§8.1): copy
/// `<registry>/<dirname>` to the cache dir and verify the
/// checksum. Under `--offline` the cache is used as-is (and a
/// missing or corrupt cache is an error, never a re-copy).
/// Returns the cache directory holding the package tree.
#[allow(clippy::too_many_arguments)]
pub fn fetch_registry_package(
    registry: &Path,
    entry: &IndexEntry,
    name: &str,
    home: &Path,
    offline: bool,
) -> Result<PathBuf, String> {
    let cached = registry_cache_dir(home, name, &entry.version);
    if cached.join("ferra.toml").exists() {
        match package_checksum(&cached) {
            Ok(sum) if sum == entry.checksum => return Ok(cached),
            Ok(sum) => {
                if offline {
                    return Err(format!(
                        "error: cached package '{}' {} is corrupt (checksum mismatch: expected {}, got {}); remove {} and rebuild without --offline",
                        name,
                        entry.version,
                        entry.checksum,
                        sum,
                        cached.display()
                    ));
                }
                let _ = fs::remove_dir_all(&cached);
            }
            Err(_) => {
                if !offline {
                    let _ = fs::remove_dir_all(&cached);
                } else {
                    return Err(format!(
                        "error: package '{}' {} is not in the offline cache ({}); rebuild without --offline to populate it",
                        name,
                        entry.version,
                        cached.display()
                    ));
                }
            }
        }
    }
    if offline {
        return Err(format!(
            "error: package '{}' {} is not in the offline cache ({}); rebuild without --offline to populate it",
            name,
            entry.version,
            cached.display()
        ));
    }
    let src_dir = registry.join(&entry.dirname);
    if !src_dir.join("ferra.toml").exists() {
        return Err(format!(
            "error: registry package '{}' {} is missing its files (looked for {})",
            name,
            entry.version,
            src_dir.display()
        ));
    }
    copy_tree(&src_dir, &cached)?;
    let sum = package_checksum(&cached)?;
    if sum != entry.checksum {
        let _ = fs::remove_dir_all(&cached);
        return Err(format!(
            "error: checksum mismatch for package '{}' {} from registry '{}': expected {}, got {}; the registry copy is corrupt or tampered with",
            name,
            entry.version,
            registry.display(),
            entry.checksum,
            sum
        ));
    }
    Ok(cached)
}

/// Is `git` on PATH?
pub fn git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run `git ls-remote <url> [ref]`: true when the URL is
/// reachable and (when a ref is given) the ref exists. Used by
/// `ferra add --git` to verify before editing.
pub fn git_ls_remote_ok(url: &str, git_ref: Option<&str>) -> Result<bool, String> {
    if !git_available() {
        return Err(
            "error: 'git' is not installed; install git to use git dependencies".to_string(),
        );
    }
    let mut cmd = Command::new("git");
    cmd.arg("ls-remote").arg(url);
    if let Some(r) = git_ref {
        cmd.arg(r);
    }
    match cmd.output() {
        Ok(out) => Ok(out.status.success()
            && match git_ref {
                Some(_) => !out.stdout.is_empty(),
                None => true,
            }),
        Err(e) => Err(format!("error: cannot run 'git ls-remote': {e}")),
    }
}

/// Ensure a git checkout exists in the cache (§8.3) and return
/// its directory. A `rev` checkout is immutable and never
/// re-fetched; a `tag`/`branch` checkout is re-fetched on a
/// non-offline build. Under `--offline` a missing cache entry
/// is an error. `git_ref` is the ref as written (`rev`, `tag`,
/// or `branch` value), or `"HEAD"` when none was given.
pub fn ensure_git_checkout(
    url: &str,
    git_ref: &str,
    is_pinned_rev: bool,
    home: &Path,
    offline: bool,
) -> Result<PathBuf, String> {
    let cached = git_cache_dir(home, url, git_ref);
    if cached.join("ferra.toml").exists() {
        if offline || is_pinned_rev {
            return Ok(cached);
        }
        // Re-fetch a moving ref (tag/branch) so a moved ref is
        // picked up; failure to fetch keeps the cached checkout.
        let fetch = Command::new("git")
            .arg("-C")
            .arg(&cached)
            .arg("fetch")
            .arg("--tags")
            .arg("origin")
            .output();
        if let Ok(out) = fetch {
            if out.status.success() {
                let _ = Command::new("git")
                    .arg("-C")
                    .arg(&cached)
                    .arg("checkout")
                    .arg("--quiet")
                    .arg(git_ref)
                    .output();
            }
        }
        return Ok(cached);
    }
    if offline {
        return Err(format!(
            "error: git dependency '{url}@{git_ref}' is not in the offline cache ({}); rebuild without --offline to populate it",
            cached.display()
        ));
    }
    if !git_available() {
        return Err(
            "error: 'git' is not installed; install git to use git dependencies".to_string(),
        );
    }
    if let Some(parent) = cached.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            format!("error: cannot create {}: {e}", parent.display())
        })?;
    }
    let clone = Command::new("git")
        .arg("clone")
        .arg("--quiet")
        .arg(url)
        .arg(&cached)
        .output()
        .map_err(|e| format!("error: cannot run 'git clone': {e}"))?;
    if !clone.status.success() {
        let stderr = String::from_utf8_lossy(&clone.stderr);
        let _ = fs::remove_dir_all(&cached);
        return Err(format!(
            "error: cannot clone git dependency '{url}': {}",
            stderr.trim()
        ));
    }
    if git_ref != "HEAD" {
        let checkout = Command::new("git")
            .arg("-C")
            .arg(&cached)
            .arg("checkout")
            .arg("--quiet")
            .arg(git_ref)
            .output()
            .map_err(|e| format!("error: cannot run 'git checkout': {e}"))?;
        if !checkout.status.success() {
            let stderr = String::from_utf8_lossy(&checkout.stderr);
            let _ = fs::remove_dir_all(&cached);
            return Err(format!(
                "error: cannot check out '{git_ref}' of git dependency '{url}': {}",
                stderr.trim()
            ));
        }
    }
    if !cached.join("ferra.toml").exists() {
        let _ = fs::remove_dir_all(&cached);
        return Err(format!(
            "error: git dependency '{url}@{git_ref}' has no ferra.toml; a dependency must be a package"
        ));
    }
    Ok(cached)
}

/// Publish a package to a local registry (§5): validate the
/// version rules, copy the tree to `<registry>/<name>-<version>/`,
/// and update the index. Returns `(version, checksum)`.
/// With `dry_run`, validates and computes the checksum without
/// writing anything.
pub fn publish_package(
    manifest: &Manifest,
    pkg_dir: &Path,
    registry: &Path,
    dry_run: bool,
) -> Result<(Version, String), String> {
    // Validation (§5.1): no path deps, no branch git deps.
    for dep in &manifest.dependencies {
        if dep.path.is_some() {
            return Err(format!(
                "error: package '{}' cannot be published: it depends on '{}' by path; published packages may only depend on registry or git dependencies",
                manifest.name, dep.name
            ));
        }
        if dep.git.is_some() && dep.git_branch.is_some() {
            return Err(format!(
                "error: package '{}' cannot be published: git dependency '{}' uses branch '{}'; pin a 'rev' or 'tag'",
                manifest.name,
                dep.name,
                dep.git_branch.as_deref().unwrap_or("")
            ));
        }
    }
    let mut entries = read_index(registry, &manifest.name)?;
    // Version rules (§5.2): not already published, greater than
    // the latest published version.
    if entries.iter().any(|e| e.version == manifest.version) {
        return Err(format!(
            "error: package '{}' version {} is already published in registry '{}'; bump the version in ferra.toml",
            manifest.name,
            manifest.version,
            registry.display()
        ));
    }
    if let Some(latest) = entries.iter().max_by(|a, b| a.version.cmp(&b.version)) {
        if manifest.version <= latest.version {
            return Err(format!(
                "error: package '{}' version {} is not greater than the latest published version {}; bump the version in ferra.toml",
                manifest.name, manifest.version, latest.version
            ));
        }
    }
    let checksum = package_checksum(pkg_dir)?;
    if dry_run {
        return Ok((manifest.version, checksum));
    }
    let dirname = format!("{}-{}", manifest.name, manifest.version);
    let dest = registry.join(&dirname);
    if dest.exists() {
        return Err(format!(
            "error: package '{}' version {} is already published in registry '{}'; bump the version in ferra.toml",
            manifest.name,
            manifest.version,
            registry.display()
        ));
    }
    fs::create_dir_all(registry.join("index")).map_err(|e| {
        format!("error: cannot write to registry '{}': {e}", registry.display())
    })?;
    copy_tree(pkg_dir, &dest)?;
    // Re-verify the checksum of the published copy: the copy
    // must hash exactly like the source tree.
    let copied = package_checksum(&dest)?;
    if copied != checksum {
        let _ = fs::remove_dir_all(&dest);
        return Err(format!(
            "error: checksum mismatch while publishing package '{}' {}; the published copy does not match the source tree",
            manifest.name, manifest.version
        ));
    }
    entries.push(IndexEntry {
        version: manifest.version,
        checksum: checksum.clone(),
        dirname,
    });
    fs::write(
        registry.join("index").join(&manifest.name),
        index_text(&entries),
    )
    .map_err(|e| {
        format!("error: cannot write to registry '{}': {e}", registry.display())
    })?;
    Ok((manifest.version, checksum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ferra-reg-{tag}-{}", std::process::id()))
    }

    fn write_pkg(dir: &Path, name: &str, version: &str, lib_src: &str) {
        let _ = fs::create_dir_all(dir.join("src"));
        fs::write(
            dir.join("ferra.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n\n[lib]\n"),
        )
        .unwrap();
        fs::write(dir.join("src/lib.fer"), lib_src).unwrap();
    }

    #[test]
    fn fnv_is_stable_and_hex() {
        assert_eq!(fnv1a_hex(b""), "cbf29ce484222325");
        assert_eq!(fnv1a_hex(b"hello"), fnv1a_hex(b"hello"));
        assert_ne!(fnv1a_hex(b"hello"), fnv1a_hex(b"hellp"));
        assert_eq!(fnv1a_hex(b"hello").len(), 16);
    }

    #[test]
    fn checksum_changes_with_content_not_readme() {
        let base = tmp("checksum");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("pkg"), "pkg", "0.1.0", "pub fn f() -> i32 { 1 }\n");
        let sum1 = package_checksum(&base.join("pkg")).unwrap();
        fs::write(base.join("pkg/src/lib.fer"), "pub fn f() -> i32 { 2 }\n").unwrap();
        let sum2 = package_checksum(&base.join("pkg")).unwrap();
        assert_ne!(sum1, sum2);
        // A target/ file does not affect the checksum.
        fs::create_dir_all(base.join("pkg/target")).unwrap();
        fs::write(base.join("pkg/target/pkg"), "binary").unwrap();
        assert_eq!(package_checksum(&base.join("pkg")).unwrap(), sum2);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn fingerprint_mixes_version_and_target() {
        let base = tmp("fp");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("pkg"), "pkg", "0.1.0", "pub fn f() -> i32 { 1 }\n");
        let dir = base.join("pkg");
        let a = package_fingerprint(&dir, "3.4.0", "linux-x86_64").unwrap();
        let b = package_fingerprint(&dir, "3.4.0", "linux-x86_64").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, package_fingerprint(&dir, "3.5.0", "linux-x86_64").unwrap());
        assert_ne!(a, package_fingerprint(&dir, "3.4.0", "windows-x86_64").unwrap());
        // A README change does not affect the fingerprint.
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        assert_eq!(a, package_fingerprint(&dir, "3.4.0", "linux-x86_64").unwrap());
        // A source change does.
        fs::write(dir.join("src/lib.fer"), "pub fn f() -> i32 { 2 }\n").unwrap();
        assert_ne!(a, package_fingerprint(&dir, "3.4.0", "linux-x86_64").unwrap());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn publish_validates_features_and_optional_deps() {
        // v4.3.1 §9: [features] publish as-is; the existing
        // no-path-deps / pinned-git rules apply to optional
        // dependencies exactly like required ones.
        let base = tmp("pubfeat");
        let _ = fs::remove_dir_all(&base);
        let pkg = base.join("http");
        let _ = fs::create_dir_all(pkg.join("src"));
        fs::write(pkg.join("src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        let registry = base.join("registry");
        // Optional path dep: rejected.
        fs::write(
            pkg.join("ferra.toml"),
            "[package]\nname = \"http\"\nversion = \"0.1.0\"\n[lib]\n[dependencies]\ntls = { path = \"../tls\", optional = true }\n[features]\ntls = [\"dep:tls\"]\n",
        )
        .unwrap();
        let m = crate::manifest::parse_manifest_file(&pkg.join("ferra.toml")).unwrap();
        let err = publish_package(&m, &pkg, &registry, true).unwrap_err();
        assert!(err.contains("depends on 'tls' by path"), "{err}");
        // Optional branch git dep: rejected.
        fs::write(
            pkg.join("ferra.toml"),
            "[package]\nname = \"http\"\nversion = \"0.1.0\"\n[lib]\n[dependencies]\ntls = { git = \"https://example.invalid/tls.git\", branch = \"main\", optional = true }\n[features]\ntls = [\"dep:tls\"]\n",
        )
        .unwrap();
        let m = crate::manifest::parse_manifest_file(&pkg.join("ferra.toml")).unwrap();
        let err = publish_package(&m, &pkg, &registry, true).unwrap_err();
        assert!(err.contains("pin a 'rev' or 'tag'"), "{err}");
        // Optional registry dep + features: publishes.
        fs::write(
            pkg.join("ferra.toml"),
            "[package]\nname = \"http\"\nversion = \"0.1.0\"\n[lib]\n[dependencies]\ntls = { version = \"^0.1.0\", optional = true }\n[features]\ndefault = []\ntls = [\"dep:tls\"]\n",
        )
        .unwrap();
        let m = crate::manifest::parse_manifest_file(&pkg.join("ferra.toml")).unwrap();
        assert!(publish_package(&m, &pkg, &registry, false).is_ok());
        let published = fs::read_to_string(registry.join("http-0.1.0/ferra.toml")).unwrap();
        assert!(published.contains("[features]"), "{published}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn publish_and_resolve_round_trip() {
        let base = tmp("pub");
        let _ = fs::remove_dir_all(&base);
        let reg = base.join("registry");
        write_pkg(&base.join("shout"), "shout", "0.2.0", "pub fn shout() -> i32 { 42 }\n");
        let m = parse_manifest_file(&base.join("shout/ferra.toml")).unwrap();
        let (v, sum) = publish_package(&m, &base.join("shout"), &reg, false).unwrap();
        assert_eq!(v, Version::new(0, 2, 0));
        assert!(!sum.is_empty());
        let entries = read_index(&reg, "shout").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].version, Version::new(0, 2, 0));
        assert_eq!(entries[0].checksum, sum);
        // Republishing the same version fails.
        let err = publish_package(&m, &base.join("shout"), &reg, false).unwrap_err();
        assert!(err.contains("is already published"), "{err}");
        // A lower version fails the monotonic rule.
        write_pkg(&base.join("shout"), "shout", "0.1.0", "pub fn shout() -> i32 { 42 }\n");
        let m2 = parse_manifest_file(&base.join("shout/ferra.toml")).unwrap();
        let err = publish_package(&m2, &base.join("shout"), &reg, false).unwrap_err();
        assert!(err.contains("is not greater than the latest published version"), "{err}");
        // Dry run writes nothing new.
        write_pkg(&base.join("shout"), "shout", "0.3.0", "pub fn shout() -> i32 { 43 }\n");
        let m3 = parse_manifest_file(&base.join("shout/ferra.toml")).unwrap();
        let (v3, _) = publish_package(&m3, &base.join("shout"), &reg, true).unwrap();
        assert_eq!(v3, Version::new(0, 3, 0));
        assert!(!reg.join("shout-0.3.0").exists());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn pick_version_uses_caret_rules() {
        let entries = vec![
            IndexEntry { version: Version::new(0, 1, 0), checksum: "a".into(), dirname: "x-0.1.0".into() },
            IndexEntry { version: Version::new(0, 2, 0), checksum: "b".into(), dirname: "x-0.2.0".into() },
            IndexEntry { version: Version::new(0, 2, 5), checksum: "c".into(), dirname: "x-0.2.5".into() },
        ];
        let req = VersionReq::parse("^0.2.0", "x", Path::new("f"), 1).unwrap();
        assert_eq!(pick_version(&entries, Some(&req)).unwrap().version, Version::new(0, 2, 5));
        let req2 = VersionReq::parse("=0.1.0", "x", Path::new("f"), 1).unwrap();
        assert_eq!(pick_version(&entries, Some(&req2)).unwrap().version, Version::new(0, 1, 0));
        let req3 = VersionReq::parse("^0.3.0", "x", Path::new("f"), 1).unwrap();
        assert!(pick_version(&entries, Some(&req3)).is_none());
        assert_eq!(pick_version(&entries, None).unwrap().version, Version::new(0, 2, 5));
    }

    #[test]
    fn remote_registry_is_rejected() {
        let err = registry_dir("https://example.com/index").unwrap_err();
        assert!(err.contains("remote registry"), "{err}");
        assert_eq!(registry_dir("file:///srv/reg").unwrap(), PathBuf::from("/srv/reg"));
        assert_eq!(registry_dir("/srv/reg").unwrap(), PathBuf::from("/srv/reg"));
    }

    #[test]
    fn static_index_parse_and_pick() {
        // docs/design/STATIC-INDEX.md §2: parse, sort, pick the
        // highest version satisfying the requirement.
        let text = r#"{
          "name": "shout",
          "description": "Shouts.",
          "versions": [
            {"version": "0.2.0", "git": "https://example.com/shout.git",
             "tag": "v0.2.0", "checksum": "bbbbbbbbbbbbbbbb"},
            {"version": "0.1.0", "git": "https://example.com/shout.git",
             "tag": "v0.1.0", "checksum": "aaaaaaaaaaaaaaaa"},
            {"version": "0.2.5", "git": "https://example.com/shout.git",
             "tag": "v0.2.5", "checksum": "cccccccccccccccc"}
          ]
        }"#;
        let entries =
            parse_static_index(text, Path::new("index/shout.json"), "shout").unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].version, Version::new(0, 1, 0));
        assert_eq!(pick_static_version(&entries, None).unwrap().version,
                   Version::new(0, 2, 5));
        let req = VersionReq::parse("^0.1.0", "shout", Path::new("f"), 1).unwrap();
        let picked = pick_static_version(&entries, Some(&req)).unwrap();
        assert_eq!(picked.version, Version::new(0, 1, 0));
        assert_eq!(picked.tag, "v0.1.0");
        assert_eq!(picked.git, "https://example.com/shout.git");
        let req2 = VersionReq::parse("^0.3.0", "shout", Path::new("f"), 1).unwrap();
        assert!(pick_static_version(&entries, Some(&req2)).is_none());
    }

    #[test]
    fn static_index_rejects_malformed_entries() {
        let path = Path::new("index/shout.json");
        // Wrong package name.
        let err = parse_static_index(
            r#"{"name": "other", "versions": [{"version": "0.1.0", "git": "g", "tag": "v0.1.0", "checksum": "aaaaaaaaaaaaaaaa"}]}"#,
            path, "shout").unwrap_err();
        assert!(err.contains("not 'shout'"), "{err}");
        // Missing versions.
        let err = parse_static_index(r#"{"name": "shout"}"#, path, "shout")
            .unwrap_err();
        assert!(err.contains("'versions'"), "{err}");
        // Duplicate version.
        let err = parse_static_index(
            r#"{"name": "shout", "versions": [
              {"version": "0.1.0", "git": "g", "tag": "v0.1.0", "checksum": "aaaaaaaaaaaaaaaa"},
              {"version": "0.1.0", "git": "g", "tag": "v0.1.0", "checksum": "bbbbbbbbbbbbbbbb"}]}"#,
            path, "shout").unwrap_err();
        assert!(err.contains("duplicate version"), "{err}");
        // Bad checksum form.
        let err = parse_static_index(
            r#"{"name": "shout", "versions": [{"version": "0.1.0", "git": "g", "tag": "v0.1.0", "checksum": "XYZ"}]}"#,
            path, "shout").unwrap_err();
        assert!(err.contains("16 lowercase hex"), "{err}");
        // Not JSON at all.
        assert!(parse_static_index("{nope", path, "shout").is_err());
        // A missing index file is an empty list, not an error.
        let base = tmp("static-missing");
        let _ = fs::remove_dir_all(&base);
        assert!(read_static_index(&base, "shout").unwrap().is_empty());
        // URL specs are rejected with clone guidance.
        let err = index_dir("https://github.com/ferra-lang/registry").unwrap_err();
        assert!(err.contains("clone the index repository"), "{err}");
        assert_eq!(index_dir("file:///srv/index").unwrap(),
                   PathBuf::from("/srv/index"));
    }

    #[test]
    fn fetch_verifies_checksum_and_offline() {
        let base = tmp("fetch");
        let _ = fs::remove_dir_all(&base);
        let reg = base.join("registry");
        let home = base.join("home");
        write_pkg(&base.join("shout"), "shout", "0.2.0", "pub fn shout() -> i32 { 42 }\n");
        let m = parse_manifest_file(&base.join("shout/ferra.toml")).unwrap();
        publish_package(&m, &base.join("shout"), &reg, false).unwrap();
        let entries = read_index(&reg, "shout").unwrap();
        // Offline with an empty cache fails.
        let err = fetch_registry_package(&reg, &entries[0], "shout", &home, true).unwrap_err();
        assert!(err.contains("not in the offline cache"), "{err}");
        // Online fetch populates the cache.
        let dir = fetch_registry_package(&reg, &entries[0], "shout", &home, false).unwrap();
        assert!(dir.join("src/lib.fer").exists());
        // Offline now works from the populated cache.
        let dir2 = fetch_registry_package(&reg, &entries[0], "shout", &home, true).unwrap();
        assert_eq!(dir, dir2);
        // Tamper with the cached copy: offline reports corruption.
        fs::write(dir.join("src/lib.fer"), "pub fn shout() -> i32 { 43 }\n").unwrap();
        let err = fetch_registry_package(&reg, &entries[0], "shout", &home, true).unwrap_err();
        assert!(err.contains("is corrupt"), "{err}");
        // Online re-fetch repairs it.
        let dir3 = fetch_registry_package(&reg, &entries[0], "shout", &home, false).unwrap();
        assert_eq!(dir, dir3);
        assert_eq!(
            fs::read_to_string(dir3.join("src/lib.fer")).unwrap(),
            "pub fn shout() -> i32 { 42 }\n"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
