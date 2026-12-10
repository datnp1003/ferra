// Ferra dependency resolution — v2.0 package manager (docs/design/V2.0.md §4).
//
// Path-only dependencies, so resolution is a graph walk with
// checks, not a search: there is exactly one candidate version per
// package (the version in that directory's `ferra.toml`). The walk
// records every edge and requirer, then checks version requirements
// (conflict first, then per-edge satisfaction) so the §4.3 conflict
// error wins over the per-edge mismatch error when two requirers
// disagree.

use crate::manifest::{check_compiler_compat, parse_manifest_file, Manifest, Version, VersionReq};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// One package in the resolved graph.
#[derive(Debug, Clone)]
pub struct ResolvedPackage {
    /// Original name as written in the manifest (e.g. `text-utils`).
    pub name: String,
    /// Normalized name (`text_utils`).
    pub normalized: String,
    pub version: Version,
    /// Canonical directory of the package.
    pub dir: PathBuf,
    pub manifest: Manifest,
    /// Lockfile `source` value, e.g. `path+../text-utils`
    /// (relative to the lockfile's directory).
    pub source: String,
    /// Direct dependencies, in manifest order:
    /// (normalized dep name, requirement as written).
    pub deps: Vec<(String, Option<VersionReq>)>,
    /// Who requires this package: (requirer original name, requirement).
    pub requirers: Vec<(String, Option<VersionReq>)>,
}

/// The resolved dependency graph. `packages` is in topological
/// order (dependencies before dependents).
#[derive(Debug, Clone)]
pub struct ResolvedGraph {
    pub root: String, // normalized root package name
    pub packages: Vec<ResolvedPackage>,
}

impl ResolvedGraph {
    pub fn get(&self, normalized: &str) -> Option<&ResolvedPackage> {
        self.packages.iter().find(|p| p.normalized == normalized)
    }

    pub fn root_package(&self) -> &ResolvedPackage {
        self.packages
            .iter()
            .find(|p| p.normalized == self.root)
            .expect("root package is in the graph")
    }
}

/// Display a path relative to the current directory when possible,
/// so error messages name manifests the way the user sees them
/// (e.g. `app/ferra.toml:8` instead of an absolute path).
pub fn display_path(path: &Path) -> String {
    if let Ok(cwd) = std::env::current_dir() {
        if let Ok(rel) = path.strip_prefix(&cwd) {
            if !rel.as_os_str().is_empty() {
                return rel.display().to_string();
            }
        }
    }
    path.display().to_string()
}

