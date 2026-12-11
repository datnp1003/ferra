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
use crate::registry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Options for resolution (v3.4 — docs/design/V3.4.md §8):
/// where the per-user cache/registry live, whether the network
/// (registry reads outside the cache, `git` runs) is forbidden,
/// and a `--registry` override for registry dependencies.
#[derive(Debug, Clone)]
pub struct ResolveOpts {
    pub ferra_home: PathBuf,
    pub offline: bool,
    pub registry_override: Option<String>,
}

impl Default for ResolveOpts {
    fn default() -> Self {
        ResolveOpts {
            ferra_home: registry::ferra_home(),
            offline: false,
            registry_override: None,
        }
    }
}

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
    /// Lockfile `source` value, e.g. `path+../text-utils`,
    /// `registry+shout@0.2.0`, `git+https://…@v0.3.0`.
    pub source: String,
    /// v3.4: the §4 checksum of the resolved tree, for registry
    /// and git dependencies (`None` for path dependencies).
    pub checksum: Option<String>,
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
    /// v3.4 resolution options (cache home, offline, registry).
    opts: ResolveOpts,
    /// v3.4: the (source, checksum) for the package about to be
    /// visited, set by the caller just before the recursive
    /// `visit` for a registry/git dependency and consumed
    /// (`take()`) at the top of that `visit`. The root package
    /// has none (its source is `path+.`).
    next_source: Option<(String, Option<String>)>,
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
        // v3.4: consume the (source, checksum) set by the caller
        // for a registry/git dependency (take it first, so an
        // already-visited package cannot leave a stale slot for
        // its sibling).
        let next_source = self.next_source.take();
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
            // v3.4 (docs/design/V3.4.md §3.1, §8): resolve the
            // dependency's directory by source kind, then visit
            // its manifest. Registry/git deps resolve through the
            // cache; the lockfile source + checksum travel in
            // `next_source` for the recursive visit.
            let (dep_manifest_path, as_written) = if dep.is_path() {
                let dep_path = dep.path.clone().unwrap_or_default();
                let dep_dir_raw = manifest.dir.join(&dep_path);
                if !dep_dir_raw.exists() {
                    return Err(format!(
                        "error: cannot find dependency '{}' (looked for {}) declared in ferra.toml at {}:{}",
                        dep.name,
                        dep_path,
                        display_path(&manifest.path),
                        dep.line
                    ));
                }
                let dep_manifest_path = dep_dir_raw.join("ferra.toml");
                if !dep_manifest_path.exists() {
                    return Err(format!(
                        "error: dependency '{}' at {} has no ferra.toml; a dependency must be a package (see docs/design/V2.0.md §2.1)",
                        dep.name, dep_path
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
                (dep_manifest_path, dep_path)
            } else if dep.is_registry() {
                let (path, written) = self.resolve_registry_dep(dep, &manifest)?;
                (path, written)
            } else if dep.is_git() {
                let (path, written) = self.resolve_git_dep(dep, &manifest)?;
                (path, written)
            } else {
                return Err(format!(
                    "error: dependency '{}' has no source; give it a 'path', a 'version' (registry), or a 'git' URL",
                    dep.name
                ));
            };
            self.visit(
                &dep_manifest_path,
                Some((
                    manifest.name.clone(),
                    dep.version.clone(),
                    as_written,
                )),
            )?;
        }
        self.stack.pop();
        let idx = self.packages.len();
        self.visited.insert(dir.clone(), idx);
        let requirers = self.requirers.get(&dir).cloned().unwrap_or_default();
        // v3.4: a registry/git dependency keeps the source +
        // checksum its resolver recorded; path deps (and the
        // root) use the `path+…` source as before.
        let (source, checksum) = match next_source {
            Some((s, c)) => (s, c),
            None => (
                format!("path+{}", relative_path(&self.lockfile_dir, &dir)),
                None,
            ),
        };
        self.packages.push(ResolvedPackage {
            name: manifest.name.clone(),
            normalized,
            version: manifest.version,
            dir,
            manifest,
            source,
            checksum,
            deps,
            requirers,
        });
        Ok(())
    }

    /// Resolve a registry dependency (§2, §8): pick the highest
    /// version in the registry index satisfying the requirement,
    /// fetch it into the cache, and return its manifest path plus
    /// the lockfile source (`registry+<name>@<version>`). The
    /// checksum travels in `next_source` for the recursive visit.
    fn resolve_registry_dep(
        &mut self,
        dep: &crate::manifest::Dependency,
        requirer: &Manifest,
    ) -> Result<(PathBuf, String), String> {
        let registry = match &dep.registry {
            Some(spec) => registry::registry_dir(spec)?,
            None => match &self.opts.registry_override {
                Some(spec) => registry::registry_dir(spec)?,
                None => registry::default_registry(&self.opts.ferra_home),
            },
        };
        let entries = registry::read_index(&registry, &dep.name)?;
        let Some(entry) = registry::pick_version(&entries, dep.version.as_ref()) else {
            let req = dep
                .version
                .as_ref()
                .map(|r| r.text.clone())
                .unwrap_or_else(|| "any".to_string());
            return Err(format!(
                "error: package '{}' {} not found in registry '{}' (declared in ferra.toml at {}:{})",
                dep.name,
                req,
                registry.display(),
                display_path(&requirer.path),
                dep.line
            ));
        };
        let cached = registry::fetch_registry_package(
            &registry,
            entry,
            &dep.name,
            &self.opts.ferra_home,
            self.opts.offline,
        )?;
        let source = format!("registry+{}@{}", dep.name, entry.version);
        self.next_source = Some((source.clone(), Some(entry.checksum.clone())));
        Ok((cached.join("ferra.toml"), source))
    }

    /// Resolve a git dependency (§8.3): ensure the checkout
    /// exists in the cache (clone it when needed, unless
    /// `--offline`), and return its manifest path plus the
    /// lockfile source (`git+<url>@<ref>`). The checkout's
    /// checksum travels in `next_source` for the recursive visit.
    /// A git package's own `ferra.toml` must name the package
    /// the dependency declares.
    fn resolve_git_dep(
        &mut self,
        dep: &crate::manifest::Dependency,
        requirer: &Manifest,
    ) -> Result<(PathBuf, String), String> {
        let url = dep.git.clone().unwrap_or_default();
        let (git_ref, is_pinned) = dep.git_ref();
        let cached = registry::ensure_git_checkout(
            &url,
            &git_ref,
            is_pinned,
            &self.opts.ferra_home,
            self.opts.offline,
        )?;
        let manifest_path = cached.join("ferra.toml");
        let checked = parse_manifest_file(&manifest_path).map_err(|e| {
            format!("error: git dependency '{url}@{git_ref}': {e}")
        })?;
        if checked.name != dep.name {
            return Err(format!(
                "error: git dependency '{}' at '{url}@{git_ref}' is a package named '{}', not '{}'",
                dep.name, checked.name, dep.name
            ));
        }
        let _ = requirer;
        let source = format!("git+{url}@{git_ref}");
        let checksum = registry::package_checksum(&cached).ok();
        self.next_source = Some((source.clone(), checksum));
        Ok((manifest_path, source))
    }
}

