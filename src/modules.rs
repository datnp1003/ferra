// Ferra module loader — Phase 7, extended in v2.0 (docs/design/V2.0.md §5).
//
// `mod foo;` in a file loads `foo.fer` from the same directory as
// that file (relative to the source file, never to the working
// directory), and `mod` items inside the loaded file resolve
// relative to *its* directory. The loader merges every loaded file
// into one flat `Program` (the later passes see a single namespace:
// item names must be unique across the whole program) and records
// each item's module + `pub` flag in `Program::visibility`, which
// the type checker enforces — a non-`pub` item is visible only
// inside its own module.
//
// Rules:
// - A module is loaded at most once, even if several files declare
//   `mod foo;` for it.
// - A circular `mod` chain is an error naming the files involved.
// - A missing module file is an error naming the path looked for.
//
// v2.0 adds `load_project` (docs/design/V2.0.md §5.5): several packages are
// loaded into one merged program, each item renamed ("mangled") to
// a globally unique internal name `__ferra__{pkg}__{module}__{item}`
// so two packages may define the same item name. Source references
// are rewritten to the mangled names at load time: bare names
// resolve within the current package only, qualified paths
// (`pkg::item`, `mod::item`) resolve across packages/modules.
// `Program::display_names` maps every internal name back to its
// qualified display name, so diagnostics never show mangled names.
// Single-file mode (`load_program`) is unchanged: no mangling.

use crate::ast::{Item, ItemVis, Program};
use crate::lexer;
use crate::parser;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A loader error with structured file attribution (LSP §6.5).
/// `message` is the core message (no `error:` prefix, no file
/// suffix); `file`/`line`/`col` say which file it belongs to.
/// `legacy` is the exact message the old `String` API produced,
/// so existing CLI output and tests are unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadError {
    pub message: String,
    pub file: Option<PathBuf>,
    pub line: usize,
    pub col: usize,
    pub legacy: String,
}

impl LoadError {
    pub fn new(message: impl Into<String>, file: Option<PathBuf>, line: usize, col: usize) -> Self {
        let message = message.into();
        let legacy = match &file {
            Some(f) => format!("error: {message} at {}:{line}:{col}", f.display()),
            None => format!("error: {message} at {line}:{col}"),
        };
        LoadError { message, file, line, col, legacy }
    }

    /// Build from an explicit legacy string (e.g. a lex/parse
    /// error rendered as `"{e} in {path}"` by the old API).
    pub fn with_legacy(
        message: impl Into<String>,
        file: Option<PathBuf>,
        line: usize,
        col: usize,
        legacy: String,
    ) -> Self {
        LoadError { message: message.into(), file, line, col, legacy }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.legacy)
    }
}
impl std::error::Error for LoadError {}

/// Load the program rooted at `root` (usually the file on the
/// command line), resolving every `mod foo;` recursively.
pub fn load_program(root: &Path) -> Result<Program, String> {
    load_program_checked(root).map_err(|e| e.legacy)
}

/// Like `load_program`, but with structured errors (LSP §6.5).
pub fn load_program_checked(root: &Path) -> Result<Program, LoadError> {
    load_program_with_overrides(root, &HashMap::new())
}

/// Like `load_program_checked`, but the text of any file whose
/// canonical path is in `overrides` is taken from the map instead
/// of disk — the LSP uses this so an editor's unsaved buffer is
/// the truth, not the file on disk (§3.3 step 2).
pub fn load_program_with_overrides(
    root: &Path,
    overrides: &HashMap<PathBuf, String>,
) -> Result<Program, LoadError> {
    load_program_with_features(root, overrides, &[])
}

/// Like `load_program_with_overrides`, with the v4.3.1 cfg
/// feature set for single-file mode (docs/design/V4.3.1.md §5.2:
/// the `--features` list; no declared set to validate against).
pub fn load_program_with_features(
    root: &Path,
    overrides: &HashMap<PathBuf, String>,
    enabled_features: &[String],
) -> Result<Program, LoadError> {
    load_program_with_features_tests(root, overrides, enabled_features, false)
}

/// Like `load_program_with_features`, with v4.5 test inclusion
/// (docs/design/V4.5.md §6.1): `keep_tests` is true only for
/// `ferra test` and the LSP; normal loads drop `#[test]`
/// functions entirely (not type-checked, not in the binary).
pub fn load_program_with_features_tests(
    root: &Path,
    overrides: &HashMap<PathBuf, String>,
    enabled_features: &[String],
    keep_tests: bool,
) -> Result<Program, LoadError> {
    let root_canon = fs::canonicalize(root).map_err(|e| {
        LoadError::with_legacy(
            format!("cannot read {}: {e}", root.display()),
            Some(root.to_path_buf()),
            1,
            1,
            format!("error: cannot read {}: {e}", root.display()),
        )
    })?;
    let mut loader = Loader {
        loading: Vec::new(),
        loaded: HashSet::new(),
        items: Vec::new(),
        visibility: HashMap::new(),
        item_files: HashMap::new(),
        overrides: overrides.clone(),
        enabled_features: enabled_features.to_vec(),
        keep_tests,
    };
    loader.load_file(&root_canon, "")?;
    Ok(Program {
        items: loader.items,
        visibility: loader.visibility,
        trait_impls: Vec::new(),
        async_fns: Vec::new(),
        impl_trait_concrete: HashMap::new(),
        display_names: HashMap::new(),
        package_names: HashMap::new(),
        pkg_deps: HashMap::new(),
        pkg_disabled_deps: HashMap::new(),
        item_files: loader.item_files,
        item_cfgs: Vec::new(),
        closures: Vec::new(),
    })
}

struct Loader {
    /// Files currently being loaded, outermost first (cycle check).
    loading: Vec<PathBuf>,
    /// Files already merged (loaded at most once).
    loaded: HashSet<PathBuf>,
    /// Merged items, root file first.
    items: Vec<Item>,
    /// Item name -> (module, `pub`), for the type checker.
    visibility: HashMap<String, ItemVis>,
    /// LSP (§6.3): internal name -> defining file.
    item_files: HashMap<String, PathBuf>,
    /// LSP: canonical path -> buffer text (unsaved editor text).
    overrides: HashMap<PathBuf, String>,
    /// v4.3.1: enabled cfg features (single-file mode).
    enabled_features: Vec<String>,
    /// v4.5: keep `#[test]` functions (test/LSP loads only).
    keep_tests: bool,
}

