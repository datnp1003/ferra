// Ferra dependency resolution — v2.0 package manager (docs/design/V2.0.md §4),
// extended in v3.4 (registry/git sources) and v4.3.1 ([features],
// optional dependencies, feature unification — docs/design/V4.3.1.md §6).
//
// There is exactly one candidate version per package, so resolution
// is not a search: it is a fixpoint over the included graph
// (enabling a feature can include an optional dependency, whose
// features can include more packages), recording every included
// edge and requirer, then checking version requirements (conflict
// first, then per-edge satisfaction) so the §4.3 conflict error
// wins over the per-edge mismatch error when two requirers
// disagree. Disabled optional dependencies are never discovered.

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
    /// v4.3.1: features requested on the root package from the
    /// command line (`--features`, docs/design/V4.3.1.md §7).
    pub root_features: Vec<String>,
    /// v4.3.1: `--no-default-features` for the root package.
    pub no_default_features: bool,
    /// v4.3.1: `--all-features` for the root package.
    pub all_features: bool,
}

impl Default for ResolveOpts {
    fn default() -> Self {
        ResolveOpts {
            ferra_home: registry::ferra_home(),
            offline: false,
            registry_override: None,
            root_features: Vec::new(),
            no_default_features: false,
            all_features: false,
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
    /// Direct dependencies, in manifest order, included edges
    /// only: (normalized dep name, requirement as written).
    pub deps: Vec<(String, Option<VersionReq>)>,
    /// Who requires this package: (requirer original name, requirement).
    /// Included edges only (v4.3.1).
    pub requirers: Vec<(String, Option<VersionReq>)>,
    /// v4.3.1: the unified enabled feature set, sorted
    /// (docs/design/V4.3.1.md §6). Recorded in `ferra.lock` and
    /// mixed into the incremental fingerprint.
    pub enabled_features: Vec<String>,
    /// v4.3.1: normalized names of this package's optional
    /// dependencies that are not enabled, sorted (§3.3).
    pub disabled_deps: Vec<String>,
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

// ---------- v4.3.1: feature-aware resolution ----------
//
// Resolution is a fixpoint (docs/design/V4.3.1.md §6): enabling a
// feature can include an optional dependency, whose own features
// can include more packages. A package state accumulates requested
// features and default-feature enablements from every included
// edge (unification: one enabled set per package, the union of all
// requests); the loop runs until no package, request, or
// enablement is new. Optional dependencies that are never enabled
// are never discovered — their manifests are not even read (§3.3).

struct PkgState {
    manifest: Manifest,
    dir: PathBuf,
    source: String,
    checksum: Option<String>,
    /// Path/source as written by the first requirer (for errors).
    as_written: String,
    requirers: Vec<(String, Option<VersionReq>)>,
    /// Features requested by included edges / feature entries /
    /// the command line (root only).
    requested: std::collections::BTreeSet<String>,
    /// Some included edge (or the command line) enables `default`.
    default_on: bool,
    /// The closed enabled set from the last fixpoint round.
    enabled: std::collections::BTreeSet<String>,
    /// Normalized names of included direct dependencies.
    included_deps: std::collections::BTreeSet<String>,
}

struct Resolver {
    states: Vec<PkgState>,
    /// Normalized name -> state index.
    by_normalized: HashMap<String, usize>,
    /// Original name -> state index (same-name check).
    by_name: HashMap<String, usize>,
    /// Canonical dir -> state index.
    by_dir: HashMap<PathBuf, usize>,
    /// (owner state, dependency name as written) -> target state,
    /// so an included edge is discovered (fetched/read) only once.
    discovered: HashMap<(usize, String), usize>,
    lockfile_dir: PathBuf,
    opts: ResolveOpts,
}

impl Resolver {
    /// Register a package manifest as a state (or return the
    /// existing state for the same directory), applying the
    /// same-name / normalized-name / compiler-compat checks.
    fn add_package(
        &mut self,
        manifest: Manifest,
        source: Option<(String, Option<String>)>,
        as_written: String,
    ) -> Result<usize, String> {
        let dir = std::fs::canonicalize(&manifest.dir).unwrap_or_else(|_| manifest.dir.clone());
        if let Some(&idx) = self.by_dir.get(&dir) {
            return Ok(idx);
        }
        if let Some(&prev) = self.by_name.get(&manifest.name) {
            let prev_written = self.states[prev].as_written.clone();
            return Err(format!(
                "error: package '{}' is provided by two different paths: {} and {}; rename one of them",
                manifest.name, prev_written, as_written
            ));
        }
        let normalized = crate::manifest::normalize_name(&manifest.name);
        if let Some(&prev) = self.by_normalized.get(&normalized) {
            let prev_name = self.states[prev].manifest.name.clone();
            if prev_name != manifest.name {
                return Err(format!(
                    "error: duplicate package name '{normalized}': packages '{prev_name}' and '{}' normalize to the same name; rename one of them",
                    manifest.name
                ));
            }
        }
        check_compiler_compat(&manifest, crate::VERSION)?;
        let (source, checksum) = match source {
            Some((s, c)) => (s, c),
            None => (
                format!("path+{}", relative_path(&self.lockfile_dir, &dir)),
                None,
            ),
        };
        let idx = self.states.len();
        self.by_name.insert(manifest.name.clone(), idx);
        self.by_normalized.insert(normalized, idx);
        self.by_dir.insert(dir.clone(), idx);
        self.states.push(PkgState {
            manifest,
            dir,
            source,
            checksum,
            as_written,
            requirers: Vec::new(),
            requested: std::collections::BTreeSet::new(),
            default_on: false,
            enabled: std::collections::BTreeSet::new(),
            included_deps: std::collections::BTreeSet::new(),
        });
        Ok(idx)
    }

    /// Discover the target of an included dependency edge: resolve
    /// its source (path / registry / git), read its manifest, and
    /// register it. Cached per (owner, dependency name).
    fn discover(
        &mut self,
        owner: usize,
        dep: &crate::manifest::Dependency,
    ) -> Result<usize, String> {
        if let Some(&idx) = self.discovered.get(&(owner, dep.name.clone())) {
            return Ok(idx);
        }
        let owner_manifest = self.states[owner].manifest.clone();
        let owner_dir = self.states[owner].dir.clone();
        let (manifest_path, as_written, source) = if dep.is_path() {
            let dep_path = dep.path.clone().unwrap_or_default();
            let dep_dir_raw = owner_manifest.dir.join(&dep_path);
            if !dep_dir_raw.exists() {
                return Err(format!(
                    "error: cannot find dependency '{}' (looked for {}) declared in ferra.toml at {}:{}",
                    dep.name,
                    dep_path,
                    display_path(&owner_manifest.path),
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
            let dep_dir_canon =
                std::fs::canonicalize(&dep_dir_raw).unwrap_or_else(|_| dep_dir_raw.clone());
            if dep_dir_canon == owner_dir {
                return Err(format!(
                    "error: package '{}' depends on itself",
                    owner_manifest.name
                ));
            }
            (dep_manifest_path, dep_path, None)
        } else if dep.is_registry() {
            let (path, written, source, checksum) =
                resolve_registry_dep(&self.opts, dep, &owner_manifest)?;
            (path, written, Some((source, Some(checksum))))
        } else if dep.is_git() {
            let (path, written, source, checksum) =
                resolve_git_dep(&self.opts, dep, &owner_manifest)?;
            (path, written, Some((source, checksum)))
        } else {
            return Err(format!(
                "error: dependency '{}' has no source; give it a 'path', a 'version' (registry), or a 'git' URL",
                dep.name
            ));
        };
        let manifest = parse_manifest_file(&manifest_path)?;
        if !manifest.has_package {
            return Err(format!(
                "error: invalid ferra.toml at {}: manifest has no [package] section; a dependency must be a package",
                display_path(&manifest_path)
            ));
        }
        if manifest.name != dep.name {
            return Err(format!(
                "error: dependency '{}' at {} is a package named '{}', not '{}'",
                dep.name, as_written, manifest.name, dep.name
            ));
        }
        let idx = self.add_package(manifest, source, as_written)?;
        self.discovered.insert((owner, dep.name.clone()), idx);
        // Record the requirer edge once.
        let requirer = (owner_manifest.name.clone(), dep.version.clone());
        if !self.states[idx].requirers.contains(&requirer) {
            self.states[idx].requirers.push(requirer);
        }
        Ok(idx)
    }

    /// Request feature `feature` on package `idx`, validating it
    /// against the package's declared features. `context` names
    /// the requester for the error message.
    fn request_feature(
        &mut self,
        idx: usize,
        feature: &str,
        context: &str,
    ) -> Result<bool, String> {
        if !self.states[idx].manifest.declares_feature(feature) {
            let m = &self.states[idx].manifest;
            return Err(format!(
                "error: {context} requests feature '{feature}' of package '{}', but '{}' does not declare it; declared features are: {}",
                m.name,
                m.name,
                m.declared_features().join(", ")
            ));
        }
        Ok(self.states[idx].requested.insert(feature.to_string()))
    }

    /// Run the §6 fixpoint from the root state.
    fn fixpoint(&mut self) -> Result<(), String> {
        loop {
            let mut changed = false;
            let mut owner = 0;
            while owner < self.states.len() {
                // Close this package's enabled set under its
                // [features] definitions, collecting the optional
                // dependencies its enabled features turn on and the
                // cross-package feature requests they make.
                let manifest = self.states[owner].manifest.clone();
                let mut enabled: std::collections::BTreeSet<String> =
                    self.states[owner].requested.clone();
                if self.states[owner].default_on {
                    enabled.insert("default".to_string());
                }
                let mut work: Vec<String> = enabled.iter().cloned().collect();
                let mut include_deps: std::collections::BTreeSet<String> =
                    std::collections::BTreeSet::new();
                // (dependency name, feature, weak, via feature)
                let mut dep_requests: Vec<(String, String, bool, String)> = Vec::new();
                while let Some(feature) = work.pop() {
                    for entry in manifest.feature_enables(&feature) {
                        if let Some(dep_name) = entry.strip_prefix("dep:") {
                            include_deps.insert(dep_name.to_string());
                        } else if entry.contains('/') {
                            let (dep_part, feat) = entry.split_once('/').unwrap();
                            let (dep_name, weak) = match dep_part.strip_suffix('?') {
                                Some(d) => (d, true),
                                None => (dep_part, false),
                            };
                            if !weak {
                                include_deps.insert(dep_name.to_string());
                            }
                            dep_requests.push((
                                dep_name.to_string(),
                                feat.to_string(),
                                weak,
                                feature.clone(),
                            ));
                        } else if enabled.insert(entry.clone()) {
                            work.push(entry.clone());
                        }
                    }
                }
                if enabled != self.states[owner].enabled {
                    self.states[owner].enabled = enabled;
                    changed = true;
                }
                // Included edges: non-optional always; optional
                // only when an enabled feature turned it on (§3).
                for dep in &manifest.dependencies {
                    let included = !dep.optional || include_deps.contains(&dep.name);
                    if !included {
                        continue;
                    }
                    let target = self.discover(owner, dep)?;
                    let dep_norm = crate::manifest::normalize_name(&dep.name);
                    if self.states[owner].included_deps.insert(dep_norm) {
                        changed = true;
                    }
                    // Per-edge feature requests (§4).
                    for f in &dep.features {
                        let context = format!(
                            "package '{}' (ferra.toml at {}:{})",
                            manifest.name,
                            display_path(&manifest.path),
                            dep.line
                        );
                        if self.request_feature(target, f, &context)? {
                            changed = true;
                        }
                    }
                    if dep.default_features && !self.states[target].default_on {
                        self.states[target].default_on = true;
                        changed = true;
                    }
                }
                // Cross-package requests from enabled features.
                for (dep_name, feat, weak, via) in &dep_requests {
                    let dep_norm = crate::manifest::normalize_name(dep_name);
                    if *weak && !self.states[owner].included_deps.contains(&dep_norm) {
                        continue; // weak: only if included some other way
                    }
                    let dep_entry = manifest
                        .dependencies
                        .iter()
                        .find(|d| &d.name == dep_name)
                        .cloned();
                    let Some(dep_entry) = dep_entry else {
                        continue; // manifest validation already rejected this
                    };
                    let target = self.discover(owner, &dep_entry)?;
                    let context = format!(
                        "feature '{via}' of package '{}' (ferra.toml at {}:{})",
                        manifest.name,
                        display_path(&manifest.path),
                        manifest
                            .features
                            .iter()
                            .find(|f| &f.name == via)
                            .map(|f| f.line)
                            .unwrap_or(dep_entry.line)
                    );
                    if self.request_feature(target, feat, &context)? {
                        changed = true;
                    }
                }
                owner += 1;
            }
            if !changed {
                return Ok(());
            }
        }
    }

    /// Topological order (dependencies before dependents) over
    /// included edges, with the circular-dependency error.
    fn topo_order(&self, root: usize) -> Result<Vec<usize>, String> {
        fn visit(
            resolver: &Resolver,
            idx: usize,
            stack: &mut Vec<usize>,
            done: &mut HashSet<usize>,
            out: &mut Vec<usize>,
        ) -> Result<(), String> {
            if done.contains(&idx) {
                return Ok(());
            }
            if let Some(pos) = stack.iter().position(|&i| i == idx) {
                let mut chain: Vec<String> = stack[pos..]
                    .iter()
                    .map(|&i| resolver.states[i].manifest.name.clone())
                    .collect();
                chain.push(resolver.states[idx].manifest.name.clone());
                return Err(format!(
                    "error: circular package dependency: {}",
                    chain.join(" -> ")
                ));
            }
            stack.push(idx);
            // Included deps in manifest order.
            let deps: Vec<String> = resolver.states[idx]
                .manifest
                .dependencies
                .iter()
                .map(|d| crate::manifest::normalize_name(&d.name))
                .filter(|n| resolver.states[idx].included_deps.contains(n))
                .collect();
            for dep_norm in deps {
                if let Some(&target) = resolver.by_normalized.get(&dep_norm) {
                    visit(resolver, target, stack, done, out)?;
                }
            }
            stack.pop();
            done.insert(idx);
            out.push(idx);
            Ok(())
        }
        let mut out = Vec::new();
        let mut done = HashSet::new();
        let mut stack = Vec::new();
        visit(self, root, &mut stack, &mut done, &mut out)?;
        Ok(out)
    }
}

/// Resolve a registry dependency (§2, §8 of V3.4): pick the highest
/// version in the registry index satisfying the requirement, fetch
/// it into the cache, and return its manifest path, the written
/// source, and the checksum.
fn resolve_registry_dep(
    opts: &ResolveOpts,
    dep: &crate::manifest::Dependency,
    requirer: &Manifest,
) -> Result<(PathBuf, String, String, String), String> {
    let registry = match &dep.registry {
        Some(spec) => registry::registry_dir(spec)?,
        None => match &opts.registry_override {
            Some(spec) => registry::registry_dir(spec)?,
            None => registry::default_registry(&opts.ferra_home),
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
        &opts.ferra_home,
        opts.offline,
    )?;
    let source = format!("registry+{}@{}", dep.name, entry.version);
    Ok((
        cached.join("ferra.toml"),
        source.clone(),
        source,
        entry.checksum.clone(),
    ))
}

/// Resolve a git dependency (§8.3 of V3.4): ensure the checkout
/// exists in the cache (clone it when needed, unless `--offline`),
/// and return its manifest path, written source, and checksum. A
/// git package's own `ferra.toml` must name the declared package.
fn resolve_git_dep(
    opts: &ResolveOpts,
    dep: &crate::manifest::Dependency,
    requirer: &Manifest,
) -> Result<(PathBuf, String, String, Option<String>), String> {
    let url = dep.git.clone().unwrap_or_default();
    let (git_ref, is_pinned) = dep.git_ref();
    let cached = registry::ensure_git_checkout(
        &url,
        &git_ref,
        is_pinned,
        &opts.ferra_home,
        opts.offline,
    )?;
    let manifest_path = cached.join("ferra.toml");
    let checked = parse_manifest_file(&manifest_path)
        .map_err(|e| format!("error: git dependency '{url}@{git_ref}': {e}"))?;
    if checked.name != dep.name {
        return Err(format!(
            "error: git dependency '{}' at '{url}@{git_ref}' is a package named '{}', not '{}'",
            dep.name, checked.name, dep.name
        ));
    }
    let _ = requirer;
    let source = format!("git+{url}@{git_ref}");
    let checksum = registry::package_checksum(&cached).ok();
    Ok((manifest_path, source.clone(), source, checksum))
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

/// Like `resolve`, with explicit options (v3.4 §8, v4.3.1 §7).
pub fn resolve_with_opts(
    root_manifest_path: &Path,
    lockfile_dir: &Path,
    opts: ResolveOpts,
) -> Result<ResolvedGraph, String> {
    if opts.all_features && opts.no_default_features {
        return Err(
            "error: --all-features and --no-default-features cannot be combined".to_string(),
        );
    }
    let lockfile_dir_canon =
        std::fs::canonicalize(lockfile_dir).unwrap_or_else(|_| lockfile_dir.to_path_buf());
    let root_manifest = parse_manifest_file(root_manifest_path)?;
    if !root_manifest.has_package {
        return Err(format!(
            "error: invalid ferra.toml at {}: manifest has no [package] section; a dependency must be a package",
            display_path(root_manifest_path)
        ));
    }
    // v4.3.1 §7: validate the command-line feature selection
    // against the root package before resolving anything.
    for f in &opts.root_features {
        if !root_manifest.declares_feature(f) {
            return Err(format!(
                "error: package '{}' does not declare feature '{f}'; declared features are: {}",
                root_manifest.name,
                root_manifest.declared_features().join(", ")
            ));
        }
    }
    let mut resolver = Resolver {
        states: Vec::new(),
        by_normalized: HashMap::new(),
        by_name: HashMap::new(),
        by_dir: HashMap::new(),
        discovered: HashMap::new(),
        lockfile_dir: lockfile_dir_canon,
        opts: opts.clone(),
    };
    let root = resolver.add_package(root_manifest, None, ".".to_string())?;
    resolver.states[root].default_on = !opts.no_default_features;
    for f in &opts.root_features {
        resolver.states[root].requested.insert(f.clone());
    }
    if opts.all_features {
        for f in resolver.states[root].manifest.declared_features() {
            resolver.states[root].requested.insert(f);
        }
        resolver.states[root].default_on = true;
    }
    resolver.fixpoint()?;
    let order = resolver.topo_order(root)?;
    let root_norm = crate::manifest::normalize_name(&resolver.states[root].manifest.name);
    let mut packages: Vec<ResolvedPackage> = Vec::new();
    for idx in order {
        let state = &resolver.states[idx];
        let manifest = &state.manifest;
        let deps: Vec<(String, Option<VersionReq>)> = manifest
            .dependencies
            .iter()
            .filter(|d| {
                state
                    .included_deps
                    .contains(&crate::manifest::normalize_name(&d.name))
            })
            .map(|d| (crate::manifest::normalize_name(&d.name), d.version.clone()))
            .collect();
        let mut disabled_deps: Vec<String> = manifest
            .dependencies
            .iter()
            .filter(|d| {
                d.optional
                    && !state
                        .included_deps
                        .contains(&crate::manifest::normalize_name(&d.name))
            })
            .map(|d| crate::manifest::normalize_name(&d.name))
            .collect();
        disabled_deps.sort();
        packages.push(ResolvedPackage {
            name: manifest.name.clone(),
            normalized: crate::manifest::normalize_name(&manifest.name),
            version: manifest.version,
            dir: state.dir.clone(),
            manifest: manifest.clone(),
            source: state.source.clone(),
            checksum: state.checksum.clone(),
            deps,
            requirers: state.requirers.clone(),
            enabled_features: state.enabled.iter().cloned().collect(),
            disabled_deps,
        });
    }
    let graph = ResolvedGraph {
        root: root_norm,
        packages,
    };
    check_requirements(&graph)?;
    // v3.1.0: a freestanding package may not depend on a hosted
    // package (see docs/design/V3.1.md §1) — a hosted dependency would pull
    // in Linux syscalls / stdout / threads the kernel has not got.
    // v4.3.1: only included dependencies are in the graph, so a
    // disabled optional hosted dependency does not trip this.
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

    /// Write a package from raw manifest text (v4.3.1 tests).
    fn write_raw_pkg(dir: &Path, toml: &str, lib: bool) {
        let _ = fs::create_dir_all(dir.join("src"));
        fs::write(dir.join("ferra.toml"), toml).unwrap();
        if lib {
            fs::write(dir.join("src/lib.fer"), "pub fn f() -> i32 { 1 }\n").unwrap();
        } else {
            fs::write(dir.join("src/main.fer"), "fn main() {}\n").unwrap();
        }
    }

    #[test]
    fn optional_dep_absent_until_enabled() {
        // v4.3.1 §3.3: a disabled optional dependency is not
        // resolved at all — its directory need not exist.
        let base = tmp("optabsent");
        let _ = fs::remove_dir_all(&base);
        write_raw_pkg(
            &base.join("app"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nghost = { path = \"../ghost\", optional = true }\n[features]\ndefault = []\nwith-ghost = [\"dep:ghost\"]\n",
            false,
        );
        let g = resolve_root(&base.join("app")).unwrap();
        assert_eq!(g.packages.len(), 1);
        assert_eq!(g.root_package().disabled_deps, vec!["ghost"]);
        assert_eq!(g.root_package().enabled_features, vec!["default"]);
        // Enabling it (without creating it) is the missing-dep error.
        let opts = ResolveOpts {
            root_features: vec!["with-ghost".to_string()],
            ..ResolveOpts::default()
        };
        let err = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts)
            .unwrap_err();
        assert!(err.contains("cannot find dependency 'ghost'"), "{err}");
        // Create it: now the feature pulls it into the graph.
        write_pkg(&base.join("ghost"), "ghost", "0.1.0", true, &[]);
        let opts = ResolveOpts {
            root_features: vec!["with-ghost".to_string()],
            ..ResolveOpts::default()
        };
        let g = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert_eq!(g.packages.len(), 2);
        assert!(g.get("ghost").is_some());
        assert!(g.root_package().disabled_deps.is_empty());
        assert_eq!(
            g.root_package().enabled_features,
            vec!["default", "with-ghost"]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn feature_unification_diamond_and_default_features() {
        // v4.3.1 §6: b and c request different features of d;
        // d is resolved once with the union. c also disables
        // default, but b enables it, so default stays on.
        let base = tmp("unify");
        let _ = fs::remove_dir_all(&base);
        write_raw_pkg(
            &base.join("d"),
            "[package]\nname = \"d\"\nversion = \"0.1.0\"\n[lib]\n[features]\ndefault = [\"base\"]\nbase = []\nx = []\ny = []\n",
            true,
        );
        write_raw_pkg(
            &base.join("b"),
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\n[lib]\n[dependencies]\nd = { path = \"../d\", features = [\"x\"] }\n",
            true,
        );
        write_raw_pkg(
            &base.join("c"),
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\n[lib]\n[dependencies]\nd = { path = \"../d\", features = [\"y\"], default-features = false }\n",
            true,
        );
        write_raw_pkg(
            &base.join("a"),
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\n[dependencies]\nb = { path = \"../b\" }\nc = { path = \"../c\" }\n",
            false,
        );
        let g = resolve_root(&base.join("a")).unwrap();
        assert_eq!(g.packages.iter().filter(|p| p.normalized == "d").count(), 1);
        assert_eq!(
            g.get("d").unwrap().enabled_features,
            vec!["base", "default", "x", "y"]
        );
        // With only c in the graph, default-features = false
        // really does keep default (and base) off.
        write_raw_pkg(
            &base.join("a2"),
            "[package]\nname = \"a2\"\nversion = \"0.1.0\"\n[dependencies]\nc = { path = \"../c\" }\n",
            false,
        );
        let g = resolve_root(&base.join("a2")).unwrap();
        assert_eq!(g.get("d").unwrap().enabled_features, vec!["y"]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn transitive_and_weak_feature_references() {
        // v4.3.1 §2.2: `lib/tls` enables lib's tls feature (and
        // lib's optional tls dep through it); `opt?/ring` only
        // fires when opt is included some other way.
        let base = tmp("transitive");
        let _ = fs::remove_dir_all(&base);
        write_raw_pkg(
            &base.join("tls"),
            "[package]\nname = \"tls\"\nversion = \"0.1.0\"\n[lib]\n[features]\nring = []\n",
            true,
        );
        write_raw_pkg(
            &base.join("lib"),
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n[lib]\n[dependencies]\ntls = { path = \"../tls\", optional = true }\n[features]\ndefault = []\ntls = [\"dep:tls\"]\nring = [\"tls?/ring\"]\n",
            true,
        );
        write_raw_pkg(
            &base.join("app"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nlib = { path = \"../lib\" }\n[features]\ndefault = []\nsecure = [\"lib/tls\"]\nring = [\"lib/ring\"]\n",
            false,
        );
        // Default: no tls package at all.
        let g = resolve_root(&base.join("app")).unwrap();
        assert!(g.get("tls").is_none());
        // ring alone: weak reference does not pull tls in.
        let opts = ResolveOpts {
            root_features: vec!["ring".to_string()],
            ..ResolveOpts::default()
        };
        let g = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert!(g.get("tls").is_none(), "weak ref must not enable the dep");
        assert_eq!(g.get("lib").unwrap().enabled_features, vec!["default", "ring"]);
        // secure + ring: tls included, and the weak ref fires.
        let opts = ResolveOpts {
            root_features: vec!["secure".to_string(), "ring".to_string()],
            ..ResolveOpts::default()
        };
        let g = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert_eq!(
            g.get("lib").unwrap().enabled_features,
            vec!["default", "ring", "tls"]
        );
        assert_eq!(
            g.get("tls").unwrap().enabled_features,
            vec!["default", "ring"]
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn unknown_feature_requests_are_errors() {
        let base = tmp("unknownfeat");
        let _ = fs::remove_dir_all(&base);
        write_raw_pkg(
            &base.join("lib"),
            "[package]\nname = \"lib\"\nversion = \"0.1.0\"\n[lib]\n[features]\nknown = []\n",
            true,
        );
        // Edge request for an undeclared feature.
        write_raw_pkg(
            &base.join("app"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nlib = { path = \"../lib\", features = [\"nope\"] }\n",
            false,
        );
        let err = resolve_root(&base.join("app")).unwrap_err();
        assert!(err.contains("requests feature 'nope' of package 'lib'"), "{err}");
        assert!(err.contains("declared features are: default, known"), "{err}");
        // CLI request for an undeclared root feature.
        write_raw_pkg(
            &base.join("app"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nlib = { path = \"../lib\" }\n",
            false,
        );
        let opts = ResolveOpts {
            root_features: vec!["nope".to_string()],
            ..ResolveOpts::default()
        };
        let err = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts)
            .unwrap_err();
        assert!(err.contains("package 'app' does not declare feature 'nope'"), "{err}");
        // --all-features enables everything declared on the root.
        write_raw_pkg(
            &base.join("app"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\ndefault = []\na = []\nb = [\"a\"]\n",
            false,
        );
        let opts = ResolveOpts {
            all_features: true,
            ..ResolveOpts::default()
        };
        let g = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert_eq!(g.root_package().enabled_features, vec!["a", "b", "default"]);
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
            ..ResolveOpts::default()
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
            ..ResolveOpts::default()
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
            ..ResolveOpts::default()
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
            ..ResolveOpts::default()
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
            ..ResolveOpts::default()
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
            ..ResolveOpts::default()
        };
        let g3 = resolve_with_opts(&base.join("app/ferra.toml"), &base.join("app"), opts).unwrap();
        assert_eq!(g3.get("net_extra").unwrap().version, Version::new(0, 3, 0));
        let _ = fs::remove_dir_all(&base);
    }
}