/// Resolve the dependency graph rooted at `root_manifest_path`
/// (§4.2). `lockfile_dir` is the directory the lockfile lives in
/// (the root package's directory, or the workspace root); sources
/// are recorded relative to it. Uses the default options (the
/// user's ferra home, online, no registry override).
pub fn resolve(
    root_manifest_path: &Path,
    lockfile_dir: &Path,
) -> Result<ResolvedGraph, String> {
    resolve_with_opts(root_manifest_path, lockfile_dir, ResolveOpts::default())
}

/// Like `resolve`, with explicit v3.4 options (§8).
pub fn resolve_with_opts(
    root_manifest_path: &Path,
    lockfile_dir: &Path,
    opts: ResolveOpts,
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
        opts,
        next_source: None,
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
                    let requirer_dep = graph
                        .get(&crate::manifest::normalize_name(requirer))
                        .and_then(|rp| {
                            rp.manifest
                                .dependencies
                                .iter()
                                .find(|d| d.name == pkg.name)
                        });
                    // v3.4: a git dep names the checkout, not a path.
                    if let Some(d) = requirer_dep {
                        if d.is_git() {
                            let (git_ref, _) = d.git_ref();
                            return Err(format!(
                                "error: package '{requirer}' requires '{}' {}, but the git checkout at {} is version {}",
                                pkg.name, req.text, git_ref, pkg.version
                            ));
                        }
                    }
                    let path_written = requirer_dep
                        .and_then(|d| d.path.clone())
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

    /// v3.4: resolve a registry dependency from a local registry.
    /// The registry is published into with the registry module,
    /// then the app resolves `^0.1.0` to the highest matching
    /// version and records the `registry+…` source + checksum.
    #[test]
    fn resolves_registry_dep() {
        use crate::registry as reg;
        let base = tmp("regdep");
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        let registry_dir = base.join("registry");
        // Publish shout 0.1.0 and 0.1.5.
        for (ver, body) in [("0.1.0", "pub fn shout() -> i32 { 1 }\n"), ("0.1.5", "pub fn shout() -> i32 { 2 }\n")] {
            write_pkg(&base.join("shout"), "shout", ver, true, &[]);
            fs::write(base.join("shout/src/lib.fer"), body).unwrap();
            let m = parse_manifest_file(&base.join("shout/ferra.toml")).unwrap();
            reg::publish_package(&m, &base.join("shout"), &registry_dir, false).unwrap();
        }
        // App depends on shout ^0.1.0 from the registry.
        let _ = fs::create_dir_all(base.join("app/src"));
        fs::write(
            base.join("app/ferra.toml"),
            format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nshout = {{ version = \"^0.1.0\", registry = \"{}\" }}\n",
                registry_dir.display()
            ),
        )
        .unwrap();
        fs::write(base.join("app/src/main.fer"), "fn main() {}\n").unwrap();
        let opts = ResolveOpts {
            ferra_home: home.clone(),
            offline: false,
            registry_override: None,
        };
        let g = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert_eq!(g.packages.len(), 2);
        let shout = g.get("shout").unwrap();
        assert_eq!(shout.version, Version::new(0, 1, 5));
        assert_eq!(shout.source, "registry+shout@0.1.5");
        assert!(shout.checksum.is_some());
        // The cache now holds the package; offline resolves too.
        let opts_off = ResolveOpts {
            ferra_home: home.clone(),
            offline: true,
            registry_override: None,
        };
        let g2 = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts_off).unwrap();
        assert_eq!(g2.get("shout").unwrap().version, Version::new(0, 1, 5));
        // An unsatisfiable requirement is a clear error.
        fs::write(
            base.join("app/ferra.toml"),
            format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nshout = {{ version = \"^0.3.0\", registry = \"{}\" }}\n",
                registry_dir.display()
            ),
        )
        .unwrap();
        let opts = ResolveOpts {
            ferra_home: home,
            offline: false,
            registry_override: None,
        };
        let err = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap_err();
        assert!(err.contains("not found in registry"), "{err}");
        assert!(err.contains("^0.3.0"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    /// v3.4: resolve a git dependency from a local git repo, by
    /// tag and by rev; the lockfile source is `git+<url>@<ref>`.
    #[test]
    fn resolves_git_dep() {
        use std::process::Command;
        if !crate::registry::git_available() {
            return; // `git` not installed on this host.
        }
        let base = tmp("gitdep");
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        // A local git repo with a tagged version.
        let repo = base.join("repo");
        write_pkg(&repo, "net-extra", "0.3.0", true, &[]);
        fs::write(repo.join("src/lib.fer"), "pub fn extra() -> i32 { 3 }\n").unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git").args(args).current_dir(&repo).output().unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        run(&["init", "-q"]);
        run(&["config", "user.email", "t@t"]);
        run(&["config", "user.name", "t"]);
        run(&["add", "."]);
        run(&["commit", "-qm", "v0.3.0"]);
        run(&["tag", "v0.3.0"]);
        let rev = {
            let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&repo).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // App depends on the repo by tag.
        let _ = fs::create_dir_all(base.join("app/src"));
        fs::write(
            base.join("app/ferra.toml"),
            format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nnet-extra = {{ git = \"{}\", tag = \"v0.3.0\" }}\n",
                repo.display()
            ),
        )
        .unwrap();
        fs::write(base.join("app/src/main.fer"), "fn main() {}\n").unwrap();
        let opts = ResolveOpts {
            ferra_home: home.clone(),
            offline: false,
            registry_override: None,
        };
        let g = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        let pkg = g.get("net_extra").unwrap();
        assert_eq!(pkg.version, Version::new(0, 3, 0));
        assert_eq!(pkg.source, format!("git+{}@v0.3.0", repo.display()));
        assert!(pkg.checksum.is_some());
        // Offline resolves from the populated cache.
        let opts_off = ResolveOpts {
            ferra_home: home.clone(),
            offline: true,
            registry_override: None,
        };
        let g2 = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts_off).unwrap();
        assert_eq!(g2.get("net_extra").unwrap().version, Version::new(0, 3, 0));
        // The same checkout by rev (a different cache key).
        fs::write(
            base.join("app/ferra.toml"),
            format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nnet-extra = {{ git = \"{}\", rev = \"{rev}\" }}\n",
                repo.display()
            ),
        )
        .unwrap();
        let opts = ResolveOpts {
            ferra_home: home,
            offline: false,
            registry_override: None,
        };
        let g3 = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert_eq!(g3.get("net_extra").unwrap().version, Version::new(0, 3, 0));
        let _ = fs::remove_dir_all(&base);
    }
}