/// Relative path from `from_dir` to `to` (both canonical), with `/`
/// separators. `"."` when they are the same directory.
pub fn relative_path(from_dir: &Path, to: &Path) -> String {
    use std::path::Component;
    let from: Vec<Component> = from_dir.components().collect();
    let to: Vec<Component> = to.components().collect();
    let mut common = 0;
    while common < from.len() && common < to.len() && from[common] == to[common] {
        common += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from.len() {
        parts.push("..".to_string());
    }
    for c in &to[common..] {
        parts.push(c.as_os_str().to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

struct Walker {
    /// Canonical dir -> index into `packages` (post-order list).
    visited: HashMap<PathBuf, usize>,
    /// Original package name -> canonical dir (same-name check).
    by_name: HashMap<String, PathBuf>,
    /// Normalized name -> original name (normalization check).
    by_normalized: HashMap<String, String>,
    /// Canonical dir -> path as written by its requirer (for errors).
    as_written: HashMap<PathBuf, String>,
    /// Canonical dirs currently on the DFS stack (cycle check).
    stack: Vec<(String, PathBuf)>,
    /// Requirers per canonical dir, in discovery order.
    requirers: HashMap<PathBuf, Vec<(String, Option<VersionReq>)>>,
    packages: Vec<ResolvedPackage>,
    lockfile_dir: PathBuf,
}

impl Walker {
    fn visit(
        &mut self,
        manifest_path: &Path,
        requirer: Option<(String, Option<VersionReq>, String)>,
    ) -> Result<(), String> {
        // `requirer`: (requirer original name, requirement, path as written).
        let manifest = parse_manifest_file(manifest_path)?;
        if !manifest.has_package {
            return Err(format!(
                "error: invalid ferra.toml at {}: manifest has no [package] section; a dependency must be a package",
                display_path(manifest_path)
            ));
        }
        let dir = std::fs::canonicalize(&manifest.dir).unwrap_or_else(|_| manifest.dir.clone());
        // Record the requirer edge (also for the root: no requirer).
        if let Some((req_name, req, as_written)) = &requirer {
            self.requirers
                .entry(dir.clone())
                .or_default()
                .push((req_name.clone(), req.clone()));
            self.as_written
                .entry(dir.clone())
                .or_insert_with(|| as_written.clone());
        } else {
            self.as_written.entry(dir.clone()).or_insert_with(|| ".".to_string());
        }
        // Already resolved: nothing more to do (requirements are
        // checked after the whole walk, §4.3).
        if self.visited.contains_key(&dir) {
            return Ok(());
        }
        // Cycle: this directory is on the DFS stack.
        if let Some(pos) = self.stack.iter().position(|(_, d)| *d == dir) {
            let mut chain: Vec<String> = self.stack[pos..]
                .iter()
                .map(|(n, _)| n.clone())
                .collect();
            chain.push(manifest.name.clone());
            return Err(format!(
                "error: circular package dependency: {}",
                chain.join(" -> ")
            ));
        }
        // Same name, different paths (§4.2 step 4).
        if let Some(prev_dir) = self.by_name.get(&manifest.name) {
            if *prev_dir != dir {
                let prev_written = self
                    .as_written
                    .get(prev_dir)
                    .cloned()
                    .unwrap_or_else(|| prev_dir.display().to_string());
                let this_written = requirer
                    .as_ref()
                    .map(|r| r.2.clone())
                    .unwrap_or_else(|| dir.display().to_string());
                return Err(format!(
                    "error: package '{}' is provided by two different paths: {} and {}; rename one of them",
                    manifest.name, prev_written, this_written
                ));
            }
        }
        // Normalized-name collision (§5.2).
        let normalized = crate::manifest::normalize_name(&manifest.name);
        if let Some(prev_name) = self.by_normalized.get(&normalized) {
            if *prev_name != manifest.name {
                return Err(format!(
                    "error: duplicate package name '{normalized}': packages '{prev_name}' and '{}' normalize to the same name; rename one of them",
                    manifest.name
                ));
            }
        }
        check_compiler_compat(&manifest, crate::VERSION)?;
        self.by_name.insert(manifest.name.clone(), dir.clone());
        self.by_normalized
            .insert(normalized.clone(), manifest.name.clone());
        self.stack.push((manifest.name.clone(), dir.clone()));
        let mut deps: Vec<(String, Option<VersionReq>)> = Vec::new();
        for dep in &manifest.dependencies {
            let dep_normalized = crate::manifest::normalize_name(&dep.name);
            deps.push((dep_normalized, dep.version.clone()));
            let dep_dir_raw = manifest.dir.join(&dep.path);
            if !dep_dir_raw.exists() {
                return Err(format!(
                    "error: cannot find dependency '{}' (looked for {}) declared in ferra.toml at {}:{}",
                    dep.name,
                    dep.path,
                    display_path(&manifest.path),
                    dep.line
                ));
            }
            let dep_manifest_path = dep_dir_raw.join("ferra.toml");
            if !dep_manifest_path.exists() {
                return Err(format!(
                    "error: dependency '{}' at {} has no ferra.toml; a dependency must be a package (see docs/design/V2.0.md §2.1)",
                    dep.name, dep.path
                ));
            }
            let dep_dir_canon = std::fs::canonicalize(&dep_dir_raw)
                .unwrap_or_else(|_| dep_dir_raw.clone());
            if dep_dir_canon == dir {
                return Err(format!(
                    "error: package '{}' depends on itself",
                    manifest.name
                ));
            }
            self.visit(
                &dep_manifest_path,
                Some((
                    manifest.name.clone(),
                    dep.version.clone(),
                    dep.path.clone(),
                )),
            )?;
        }
        self.stack.pop();
        let idx = self.packages.len();
        self.visited.insert(dir.clone(), idx);
        let requirers = self.requirers.get(&dir).cloned().unwrap_or_default();
        let source = format!(
            "path+{}",
            relative_path(&self.lockfile_dir, &dir)
        );
        self.packages.push(ResolvedPackage {
            name: manifest.name.clone(),
            normalized,
            version: manifest.version,
            dir,
            manifest,
            source,
            deps,
            requirers,
        });
        Ok(())
    }
}

/// Resolve the dependency graph rooted at `root_manifest_path`
/// (§4.2). `lockfile_dir` is the directory the lockfile lives in
/// (the root package's directory, or the workspace root); sources
/// are recorded relative to it.
pub fn resolve(
    root_manifest_path: &Path,
    lockfile_dir: &Path,
) -> Result<ResolvedGraph, String> {
    let lockfile_dir_canon =
        std::fs::canonicalize(lockfile_dir).unwrap_or_else(|_| lockfile_dir.to_path_buf());
    let mut walker = Walker {
        visited: HashMap::new(),
        by_name: HashMap::new(),
        by_normalized: HashMap::new(),
        as_written: HashMap::new(),
        stack: Vec::new(),
        requirers: HashMap::new(),
        packages: Vec::new(),
        lockfile_dir: lockfile_dir_canon,
    };
    walker.visit(root_manifest_path, None)?;
    // Fix up requirers (they were recorded by canonical dir, but
    // the push above looked them up by the manifest's raw dir).
    for pkg in &mut walker.packages {
        if let Some(reqs) = walker.requirers.get(&pkg.dir) {
            pkg.requirers = reqs.clone();
        }
    }
    let root = walker
        .packages
        .iter()
        .find(|p| {
            // The root is the package whose manifest was passed in.
            std::fs::canonicalize(root_manifest_path)
                .ok()
                .and_then(|c| c.parent().map(|d| d.to_path_buf()))
                == Some(p.dir.clone())
        })
        .map(|p| p.normalized.clone())
        .unwrap_or_else(|| walker.packages.last().map(|p| p.normalized.clone()).unwrap_or_default());
    let graph = ResolvedGraph {
        root,
        packages: walker.packages,
    };
    check_requirements(&graph)?;
    // v3.1.0: a freestanding package may not depend on a hosted
    // package (see docs/design/V3.1.md §1) — a hosted dependency would pull
    // in Linux syscalls / stdout / threads the kernel has not got.
    if let Some(root_pkg) = graph.packages.iter().find(|p| p.normalized == graph.root) {
        if root_pkg.manifest.freestanding {
            for pkg in &graph.packages {
                if pkg.normalized != graph.root && !pkg.manifest.freestanding {
                    return Err(format!(
                        "error: freestanding package '{}' cannot depend on hosted package '{}'; mark '{}' freestanding in its ferra.toml or drop the dependency (docs/design/V3.1.md §1)",
                        root_pkg.name, pkg.name, pkg.name
                    ));
                }
            }
        }
    }
    Ok(graph)
}

/// Post-walk requirement checks (§4.3): disjoint requirements are
/// the conflict error; otherwise a requirement the single available
/// version does not satisfy is the per-edge mismatch error.
fn check_requirements(graph: &ResolvedGraph) -> Result<(), String> {
    for pkg in &graph.packages {
        let reqs: Vec<&(String, Option<VersionReq>)> = pkg.requirers.iter().collect();
        // Conflict: any two requirements with no common version.
        for i in 0..reqs.len() {
            for j in (i + 1)..reqs.len() {
                if let (Some(r1), Some(r2)) = (&reqs[i].1, &reqs[j].1) {
                    if !r1.overlaps(r2) {
                        return Err(format!(
                            "error: version conflict for package '{}': '{}' requires {} {}, but '{}' requires {} {}\n  (no single version of '{}' can satisfy both requirements; v2.0 allows only one version of a package per build)",
                            pkg.name, reqs[i].0, pkg.name, r1.text, reqs[j].0, pkg.name, r2.text, pkg.name
                        ));
                    }
                }
            }
        }
        // Per-edge satisfaction, in requirer order.
        for (requirer, req) in &pkg.requirers {
            if let Some(req) = req {
                if !req.satisfies(&pkg.version) {
                    // The path as written by the requirer: look it up
                    // from the requirer's manifest.
                    let path_written = graph
                        .get(&crate::manifest::normalize_name(requirer))
                        .and_then(|rp| {
                            rp.manifest
                                .dependencies
                                .iter()
                                .find(|d| d.name == pkg.name)
                                .map(|d| d.path.clone())
                        })
                        .unwrap_or_else(|| pkg.dir.display().to_string());
                    return Err(format!(
                        "error: package '{requirer}' requires '{}' {}, but {} is version {}",
                        pkg.name, req.text, path_written, pkg.version
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Workspace member expansion (§2.6): each entry is a literal path
/// or a single-segment glob `*`. Returns the member package
/// directories (canonicalized), in manifest order. A member path
/// that is not a package is an error naming the path.
pub fn expand_workspace_members(
    workspace_dir: &Path,
    members: &[String],
) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for member in members {
        if member.contains("**") || member.contains('?') {
            return Err(format!(
                "error: unsupported workspace member pattern '{member}': only a single-segment '*' glob is supported in v2.0"
            ));
        }
        if let Some((base, _star)) = member.split_once("/*") {
            // Single-segment glob: `<base>/*` (the `*` must be the
            // last segment; anything after it is rejected above by
            // the `**`/`?` check only if it contains those — also
            // reject a trailing segment after `*`).
            if member.matches('*').count() != 1 || !member.ends_with("/*") {
                return Err(format!(
                    "error: unsupported workspace member pattern '{member}': only a single-segment '*' glob is supported in v2.0"
                ));
            }
            let base_dir = workspace_dir.join(base);
            let entries = std::fs::read_dir(&base_dir).map_err(|_| {
                format!(
                    "error: workspace member '{member}' does not exist (looked for {})",
                    base_dir.display()
                )
            })?;
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            dirs.sort();
            for dir in dirs {
                let manifest = dir.join("ferra.toml");
                if !manifest.exists() {
                    return Err(format!(
                        "error: workspace member '{}' is not a package (no ferra.toml in {})",
                        dir.display(),
                        dir.display()
                    ));
                }
                let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
                if seen.insert(canon.clone()) {
                    out.push(canon);
                }
            }
        } else {
            let dir = workspace_dir.join(member);
            if !dir.join("ferra.toml").exists() {
                return Err(format!(
                    "error: workspace member '{member}' is not a package (no ferra.toml in {})",
                    dir.display()
                ));
            }
            let canon = std::fs::canonicalize(&dir).unwrap_or(dir);
            if seen.insert(canon.clone()) {
                out.push(canon);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ferra-resolve-{}-{tag}", std::process::id()))
    }

    /// Write a package dir: `ferra.toml` + `src/lib.fer` (lib) or
    /// `src/main.fer` (bin). `deps` are `(name, path, version req)` triples.
    fn write_pkg(
        dir: &Path,
        name: &str,
        version: &str,
        lib: bool,
        deps: &[(&str, &str, Option<&str>)],
    ) {
        let _ = fs::create_dir_all(dir.join("src"));
        let mut toml = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n");
        if !deps.is_empty() {
            toml.push_str("\n[dependencies]\n");
            for (dname, dpath, dver) in deps {
                match dver {
                    Some(v) => toml.push_str(&format!(
                        "{dname} = {{ path = \"{dpath}\", version = \"{v}\" }}\n"
                    )),
                    None => toml.push_str(&format!("{dname} = {{ path = \"{dpath}\" }}\n")),
                }
            }
        }
        if lib {
            toml.push_str("\n[lib]\n");
            fs::write(dir.join("src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        } else {
            fs::write(dir.join("src/main.fer"), "fn main() {}\n").unwrap();
        }
        fs::write(dir.join("ferra.toml"), toml).unwrap();
    }

    fn resolve_root(root: &Path) -> Result<ResolvedGraph, String> {
        resolve(&root.join("ferra.toml"), root)
    }

    #[test]
    fn resolves_t1_graph() {
        let base = tmp("t1");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("text-utils"), "text-utils", "0.1.0", true, &[]);
        write_pkg(
            &base.join("app"),
            "app",
            "0.1.0",
            false,
            &[("text-utils", "../text-utils", Some("^0.1.0"))],
        );
        let g = resolve_root(&base.join("app")).unwrap();
        assert_eq!(g.packages.len(), 2);
        // Topological order: dependency first.
        assert_eq!(g.packages[0].normalized, "text_utils");
        assert_eq!(g.packages[1].normalized, "app");
        assert_eq!(g.packages[0].source, "path+../text-utils");
        assert_eq!(g.packages[1].source, "path+.");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_diamond_once() {
        let base = tmp("diamond");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("d"), "d", "0.1.0", true, &[]);
        write_pkg(&base.join("b"), "b", "0.1.0", true, &[("d", "../d", Some("^0.1.0"))]);
        write_pkg(&base.join("c"), "c", "0.1.0", true, &[("d", "../d", None)]);
        write_pkg(
            &base.join("a"),
            "a",
            "0.1.0",
            false,
            &[("b", "../b", None), ("c", "../c", None)],
        );
        let g = resolve_root(&base.join("a")).unwrap();
        assert_eq!(g.packages.iter().filter(|p| p.normalized == "d").count(), 1);
        assert_eq!(g.packages.len(), 4);
        // d before b and c, both before a.
        let pos = |n: &str| g.packages.iter().position(|p| p.normalized == n).unwrap();
        assert!(pos("d") < pos("b") && pos("d") < pos("c"));
        assert!(pos("b") < pos("a") && pos("c") < pos("a"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn version_mismatch_error() {
        let base = tmp("mismatch");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("text-utils"), "text-utils", "0.1.0", true, &[]);
        write_pkg(
            &base.join("app"),
            "app",
            "0.1.0",
            false,
            &[("text-utils", "../text-utils", Some("^0.2.0"))],
        );
        let err = resolve_root(&base.join("app")).unwrap_err();
        assert_eq!(
            err,
            "error: package 'app' requires 'text-utils' ^0.2.0, but ../text-utils is version 0.1.0"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn version_conflict_error() {
        let base = tmp("conflict");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("d"), "d", "0.1.0", true, &[]);
        write_pkg(&base.join("b"), "b", "0.1.0", true, &[("d", "../d", Some("^0.1.0"))]);
        write_pkg(&base.join("c"), "c", "0.1.0", true, &[("d", "../d", Some("^0.2.0"))]);
        write_pkg(
            &base.join("a"),
            "a",
            "0.1.0",
            false,
            &[("b", "../b", None), ("c", "../c", None)],
        );
        let err = resolve_root(&base.join("a")).unwrap_err();
        assert!(
            err.contains("error: version conflict for package 'd': 'b' requires d ^0.1.0, but 'c' requires d ^0.2.0"),
            "{err}"
        );
        assert!(err.contains("no single version of 'd' can satisfy both requirements"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn cycle_error() {
        let base = tmp("cycle");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("a"), "a", "0.1.0", false, &[("b", "../b", None)]);
        write_pkg(&base.join("b"), "b", "0.1.0", true, &[("a", "../a", None)]);
        let err = resolve_root(&base.join("a")).unwrap_err();
        assert_eq!(err, "error: circular package dependency: a -> b -> a");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn same_name_different_paths_error() {
        let base = tmp("samename");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("d1"), "d", "0.1.0", true, &[]);
        write_pkg(&base.join("d2"), "d", "0.1.0", true, &[]);
        write_pkg(
            &base.join("a"),
            "a",
            "0.1.0",
            false,
            &[("d", "../d1", None)],
        );
        // b also depends on d, via a different directory.
        write_pkg(&base.join("b"), "b", "0.1.0", true, &[("d", "../d2", None)]);
        // a -> b as well, so both d's enter one graph.
        let app_toml = "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\nd = { path = \"../d1\" }\nb = { path = \"../b\" }\n";
        fs::write(base.join("a/ferra.toml"), app_toml).unwrap();
        let err = resolve_root(&base.join("a")).unwrap_err();
        assert!(
            err.contains("error: package 'd' is provided by two different paths:"),
            "{err}"
        );
        assert!(err.contains("../d1") && err.contains("../d2"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn normalized_duplicate_error() {
        let base = tmp("normdup");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("tu1"), "text-utils", "0.1.0", true, &[]);
        write_pkg(&base.join("tu2"), "text_utils", "0.1.0", true, &[]);
        write_pkg(&base.join("b"), "b", "0.1.0", true, &[("text-utils", "../tu1", None)]);
        let app_toml = "[package]\nname = \"a\"\nversion = \"0.1.0\"\n\n[dependencies]\ntext-utils = { path = \"../tu1\" }\ntext_utils = { path = \"../tu2\" }\n";
        write_pkg(&base.join("a"), "a", "0.1.0", false, &[]);
        fs::write(base.join("a/ferra.toml"), app_toml).unwrap();
        let err = resolve_root(&base.join("a")).unwrap_err();
        assert!(
            err.contains("error: duplicate package name 'text_utils'"),
            "{err}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_path_and_manifest_errors() {
        let base = tmp("missing");
        let _ = fs::remove_dir_all(&base);
        write_pkg(
            &base.join("app"),
            "app",
            "0.1.0",
            false,
            &[("ghost", "../ghost", None)],
        );
        let err = resolve_root(&base.join("app")).unwrap_err();
        assert!(
            err.contains("error: cannot find dependency 'ghost' (looked for ../ghost)"),
            "{err}"
        );
        // Bare directory of .fer files, no manifest.
        let bare = base.join("bare");
        let _ = fs::create_dir_all(&bare);
        fs::write(bare.join("lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        write_pkg(
            &base.join("app2"),
            "app2",
            "0.1.0",
            false,
            &[("bare", "../bare", None)],
        );
        let err = resolve_root(&base.join("app2")).unwrap_err();
        assert_eq!(
            err,
            "error: dependency 'bare' at ../bare has no ferra.toml; a dependency must be a package (see docs/design/V2.0.md §2.1)"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn self_dependency_error() {
        let base = tmp("selfdep");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("app"), "app", "0.1.0", false, &[("app", ".", None)]);
        let err = resolve_root(&base.join("app")).unwrap_err();
        assert_eq!(err, "error: package 'app' depends on itself");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn same_package_two_spellings_loads_once() {
        let base = tmp("spellings");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("d"), "d", "0.1.0", true, &[]);
        write_pkg(&base.join("b"), "b", "0.1.0", true, &[("d", "../d", None)]);
        write_pkg(&base.join("c"), "c", "0.1.0", true, &[("d", "./../d", None)]);
        write_pkg(
            &base.join("a"),
            "a",
            "0.1.0",
            false,
            &[("b", "../b", None), ("c", "../c", None)],
        );
        let g = resolve_root(&base.join("a")).unwrap();
        assert_eq!(g.packages.iter().filter(|p| p.normalized == "d").count(), 1);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn compiler_too_old_error() {
        let base = tmp("oldcomp");
        let _ = fs::remove_dir_all(&base);
        let _ = fs::create_dir_all(base.join("lib/src"));
        fs::write(
            base.join("lib/ferra.toml"),
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\nferra = \"99.0\"\n[lib]\n",
        )
        .unwrap();
        fs::write(base.join("lib/src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        write_pkg(
            &base.join("app"),
            "app",
            "0.1.0",
            false,
            &[("lib", "../lib", None)],
        );
        let err = resolve_root(&base.join("app")).unwrap_err();
        assert!(err.contains("requires ferra >="), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn workspace_glob_expansion() {
        let base = tmp("wsglob");
        let _ = fs::remove_dir_all(&base);
        write_pkg(&base.join("crates/a"), "a", "0.1.0", true, &[]);
        write_pkg(&base.join("crates/b"), "b", "0.1.0", true, &[]);
        write_pkg(&base.join("tools/wc"), "wc", "0.1.0", false, &[]);
        let members = expand_workspace_members(
            &base,
            &["crates/*".to_string(), "tools/wc".to_string()],
        )
        .unwrap();
        assert_eq!(members.len(), 3);
        let _ = fs::remove_dir_all(&base);
    }
}