impl Loader {
    fn load_file(&mut self, path: &Path, module: &str) -> Result<(), LoadError> {
        if self.loading.iter().any(|p| p == path) {
            let mut chain: Vec<String> = self
                .loading
                .iter()
                .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
                .collect();
            chain.push(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
            return Err(LoadError::new(
                format!("circular module dependency: {}", chain.join(" -> ")),
                Some(path.to_path_buf()),
                1,
                1,
            ));
        }
        if self.loaded.contains(path) {
            return Ok(());
        }
        self.loading.push(path.to_path_buf());
        let result = self.load_file_inner(path, module);
        self.loading.pop();
        if result.is_ok() {
            self.loaded.insert(path.to_path_buf());
        }
        result
    }

    fn load_file_inner(&mut self, path: &Path, module: &str) -> Result<(), LoadError> {
        let src = match self.overrides.get(path) {
            Some(text) => text.clone(),
            None => fs::read_to_string(path).map_err(|e| {
                LoadError::with_legacy(
                    format!("cannot read {}: {e}", path.display()),
                    Some(path.to_path_buf()),
                    1,
                    1,
                    format!("error: cannot read {}: {e}", path.display()),
                )
            })?,
        };
        let tokens = lexer::lex(&src).map_err(|e| {
            LoadError::with_legacy(
                e.message.clone(),
                Some(path.to_path_buf()),
                e.line,
                e.col,
                format!("{e} in {}", path.display()),
            )
        })?;
        let prog = parser::parse_tokens(tokens).map_err(|e| {
            LoadError::with_legacy(
                e.message.clone(),
                Some(path.to_path_buf()),
                e.line,
                e.col,
                format!("{e} in {}", path.display()),
            )
        })?;
        // v4.3.1: drop cfg-gated-off items before merging (§5.1).
        // Single-file mode has no declared set to validate (§5.2).
        let mut prog = filter_cfg_items(prog, &self.enabled_features, None, "", path)?;
        if !self.keep_tests {
            prog.items.retain(|it| !is_test_item(it));
        }
        // This file's own items first (root file first overall),
        // then its submodules.
        for item in &prog.items {
            if let Item::Mod { .. } = item {
                continue;
            }
            // Phase 8: an `impl` block records visibility per
            // method, under the generated free-function name.
            if let Item::Impl {
                target,
                trait_name,
                methods,
                ..
            } = item
            {
                for m in methods {
                    let mangled = crate::ast::method_fn_name(target, &m.name);
                    self.item_files
                        .insert(mangled.clone(), path.to_path_buf());
                    if let Some(tr) = trait_name {
                        let tkey =
                            crate::ast::trait_method_fn_name(tr, target, &m.name);
                        self.item_files.insert(tkey, path.to_path_buf());
                    }
                    if let Some(vis) = prog.visibility.get(&mangled) {
                        self.visibility.insert(
                            mangled,
                            ItemVis {
                                module: module.to_string(),
                                public: vis.public,
                                package: String::new(),
                            },
                        );
                    }
                }
                self.items.push(item.clone());
                continue;
            }
            let name = item_name(item);
            self.item_files
                .insert(name.to_string(), path.to_path_buf());
            if let Some(vis) = prog.visibility.get(name) {
                self.visibility.insert(
                    name.to_string(),
                    ItemVis {
                        module: module.to_string(),
                        public: vis.public,
                        package: String::new(),
                    },
                );
            }
            self.items.push(item.clone());
        }
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        for item in &prog.items {
            if let Item::Mod { name, line } = item {
                let sub_path = dir.join(format!("{name}.fer"));
                let sub_canon = fs::canonicalize(&sub_path).map_err(|_| {
                    LoadError::new(
                        format!(
                            "cannot find module `{name}` (looked for {})",
                            sub_path.display()
                        ),
                        Some(path.to_path_buf()),
                        *line,
                        1,
                    )
                })?;
                let sub_module = if module.is_empty() {
                    name.clone()
                } else {
                    format!("{module}::{name}")
                };
                self.load_file(&sub_canon, &sub_module)?;
            }
        }
        Ok(())
    }
}

/// v4.3.1: evaluate one encoded cfg predicate
/// (`feature=NAME` / `not(...)` / `all(...)` / `any(...)`, the
/// parser's canonical encoding) against an enabled set. Returns
/// the value and every feature name the predicate mentions (for
/// the §5.2 unknown-feature check, which covers all branches).
pub fn eval_cfg(pred: &str, enabled: &[String]) -> (bool, Vec<String>) {
    fn parse(s: &[u8], pos: &mut usize, enabled: &[String], names: &mut Vec<String>) -> bool {
        let rest = std::str::from_utf8(&s[*pos..]).unwrap_or("");
        if let Some(r) = rest.strip_prefix("feature=") {
            let name_len = r
                .bytes()
                .take_while(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
                .count();
            let name = &r[..name_len];
            *pos += "feature=".len() + name_len;
            names.push(name.to_string());
            return enabled.iter().any(|f| f == name);
        }
        for (kw, is_all, is_any) in [("not", false, false), ("all", true, false), ("any", false, true)] {
            if rest.starts_with(kw) && rest[kw.len()..].starts_with('(') {
                *pos += kw.len() + 1;
                let mut vals: Vec<bool> = Vec::new();
                if s.get(*pos) == Some(&b')') {
                    *pos += 1;
                } else {
                    loop {
                        vals.push(parse(s, pos, enabled, names));
                        if s.get(*pos) == Some(&b',') {
                            *pos += 1;
                            continue;
                        }
                        if s.get(*pos) == Some(&b')') {
                            *pos += 1;
                        }
                        break;
                    }
                }
                return if is_all {
                    vals.iter().all(|v| *v)
                } else if is_any {
                    vals.iter().any(|v| *v)
                } else {
                    !vals.first().copied().unwrap_or(false)
                };
            }
        }
        // The parser only produces the shapes above; anything else
        // is treated as false rather than panicking.
        *pos = s.len();
        false
    }
    let mut pos = 0usize;
    let mut names = Vec::new();
    let value = parse(pred.as_bytes(), &mut pos, enabled, &mut names);
    (value, names)
}

/// v4.3.1: remove cfg-gated-off items from a freshly parsed file
/// (docs/design/V4.3.1.md §5.1). `declared` is the owning
/// package's declared feature set in project mode (unknown cfg
/// features are an error, §5.2) and `None` in single-file mode.
/// Visibility is rebuilt from the surviving items so complementary
/// cfg variants of one item keep the surviving variant's `pub`.
fn filter_cfg_items(
    prog: Program,
    enabled: &[String],
    declared: Option<&[String]>,
    pkg_orig: &str,
    file: &Path,
) -> Result<Program, LoadError> {
    if prog.item_cfgs.iter().all(|c| c.is_empty()) {
        return Ok(prog);
    }
    let mut keep: Vec<bool> = Vec::with_capacity(prog.items.len());
    for (i, entry) in prog.item_cfgs.iter().enumerate() {
        if entry.is_empty() {
            keep.push(true);
            continue;
        }
        // Entry shape: <pub-flag><attr-line>:<predicate>.
        let (line_s, pred) = entry[1..].split_once(':').unwrap_or(("1", ""));
        let line: usize = line_s.parse().unwrap_or(1);
        let (value, names) = eval_cfg(pred, enabled);
        if let Some(declared) = declared {
            for name in &names {
                if !declared.iter().any(|d| d == name) {
                    return Err(LoadError::new(
                        format!(
                            "unknown feature '{name}' in cfg: package '{pkg_orig}' declares: {}",
                            declared.join(", ")
                        ),
                        Some(file.to_path_buf()),
                        line,
                        1,
                    ));
                }
            }
        }
        let _ = i;
        keep.push(value);
    }
    let mut items: Vec<Item> = Vec::new();
    let mut visibility: HashMap<String, ItemVis> = HashMap::new();
    for ((item, entry), kept) in prog.items.iter().zip(prog.item_cfgs.iter()).zip(keep.iter()) {
        if !kept {
            continue;
        }
        // The surviving variant's pub flag: from the cfg entry
        // when gated, else from the parser's visibility map.
        let gated_pub = if entry.is_empty() {
            None
        } else {
            Some(entry.starts_with('1'))
        };
        match item {
            Item::Impl { target, methods, .. } => {
                for m in methods {
                    let key = crate::ast::method_fn_name(target, &m.name);
                    let public = gated_pub
                        .or_else(|| prog.visibility.get(&key).map(|v| v.public))
                        .unwrap_or(false);
                    visibility.insert(
                        key,
                        ItemVis { module: String::new(), public, package: String::new() },
                    );
                }
            }
            Item::Mod { .. } => {}
            _ => {
                let name = item_name(item).to_string();
                let public = gated_pub
                    .or_else(|| prog.visibility.get(&name).map(|v| v.public))
                    .unwrap_or(false);
                visibility.insert(
                    name,
                    ItemVis { module: String::new(), public, package: String::new() },
                );
            }
        }
        items.push(item.clone());
    }
    Ok(Program {
        items,
        visibility,
        item_cfgs: Vec::new(),
        ..prog
    })
}

/// v4.5: is this item a `#[test]` function (parser-renamed)?
pub fn is_test_item(item: &Item) -> bool {
    match item {
        Item::Fn(f) => crate::ast::is_test_fn_name(&f.name),
        _ => false,
    }
}

fn item_name(item: &Item) -> &str {
    match item {
        Item::Fn(f) => &f.name,
        Item::Struct(s) => &s.name,
        Item::Enum(e) => &e.name,
        Item::Const(c) => &c.name,
        Item::Mod { name, .. } => name,
        // `impl` items are handled per-method above; `trait`
        // declarations carry their own name.
        Item::Impl { .. } => "impl",
        Item::Trait { name, .. } => name,
    }
}

// ---------- v2.0: project loading ----------

/// One target root to load into a project-mode program (§5.5).
/// Roots are given in topological order (dependencies first).
#[derive(Debug, Clone)]
pub struct ProjectPackage {
    /// The target's root file (`src/lib.fer` or `src/main.fer`).
    pub root: PathBuf,
    /// Normalized package name (`text_utils`).
    pub pkg: String,
    /// Original package name (`text-utils`).
    pub pkg_orig: String,
    /// Canonical package directory.
    pub pkg_dir: PathBuf,
    /// True when the root is a library target.
    pub is_lib: bool,
    /// True when the root is the binary target whose `fn main`
    /// keeps the internal name `main` (§5.2 main exception).
    pub is_main_target: bool,
    /// Normalized names of this package's direct dependencies
    /// (included edges only — v4.3.1 disabled optional
    /// dependencies are not here).
    pub direct_deps: Vec<String>,
    /// v4.3.1: this package's enabled feature set (sorted).
    pub enabled_features: Vec<String>,
    /// v4.3.1: this package's declared feature set (sorted,
    /// always including `default`), for cfg validation (§5.2).
    pub declared_features: Vec<String>,
    /// v4.3.1: normalized names of this package's optional
    /// dependencies that are not enabled (§3.3 diagnostic).
    pub disabled_deps: Vec<String>,
    /// v4.5: keep this root's `#[test]` functions. True only
    /// for the selected package's own target root(s) under
    /// `ferra test` (and for every root under the LSP);
    /// dependency roots always drop their tests (§3.1).
    pub keep_tests: bool,
}

/// The mangled internal name for an item (§5.2).
/// Root module: `__ferra__{pkg}__{name}`; module `m1::m2`:
/// `__ferra__{pkg}__{m1}__{m2}__{name}`.
pub fn mangle_name(pkg: &str, module: &str, name: &str) -> String {
    if module.is_empty() {
        format!("__ferra__{pkg}__{name}")
    } else {
        format!("__ferra__{pkg}__{}__{name}", module.replace("::", "__"))
    }
}

/// The qualified display name for an item (`pkg::mod::name`).
pub fn display_name(pkg: &str, module: &str, name: &str) -> String {
    if module.is_empty() {
        format!("{pkg}::{name}")
    } else {
        format!("{pkg}::{module}::{name}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Fn,
    Struct,
    Enum,
    Const,
    Trait,
}

#[derive(Debug, Clone)]
struct ItemRec {
    kind: ItemKind,
    internal: String,
    display: String,
    public: bool,
    file: PathBuf,
    line: usize,
    module: String,
    pkg: String,
    /// Enum variant names (for `Enum` records only).
    variants: Vec<String>,
}

impl ItemRec {
    fn is_type(&self) -> bool {
        matches!(self.kind, ItemKind::Struct | ItemKind::Enum)
    }
}

#[derive(Debug, Default)]
struct PkgIndex {
    /// (module, source name) -> record index.
    by_module_name: HashMap<(String, String), usize>,
    /// Source name -> record indices (bare lookup across modules).
    by_name: HashMap<String, Vec<usize>>,
    /// First segments of this package's module paths.
    module_first_segs: HashSet<String>,
    /// Inherent method names defined on builtin targets
    /// (`impl i32 { fn double }`): those methods are renamed per
    /// package (see the rewriter), because the generated
    /// `__method_i32_double` name carries no package.
    builtin_impl_methods: HashSet<String>,
}

/// One parsed file, attributed to a package.
struct RawFile {
    path: PathBuf,
    pkg_idx: usize,
    module: String,
    items: Vec<crate::ast::Item>,
    visibility: HashMap<String, ItemVis>,
    is_root: bool,
    root_is_main_target: bool,
}

/// Load a whole project: every target root in `roots` (topological
/// order) plus each root's `mod` tree, mangled per §5.2.
pub fn load_project(roots: &[ProjectPackage]) -> Result<Program, String> {
    load_project_checked(roots).map_err(|e| e.legacy)
}

/// Like `load_project`, but with structured errors (LSP §6.5).
pub fn load_project_checked(roots: &[ProjectPackage]) -> Result<Program, LoadError> {
    load_project_with_overrides(roots, &HashMap::new())
}

/// Like `load_project_checked`, but the text of any file whose
/// canonical path is in `overrides` is taken from the map instead
/// of disk — the LSP uses this so an editor's unsaved buffer is
/// the truth, not the file on disk (§3.3 step 2).
pub fn load_project_with_overrides(
    roots: &[ProjectPackage],
    overrides: &HashMap<PathBuf, String>,
) -> Result<Program, LoadError> {
    // Distinct packages, in first-seen order.
    let mut pkgs: Vec<(String, String, PathBuf, Vec<String>)> = Vec::new();
    // v4.3.1, parallel to `pkgs`: (enabled features, declared
    // features, disabled optional deps) per package.
    let mut pkg_cfg: Vec<(Vec<String>, Vec<String>, Vec<String>)> = Vec::new();
    let mut pkg_idx_of: HashMap<String, usize> = HashMap::new();
    for r in roots {
        if !pkg_idx_of.contains_key(&r.pkg) {
            pkg_idx_of.insert(r.pkg.clone(), pkgs.len());
            pkgs.push((
                r.pkg.clone(),
                r.pkg_orig.clone(),
                r.pkg_dir.clone(),
                r.direct_deps.clone(),
            ));
            pkg_cfg.push((
                r.enabled_features.clone(),
                r.declared_features.clone(),
                r.disabled_deps.clone(),
            ));
        }
    }
    // Phase A: parse every file.
    let mut loader = ProjectLoader {
        loading: Vec::new(),
        loaded: HashSet::new(),
        files: Vec::new(),
        file_set_per_root: vec![HashSet::new(); roots.len()],
        cur_root: 0,
        pkg_table: pkgs.clone(),
        overrides: overrides.clone(),
        pkg_cfg: pkg_cfg.clone(),
        root_keep_tests: roots.iter().map(|r| r.keep_tests).collect(),
    };
    for (root_idx, r) in roots.iter().enumerate() {
        loader.cur_root = root_idx;
        let pkg_idx = pkg_idx_of[&r.pkg];
        let root_canon = fs::canonicalize(&r.root).map_err(|e| {
            LoadError::with_legacy(
                format!("cannot read {}: {e}", r.root.display()),
                Some(r.root.clone()),
                1,
                1,
                format!("error: cannot read {}: {e}", r.root.display()),
            )
        })?;
        loader.load_file(&root_canon, "", pkg_idx, true, r.is_main_target)?;
    }
    let files = std::mem::take(&mut loader.files);
    // Phase B: build the item index (records + collision check).
    let mut recs: Vec<ItemRec> = Vec::new();
    let mut indexes: Vec<PkgIndex> = (0..pkgs.len()).map(|_| PkgIndex::default()).collect();
    let mut by_internal: HashMap<String, usize> = HashMap::new();
    for (file_idx, file) in files.iter().enumerate() {
        let (pkg, _orig, _dir, _) = &pkgs[file.pkg_idx];
        for item in &file.items {
            if matches!(item, Item::Mod { .. }) {
                continue;
            }
            if matches!(item, Item::Impl { .. }) {
                continue; // impls have no record of their own
            }
            let (kind, name, line) = match item {
                Item::Fn(f) => (ItemKind::Fn, f.name.clone(), f.line),
                Item::Struct(s) => (ItemKind::Struct, s.name.clone(), s.line),
                Item::Enum(e) => (ItemKind::Enum, e.name.clone(), e.line),
                Item::Const(c) => (ItemKind::Const, c.name.clone(), c.line),
                Item::Trait { name, line, .. } => (ItemKind::Trait, name.clone(), *line),
                _ => unreachable!(),
            };
            let public = file
                .visibility
                .get(&name)
                .map(|v| v.public)
                .unwrap_or(false);
            let (internal, display) =
                if file.is_root && file.root_is_main_target && file.module.is_empty() && name == "main" {
                    ("main".to_string(), format!("{pkg}::main"))
                } else {
                    (
                        mangle_name(pkg, &file.module, &name),
                        display_name(pkg, &file.module, &name),
                    )
                };
            if let Some(prev) = by_internal.get(&internal) {
                let prev = &recs[*prev];
                let (pkg_dir, prev_pkg_dir) = (&pkgs[file.pkg_idx].2, &pkgs[pkg_idx_of[&prev.pkg]].2);
                return Err(LoadError::with_legacy(
                    format!(
                        "internal name collision: '{internal}' is defined by both {} and {}; do not name items starting with '__ferra__'",
                        prev.display, display
                    ),
                    Some(file.path.clone()),
                    line,
                    1,
                    format!(
                        "error: internal name collision: '{internal}' is defined by both {} ({}:{}:1) and {} ({}:{}:1); do not name items starting with '__ferra__'",
                        prev.display,
                        crate::resolve::relative_path(prev_pkg_dir, &prev.file),
                        prev.line,
                        display,
                        crate::resolve::relative_path(pkg_dir, &file.path),
                        line,
                    ),
                ));
            }
            let variants = match item {
                Item::Enum(e) => e.variants.iter().map(|v| v.name.clone()).collect(),
                _ => Vec::new(),
            };
            let idx = recs.len();
            by_internal.insert(internal.clone(), idx);
            if !file.module.is_empty() {
                indexes[file.pkg_idx]
                    .module_first_segs
                    .insert(file.module.split("::").next().unwrap().to_string());
            }
            indexes[file.pkg_idx]
                .by_module_name
                .insert((file.module.clone(), name.clone()), idx);
            indexes[file.pkg_idx]
                .by_name
                .entry(name.clone())
                .or_default()
                .push(idx);
            recs.push(ItemRec {
                kind,
                internal,
                display,
                public,
                file: file.path.clone(),
                line,
                module: file.module.clone(),
                pkg: pkg.clone(),
                variants,
            });
            let _ = file_idx;
        }
    }
    // Impl methods on builtin targets, per package (for the
    // per-package method rename in the rewriter).
    for file in &files {
        for item in &file.items {
            if let Item::Impl {
                target,
                trait_name,
                methods,
                ..
            } = item
            {
                // Only inherent impls: trait methods resolve by
                // (trait, target, method) and are never renamed.
                if trait_name.is_none()
                    && !target_mentions_user_type(target, &recs, &indexes)
                {
                    for m in methods {
                        indexes[file.pkg_idx]
                            .builtin_impl_methods
                            .insert(m.name.clone());
                    }
                }
            }
        }
    }
    // Module-vs-dependency name clash (§5.3 rule 4).
    for (pkg_idx, (pkg, orig, _, deps)) in pkgs.iter().enumerate() {
        for seg in &indexes[pkg_idx].module_first_segs {
            if deps.iter().any(|d| d == seg) {
                return Err(LoadError::new(
                    format!(
                        "name '{seg}' is both a module of package '{orig}' and a dependency; rename the module"
                    ),
                    None,
                    1,
                    1,
                ));
            }
        }
        let _ = pkg;
    }
    // Library `fn main` check (§2.5), per lib root's file set.
    for (root_idx, r) in roots.iter().enumerate() {
        if !r.is_lib {
            continue;
        }
        for file in &files {
            if !loader.file_set_per_root[root_idx].contains(&file.path) {
                continue;
            }
            for item in &file.items {
                if let Item::Fn(f) = item {
                    if f.name == "main" {
                        return Err(LoadError::with_legacy(
                            format!(
                                "library package '{}' defines fn main; only binary targets may define fn main",
                                r.pkg_orig
                            ),
                            Some(file.path.clone()),
                            f.line,
                            1,
                            format!(
                                "error: library package '{}' defines fn main in {}:{}:1; only binary targets may define fn main",
                                r.pkg_orig,
                                crate::resolve::relative_path(&r.pkg_dir, &file.path),
                                f.line,
                            ),
                        ));
                    }
                }
            }
        }
    }
    // Phase C: rewrite every item's references and merge.
    let mut out_items: Vec<Item> = Vec::new();
    let mut visibility: HashMap<String, ItemVis> = HashMap::new();
    let mut display_names: HashMap<String, String> = HashMap::new();
    let mut item_files: HashMap<String, PathBuf> = HashMap::new();
    for file in &files {
        let (pkg, _orig, _dir, _) = &pkgs[file.pkg_idx];
        let mut ctx = RewriteCtx {
            recs: &recs,
            indexes: &indexes,
            pkgs: &pkgs,
            cur_pkg_idx: file.pkg_idx,
            cur_module: file.module.clone(),
            file: file.path.clone(),
            pkg_dir: pkgs[file.pkg_idx].2.clone(),
            file_is_main_root: file.is_root && file.root_is_main_target,
            bound_names: HashSet::new(),
            type_params: HashSet::new(),
        };
        for item in &file.items {
            if matches!(item, Item::Mod { .. }) {
                continue;
            }
            let rewritten = ctx.rewrite_item(item, file).map_err(|legacy| {
                // Rewrite errors name the file being rewritten;
                // attribute them to it (§6.5).
                LoadError::with_legacy(
                    legacy
                        .strip_prefix("error: ")
                        .unwrap_or(&legacy)
                        .to_string(),
                    Some(file.path.clone()),
                    1,
                    1,
                    legacy,
                )
            })?;
            // Record visibility under the rewritten name(s).
            match &rewritten {
                Item::Fn(f) => {
                    let src_name = item_name(item);
                    let public = file
                        .visibility
                        .get(src_name)
                        .map(|v| v.public)
                        .unwrap_or(false);
                    item_files.insert(f.name.clone(), file.path.clone());
                    visibility.insert(
                        f.name.clone(),
                        ItemVis {
                            module: file.module.clone(),
                            public,
                            package: pkg.clone(),
                        },
                    );
                    display_names.insert(
                        f.name.clone(),
                        display_name(pkg, &file.module, src_name),
                    );
                }
                Item::Struct(_) | Item::Enum(_) => {
                    let src_name = item_name(item);
                    let public = file
                        .visibility
                        .get(src_name)
                        .map(|v| v.public)
                        .unwrap_or(false);
                    let internal = match &rewritten {
                        Item::Struct(s) => s.name.clone(),
                        Item::Enum(e) => e.name.clone(),
                        _ => unreachable!(),
                    };
                    item_files.insert(internal.clone(), file.path.clone());
                    visibility.insert(
                        internal.clone(),
                        ItemVis {
                            module: file.module.clone(),
                            public,
                            package: pkg.clone(),
                        },
                    );
                    display_names.insert(
                        internal,
                        display_name(pkg, &file.module, src_name),
                    );
                }
                Item::Const(c) => {
                    let src_name = item_name(item);
                    let public = file
                        .visibility
                        .get(src_name)
                        .map(|v| v.public)
                        .unwrap_or(false);
                    item_files.insert(c.name.clone(), file.path.clone());
                    visibility.insert(
                        c.name.clone(),
                        ItemVis {
                            module: file.module.clone(),
                            public,
                            package: pkg.clone(),
                        },
                    );
                    display_names.insert(
                        c.name.clone(),
                        display_name(pkg, &file.module, src_name),
                    );
                }
                Item::Trait { name, .. } => {
                    let src_name = item_name(item);
                    let public = file
                        .visibility
                        .get(src_name)
                        .map(|v| v.public)
                        .unwrap_or(false);
                    item_files.insert(name.clone(), file.path.clone());
                    visibility.insert(
                        name.clone(),
                        ItemVis {
                            module: file.module.clone(),
                            public,
                            package: pkg.clone(),
                        },
                    );
                    display_names.insert(
                        name.clone(),
                        display_name(pkg, &file.module, src_name),
                    );
                }
                Item::Impl {
                    target,
                    trait_name,
                    methods,
                    ..
                } => {
                    // Visibility per method, under the generated
                    // free-function name (same computation as
                    // expand.rs, on the rewritten target/methods).
                    // LSP (§6.3): record the same generated names
                    // in `item_files`, so the checkers can attribute
                    // method errors to this file.
                    for m in methods.iter() {
                        let key = crate::ast::method_fn_name(target, &m.name);
                        item_files.insert(key, file.path.clone());
                        if let Some(tr) = trait_name {
                            let tkey =
                                crate::ast::trait_method_fn_name(tr, target, &m.name);
                            item_files.insert(tkey, file.path.clone());
                        }
                    }
                    if let Item::Impl {
                        target: src_target,
                        methods: src_methods,
                        ..
                    } = item
                    {
                        for (m, src_m) in methods.iter().zip(src_methods.iter()) {
                            let src_key =
                                crate::ast::method_fn_name(src_target, &src_m.name);
                            let public = file
                                .visibility
                                .get(&src_key)
                                .map(|v| v.public)
                                .unwrap_or(false);
                            let key = crate::ast::method_fn_name(target, &m.name);
                            visibility.insert(
                                key,
                                ItemVis {
                                    module: file.module.clone(),
                                    public,
                                    package: pkg.clone(),
                                },
                            );
                        }
                    }
                }
                Item::Mod { .. } => unreachable!(),
            }
            out_items.push(rewritten);
        }
    }
    let mut package_names: HashMap<String, String> = HashMap::new();
    let mut pkg_deps: HashMap<String, Vec<String>> = HashMap::new();
    let mut pkg_disabled_deps: HashMap<String, Vec<String>> = HashMap::new();
    for (i, (pkg, orig, _, deps)) in pkgs.iter().enumerate() {
        package_names.insert(pkg.clone(), orig.clone());
        pkg_deps.insert(pkg.clone(), deps.clone());
        if !pkg_cfg[i].2.is_empty() {
            pkg_disabled_deps.insert(pkg.clone(), pkg_cfg[i].2.clone());
        }
    }
    Ok(Program {
        items: out_items,
        visibility,
        trait_impls: Vec::new(),
        async_fns: Vec::new(),
        impl_trait_concrete: HashMap::new(),
        display_names,
        package_names,
        pkg_deps,
        pkg_disabled_deps,
        item_files,
        item_cfgs: Vec::new(),
        closures: Vec::new(),
    })
}

/// Does `target` mention a user-defined struct/enum of any loaded
/// package (by source name)? Used to tell builtin-target impls
/// (`impl i32`, `impl Vec<T>`) from user-type impls.
fn target_mentions_user_type(target: &crate::ast::Type, recs: &[ItemRec], indexes: &[PkgIndex]) -> bool {
    match target {
        crate::ast::Type::Named(name, args) => {
            if name.contains("::") {
                return false; // qualified paths are handled by rewrite
            }
            let is_user = indexes.iter().any(|idx| {
                idx.by_name
                    .get(name)
                    .map(|ids| ids.iter().any(|&i| recs[i].is_type()))
                    .unwrap_or(false)
            });
            is_user || args.iter().any(|a| target_mentions_user_type(a, recs, indexes))
        }
        crate::ast::Type::Ref { inner, .. } => target_mentions_user_type(inner, recs, indexes),
        crate::ast::Type::RawPtr { inner, .. } => {
            target_mentions_user_type(inner, recs, indexes)
        }
        crate::ast::Type::Array { inner, .. } | crate::ast::Type::Slice(inner) => {
            target_mentions_user_type(inner, recs, indexes)
        }
        crate::ast::Type::Tuple(tys) => tys
            .iter()
            .any(|t| target_mentions_user_type(t, recs, indexes)),
        crate::ast::Type::Unit => false,
        // v4.0: `dyn Trait` / `impl Trait` never mention a user type.
        crate::ast::Type::Dyn(_) | crate::ast::Type::ImplTrait(_) => false,
        // v4.11: a `fn` type mentions a user type when a
        // parameter or the return type does.
        crate::ast::Type::Fn { params, ret } => {
            params
                .iter()
                .any(|p| target_mentions_user_type(p, recs, indexes))
                || target_mentions_user_type(ret, recs, indexes)
        }
    }
}

struct ProjectLoader {
    loading: Vec<PathBuf>,
    loaded: HashSet<PathBuf>,
    files: Vec<RawFile>,
    file_set_per_root: Vec<HashSet<PathBuf>>,
    cur_root: usize,
    /// (normalized name, original name, dir, direct deps), by package index.
    pkg_table: Vec<(String, String, PathBuf, Vec<String>)>,
    /// LSP: canonical path -> buffer text (unsaved editor text).
    overrides: HashMap<PathBuf, String>,
    /// v4.3.1, parallel to `pkg_table`: (enabled, declared,
    /// disabled-deps) per package, for cfg filtering (§5).
    pkg_cfg: Vec<(Vec<String>, Vec<String>, Vec<String>)>,
    /// v4.5: per-root keep-tests flag, parallel to the roots.
    root_keep_tests: Vec<bool>,
}

impl ProjectLoader {
    fn load_file(
        &mut self,
        path: &Path,
        module: &str,
        pkg_idx: usize,
        is_root: bool,
        root_is_main_target: bool,
    ) -> Result<(), LoadError> {
        if self.loading.iter().any(|p| p == path) {
            let mut chain: Vec<String> = self
                .loading
                .iter()
                .map(|p| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
                .collect();
            chain.push(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
            return Err(LoadError::new(
                format!("circular module dependency: {}", chain.join(" -> ")),
                Some(path.to_path_buf()),
                1,
                1,
            ));
        }
        self.file_set_per_root[self.cur_root].insert(path.to_path_buf());
        if self.loaded.contains(path) {
            return Ok(());
        }
        self.loading.push(path.to_path_buf());
        let result = self.load_file_inner(path, module, pkg_idx, is_root, root_is_main_target);
        self.loading.pop();
        if result.is_ok() {
            self.loaded.insert(path.to_path_buf());
        }
        result
    }

    fn load_file_inner(
        &mut self,
        path: &Path,
        module: &str,
        pkg_idx: usize,
        is_root: bool,
        root_is_main_target: bool,
    ) -> Result<(), LoadError> {
        let src = match self.overrides.get(path) {
            Some(text) => text.clone(),
            None => fs::read_to_string(path).map_err(|e| {
                LoadError::with_legacy(
                    format!("cannot read {}: {e}", path.display()),
                    Some(path.to_path_buf()),
                    1,
                    1,
                    format!("error: cannot read {}: {e}", path.display()),
                )
            })?,
        };
        let tokens = lexer::lex(&src).map_err(|e| {
            LoadError::with_legacy(
                e.message.clone(),
                Some(path.to_path_buf()),
                e.line,
                e.col,
                format!("{e} in {}", path.display()),
            )
        })?;
        let prog = parser::parse_tokens(tokens).map_err(|e| {
            LoadError::with_legacy(
                e.message.clone(),
                Some(path.to_path_buf()),
                e.line,
                e.col,
                format!("{e} in {}", path.display()),
            )
        })?;
        // v4.3.1: filter cfg-gated items with the owning
        // package's enabled/declared feature sets (§5). A
        // gated-off `mod` therefore never loads its file.
        let (enabled, declared, _) = &self.pkg_cfg[pkg_idx];
        let mut prog = filter_cfg_items(
            prog,
            enabled,
            Some(declared),
            &self.pkg_table[pkg_idx].1.clone(),
            path,
        )?;
        if !self.root_keep_tests.get(self.cur_root).copied().unwrap_or(false) {
            prog.items.retain(|it| !is_test_item(it));
        }
        let file_idx = self.files.len();
        self.files.push(RawFile {
            path: path.to_path_buf(),
            pkg_idx,
            module: module.to_string(),
            items: prog.items.clone(),
            visibility: prog.visibility.clone(),
            is_root,
            root_is_main_target,
        });
        let _ = file_idx;
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        for item in &prog.items {
            if let Item::Mod { name, line } = item {
                let sub_path = dir.join(format!("{name}.fer"));
                let sub_canon = fs::canonicalize(&sub_path).map_err(|_| {
                    LoadError::new(
                        format!(
                            "cannot find module `{name}` (looked for {})",
                            sub_path.display()
                        ),
                        Some(path.to_path_buf()),
                        *line,
                        1,
                    )
                })?;
                // §3.4: a module file must live inside its own
                // package's directory.
                let pkg_dir = self.pkg_dir_of(pkg_idx);
                if !sub_canon.starts_with(&pkg_dir) {
                    return Err(LoadError::new(
                        format!(
                            "module '{name}' in package '{}' resolves outside the package directory ({}); use a [dependencies] entry instead",
                            self.pkg_orig_of(pkg_idx),
                            crate::resolve::relative_path(&pkg_dir, &sub_canon),
                        ),
                        Some(path.to_path_buf()),
                        *line,
                        1,
                    ));
                }
                let sub_module = if module.is_empty() {
                    name.clone()
                } else {
                    format!("{module}::{name}")
                };
                self.load_file(&sub_canon, &sub_module, pkg_idx, false, false)?;
            }
        }
        Ok(())
    }

    // The package dir / original name come from the package table
    // `load_project` hands the loader.
    fn pkg_dir_of(&self, pkg_idx: usize) -> PathBuf {
        self.pkg_table
            .get(pkg_idx)
            .map(|(_, _, d, _)| d.clone())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn pkg_orig_of(&self, pkg_idx: usize) -> String {
        self.pkg_table
            .get(pkg_idx)
            .map(|(_, o, _, _)| o.clone())
            .unwrap_or_default()
    }
}

// ---------- v2.0: reference rewriting ----------

use crate::ast::{AsmOperand, Expr, FnItem, Pattern, Stmt, Type};

/// What a qualified path resolved to.
enum ResolvedRef {
    Item(usize),
    /// A rewritten `Enum::Variant` path (`mangled::Variant`).
    Variant(String),
}

/// Builtin type names the rewriter never touches.
fn is_builtin_type_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "isize"
            | "usize"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "str"
            | "String"
            | "Vec"
            | "Box"
            | "Option"
            | "Result"
            | "HashMap"
            | "Mutex"
            | "MutexGuard"
            | "JoinHandle"
            | "Sender"
            | "Receiver"
            | "Range"
            | "f32x4"
            | "f64x2"
            | "i32x4"
            | "i64x2"
            | "Self"
            | "__Self"
    )
}

struct RewriteCtx<'a> {
    recs: &'a [ItemRec],
    indexes: &'a [PkgIndex],
    pkgs: &'a [(String, String, PathBuf, Vec<String>)],
    cur_pkg_idx: usize,
    cur_module: String,
    file: PathBuf,
    pkg_dir: PathBuf,
    file_is_main_root: bool,
    /// Locals bound in the function currently being rewritten
    /// (parameters, `let` names, `for` variables, match bindings).
    /// A bare `Ident` naming one of these is a variable, never an item.
    bound_names: HashSet<String>,
    /// Type parameters in scope in the item being rewritten.
    type_params: HashSet<String>,
}

impl<'a> RewriteCtx<'a> {
    fn cur_pkg(&self) -> &str {
        &self.pkgs[self.cur_pkg_idx].0
    }

    fn cur_orig(&self) -> &str {
        &self.pkgs[self.cur_pkg_idx].1
    }

    fn rel_file(&self) -> String {
        crate::resolve::relative_path(&self.pkg_dir, &self.file)
    }

    fn err_at(&self, line: usize, msg: &str) -> String {
        format!("error: {msg} at {}:{line}:1", self.rel_file())
    }

    fn pkg_idx_of(&self, normalized: &str) -> Option<usize> {
        self.pkgs.iter().position(|(p, _, _, _)| p == normalized)
    }

    fn is_direct_dep(&self, normalized: &str) -> bool {
        self.pkgs[self.cur_pkg_idx]
            .3
            .iter()
            .any(|d| d == normalized)
    }

    /// Bare-name lookup in the current package, across its modules.
    /// `kind_ok` filters by item kind. Ambiguity is an error (§5.3
    /// rule 3); no candidate returns `Ok(None)` (the caller leaves
    /// the name for the type checker to report).
    fn lookup_bare(
        &self,
        name: &str,
        kind_ok: fn(&ItemKind) -> bool,
        line: usize,
    ) -> Result<Option<usize>, String> {
        let idx = &self.indexes[self.cur_pkg_idx];
        let Some(cands) = idx.by_name.get(name) else {
            return Ok(None);
        };
        let cands: Vec<usize> = cands
            .iter()
            .copied()
            .filter(|&i| kind_ok(&self.recs[i].kind))
            .collect();
        match cands.len() {
            0 => Ok(None),
            1 => Ok(Some(cands[0])),
            _ => {
                let displays: Vec<String> =
                    cands.iter().map(|&i| self.recs[i].display.clone()).collect();
                Err(self.err_at(
                    line,
                    &format!(
                        "ambiguous name '{name}': candidates are {}; qualify it with the module path",
                        displays.join(" and ")
                    ),
                ))
            }
        }
    }

    /// Qualified-path lookup. `segs` is the `::`-split path.
    /// Returns the item, or a rewritten `Enum::Variant` path, or
    /// `None` when the path does not name a loaded item (left for
    /// the type checker: unknown name / not-a-dependency errors).
    fn lookup_qualified(
        &self,
        segs: &[String],
        kind_ok: fn(&ItemKind) -> bool,
    ) -> Option<ResolvedRef> {
        if segs.is_empty() {
            return None;
        }
        let first = &segs[0];
        if first == "std" {
            return None;
        }
        // (package index, remaining segments after the package/module
        // prefix). `None` means "not a path this loader resolves".
        let (pkg_idx, rest): (usize, &[String]) = if first == self.cur_pkg() {
            (self.cur_pkg_idx, &segs[1..])
        } else if self.indexes[self.cur_pkg_idx]
            .module_first_segs
            .contains(first)
        {
            (self.cur_pkg_idx, segs)
        } else if self.is_direct_dep(first) {
            match self.pkg_idx_of(first) {
                Some(i) => (i, &segs[1..]),
                None => return None,
            }
        } else if segs.len() == 2 {
            // `Shape::Circle`: first segment is a type of the
            // current package, second is its variant.
            if let Ok(Some(t)) =
                self.lookup_bare(first, |k| matches!(k, ItemKind::Enum), 1)
            {
                return Some(ResolvedRef::Variant(format!(
                    "{}::{}",
                    self.recs[t].internal, segs[1]
                )));
            }
            return None;
        } else {
            return None;
        };
        if rest.is_empty() {
            return None;
        }
        let (module, item) = if rest.len() == 1 {
            (String::new(), rest[0].clone())
        } else {
            (rest[..rest.len() - 1].join("::"), rest[rest.len() - 1].clone())
        };
        let idx = &self.indexes[pkg_idx];
        if let Some(&i) = idx.by_module_name.get(&(module.clone(), item.clone())) {
            if kind_ok(&self.recs[i].kind) {
                return Some(ResolvedRef::Item(i));
            }
        }
        // Enum-variant form: `...::Type::Variant`.
        if rest.len() >= 2 {
            let (vmodule, type_name) = if rest.len() == 2 {
                (String::new(), rest[0].clone())
            } else {
                (
                    rest[..rest.len() - 2].join("::"),
                    rest[rest.len() - 2].clone(),
                )
            };
            let variant = rest[rest.len() - 1].clone();
            if let Some(&i) = idx.by_module_name.get(&(vmodule, type_name)) {
                if self.recs[i].kind == ItemKind::Enum {
                    return Some(ResolvedRef::Variant(format!(
                        "{}::{variant}",
                        self.recs[i].internal
                    )));
                }
            }
        }
        None
    }

    fn resolve_fn_path(&self, name: &str, line: usize) -> Result<Option<String>, String> {
        if name.contains("::") {
            let segs: Vec<String> = name.split("::").map(|s| s.to_string()).collect();
            return Ok(match self.lookup_qualified(&segs, |k| *k == ItemKind::Fn) {
                Some(ResolvedRef::Item(i)) => Some(self.recs[i].internal.clone()),
                Some(ResolvedRef::Variant(v)) => Some(v),
                None => None,
            });
        }
        Ok(match self.lookup_bare(name, |k| *k == ItemKind::Fn, line)? {
            Some(i) => Some(self.recs[i].internal.clone()),
            None => None,
        })
    }

    fn resolve_type_path(&self, name: &str, line: usize) -> Result<Option<String>, String> {
        if name.contains("::") {
            let segs: Vec<String> = name.split("::").map(|s| s.to_string()).collect();
            return Ok(match self.lookup_qualified(&segs, |k| {
                matches!(k, ItemKind::Struct | ItemKind::Enum)
            }) {
                Some(ResolvedRef::Item(i)) => Some(self.recs[i].internal.clone()),
                Some(ResolvedRef::Variant(_)) => None,
                None => None,
            });
        }
        if is_builtin_type_name(name) || self.type_params.contains(name) {
            return Ok(None);
        }
        Ok(match self.lookup_bare(name, |k| matches!(k, ItemKind::Struct | ItemKind::Enum), line)? {
            Some(i) => Some(self.recs[i].internal.clone()),
            None => None,
        })
    }

    fn resolve_trait_path(&self, name: &str) -> Option<String> {
        if name.contains("::") {
            let segs: Vec<String> = name.split("::").map(|s| s.to_string()).collect();
            return match self.lookup_qualified(&segs, |k| *k == ItemKind::Trait) {
                Some(ResolvedRef::Item(i)) => Some(self.recs[i].internal.clone()),
                _ => None,
            };
        }
        match self.lookup_bare(name, |k| *k == ItemKind::Trait, 1) {
            Ok(Some(i)) => Some(self.recs[i].internal.clone()),
            _ => None,
        }
    }

    fn rewrite_type(&self, ty: &Type) -> Result<Type, String> {
        match ty {
            Type::Unit => Ok(Type::Unit),
            Type::Named(name, args) => {
                let args: Vec<Type> = args
                    .iter()
                    .map(|a| self.rewrite_type(a))
                    .collect::<Result<_, _>>()?;
                if name.contains("::") {
                    if name.starts_with("std::") {
                        return Ok(Type::Named(name.clone(), args));
                    }
                    return Ok(match self.resolve_type_path(name, 1)? {
                        Some(internal) => Type::Named(internal, args),
                        None => Type::Named(name.clone(), args),
                    });
                }
                if is_builtin_type_name(name) || self.type_params.contains(name) {
                    return Ok(Type::Named(name.clone(), args));
                }
                Ok(match self.resolve_type_path(name, 1)? {
                    Some(internal) => Type::Named(internal, args),
                    None => Type::Named(name.clone(), args),
                })
            }
            Type::RawPtr { mutable, inner } => Ok(Type::RawPtr {
                mutable: *mutable,
                inner: Box::new(self.rewrite_type(inner)?),
            }),
            Type::Ref { mutable, inner } => Ok(Type::Ref {
                mutable: *mutable,
                inner: Box::new(self.rewrite_type(inner)?),
            }),
            Type::Array { inner, size } => Ok(Type::Array {
                inner: Box::new(self.rewrite_type(inner)?),
                size: *size,
            }),
            Type::Slice(inner) => Ok(Type::Slice(Box::new(self.rewrite_type(inner)?))),
            Type::Tuple(tys) => Ok(Type::Tuple(
                tys.iter()
                    .map(|t| self.rewrite_type(t))
                    .collect::<Result<_, _>>()?,
            )),
            // v4.0: `dyn Trait` / `impl Trait` — the trait name is
            // resolved like any other trait path when it is not a
            // `std::` path.
            Type::Dyn(name) => Ok(Type::Dyn(
                self.resolve_trait_path(name).unwrap_or_else(|| name.clone()),
            )),
            Type::ImplTrait(name) => Ok(Type::ImplTrait(
                self.resolve_trait_path(name).unwrap_or_else(|| name.clone()),
            )),
            // v4.11: `fn(P...) -> R` — rewrite each component.
            Type::Fn { params, ret } => Ok(Type::Fn {
                params: params
                    .iter()
                    .map(|p| self.rewrite_type(p))
                    .collect::<Result<_, _>>()?,
                ret: Box::new(self.rewrite_type(ret)?),
            }),
        }
    }

    fn rewrite_bounds(&self, bounds: &[String]) -> Vec<String> {
        bounds
            .iter()
            .map(|b| self.resolve_trait_path(b).unwrap_or_else(|| b.clone()))
            .collect()
    }

    fn rewrite_fn(&mut self, f: &FnItem, internal_name: &str) -> Result<FnItem, String> {
        let saved_bounds = std::mem::take(&mut self.bound_names);
        let saved_tps = std::mem::take(&mut self.type_params);
        self.type_params = f.type_params.iter().map(|tp| tp.name.clone()).collect();
        self.bound_names = f.params.iter().map(|p| p.name.clone()).collect();
        collect_bound_names_stmts(&f.body, &mut self.bound_names);
        let mut out = f.clone();
        out.name = internal_name.to_string();
        for tp in &mut out.type_params {
            tp.bounds = self.rewrite_bounds(&tp.bounds);
        }
        for p in &mut out.params {
            p.ty = self.rewrite_type(&p.ty)?;
        }
        if let Some(ret) = &mut out.ret {
            *ret = self.rewrite_type(ret)?;
        }
        let mut body = Vec::with_capacity(f.body.len());
        for stmt in &f.body {
            body.push(self.rewrite_stmt(stmt)?);
        }
        out.body = body;
        self.bound_names = saved_bounds;
        self.type_params = saved_tps;
        Ok(out)
    }

    fn rewrite_item(&mut self, item: &Item, file: &RawFile) -> Result<Item, String> {
        let rec_internal = |this: &RewriteCtx, name: &str| -> String {
            this.indexes[this.cur_pkg_idx]
                .by_module_name
                .get(&(this.cur_module.clone(), name.to_string()))
                .map(|&i| this.recs[i].internal.clone())
                .unwrap_or_else(|| mangle_name(this.cur_pkg(), &this.cur_module, name))
        };
        match item {
            Item::Fn(f) => {
                let internal = if file.is_root
                    && file.root_is_main_target
                    && file.module.is_empty()
                    && f.name == "main"
                {
                    "main".to_string()
                } else {
                    rec_internal(self, &f.name)
                };
                Ok(Item::Fn(self.rewrite_fn(f, &internal)?))
            }
            Item::Struct(s) => {
                let internal = rec_internal(self, &s.name);
                let saved_tps = std::mem::take(&mut self.type_params);
                self.type_params = s.type_params.iter().cloned().collect();
                let mut out = s.clone();
                out.name = internal;
                for (_, ty) in &mut out.fields {
                    *ty = self.rewrite_type(ty)?;
                }
                self.type_params = saved_tps;
                Ok(Item::Struct(out))
            }
            Item::Enum(e) => {
                let internal = rec_internal(self, &e.name);
                let mut out = e.clone();
                out.name = internal;
                for v in &mut out.variants {
                    for ty in &mut v.fields {
                        *ty = self.rewrite_type(ty)?;
                    }
                }
                Ok(Item::Enum(out))
            }
            Item::Const(c) => {
                let internal = rec_internal(self, &c.name);
                let saved_bounds = std::mem::take(&mut self.bound_names);
                let saved_tps = std::mem::take(&mut self.type_params);
                self.bound_names = HashSet::new();
                self.type_params = HashSet::new();
                let mut out = c.clone();
                out.name = internal;
                if let Some(ty) = &mut out.ty {
                    *ty = self.rewrite_type(ty)?;
                }
                out.value = self.rewrite_expr(&c.value)?;
                self.bound_names = saved_bounds;
                self.type_params = saved_tps;
                Ok(Item::Const(out))
            }
            Item::Trait {
                name,
                methods,
                assoc_types,
                assoc_consts,
                line,
            } => {
                let internal = rec_internal(self, name);
                let mut out_methods = Vec::with_capacity(methods.len());
                for m in methods {
                    let mut m = m.clone();
                    for tp in &mut m.type_params {
                        tp.bounds = self.rewrite_bounds(&tp.bounds);
                    }
                    for p in &mut m.params {
                        p.ty = self.rewrite_type(&p.ty)?;
                    }
                    if let Some(ret) = &mut m.ret {
                        *ret = self.rewrite_type(ret)?;
                    }
                    if let Some(body) = &mut m.body {
                        // The default body is rewritten with the
                        // method's type parameters in scope (like
                        // `rewrite_fn` does for a function body).
                        let saved_tps =
                            std::mem::replace(&mut self.type_params, m.type_params.iter().map(|tp| tp.name.clone()).collect());
                        let mut out_body = Vec::with_capacity(body.len());
                        for stmt in body.iter() {
                            out_body.push(self.rewrite_stmt(stmt)?);
                        }
                        *body = out_body;
                        self.type_params = saved_tps;
                    }
                    out_methods.push(m);
                }
                let mut out_consts = Vec::with_capacity(assoc_consts.len());
                for (cn, ct) in assoc_consts {
                    out_consts.push((cn.clone(), self.rewrite_type(ct)?));
                }
                Ok(Item::Trait {
                    name: internal,
                    methods: out_methods,
                    assoc_types: assoc_types.clone(),
                    assoc_consts: out_consts,
                    line: *line,
                })
            }
            Item::Impl {
                target,
                trait_name,
                methods,
                assoc_types,
                assoc_consts,
                line,
            } => {
                let new_target = self.rewrite_type(target)?;
                let new_trait = match trait_name {
                    Some(t) => Some(self.resolve_trait_path(t).unwrap_or_else(|| t.clone())),
                    None => None,
                };
                // Inherent methods on builtin targets are renamed
                // per package (the generated `__method_i32_x` name
                // carries no package); methods on user types keep
                // their name because the mangled target type in the
                // generated name already disambiguates them. Trait
                // methods are never renamed: they resolve by
                // (mangled trait, target, method), which is already
                // unique per package.
                let builtin_target =
                    trait_name.is_none() && !type_contains_mangled(&new_target);
                let mut out_methods = Vec::with_capacity(methods.len());
                for m in methods {
                    let renamed = if builtin_target {
                        format!("{}__ferra_pkg_{}", m.name, self.cur_pkg())
                    } else {
                        m.name.clone()
                    };
                    out_methods.push(self.rewrite_fn(m, &renamed)?);
                }
                let mut out_assoc_types = Vec::with_capacity(assoc_types.len());
                for (an, at) in assoc_types {
                    out_assoc_types.push((an.clone(), self.rewrite_type(at)?));
                }
                let mut out_assoc_consts = Vec::with_capacity(assoc_consts.len());
                for (cn, ct, cv) in assoc_consts {
                    out_assoc_consts.push((
                        cn.clone(),
                        self.rewrite_type(ct)?,
                        self.rewrite_expr(cv)?,
                    ));
                }
                Ok(Item::Impl {
                    target: new_target,
                    trait_name: new_trait,
                    methods: out_methods,
                    assoc_types: out_assoc_types,
                    assoc_consts: out_assoc_consts,
                    line: *line,
                })
            }
            Item::Mod { .. } => unreachable!("mod items are resolved by the loader"),
        }
    }

    fn rewrite_stmt(&mut self, stmt: &Stmt) -> Result<Stmt, String> {
        match stmt {
            Stmt::Let {
                name,
                mutable,
                ty,
                value,
                line,
            } => Ok(Stmt::Let {
                name: name.clone(),
                mutable: *mutable,
                ty: match ty {
                    Some(t) => Some(self.rewrite_type(t)?),
                    None => None,
                },
                value: match value {
                    Some(v) => Some(self.rewrite_expr(v)?),
                    None => None,
                },
                line: *line,
            }),
            Stmt::LetTuple {
                names,
                mutable,
                ty,
                value,
                line,
            } => Ok(Stmt::LetTuple {
                names: names.clone(),
                mutable: *mutable,
                ty: match ty {
                    Some(t) => Some(self.rewrite_type(t)?),
                    None => None,
                },
                value: self.rewrite_expr(value)?,
                line: *line,
            }),
            Stmt::Return(expr, line) => Ok(Stmt::Return(
                match expr {
                    Some(e) => Some(self.rewrite_expr(e)?),
                    None => None,
                },
                *line,
            )),
            Stmt::Break => Ok(Stmt::Break),
            Stmt::Continue => Ok(Stmt::Continue),
            Stmt::Expr(e, semi, line) => Ok(Stmt::Expr(self.rewrite_expr(e)?, *semi, *line)),
            Stmt::Assign {
                target,
                op,
                value,
                line,
            } => Ok(Stmt::Assign {
                target: Box::new(self.rewrite_expr(target)?),
                op: *op,
                value: self.rewrite_expr(value)?,
                line: *line,
            }),
        }
    }

    fn rewrite_expr(&mut self, expr: &Expr) -> Result<Expr, String> {
        match expr {
            Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Char(_) | Expr::Bool(_) => {
                Ok(expr.clone())
            }
            Expr::Ident(name) => {
                if self.bound_names.contains(name) {
                    return Ok(expr.clone());
                }
                if name.contains("::") {
                    let segs: Vec<String> =
                        name.split("::").map(|s| s.to_string()).collect();
                    return Ok(match self.lookup_qualified(&segs, |k| *k == ItemKind::Const) {
                        Some(ResolvedRef::Item(i)) => Expr::Ident(self.recs[i].internal.clone()),
                        Some(ResolvedRef::Variant(v)) => Expr::Ident(v),
                        // v4.11: a qualified function name used
                        // as a value.
                        None => match self.resolve_fn_path(name, 1)? {
                            Some(resolved) => Expr::Ident(resolved),
                            None => expr.clone(),
                        },
                    });
                }
                // A bare const reference from the current package.
                if let Some(i) =
                    self.lookup_bare(name, |k| *k == ItemKind::Const, 1)?
                {
                    return Ok(Expr::Ident(self.recs[i].internal.clone()));
                }
                // v4.11: a bare function name used as a value
                // (coerced to a `fn` type, or passed to an
                // iterator adapter) mangles like a call does.
                if let Some(resolved) = self.resolve_fn_path(name, 1)? {
                    return Ok(Expr::Ident(resolved));
                }
                Ok(expr.clone())
            }
            Expr::Binary { op, left, right } => Ok(Expr::Binary {
                op: *op,
                left: Box::new(self.rewrite_expr(left)?),
                right: Box::new(self.rewrite_expr(right)?),
            }),
            Expr::Unary { op, expr } => Ok(Expr::Unary {
                op: *op,
                expr: Box::new(self.rewrite_expr(expr)?),
            }),
            Expr::Call { callee, args } => {
                // `std::thread::spawn(worker, arg)`: the first
                // argument is a function reference, not a value.
                if let Expr::Ident(name) = callee.as_ref() {
                    if name == "std::thread::spawn" {
                        let mut new_args = Vec::with_capacity(args.len());
                        for (i, a) in args.iter().enumerate() {
                            if i == 0 {
                                if let Expr::Ident(fn_name) = a {
                                    if let Some(resolved) =
                                        self.resolve_fn_path(fn_name, 1)?
                                    {
                                        new_args.push(Expr::Ident(resolved));
                                        continue;
                                    }
                                }
                            }
                            new_args.push(self.rewrite_expr(a)?);
                        }
                        return Ok(Expr::Call {
                            callee: callee.clone(),
                            args: new_args,
                        });
                    }
                }
                let new_callee = match callee.as_ref() {
                    Expr::Ident(name) if !name.contains('!') => {
                        match self.resolve_fn_path(name, 1)? {
                            Some(resolved) => Expr::Ident(resolved),
                            None => self.rewrite_expr(callee)?,
                        }
                    }
                    Expr::Field { base, name } => {
                        let new_base = self.rewrite_expr(base)?;
                        let new_name =
                            if self.indexes[self.cur_pkg_idx].builtin_impl_methods.contains(name) {
                                format!("{name}__ferra_pkg_{}", self.cur_pkg())
                            } else {
                                name.clone()
                            };
                        Expr::Field {
                            base: Box::new(new_base),
                            name: new_name,
                        }
                    }
                    other => self.rewrite_expr(other)?,
                };
                let mut new_args = Vec::with_capacity(args.len());
                for a in args {
                    new_args.push(self.rewrite_expr(a)?);
                }
                Ok(Expr::Call {
                    callee: Box::new(new_callee),
                    args: new_args,
                })
            }
            Expr::Index { base, index } => Ok(Expr::Index {
                base: Box::new(self.rewrite_expr(base)?),
                index: Box::new(self.rewrite_expr(index)?),
            }),
            Expr::Struct { name, fields } => {
                let new_name = match self.resolve_type_path(name, 1)? {
                    Some(internal) => internal,
                    None => name.clone(),
                };
                let mut new_fields = Vec::with_capacity(fields.len());
                for (fname, fexpr) in fields {
                    new_fields.push((fname.clone(), self.rewrite_expr(fexpr)?));
                }
                Ok(Expr::Struct {
                    name: new_name,
                    fields: new_fields,
                })
            }
            Expr::Field { base, name } => Ok(Expr::Field {
                base: Box::new(self.rewrite_expr(base)?),
                name: name.clone(),
            }),
            Expr::If {
                cond,
                then_branch,
                else_branch,
            } => Ok(Expr::If {
                cond: Box::new(self.rewrite_expr(cond)?),
                then_branch: self.rewrite_stmts(then_branch)?,
                else_branch: match else_branch {
                    Some(e) => Some(Box::new(self.rewrite_expr(e)?)),
                    None => None,
                },
            }),
            Expr::Block(stmts) => Ok(Expr::Block(self.rewrite_stmts(stmts)?)),
            Expr::UnsafeBlock(stmts) => {
                Ok(Expr::UnsafeBlock(self.rewrite_stmts(stmts)?))
            }
            Expr::RawAddr { mutable, place } => Ok(Expr::RawAddr {
                mutable: *mutable,
                place: Box::new(self.rewrite_expr(place)?),
            }),
            Expr::Asm {
                template,
                operands,
                options,
                line,
                col,
            } => {
                let operands = operands
                    .iter()
                    .map(|o| -> Result<AsmOperand, String> { match o {
                        AsmOperand::In { reg, expr } => Ok(AsmOperand::In {
                            reg: reg.clone(),
                            expr: Box::new(self.rewrite_expr(expr)?),
                        }),
                        AsmOperand::Out { reg, place } => Ok(AsmOperand::Out {
                            reg: reg.clone(),
                            place: Box::new(self.rewrite_expr(place)?),
                        }),
                        AsmOperand::InOut { reg, place } => Ok(AsmOperand::InOut {
                            reg: reg.clone(),
                            place: Box::new(self.rewrite_expr(place)?),
                        }),
                        AsmOperand::Const(e) => Ok(AsmOperand::Const(Box::new(
                            self.rewrite_expr(e)?,
                        ))),
                    } })
                    .collect::<Result<_, _>>()?;
                Ok(Expr::Asm {
                    template: template.clone(),
                    operands,
                    options: options.clone(),
                    line: *line,
                    col: *col,
                })
            }
            Expr::Loop(body) => Ok(Expr::Loop(self.rewrite_stmts(body)?)),
            Expr::While { cond, body } => Ok(Expr::While {
                cond: Box::new(self.rewrite_expr(cond)?),
                body: self.rewrite_stmts(body)?,
            }),
            Expr::For { var, iter, body } => Ok(Expr::For {
                var: var.clone(),
                iter: Box::new(self.rewrite_expr(iter)?),
                body: self.rewrite_stmts(body)?,
            }),
            Expr::Match { scrutinee, arms } => {
                let mut new_arms = Vec::with_capacity(arms.len());
                for arm in arms {
                    new_arms.push(crate::ast::MatchArm {
                        pattern: self.rewrite_pattern(&arm.pattern)?,
                        body: self.rewrite_expr(&arm.body)?,
                    });
                }
                Ok(Expr::Match {
                    scrutinee: Box::new(self.rewrite_expr(scrutinee)?),
                    arms: new_arms,
                })
            }
            Expr::Array(elems) => Ok(Expr::Array(
                elems
                    .iter()
                    .map(|e| self.rewrite_expr(e))
                    .collect::<Result<_, _>>()?,
            )),
            Expr::Tuple(elems) => Ok(Expr::Tuple(
                elems
                    .iter()
                    .map(|e| self.rewrite_expr(e))
                    .collect::<Result<_, _>>()?,
            )),
            Expr::Cast { expr, ty } => Ok(Expr::Cast {
                expr: Box::new(self.rewrite_expr(expr)?),
                ty: self.rewrite_type(ty)?,
            }),
            Expr::Try(inner) => Ok(Expr::Try(Box::new(self.rewrite_expr(inner)?))),
            Expr::Await(inner) => {
                Ok(Expr::Await(Box::new(self.rewrite_expr(inner)?)))
            }
            Expr::Range {
                start,
                end,
                inclusive,
            } => Ok(Expr::Range {
                start: Box::new(self.rewrite_expr(start)?),
                end: Box::new(self.rewrite_expr(end)?),
                inclusive: *inclusive,
            }),
            // v4.11: a closure literal — parameter names are
            // bound (collected into `bound_names` before
            // rewriting), annotations rewrite like any type,
            // and the body rewrites in the enclosing scope
            // (captures are enclosing locals, already bound).
            Expr::Closure {
                id,
                params,
                ret,
                body,
                line,
            } => {
                let mut new_params = Vec::with_capacity(params.len());
                for p in params {
                    new_params.push(crate::ast::ClosureParam {
                        name: p.name.clone(),
                        mutable: p.mutable,
                        ty: match &p.ty {
                            Some(t) => Some(self.rewrite_type(t)?),
                            None => None,
                        },
                    });
                }
                Ok(Expr::Closure {
                    id: *id,
                    params: new_params,
                    ret: match ret {
                        Some(t) => Some(self.rewrite_type(t)?),
                        None => None,
                    },
                    body: Box::new(self.rewrite_expr(body)?),
                    line: *line,
                })
            }
        }
    }

    fn rewrite_stmts(&mut self, stmts: &[Stmt]) -> Result<Vec<Stmt>, String> {
        stmts.iter().map(|s| self.rewrite_stmt(s)).collect()
    }

    fn rewrite_pattern(&mut self, pat: &Pattern) -> Result<Pattern, String> {
        match pat {
            Pattern::EnumVariant { name, args } => {
                if name.contains("::") {
                    let segs: Vec<String> =
                        name.split("::").map(|s| s.to_string()).collect();
                    let resolved = self.lookup_qualified(&segs, |k| *k == ItemKind::Fn);
                    let new_name = match resolved {
                        Some(ResolvedRef::Variant(v)) => v,
                        Some(ResolvedRef::Item(i)) => self.recs[i].internal.clone(),
                        None => name.clone(),
                    };
                    let mut new_args = Vec::with_capacity(args.len());
                    for a in args {
                        new_args.push(self.rewrite_pattern(a)?);
                    }
                    return Ok(Pattern::EnumVariant {
                        name: new_name,
                        args: new_args,
                    });
                }
                let mut new_args = Vec::with_capacity(args.len());
                for a in args {
                    new_args.push(self.rewrite_pattern(a)?);
                }
                Ok(Pattern::EnumVariant {
                    name: name.clone(),
                    args: new_args,
                })
            }
            Pattern::Tuple(pats) => Ok(Pattern::Tuple(
                pats.iter()
                    .map(|p| self.rewrite_pattern(p))
                    .collect::<Result<_, _>>()?,
            )),
            _ => Ok(pat.clone()),
        }
    }
}

/// Does a (rewritten) type mention a mangled user type?
fn type_contains_mangled(ty: &Type) -> bool {
    match ty {
        Type::Named(name, args) => {
            name.starts_with("__ferra__") || args.iter().any(type_contains_mangled)
        }
        Type::Ref { inner, .. } => type_contains_mangled(inner),
        Type::RawPtr { inner, .. } => type_contains_mangled(inner),
        Type::Array { inner, .. } | Type::Slice(inner) => type_contains_mangled(inner),
        Type::Tuple(tys) => tys.iter().any(type_contains_mangled),
        Type::Unit => false,
        // v4.0: `dyn Trait` / `impl Trait` name a trait, never a
        // user struct/enum.
        Type::Dyn(_) | Type::ImplTrait(_) => false,
        // v4.11: a `fn` type contains a mangled type when a
        // parameter or the return type does.
        Type::Fn { params, ret } => {
            params.iter().any(type_contains_mangled)
                || type_contains_mangled(ret)
        }
    }
}

/// Collect every name bound inside a list of statements (parameters
/// are added by the caller): `let` / `let (a, b)` names, `for`
/// variables, and match-arm bindings.
fn collect_bound_names_stmts(stmts: &[Stmt], out: &mut HashSet<String>) {
    for stmt in stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                out.insert(name.clone());
                if let Some(v) = value {
                    collect_bound_names_expr(v, out);
                }
            }
            Stmt::LetTuple { names, value, .. } => {
                for n in names {
                    out.insert(n.clone());
                }
                collect_bound_names_expr(value, out);
            }
            Stmt::Return(e, _) => {
                if let Some(e) = e {
                    collect_bound_names_expr(e, out);
                }
            }
            Stmt::Expr(e, _, _) => collect_bound_names_expr(e, out),
            Stmt::Assign { target, value, .. } => {
                collect_bound_names_expr(target, out);
                collect_bound_names_expr(value, out);
            }
            Stmt::Break | Stmt::Continue => {}
        }
    }
}

fn collect_bound_names_expr(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::Block(stmts) | Expr::UnsafeBlock(stmts) => {
            collect_bound_names_stmts(stmts, out)
        }
        Expr::RawAddr { place, .. } => collect_bound_names_expr(place, out),
        Expr::Asm { operands, .. } => {
            for op in operands {
                match op {
                    AsmOperand::In { expr, .. } => collect_bound_names_expr(expr, out),
                    AsmOperand::Out { place, .. } | AsmOperand::InOut { place, .. } => {
                        collect_bound_names_expr(place, out)
                    }
                    AsmOperand::Const(e) => collect_bound_names_expr(e, out),
                }
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_bound_names_stmts(then_branch, out);
            if let Some(e) = else_branch {
                collect_bound_names_expr(e, out);
            }
        }
        Expr::Loop(body) | Expr::While { body, .. } => collect_bound_names_stmts(body, out),
        Expr::For { var, body, .. } => {
            out.insert(var.clone());
            collect_bound_names_stmts(body, out);
        }
        Expr::Match { arms, .. } => {
            for arm in arms {
                collect_bound_names_pattern(&arm.pattern, out);
                collect_bound_names_expr(&arm.body, out);
            }
        }
        // v4.11: a closure literal binds its parameters; the
        // body's own bindings count too (the flat set is an
        // approximation, like the branches above).
        Expr::Closure { params, body, .. } => {
            for p in params {
                out.insert(p.name.clone());
            }
            collect_bound_names_expr(body, out);
        }
        // v4.11: recurse into containers so a closure literal
        // nested in a call argument / tuple / struct field is
        // still found.
        Expr::Call { callee, args } => {
            collect_bound_names_expr(callee, out);
            for a in args {
                collect_bound_names_expr(a, out);
            }
        }
        Expr::Binary { left, right, .. } => {
            collect_bound_names_expr(left, out);
            collect_bound_names_expr(right, out);
        }
        Expr::Unary { expr, .. } => collect_bound_names_expr(expr, out),
        Expr::Tuple(elems) | Expr::Array(elems) => {
            for e in elems {
                collect_bound_names_expr(e, out);
            }
        }
        Expr::Struct { fields, .. } => {
            for (_, e) in fields {
                collect_bound_names_expr(e, out);
            }
        }
        Expr::Field { base, .. } => collect_bound_names_expr(base, out),
        Expr::Index { base, index } => {
            collect_bound_names_expr(base, out);
            collect_bound_names_expr(index, out);
        }
        Expr::Cast { expr, .. } => collect_bound_names_expr(expr, out),
        Expr::Try(inner) | Expr::Await(inner) => {
            collect_bound_names_expr(inner, out)
        }
        _ => {}
    }
}

fn collect_bound_names_pattern(pat: &Pattern, out: &mut HashSet<String>) {
    match pat {
        Pattern::Ident(name) => {
            out.insert(name.clone());
        }
        Pattern::Tuple(pats) => {
            for p in pats {
                collect_bound_names_pattern(p, out);
            }
        }
        Pattern::EnumVariant { args, .. } => {
            for p in args {
                collect_bound_names_pattern(p, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp dir with `main.fer` + `utils.fer`, as the loader sees them.
    fn write_fixture(dir: &Path, main_src: &str, utils_src: &str) -> PathBuf {
        let _ = fs::create_dir_all(dir);
        let main = dir.join("main.fer");
        let utils = dir.join("utils.fer");
        fs::write(&main, main_src).unwrap();
        fs::write(&utils, utils_src).unwrap();
        main
    }

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ferra-mod-{}-{}",
            std::process::id(),
            tag
        ))
    }

    #[test]
    fn loads_pub_fn_from_submodule() {
        let dir = tmp_dir("pub");
        let main = write_fixture(
            &dir,
            "mod utils;\nfn main() { let x = greet(); println!(\"{}\", x); }\n",
            "pub fn greet() -> i32 { 7 }\nfn secret() -> i32 { 8 }\n",
        );
        let prog = load_program(&main).unwrap();
        assert_eq!(prog.items.len(), 3); // main + greet + secret
        assert_eq!(prog.visibility["greet"].module, "utils");
        assert!(prog.visibility["greet"].public);
        assert_eq!(prog.visibility["secret"].module, "utils");
        assert!(!prog.visibility["secret"].public);
        assert_eq!(prog.visibility["main"].module, "");
        assert!(!prog.visibility["main"].public);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_module_is_an_error() {
        let dir = tmp_dir("missing");
        let _ = fs::create_dir_all(&dir);
        let main = dir.join("main.fer");
        fs::write(&main, "mod nope;\nfn main() {}\n").unwrap();
        let err = load_program(&main).unwrap_err();
        assert!(err.contains("cannot find module `nope`"), "{err}");
        assert!(err.contains("nope.fer"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn circular_modules_are_an_error() {
        let dir = tmp_dir("cycle");
        let _ = fs::create_dir_all(&dir);
        let a = dir.join("a.fer");
        let b = dir.join("b.fer");
        fs::write(&a, "mod b;\nfn fa() {}\n").unwrap();
        fs::write(&b, "mod a;\nfn fb() {}\n").unwrap();
        let err = load_program(&a).unwrap_err();
        assert!(err.contains("circular module dependency"), "{err}");
        assert!(err.contains("a.fer"), "{err}");
        assert!(err.contains("b.fer"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn module_loaded_once() {
        let dir = tmp_dir("once");
        let _ = fs::create_dir_all(&dir);
        let main = dir.join("main.fer");
        let sub = dir.join("sub.fer");
        let utils = dir.join("utils.fer");
        fs::write(&main, "mod utils;\nmod sub;\nfn main() {}\n").unwrap();
        fs::write(&sub, "mod utils;\nfn fs() {}\n").unwrap();
        fs::write(&utils, "pub fn g() -> i32 { 1 }\n").unwrap();
        let prog = load_program(&main).unwrap();
        // main + fs + g (utils merged once, not twice).
        assert_eq!(prog.items.len(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_module_resolves_relative_to_its_own_dir() {
        // main.fer declares `mod sub;` -> dir/sub.fer; sub.fer
        // declares `mod inner;` -> dir/inner.fer (the directory of
        // sub.fer, not of main.fer).
        let dir = tmp_dir("nested");
        let _ = fs::create_dir_all(&dir);
        let main = dir.join("main.fer");
        fs::write(&main, "mod sub;\nfn main() {}\n").unwrap();
        fs::write(&dir.join("sub.fer"), "mod inner;\nfn fs() {}\n").unwrap();
        fs::write(&dir.join("inner.fer"), "pub fn gi() -> i32 { 2 }\n").unwrap();
        let prog = load_program(&main).unwrap();
        assert_eq!(prog.items.len(), 3);
        assert_eq!(prog.visibility["gi"].module, "sub::inner");
        assert!(prog.visibility["gi"].public);
        let _ = fs::remove_dir_all(&dir);
    }

    // ---------- v2.0 project tests ----------

    fn proj_tmp(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ferra-proj-{}-{tag}", std::process::id()))
    }

    /// Write a package: `ferra.toml` + `src/lib.fer` and/or
    /// `src/main.fer`. Returns the package dir.
    fn write_pkg_dir(
        base: &Path,
        name: &str,
        lib_src: Option<&str>,
        main_src: Option<&str>,
        extra: &[(&str, &str)],
    ) -> PathBuf {
        let dir = base.join(name);
        let _ = fs::create_dir_all(dir.join("src"));
        let mut toml = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
        if lib_src.is_some() {
            toml.push_str("\n[lib]\n");
            fs::write(dir.join("src/lib.fer"), lib_src.unwrap()).unwrap();
        }
        if let Some(m) = main_src {
            fs::write(dir.join("src/main.fer"), m).unwrap();
        }
        for (rel, src) in extra {
            let p = dir.join(rel);
            let _ = fs::create_dir_all(p.parent().unwrap());
            fs::write(p, src).unwrap();
        }
        fs::write(dir.join("ferra.toml"), toml).unwrap();
        dir
    }

    fn canon(p: &Path) -> PathBuf {
        fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
    }

    fn pkg_root(dir: &Path, pkg: &str, orig: &str, lib: bool, main_target: bool, deps: &[&str]) -> ProjectPackage {
        ProjectPackage {
            root: dir.join(if lib { "src/lib.fer" } else { "src/main.fer" }),
            pkg: pkg.to_string(),
            pkg_orig: orig.to_string(),
            pkg_dir: canon(dir),
            is_lib: lib,
            is_main_target: main_target,
            direct_deps: deps.iter().map(|s| s.to_string()).collect(),
            enabled_features: Vec::new(),
            declared_features: vec!["default".to_string()],
            disabled_deps: Vec::new(),
            keep_tests: false,
        }
    }

    #[test]
    fn project_two_packages_may_define_double() {
        // §5.6 / T4 at the loader level: both libraries define
        // `double`; the app calls both qualified.
        let base = proj_tmp("double");
        let _ = fs::remove_dir_all(&base);
        let tu = write_pkg_dir(
            &base,
            "text-utils",
            Some("pub fn double(x: i32) -> i32 { x * 2 }\n"),
            None,
            &[],
        );
        let me = write_pkg_dir(
            &base,
            "math-extra",
            Some("pub fn double(x: i32) -> i32 { x * 2 + 1 }\n"),
            None,
            &[],
        );
        let app = write_pkg_dir(
            &base,
            "app",
            None,
            Some("fn main() { println!(\"{}\", text_utils::double(21)); println!(\"{}\", math_extra::double(21)); }\n"),
            &[],
        );
        let prog = load_project(&[
            pkg_root(&tu, "text_utils", "text-utils", true, false, &[]),
            pkg_root(&me, "math_extra", "math-extra", true, false, &[]),
            pkg_root(&app, "app", "app", false, true, &["text_utils", "math_extra"]),
        ])
        .unwrap();
        // Both `double`s exist under distinct internal names, and
        // `main` kept its name.
        let names: Vec<&str> = prog
            .items
            .iter()
            .map(|i| match i {
                Item::Fn(f) => f.name.as_str(),
                _ => "?",
            })
            .collect();
        assert!(names.contains(&"__ferra__text_utils__double"), "{names:?}");
        assert!(names.contains(&"__ferra__math_extra__double"), "{names:?}");
        assert!(names.contains(&"main"), "{names:?}");
        assert_eq!(
            prog.display_names["__ferra__text_utils__double"],
            "text_utils::double"
        );
        assert_eq!(
            prog.visibility["__ferra__text_utils__double"].package, "text_utils"
        );
        assert!(prog.visibility["__ferra__text_utils__double"].public);
        // The app's main body calls the mangled names.
        let main_body = format!("{:?}", prog.items);
        assert!(main_body.contains("__ferra__text_utils__double"), "{main_body}");
        assert!(main_body.contains("__ferra__math_extra__double"), "{main_body}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn project_bare_name_resolves_within_package() {
        // A bare call finds the same package's item in another
        // module; a struct type from the same package resolves too.
        let base = proj_tmp("bare");
        let _ = fs::remove_dir_all(&base);
        let app = write_pkg_dir(
            &base,
            "app",
            None,
            Some("mod util;\nstruct Point { x: i32, y: i32 }\nfn main() { let p = Point { x: 1, y: 2 }; println!(\"{}\", helper(p.x)); }\n"),
            &[("src/util.fer", "pub fn helper(x: i32) -> i32 { x + 1 }\n")],
        );
        let prog = load_project(&[pkg_root(&app, "app", "app", false, true, &[])]).unwrap();
        let names: Vec<String> = prog
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Fn(f) => Some(f.name.clone()),
                Item::Struct(s) => Some(s.name.clone()),
                _ => None,
            })
            .collect();
        assert!(names.contains(&"__ferra__app__util__helper".to_string()), "{names:?}");
        assert!(names.contains(&"__ferra__app__Point".to_string()), "{names:?}");
        assert!(names.contains(&"main".to_string()), "{names:?}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn project_ambiguous_bare_name_is_error() {
        let base = proj_tmp("ambig");
        let _ = fs::remove_dir_all(&base);
        let app = write_pkg_dir(
            &base,
            "app",
            None,
            Some("mod cli;\nmod net;\nfn main() { println!(\"{}\", helper()); }\n"),
            &[
                ("src/cli.fer", "pub fn helper() -> i32 { 1 }\n"),
                ("src/net.fer", "pub fn helper() -> i32 { 2 }\n"),
            ],
        );
        let err = load_project(&[pkg_root(&app, "app", "app", false, true, &[])]).unwrap_err();
        assert!(
            err.contains("error: ambiguous name 'helper'"),
            "{err}"
        );
        assert!(err.contains("app::cli::helper"), "{err}");
        assert!(err.contains("app::net::helper"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn project_library_main_is_error() {
        let base = proj_tmp("libmain");
        let _ = fs::remove_dir_all(&base);
        let lib = write_pkg_dir(
            &base,
            "text-utils",
            Some("fn main() {}\npub fn f() -> i32 { 1 }\n"),
            None,
            &[],
        );
        let err = load_project(&[pkg_root(&lib, "text_utils", "text-utils", true, false, &[])]).unwrap_err();
        assert!(
            err.contains("error: library package 'text-utils' defines fn main in src/lib.fer:1:1"),
            "{err}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn project_module_outside_package_is_error() {
        // A `mod` file reached through a symlink that points
        // outside the package directory is rejected (§3.4).
        let base = proj_tmp("escape");
        let _ = fs::remove_dir_all(&base);
        let outside = base.join("outside.fer");
        let _ = fs::create_dir_all(&base);
        fs::write(&outside, "pub fn f() -> i32 { 1 }\n").unwrap();
        let app = write_pkg_dir(
            &base,
            "app",
            None,
            Some("mod other;\nfn main() { println!(\"{}\", f()); }\n"),
            &[],
        );
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, app.join("src/other.fer")).unwrap();
        let err = load_project(&[pkg_root(&app, "app", "app", false, true, &[])]);
        #[cfg(unix)]
        {
            let err = err.unwrap_err();
            assert!(
                err.contains("resolves outside the package directory"),
                "{err}"
            );
            assert!(err.contains("use a [dependencies] entry instead"), "{err}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn project_internal_collision_is_error() {
        // A root item literally named `__ferra__text_utils__double`
        // mangles to the same internal name as `double` in a module
        // literally named `__ferra__text_utils` (§5.2).
        let base = proj_tmp("collision");
        let _ = fs::remove_dir_all(&base);
        let lib = write_pkg_dir(
            &base,
            "text-utils",
            Some("mod __ferra__text_utils;\npub fn __ferra__text_utils__double(x: i32) -> i32 { x }\n"),
            None,
            &[("src/__ferra__text_utils.fer", "pub fn double(x: i32) -> i32 { x }\n")],
        );
        let err = load_project(&[pkg_root(&lib, "text_utils", "text-utils", true, false, &[])]).unwrap_err();
        assert!(err.contains("internal name collision"), "{err}");
        assert!(err.contains("__ferra__text_utils__double"), "{err}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn project_qualified_struct_type_across_packages() {
        let base = proj_tmp("qtype");
        let _ = fs::remove_dir_all(&base);
        let lib = write_pkg_dir(
            &base,
            "text-utils",
            Some("pub struct Config { x: i32 }\npub fn make() -> Config { Config { x: 7 } }\npub fn get(c: Config) -> i32 { c.x }\n"),
            None,
            &[],
        );
        let app = write_pkg_dir(
            &base,
            "app",
            None,
            Some("fn main() { let c: text_utils::Config = text_utils::make(); println!(\"{}\", text_utils::get(c)); }\n"),
            &[],
        );
        let prog = load_project(&[
            pkg_root(&lib, "text_utils", "text-utils", true, false, &[]),
            pkg_root(&app, "app", "app", false, true, &["text_utils"]),
        ])
        .unwrap();
        let names: Vec<String> = prog
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Struct(s) => Some(s.name.clone()),
                _ => None,
            })
            .collect();
        assert!(names.contains(&"__ferra__text_utils__Config".to_string()), "{names:?}");
        // The app's `let` annotation and calls were rewritten to
        // the mangled type / function names.
        let dumped = format!("{prog:?}");
        assert!(dumped.contains("__ferra__text_utils__Config"), "{dumped}");
        assert!(dumped.contains("__ferra__text_utils__make"), "{dumped}");
        assert!(dumped.contains("__ferra__text_utils__get"), "{dumped}");
        let _ = fs::remove_dir_all(&base);
    }
}
