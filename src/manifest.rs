// Ferra manifest parser — v2.0 package manager (docs/design/V2.0.md §2).
//
// Hand-written TOML-subset parser (std only — Cargo.toml has no
// dependencies). Parses exactly the six sections `[package]`,
// `[dependencies]`, `[features]`, `[lib]`, `[[bin]]`, `[workspace]`;
// values are double-quoted strings, booleans, arrays of
// double-quoted strings, or inline tables (dependency values only,
// whose values may themselves be strings, booleans, or string
// arrays — v4.3.1 `optional` / `features` / `default-features`,
// docs/design/V4.3.1.md §2-§3). Everything else is an error with
// a line number: `error: invalid ferra.toml at <path>:<line>: <reason>`.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

/// A semver version `MAJOR.MINOR.PATCH` (no prerelease / build
/// metadata in v2.0 — see docs/design/V2.0.md §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    pub fn new(major: u64, minor: u64, patch: u64) -> Self {
        Version { major, minor, patch }
    }

    /// Parse a strict `MAJOR.MINOR.PATCH`. `path`/`line` are used
    /// only for the error message. Prerelease/build metadata is the
    /// §4.3 error, not a generic parse error.
    pub fn parse(s: &str, path: &Path, line: usize) -> Result<Version, String> {
        if s.contains('-') || s.contains('+') {
            return Err(format!(
                "error: version '{s}' in ferra.toml at {}:{line}: prerelease versions are not supported in v2.0",
                path.display()
            ));
        }
        let parts: Vec<&str> = s.split('.').collect();
        if parts.len() != 3
            || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(format!(
                "error: invalid ferra.toml at {}:{line}: version '{s}' is not valid semver MAJOR.MINOR.PATCH",
                path.display()
            ));
        }
        let nums: Vec<u64> = parts.iter().map(|p| p.parse().unwrap_or(0)).collect();
        Ok(Version::new(nums[0], nums[1], nums[2]))
    }

    /// Parse a partial version (`"1"`, `"1.3"`, `"1.3.2"`) as used
    /// by the `[package] ferra` minimum-compiler field (§7).
    /// Missing components default to 0.
    pub fn parse_partial(s: &str) -> Option<Version> {
        if s.contains('-') || s.contains('+') {
            return None;
        }
        let parts: Vec<&str> = s.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        if parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
            return None;
        }
        let mut nums = [0u64; 3];
        for (i, p) in parts.iter().enumerate() {
            nums[i] = p.parse().ok()?;
        }
        Some(Version::new(nums[0], nums[1], nums[2]))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// A version requirement (§4.3): caret (`^x.y.z`, or bare `x.y.z`
/// which means caret), exact (`=x.y.z`), or absent (any version).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionReq {
    pub kind: ReqKind,
    pub version: Version,
    /// The requirement as written in the manifest (e.g. `^0.2.0`).
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReqKind {
    Caret,
    Exact,
}

impl VersionReq {
    /// Parse a requirement string. `dep_name`, `path` and `line`
    /// are used only for the error message (§4.3 exact wording).
    pub fn parse(s: &str, dep_name: &str, path: &Path, line: usize) -> Result<VersionReq, String> {
        let unsupported = || {
            format!(
                "error: unsupported version requirement '{s}' for '{dep_name}' in ferra.toml at {}:{line}: supported forms are '^x.y.z', '=x.y.z', 'x.y.z' (caret), or no version (any)",
                path.display()
            )
        };
        if let Some(rest) = s.strip_prefix('=') {
            let v = Version::parse(rest, path, line).map_err(|_| unsupported())?;
            return Ok(VersionReq {
                kind: ReqKind::Exact,
                version: v,
                text: s.to_string(),
            });
        }
        if let Some(rest) = s.strip_prefix('^') {
            let v = Version::parse(rest, path, line).map_err(|_| unsupported())?;
            return Ok(VersionReq {
                kind: ReqKind::Caret,
                version: v,
                text: s.to_string(),
            });
        }
        // Bare `x.y.z` means caret (Cargo-style default).
        match Version::parse(s, path, line) {
            Ok(v) => Ok(VersionReq {
                kind: ReqKind::Caret,
                version: v,
                text: format!("^{s}"),
            }),
            Err(_) => Err(unsupported()),
        }
    }

    /// The half-open range `[lo, hi)` this requirement accepts.
    /// Caret rules (§4.3): the leftmost non-zero component is fixed.
    pub fn range(&self) -> (Version, Version) {
        let v = self.version;
        match self.kind {
            ReqKind::Exact => (v, Version::new(v.major, v.minor, v.patch + 1)),
            ReqKind::Caret => {
                let hi = if v.major > 0 {
                    Version::new(v.major + 1, 0, 0)
                } else if v.minor > 0 {
                    Version::new(0, v.minor + 1, 0)
                } else {
                    Version::new(0, 0, v.patch + 1)
                };
                (v, hi)
            }
        }
    }

    pub fn satisfies(&self, v: &Version) -> bool {
        let (lo, hi) = self.range();
        *v >= lo && *v < hi
    }

    /// Do two requirements admit any common version? (Used for the
    /// §4.3 conflict error: disjoint requirements can never be
    /// satisfied by one version.)
    pub fn overlaps(&self, other: &VersionReq) -> bool {
        let (lo1, hi1) = self.range();
        let (lo2, hi2) = other.range();
        lo1 < hi2 && lo2 < hi1
    }
}

/// One `[dependencies]` entry (§2.4, extended in v3.4 —
/// docs/design/V3.4.md §3.1: exactly one source kind).
#[derive(Debug, Clone)]
pub struct Dependency {
    pub name: String,
    /// v2.0 path dependency (`None` for registry/git deps).
    pub path: Option<String>,
    pub version: Option<VersionReq>,
    /// v3.4 registry dependency: the registry URL/path as
    /// written (`None` = the default registry).
    pub registry: Option<String>,
    /// v3.4 git dependency: the git URL.
    pub git: Option<String>,
    /// v3.4 git ref: exactly one of these may be set.
    pub git_rev: Option<String>,
    pub git_tag: Option<String>,
    pub git_branch: Option<String>,
    /// v4.3.1: `optional = true` — the dependency is resolved
    /// only when an enabled feature turns it on via `dep:<name>`
    /// or a strong `<name>/<feature>` reference
    /// (docs/design/V4.3.1.md §3). No implicit feature is created.
    pub optional: bool,
    /// v4.3.1: `features = [...]` — features of the dependency
    /// this edge requests whenever it is included (§4).
    pub features: Vec<String>,
    /// v4.3.1: `default-features = false` — this edge does not
    /// enable the dependency's `default` feature (§4).
    pub default_features: bool,
    pub line: usize,
}

/// One `[features]` entry (v4.3.1, docs/design/V4.3.1.md §2):
/// enabling `name` enables each entry of `enables`, where an entry
/// is a plain feature name, `dep:<dependency>`,
/// `<dependency>/<feature>`, or `<dependency>?/<feature>`.
#[derive(Debug, Clone)]
pub struct Feature {
    pub name: String,
    pub enables: Vec<String>,
    pub line: usize,
}

/// Is `name` a valid feature name (§2.1: `[a-z][a-z0-9_-]*`,
/// at most 64 characters)?
pub fn is_valid_feature_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .next()
            .map(|b| b.is_ascii_lowercase())
            .unwrap_or(false)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

impl Dependency {
    /// True for a v2.0 path dependency.
    pub fn is_path(&self) -> bool {
        self.path.is_some()
    }

    /// True for a v3.4 registry dependency (a version
    /// requirement with no `path` and no `git`).
    pub fn is_registry(&self) -> bool {
        self.path.is_none() && self.git.is_none() && self.version.is_some()
    }

    /// True for a v3.4 git dependency.
    pub fn is_git(&self) -> bool {
        self.git.is_some()
    }

    /// The git ref as written (`rev`, `tag`, or `branch`
    /// value), or `"HEAD"` when none was given. The second
    /// element is true when the ref is a pinned `rev`
    /// (immutable, never re-fetched — docs/design/V3.4.md §8).
    pub fn git_ref(&self) -> (String, bool) {
        if let Some(r) = &self.git_rev {
            (r.clone(), true)
        } else if let Some(t) = &self.git_tag {
            (t.clone(), false)
        } else if let Some(b) = &self.git_branch {
            (b.clone(), false)
        } else {
            ("HEAD".to_string(), false)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LibTarget {
    pub name: Option<String>,
    pub path: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct BinTarget {
    pub name: String,
    pub path: Option<String>,
    pub line: usize,
}

/// A parsed `ferra.toml` (§2).
#[derive(Debug, Clone)]
pub struct Manifest {
    pub name: String,
    pub version: Version,
    pub edition: String,
    /// Raw `[package] ferra` minimum-compiler string, e.g. `"1.3"`.
    pub ferra: Option<String>,
    pub authors: Vec<String>,
    pub description: Option<String>,
    pub dependencies: Vec<Dependency>,
    /// v4.3.1: `[features]` declarations, in manifest order.
    /// `default` is always a declared feature (§2.1) even when it
    /// does not appear here.
    pub features: Vec<Feature>,
    pub lib: Option<LibTarget>,
    pub bins: Vec<BinTarget>,
    /// `None` when the manifest has no `[workspace]` section.
    pub workspace_members: Option<Vec<String>>,
    /// False for a virtual workspace manifest (`[workspace]` only).
    pub has_package: bool,
    /// v3.1.0: `freestanding = true` in `[package]` — the package
    /// builds for `--target freestanding-x86_64` (see docs/design/V3.1.md §1).
    pub freestanding: bool,
    /// `[windows] icon = "x.ico"`: embedded as `.rsrc` (RT_GROUP_ICON id 1)
    /// in the windows-x86_64 exe; relative to the manifest directory.
    /// Ignored on other targets.
    pub windows_icon: Option<String>,
    /// Path of the manifest file, as passed to the parser.
    pub path: PathBuf,
    /// Directory containing the manifest.
    pub dir: PathBuf,
    /// Line of the `[package]` section header (0 when absent).
    pub package_line: usize,
}

impl Manifest {
    /// Normalized package name: hyphens → underscores (§2.3).
    pub fn normalized_name(&self) -> String {
        normalize_name(&self.name)
    }

    /// Library target name after normalization (§2.5): the explicit
    /// `[lib] name`, else the package name with `-` → `_`.
    pub fn lib_name(&self) -> String {
        match &self.lib {
            Some(l) => match &l.name {
                Some(n) => normalize_name(n),
                None => self.normalized_name(),
            },
            None => self.normalized_name(),
        }
    }

    /// Library target path, relative to the package directory.
    pub fn lib_path(&self) -> String {
        match &self.lib {
            Some(l) => l.path.clone().unwrap_or_else(|| "src/lib.fer".to_string()),
            None => "src/lib.fer".to_string(),
        }
    }

    /// Binary targets as (name, path relative to the package dir).
    /// A manifest with neither `[lib]` nor any `[[bin]]` is a binary
    /// package with one implicit bin (§2.5).
    pub fn bin_targets(&self) -> Vec<(String, String)> {
        if !self.bins.is_empty() {
            return self
                .bins
                .iter()
                .map(|b| {
                    let path = b.path.clone().unwrap_or_else(|| {
                        format!("src/bin/{}.fer", b.name)
                    });
                    (b.name.clone(), path)
                })
                .collect();
        }
        if self.lib.is_some() {
            return Vec::new();
        }
        vec![(self.normalized_name(), "src/main.fer".to_string())]
    }

    pub fn has_lib(&self) -> bool {
        self.lib.is_some()
    }

    /// Every declared feature name, sorted, always including
    /// `default` (v4.3.1 §2.1).
    pub fn declared_features(&self) -> Vec<String> {
        let mut names: Vec<String> = self.features.iter().map(|f| f.name.clone()).collect();
        if !names.iter().any(|n| n == "default") {
            names.push("default".to_string());
        }
        names.sort();
        names
    }

    /// Does this package declare feature `name`? (`default`
    /// always counts.)
    pub fn declares_feature(&self, name: &str) -> bool {
        name == "default" || self.features.iter().any(|f| f.name == name)
    }

    /// What enabling feature `name` enables (§2.2). Empty for an
    /// undeclared `default` and for unknown names (callers
    /// validate names before relying on this).
    pub fn feature_enables(&self, name: &str) -> &[String] {
        match self.features.iter().find(|f| f.name == name) {
            Some(f) => &f.enables,
            None => &[],
        }
    }
}

/// Hyphens → underscores (§2.3, §5.1).
pub fn normalize_name(name: &str) -> String {
    name.replace('-', "_")
}

/// Validate a package name (§2.3). Returns the full `error: ...`
/// message on failure (the caller supplies the manifest path and
/// the line of the `name` key).
pub fn validate_package_name(name: &str, path: &Path, line: usize) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .next()
            .map(|b| b.is_ascii_lowercase())
            .unwrap_or(false)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !ok {
        return Err(format!(
            "error: invalid package name '{name}' in ferra.toml at {}:{line}: package names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'",
            path.display()
        ));
    }
    if name == "std" {
        return Err(format!(
            "error: package name 'std' is reserved in ferra.toml at {}:{line}",
            path.display()
        ));
    }
    Ok(())
}

/// Is `name` a valid Ferra identifier (used for `[lib] name`)?
pub fn is_valid_ident(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .next()
            .map(|b| b.is_ascii_alphabetic() || b == b'_')
            .unwrap_or(false)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

// ---------- TOML-subset parser ----------

#[derive(Debug, Clone)]
enum Value {
    Str(String),
    /// v3.1.0: a bare `true` / `false` value (`freestanding`).
    Bool(bool),
    StrArray(Vec<String>),
    /// Inline table: (key, value, line). Values may be strings,
    /// booleans, or string arrays (v4.3.1 dependency keys).
    Table(Vec<(String, TableValue, usize)>),
}

/// One value inside a dependency inline table.
#[derive(Debug, Clone)]
enum TableValue {
    Str(String),
    Bool(bool),
    StrArray(Vec<String>),
}

#[derive(Debug)]
struct Section {
    name: String,
    is_array: bool,
    line: usize,
    entries: Vec<(String, Value, usize)>,
}

fn parse_error(path: &Path, line: usize, reason: &str) -> String {
    format!(
        "error: invalid ferra.toml at {}:{line}: {reason}",
        path.display()
    )
}

/// Strip a `#` comment that is outside a double-quoted string.
fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
        } else if c == '"' {
            in_str = true;
        } else if c == '#' {
            return line[..i].trim_end();
        }
    }
    line
}

fn parse_quoted(s: &str, path: &Path, line: usize) -> Result<(String, usize), String> {
    // `s` starts at the opening quote. Returns (value, bytes used).
    let mut out = String::new();
    let mut chars = s.char_indices().peekable();
    chars.next(); // opening quote
    loop {
        let Some((i, c)) = chars.next() else {
            return Err(parse_error(path, line, "unterminated string"));
        };
        match c {
            '"' => return Ok((out, i + 1)),
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, 't')) => out.push('\t'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, '"')) => out.push('"'),
                Some((_, other)) => {
                    return Err(parse_error(
                        path,
                        line,
                        &format!("unsupported escape '\\{other}' in string"),
                    ))
                }
                None => return Err(parse_error(path, line, "unterminated string")),
            },
            _ => out.push(c),
        }
    }
}

/// Parse `["a", "b"]` (already joined onto one line) into its
/// string items. Trailing commas are allowed.
fn parse_str_array(s: &str, path: &Path, line: usize) -> Result<Vec<String>, String> {
    let rest = s
        .strip_prefix('[')
        .ok_or_else(|| parse_error(path, line, "expected an array of strings"))?;
    let inner = rest.trim_end();
    let inner = inner
        .strip_suffix(']')
        .ok_or_else(|| parse_error(path, line, "unterminated array"))?;
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut rest = inner;
    loop {
        let rest_t = rest.trim_start();
        if !rest_t.starts_with('"') {
            return Err(parse_error(
                path,
                line,
                "array items must be double-quoted strings",
            ));
        }
        let (v, used) = parse_quoted(rest_t, path, line)?;
        items.push(v);
        let after = rest_t[used..].trim_start();
        if after.is_empty() {
            break;
        }
        if let Some(a) = after.strip_prefix(',') {
            rest = a;
            if rest.trim().is_empty() {
                break; // trailing comma
            }
            continue;
        }
        return Err(parse_error(path, line, "expected ',' between array items"));
    }
    Ok(items)
}

/// Split an inline table body on top-level commas: commas inside
/// double-quoted strings or inside a `[...]` array value (v4.3.1
/// `features = ["a", "b"]`) do not split.
fn split_inline_table(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut escaped = false;
    let mut depth = 0usize;
    for c in inner.chars() {
        if in_str {
            cur.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                cur.push(c);
            }
            '[' => {
                depth += 1;
                cur.push(c);
            }
            ']' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

fn parse_value(
    s: &str,
    path: &Path,
    line: usize,
    allow_table: bool,
) -> Result<Value, String> {
    let s = s.trim();
    if s.starts_with('"') {
        let (v, used) = parse_quoted(s, path, line)?;
        if !s[used..].trim().is_empty() {
            return Err(parse_error(path, line, "unexpected text after string value"));
        }
        return Ok(Value::Str(v));
    }
    if s.starts_with('[') {
        // Array of double-quoted strings (single line here; the
        // caller joins multi-line arrays before calling).
        return Ok(Value::StrArray(parse_str_array(s, path, line)?));
    }
    if s == "true" || s == "false" {
        return Ok(Value::Bool(s == "true"));
    }
    if s.starts_with('{') {
        if !allow_table {
            return Err(parse_error(
                path,
                line,
                "inline tables are only allowed as dependency values in [dependencies]",
            ));
        }
        let inner = s
            .strip_suffix('}')
            .ok_or_else(|| parse_error(path, line, "unterminated inline table"))?;
        let inner = inner[1..].trim();
        let mut entries = Vec::new();
        if !inner.is_empty() {
            for part in split_inline_table(inner) {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let (k, v) = part.split_once('=').ok_or_else(|| {
                    parse_error(path, line, "expected 'key = \"value\"' in inline table")
                })?;
                let k = k.trim();
                let v = v.trim();
                if k.is_empty()
                    || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(parse_error(path, line, &format!("invalid key '{k}' in inline table")));
                }
                // v4.3.1: values may be strings, booleans
                // (`optional`, `default-features`), or string
                // arrays (`features`).
                let val = if v.starts_with('"') {
                    let (val, used) = parse_quoted(v, path, line)?;
                    if !v[used..].trim().is_empty() {
                        return Err(parse_error(path, line, "unexpected text after string value"));
                    }
                    TableValue::Str(val)
                } else if v == "true" || v == "false" {
                    TableValue::Bool(v == "true")
                } else if v.starts_with('[') {
                    TableValue::StrArray(parse_str_array(v, path, line)?)
                } else {
                    return Err(parse_error(
                        path,
                        line,
                        "inline table values must be double-quoted strings, booleans, or arrays of strings",
                    ));
                };
                if entries.iter().any(|(ek, _, _): &(String, TableValue, usize)| ek == k) {
                    return Err(parse_error(path, line, &format!("duplicate key '{k}' in inline table")));
                }
                entries.push((k.to_string(), val, line));
            }
        }
        return Ok(Value::Table(entries));
    }
    Err(parse_error(
        path,
        line,
        &format!(
            "unsupported value '{s}': only double-quoted strings, booleans, arrays of strings, and inline tables are supported"
        ),
    ))
}

/// Parse the raw sections of a manifest file.
fn parse_sections(text: &str, path: &Path) -> Result<Vec<Section>, String> {
    let mut sections: Vec<Section> = Vec::new();
    // The file starts in an implicit "no section" state; a key/value
    // line before any section is an error.
    let mut cur: Option<usize> = None;
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let lineno = i + 1;
        let raw = lines[i];
        let line = strip_comment(raw).trim();
        i += 1;
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let (is_array, name) = if let Some(rest) = line.strip_prefix("[[") {
                let name = rest.strip_suffix("]]").ok_or_else(|| {
                    parse_error(path, lineno, "malformed section header (expected '[[name]]')")
                })?;
                (true, name.trim().to_string())
            } else {
                let name = line.strip_suffix(']').ok_or_else(|| {
                    parse_error(path, lineno, "malformed section header (expected '[name]')")
                })?;
                (false, name[1..].trim().to_string())
            };
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
                return Err(parse_error(path, lineno, &format!("invalid section name '[{name}]'")));
            }
            match name.as_str() {
                "package" | "dependencies" | "features" | "lib" | "bin" | "workspace" | "windows" => {}
                _ => {
                    return Err(parse_error(
                        path,
                        lineno,
                        &format!("unknown section '[{name}]'"),
                    ))
                }
            }
            if is_array && name != "bin" {
                return Err(parse_error(
                    path,
                    lineno,
                    &format!("section '[[{name}]]' is not supported; only '[[bin]]' may repeat"),
                ));
            }
            if !is_array && sections.iter().any(|s: &Section| s.name == name && !s.is_array) {
                return Err(parse_error(
                    path,
                    lineno,
                    &format!("duplicate section '[{name}]'"),
                ));
            }
            sections.push(Section {
                name,
                is_array,
                line: lineno,
                entries: Vec::new(),
            });
            cur = Some(sections.len() - 1);
            continue;
        }
        // Key/value line.
        let Some(idx) = cur else {
            return Err(parse_error(
                path,
                lineno,
                "key/value line before any section; expected a section header like '[package]'",
            ));
        };
        let (key, value_text) = line.split_once('=').ok_or_else(|| {
            parse_error(path, lineno, &format!("expected 'key = value', found '{line}'"))
        })?;
        let key = key.trim();
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            if key.contains('.') {
                return Err(parse_error(path, lineno, "dotted keys (e.g. 'a.b = 1') are not supported"));
            }
            return Err(parse_error(path, lineno, &format!("invalid key '{key}'")));
        }
        if sections[idx].entries.iter().any(|(k, _, _)| k == key) {
            return Err(parse_error(
                path,
                lineno,
                &format!("duplicate key '{key}'"),
            ));
        }
        // Join a multi-line array value.
        let mut value_text = value_text.trim().to_string();
        let mut value_line = lineno;
        if value_text.starts_with('[') && !value_text.contains(']') {
            let mut joined = value_text.clone();
            while i < lines.len() {
                let next = strip_comment(lines[i]).trim();
                value_line = i + 1;
                i += 1;
                if next.is_empty() {
                    continue;
                }
                joined.push(' ');
                joined.push_str(next);
                if next.contains(']') {
                    break;
                }
            }
            value_text = joined;
        }
        let allow_table = sections[idx].name == "dependencies";
        let value = parse_value(&value_text, path, value_line, allow_table)?;
        sections[idx].entries.push((key.to_string(), value, lineno));
    }
    Ok(sections)
}

fn section<'a>(sections: &'a [Section], name: &str) -> Option<&'a Section> {
    sections.iter().find(|s| s.name == name && !s.is_array)
}

fn get_str<'a>(
    sec: &'a Section,
    key: &str,
    path: &Path,
) -> Result<Option<(&'a str, usize)>, String> {
    for (k, v, line) in &sec.entries {
        if k == key {
            return match v {
                Value::Str(s) => Ok(Some((s.as_str(), *line))),
                _ => Err(parse_error(
                    path,
                    *line,
                    &format!("key '{key}' must be a double-quoted string"),
                )),
            };
        }
    }
    Ok(None)
}

fn get_bool(
    sec: &Section,
    key: &str,
    path: &Path,
) -> Result<Option<(bool, usize)>, String> {
    for (k, v, line) in &sec.entries {
        if k == key {
            return match v {
                Value::Bool(b) => Ok(Some((*b, *line))),
                _ => Err(parse_error(
                    path,
                    *line,
                    &format!("key '{key}' must be 'true' or 'false'"),
                )),
            };
        }
    }
    Ok(None)
}

fn req_str<'a>(
    sec: &'a Section,
    key: &str,
    path: &Path,
) -> Result<(&'a str, usize), String> {
    match get_str(sec, key, path)? {
        Some(v) => Ok(v),
        None => Err(parse_error(
            path,
            sec.line,
            &format!("missing required field '{key}' in [{}]", sec.name),
        )),
    }
}

fn check_keys(sec: &Section, allowed: &[&str], path: &Path) -> Result<(), String> {
    for (k, _, line) in &sec.entries {
        if !allowed.contains(&k.as_str()) {
            return Err(parse_error(
                path,
                *line,
                &format!("unknown key '{k}' in [{}]", sec.name),
            ));
        }
    }
    Ok(())
}

/// Parse a manifest from its text. `path` is used in error messages
/// and recorded on the manifest (it need not exist on disk).
pub fn parse_manifest_text(text: &str, path: &Path) -> Result<Manifest, String> {
    let sections = parse_sections(text, path)?;
    let pkg_sec = section(&sections, "package");
    let ws_sec = section(&sections, "workspace");
    if pkg_sec.is_none() && ws_sec.is_none() {
        return Err(parse_error(path, 1, "missing [package] section"));
    }
    let mut manifest = Manifest {
        name: String::new(),
        version: Version::new(0, 0, 0),
        edition: "1".to_string(),
        ferra: None,
        authors: Vec::new(),
        description: None,
        dependencies: Vec::new(),
        features: Vec::new(),
        lib: None,
        bins: Vec::new(),
        workspace_members: None,
        has_package: pkg_sec.is_some(),
        freestanding: false,
        windows_icon: None,
        path: path.to_path_buf(),
        dir: path
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".")),
        package_line: pkg_sec.map(|s| s.line).unwrap_or(0),
    };
    if let Some(pkg) = pkg_sec {
        check_keys(
            pkg,
            &[
                "name", "version", "edition", "ferra", "authors",
                "description", "freestanding",
            ],
            path,
        )?;
        if let Some((fs, fs_line)) = get_bool(pkg, "freestanding", path)? {
            let _ = fs_line;
            manifest.freestanding = fs;
        }
        let (name, name_line) = req_str(pkg, "name", path)?;
        validate_package_name(name, path, name_line)?;
        manifest.name = name.to_string();
        let (version_s, version_line) = req_str(pkg, "version", path)?;
        manifest.version = Version::parse(version_s, path, version_line)?;
        if let Some((edition, _)) = get_str(pkg, "edition", path)? {
            if edition.is_empty() {
                return Err(parse_error(path, pkg.line, "edition must not be empty"));
            }
            manifest.edition = edition.to_string();
        }
        if let Some((ferra, ferra_line)) = get_str(pkg, "ferra", path)? {
            if Version::parse_partial(ferra).is_none() {
                return Err(parse_error(
                    path,
                    ferra_line,
                    &format!("invalid minimum compiler version '{ferra}': expected 'MAJOR', 'MAJOR.MINOR' or 'MAJOR.MINOR.PATCH'"),
                ));
            }
            manifest.ferra = Some(ferra.to_string());
        }
        if let Some(sec_entry) = pkg.entries.iter().find(|(k, _, _)| k == "authors") {
            match &sec_entry.1 {
                Value::StrArray(items) => manifest.authors = items.clone(),
                _ => {
                    return Err(parse_error(
                        path,
                        sec_entry.2,
                        "key 'authors' must be an array of strings",
                    ))
                }
            }
        }
        if let Some((desc, _)) = get_str(pkg, "description", path)? {
            manifest.description = Some(desc.to_string());
        }
    }
    if let Some(deps) = section(&sections, "dependencies") {
        for (key, value, line) in &deps.entries {
            validate_package_name(key, path, *line)?;
            let table = match value {
                Value::Table(entries) => entries,
                _ => {
                    return Err(parse_error(
                        path,
                        *line,
                        &format!("dependency '{key}' must be an inline table, e.g. '{key} = {{ path = \"../{key}\" }}'"),
                    ))
                }
            };
            let mut dep_path: Option<String> = None;
            let mut dep_version: Option<VersionReq> = None;
            // v3.4 (docs/design/V3.4.md §3.1): registry + git keys.
            let mut dep_registry: Option<String> = None;
            let mut dep_git: Option<String> = None;
            let mut dep_rev: Option<String> = None;
            let mut dep_tag: Option<String> = None;
            let mut dep_branch: Option<String> = None;
            // v4.3.1 (docs/design/V4.3.1.md §3-§4): optional
            // dependencies and per-edge feature requests.
            let mut dep_optional = false;
            let mut dep_features: Vec<String> = Vec::new();
            let mut dep_default_features = true;
            for (tk, tv, tline) in table {
                // String-valued keys share one extraction.
                let tv_str = match tv {
                    TableValue::Str(v) => Some(v.as_str()),
                    _ => None,
                };
                let need_str = |tk: &str| -> Result<String, String> {
                    match tv_str {
                        Some(v) => Ok(v.to_string()),
                        None => Err(parse_error(
                            path,
                            *tline,
                            &format!("key '{tk}' of dependency '{key}' must be a double-quoted string"),
                        )),
                    }
                };
                match tk.as_str() {
                    "path" => dep_path = Some(need_str(tk)?),
                    "version" => {
                        dep_version = Some(VersionReq::parse(&need_str(tk)?, key, path, *tline)?);
                    }
                    "registry" => dep_registry = Some(need_str(tk)?),
                    "git" => dep_git = Some(need_str(tk)?),
                    "rev" => dep_rev = Some(need_str(tk)?),
                    "tag" => dep_tag = Some(need_str(tk)?),
                    "branch" => dep_branch = Some(need_str(tk)?),
                    "optional" | "default-features" => {
                        let b = match tv {
                            TableValue::Bool(b) => *b,
                            _ => {
                                return Err(parse_error(
                                    path,
                                    *tline,
                                    &format!("key '{tk}' of dependency '{key}' must be 'true' or 'false'"),
                                ))
                            }
                        };
                        if tk == "optional" {
                            dep_optional = b;
                        } else {
                            dep_default_features = b;
                        }
                    }
                    "features" => {
                        let items = match tv {
                            TableValue::StrArray(items) => items,
                            _ => {
                                return Err(parse_error(
                                    path,
                                    *tline,
                                    &format!("key 'features' of dependency '{key}' must be an array of strings"),
                                ))
                            }
                        };
                        for f in items {
                            if !is_valid_feature_name(f) {
                                return Err(parse_error(
                                    path,
                                    *tline,
                                    &format!("invalid feature name '{f}' in 'features' of dependency '{key}': feature names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_' (dep: and dep/feature forms belong in [features], not here)"),
                                ));
                            }
                            if !dep_features.contains(f) {
                                dep_features.push(f.clone());
                            }
                        }
                    }
                    other => {
                        return Err(format!(
                            "error: unsupported dependency key '{other}' for '{key}' in ferra.toml at {}:{tline}: only 'path', 'version', 'registry', 'git', 'rev', 'tag', 'branch', 'optional', 'features', and 'default-features' are supported",
                            path.display()
                        ));
                    }
                }
            }
            // Exactly one source kind (§3.1).
            let refs = [dep_rev.is_some(), dep_tag.is_some(), dep_branch.is_some()]
                .iter()
                .filter(|b| **b)
                .count();
            if refs > 1 {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' specifies more than one of 'rev', 'tag', 'branch'; pass exactly one (or none for the default branch)"),
                ));
            }
            if dep_path.is_some() && dep_git.is_some() {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' specifies both 'git' and 'path'; a dependency has exactly one source"),
                ));
            }
            if dep_path.is_some() && dep_registry.is_some() {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' specifies both 'registry' and 'path'; a dependency has exactly one source"),
                ));
            }
            if dep_git.is_some() && dep_registry.is_some() {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' specifies both 'registry' and 'git'; a dependency has exactly one source"),
                ));
            }
            if dep_registry.is_some() && dep_version.is_none() {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' has a 'registry' but no 'version'; a registry dependency needs a version requirement"),
                ));
            }
            if dep_git.is_none() && refs > 0 {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' has a git ref but no 'git'; 'rev', 'tag', and 'branch' need a 'git' URL"),
                ));
            }
            if dep_path.is_none() && dep_version.is_none() && dep_git.is_none() {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("dependency '{key}' requires one of 'path', 'version' (registry), or 'git'"),
                ));
            }
            manifest.dependencies.push(Dependency {
                name: key.clone(),
                path: dep_path,
                version: dep_version,
                registry: dep_registry,
                git: dep_git,
                git_rev: dep_rev,
                git_tag: dep_tag,
                git_branch: dep_branch,
                optional: dep_optional,
                features: dep_features,
                default_features: dep_default_features,
                line: *line,
            });
        }
    }
    if let Some(feats) = section(&sections, "features") {
        // v4.3.1 (docs/design/V4.3.1.md §2): each key is a
        // feature name, each value the array of what enabling it
        // enables. Cross-references are validated after the whole
        // manifest is parsed (validate_features), because section
        // order in the file is free.
        for (key, value, line) in &feats.entries {
            if !is_valid_feature_name(key) {
                return Err(parse_error(
                    path,
                    *line,
                    &format!("invalid feature name '{key}' in [features]: feature names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'"),
                ));
            }
            let items = match value {
                Value::StrArray(items) => items.clone(),
                _ => {
                    return Err(parse_error(
                        path,
                        *line,
                        &format!("key '{key}' in [features] must be an array of strings"),
                    ))
                }
            };
            let mut enables: Vec<String> = Vec::new();
            for e in items {
                if !enables.contains(&e) {
                    enables.push(e);
                }
            }
            manifest.features.push(Feature {
                name: key.clone(),
                enables,
                line: *line,
            });
        }
    }
    if let Some(win) = section(&sections, "windows") {
        check_keys(win, &["icon"], path)?;
        if let Some((i, line)) = get_str(win, "icon", path)? {
            if i.is_empty() {
                return Err(parse_error(path, line, "icon must not be empty"));
            }
            manifest.windows_icon = Some(i.to_string());
        }
    }
    if let Some(lib) = section(&sections, "lib") {
        check_keys(lib, &["name", "path"], path)?;
        let mut target = LibTarget {
            line: lib.line,
            ..Default::default()
        };
        if let Some((name, name_line)) = get_str(lib, "name", path)? {
            let normalized = normalize_name(name);
            if !is_valid_ident(&normalized) {
                return Err(parse_error(
                    path,
                    name_line,
                    &format!("invalid library name '{name}': after '-' -> '_' it must be a valid Ferra identifier"),
                ));
            }
            target.name = Some(name.to_string());
        }
        if let Some((p, _)) = get_str(lib, "path", path)? {
            target.path = Some(p.to_string());
        }
        manifest.lib = Some(target);
    }
    for bin_sec in sections.iter().filter(|s| s.name == "bin" && s.is_array) {
        check_keys(bin_sec, &["name", "path"], path)?;
        let (name, _) = req_str(bin_sec, "name", path).map_err(|_| {
            parse_error(
                path,
                bin_sec.line,
                "[[bin]] requires a 'name'",
            )
        })?;
        if !is_valid_ident(&normalize_name(name)) {
            return Err(parse_error(
                path,
                bin_sec.line,
                &format!("invalid binary name '{name}': it must be a valid Ferra identifier after '-' -> '_'"),
            ));
        }
        let bin_path = match get_str(bin_sec, "path", path)? {
            Some((p, _)) => Some(p.to_string()),
            None => None,
        };
        manifest.bins.push(BinTarget {
            name: name.to_string(),
            path: bin_path,
            line: bin_sec.line,
        });
    }
    if let Some(ws) = ws_sec {
        check_keys(ws, &["members"], path)?;
        let members = match ws.entries.iter().find(|(k, _, _)| k == "members") {
            Some((_, Value::StrArray(items), _)) => items.clone(),
            Some((_, _, line)) => {
                return Err(parse_error(
                    path,
                    *line,
                    "key 'members' must be an array of strings",
                ))
            }
            None => {
                return Err(parse_error(
                    path,
                    ws.line,
                    "[workspace] requires 'members'",
                ))
            }
        };
        manifest.workspace_members = Some(members);
    }
    validate_features(&manifest, path)?;
    Ok(manifest)
}

/// Validate `[features]` cross-references that need only this
/// manifest (v4.3.1 §2.2): plain entries must name declared
/// features, `dep:<name>` must name an optional dependency,
/// `<dep>/<feature>` / `<dep>?/<feature>` must name a declared
/// dependency (weak references only to optional ones). The
/// `<feature>` part of a `<dep>/<feature>` entry is checked at
/// resolution time against the dependency's own manifest.
fn validate_features(manifest: &Manifest, path: &Path) -> Result<(), String> {
    for feature in &manifest.features {
        for entry in &feature.enables {
            let malformed = || {
                parse_error(
                    path,
                    feature.line,
                    &format!("invalid entry '{entry}' in feature '{}': expected a feature name, 'dep:<dependency>', '<dependency>/<feature>', or '<dependency>?/<feature>'", feature.name),
                )
            };
            if let Some(dep_name) = entry.strip_prefix("dep:") {
                if dep_name.is_empty() || dep_name.contains('/') || dep_name.contains('?') {
                    return Err(malformed());
                }
                match manifest.dependencies.iter().find(|d| d.name == dep_name) {
                    None => {
                        return Err(parse_error(
                            path,
                            feature.line,
                            &format!("feature '{}' enables 'dep:{dep_name}' but '{dep_name}' is not a dependency of package '{}'", feature.name, manifest.name),
                        ))
                    }
                    Some(d) if !d.optional => {
                        return Err(parse_error(
                            path,
                            feature.line,
                            &format!("feature '{}' enables 'dep:{dep_name}' but dependency '{dep_name}' is not optional; mark it 'optional = true' or drop the 'dep:' entry", feature.name),
                        ))
                    }
                    _ => {}
                }
                continue;
            }
            if entry.contains('/') {
                let (dep_part, feat_part) = entry.split_once('/').unwrap();
                if feat_part.contains('/') || feat_part.contains('?') || feat_part.contains(':') {
                    return Err(malformed());
                }
                let (dep_name, weak) = match dep_part.strip_suffix('?') {
                    Some(d) => (d, true),
                    None => (dep_part, false),
                };
                if dep_name.is_empty() || dep_name.contains('?') || dep_name.contains(':') {
                    return Err(malformed());
                }
                if !is_valid_feature_name(feat_part) {
                    return Err(parse_error(
                        path,
                        feature.line,
                        &format!("invalid feature name '{feat_part}' in entry '{entry}' of feature '{}': feature names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'", feature.name),
                    ));
                }
                match manifest.dependencies.iter().find(|d| d.name == dep_name) {
                    None => {
                        return Err(parse_error(
                            path,
                            feature.line,
                            &format!("feature '{}' enables '{entry}' but '{dep_name}' is not a dependency of package '{}'", feature.name, manifest.name),
                        ))
                    }
                    Some(d) if weak && !d.optional => {
                        return Err(parse_error(
                            path,
                            feature.line,
                            &format!("feature '{}' enables '{entry}' but dependency '{dep_name}' is not optional; weak references ('{dep_name}?/...') need an optional dependency — use '{dep_name}/{feat_part}' instead", feature.name),
                        ))
                    }
                    _ => {}
                }
                continue;
            }
            // Plain feature name.
            if !is_valid_feature_name(entry) {
                return Err(malformed());
            }
            if !manifest.declares_feature(entry) {
                return Err(parse_error(
                    path,
                    feature.line,
                    &format!("feature '{}' enables unknown feature '{entry}'; package '{}' declares: {}", feature.name, manifest.name, manifest.declared_features().join(", ")),
                ));
            }
        }
    }
    Ok(())
}

/// Read and parse a manifest file.
pub fn parse_manifest_file(path: &Path) -> Result<Manifest, String> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        format!("error: cannot read {}: {e}", path.display())
    })?;
    parse_manifest_text(&text, path)
}

/// Check a package's compiler/edition requirements against the
/// running compiler (§7). `compiler_version` is e.g. `"2.0.0"`.
pub fn check_compiler_compat(manifest: &Manifest, compiler_version: &str) -> Result<(), String> {
    if manifest.edition != "1" {
        return Err(format!(
            "error: package '{}' requires edition {}, but this compiler supports edition 1",
            manifest.name, manifest.edition
        ));
    }
    if let Some(ferra) = &manifest.ferra {
        let min = Version::parse_partial(ferra).unwrap_or(Version::new(0, 0, 0));
        let cur = Version::parse_partial(compiler_version).unwrap_or(Version::new(0, 0, 0));
        // Caret semantics on the minimum: "1.3" means >= 1.3.0, < 2.0.0.
        let (lo, _hi) = {
            let req = VersionReq {
                kind: ReqKind::Caret,
                version: min,
                text: ferra.clone(),
            };
            req.range()
        };
        if cur < lo {
            return Err(format!(
                "error: package '{}' requires ferra >= {}, but this compiler is ferra {}",
                manifest.name, min, compiler_version
            ));
        }
    }
    Ok(())
}

/// The set of section names the parser accepts.
pub fn known_sections() -> HashSet<&'static str> {
    ["package", "dependencies", "features", "lib", "bin", "workspace", "windows"]
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn parse(text: &str) -> Result<Manifest, String> {
        parse_manifest_text(text, Path::new("ferra.toml"))
    }

    fn parse_at(text: &str, path: &str) -> Result<Manifest, String> {
        parse_manifest_text(text, Path::new(path))
    }

    #[test]
    fn parses_full_example() {
        let m = parse(
            "# comment\n[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"1\"\nferra = \"1.3\"\nauthors = [\"Dat Nguyen\"]\ndescription = \"A CLI tool\"\n\n[dependencies]\ntext-utils = { path = \"../text-utils\", version = \"^0.1.0\" }\nmath-extra = { path = \"../math-extra\" }\n",
        )
        .unwrap();
        assert_eq!(m.name, "app");
        assert_eq!(m.version, Version::new(0, 1, 0));
        assert_eq!(m.edition, "1");
        assert_eq!(m.ferra.as_deref(), Some("1.3"));
        assert_eq!(m.authors, vec!["Dat Nguyen"]);
        assert_eq!(m.dependencies.len(), 2);
        assert_eq!(m.dependencies[0].name, "text-utils");
        assert_eq!(m.dependencies[0].path.as_deref(), Some("../text-utils"));
        assert_eq!(m.dependencies[0].version.as_ref().unwrap().text, "^0.1.0");
        assert!(m.dependencies[1].version.is_none());
        // Implicit bin (no [lib], no [[bin]]).
        assert_eq!(m.bin_targets(), vec![("app".to_string(), "src/main.fer".to_string())]);
    }

    #[test]
    fn parses_lib_and_bins() {
        let m = parse(
            "[package]\nname = \"tool\"\nversion = \"1.0.0\"\n[lib]\nname = \"tool_lib\"\npath = \"src/lib.fer\"\n[[bin]]\nname = \"tool-a\"\n[[bin]]\nname = \"tool-b\"\npath = \"src/tool_b.fer\"\n",
        )
        .unwrap();
        assert_eq!(m.lib_name(), "tool_lib");
        assert_eq!(m.lib_path(), "src/lib.fer");
        assert_eq!(
            m.bin_targets(),
            vec![
                ("tool-a".to_string(), "src/bin/tool-a.fer".to_string()),
                ("tool-b".to_string(), "src/tool_b.fer".to_string()),
            ]
        );
    }

    #[test]
    fn lib_only_has_no_bins() {
        let m = parse("[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\n[lib]\n").unwrap();
        assert!(m.bin_targets().is_empty());
        assert_eq!(m.lib_name(), "text_utils");
    }

    #[test]
    fn virtual_workspace_parses() {
        let m = parse("[workspace]\nmembers = [\"app\", \"text-utils\"]\n").unwrap();
        assert!(!m.has_package);
        assert_eq!(
            m.workspace_members.as_deref().unwrap(),
            ["app".to_string(), "text-utils".to_string()].as_slice()
        );
    }

    #[test]
    fn unknown_section_is_error_with_line() {
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[registry]\nurl = \"x\"\n").unwrap_err();
        assert!(err.contains("unknown section '[registry]'"), "{err}");
        assert!(err.contains("ferra.toml:4"), "{err}");
    }

    #[test]
    fn unknown_key_is_error() {
        let err = parse("[package]\nname = \"app\"\nversoin = \"0.1.0\"\n").unwrap_err();
        assert!(err.contains("unknown key 'versoin'"), "{err}");
    }

    #[test]
    fn duplicate_key_is_error() {
        let err = parse("[package]\nname = \"app\"\nname = \"app\"\nversion = \"0.1.0\"\n").unwrap_err();
        assert!(err.contains("duplicate key 'name'"), "{err}");
    }

    #[test]
    fn bad_package_name_is_error() {
        let err = parse_at(
            "[package]\nname = \"Text_Utils\"\nversion = \"0.1.0\"\n",
            "../text-utils/ferra.toml",
        )
        .unwrap_err();
        assert_eq!(
            err,
            "error: invalid package name 'Text_Utils' in ferra.toml at ../text-utils/ferra.toml:2: package names must start with a lowercase letter and contain only lowercase letters, digits, '-' and '_'"
        );
    }

    #[test]
    fn std_name_is_reserved() {
        let err = parse("[package]\nname = \"std\"\nversion = \"0.1.0\"\n").unwrap_err();
        assert!(err.contains("package name 'std' is reserved"), "{err}");
    }

    #[test]
    fn prerelease_version_is_error() {
        let err = parse("[package]\nname = \"app\"\nversion = \"1.0.0-alpha\"\n").unwrap_err();
        assert_eq!(
            err,
            "error: version '1.0.0-alpha' in ferra.toml at ferra.toml:3: prerelease versions are not supported in v2.0"
        );
    }

    #[test]
    fn bad_version_string_is_error() {
        let err = parse("[package]\nname = \"app\"\nversion = \"1.2\"\n").unwrap_err();
        assert!(err.contains("not valid semver"), "{err}");
    }

    #[test]
    fn unsupported_requirement_is_error() {
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ntext-utils = { path = \"../text-utils\", version = \"~1.2.3\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("unsupported version requirement '~1.2.3' for 'text-utils'"), "{err}");
        assert!(err.contains("supported forms are"), "{err}");
    }

    #[test]
    fn unsupported_dependency_key_is_error() {
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ntext-utils = { path = \"../text-utils\", bogus = \"x\" }\n",
        )
        .unwrap_err();
        assert_eq!(
            err,
            "error: unsupported dependency key 'bogus' for 'text-utils' in ferra.toml at ferra.toml:5: only 'path', 'version', 'registry', 'git', 'rev', 'tag', 'branch', 'optional', 'features', and 'default-features' are supported"
        );
        // v4.3.1: `features` is a real key now, but it must be an
        // array of strings, not a bare string.
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\ntext-utils = { path = \"../text-utils\", features = \"x\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("key 'features' of dependency 'text-utils' must be an array of strings"), "{err}");
    }

    #[test]
    fn registry_and_git_deps_parse() {
        let m = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nshout = { version = \"^0.2.0\" }\npinned = { version = \"=0.2.0\", registry = \"/srv/reg\" }\nnet-extra = { git = \"https://example.com/net-extra\", tag = \"v0.3.0\" }\nnet-dev = { git = \"/srv/git/net-extra\", rev = \"a1b2c3d4\" }\nplain-git = { git = \"https://example.com/plain\" }\n",
        )
        .unwrap();
        assert_eq!(m.dependencies.len(), 5);
        let shout = &m.dependencies[0];
        assert!(shout.is_registry());
        assert_eq!(shout.registry, None);
        assert_eq!(shout.version.as_ref().unwrap().text, "^0.2.0");
        let pinned = &m.dependencies[1];
        assert!(pinned.is_registry());
        assert_eq!(pinned.registry.as_deref(), Some("/srv/reg"));
        let net = &m.dependencies[2];
        assert!(net.is_git());
        assert_eq!(net.git_ref(), ("v0.3.0".to_string(), false));
        let dev = &m.dependencies[3];
        assert_eq!(dev.git_ref(), ("a1b2c3d4".to_string(), true));
        let plain = &m.dependencies[4];
        assert_eq!(plain.git_ref(), ("HEAD".to_string(), false));
    }

    #[test]
    fn dependency_source_conflicts_are_errors() {
        // rev + tag together.
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { git = \"https://example.com/x\", rev = \"a\", tag = \"v1\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("more than one of 'rev', 'tag', 'branch'"), "{err}");
        // git + path.
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { git = \"https://example.com/x\", path = \"../x\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("both 'git' and 'path'"), "{err}");
        // registry without version.
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { registry = \"/srv/reg\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("needs a version requirement"), "{err}");
        // tag without git.
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { tag = \"v1\" }\n",
        )
        .unwrap_err();
        assert!(err.contains("need a 'git' URL"), "{err}");
        // no source at all.
        let err = parse(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { version = \"^0.1.0\" }\n",
        );
        // A bare version is a registry dep — valid, not an error.
        assert!(err.is_ok(), "bare version is a registry dep");
        // [features] landed in v4.3.1 (docs/design/V4.3.1.md):
        // `default = ["a"]` with no `a` declared is the
        // unknown-feature error, not an unknown section.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\ndefault = [\"a\"]\n").unwrap_err();
        assert!(err.contains("enables unknown feature 'a'"), "{err}");
    }

    #[test]
    fn missing_required_field_is_error() {
        let err = parse("[package]\nname = \"app\"\n").unwrap_err();
        assert!(err.contains("missing required field 'version'"), "{err}");
    }

    #[test]
    fn caret_rules() {
        let v = |s: &str| Version::parse(s, Path::new("f"), 1).unwrap();
        let req = |s: &str| VersionReq::parse(s, "d", Path::new("f"), 1).unwrap();
        assert!(req("^1.2.3").satisfies(&v("1.9.9")));
        assert!(!req("^1.2.3").satisfies(&v("2.0.0")));
        assert!(!req("^1.2.3").satisfies(&v("1.2.2")));
        assert!(req("^0.2.3").satisfies(&v("0.2.9")));
        assert!(!req("^0.2.3").satisfies(&v("0.3.0")));
        assert!(req("^0.0.3").satisfies(&v("0.0.3")));
        assert!(!req("^0.0.3").satisfies(&v("0.0.4")));
        assert!(req("=1.2.3").satisfies(&v("1.2.3")));
        assert!(!req("=1.2.3").satisfies(&v("1.2.4")));
        // Bare means caret.
        assert!(req("1.2.3").satisfies(&v("1.5.0")));
        assert!(!req("1.2.3").satisfies(&v("2.0.0")));
        // Disjoint requirements do not overlap.
        assert!(!req("^0.1.0").overlaps(&req("^0.2.0")));
        assert!(req("^0.1.0").overlaps(&req("^0.1.5")));
        assert!(req("^1.0.0").overlaps(&req("=1.5.0")));
    }

    #[test]
    fn compiler_compat_checks() {
        let mut m = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\nferra = \"1.3\"\n").unwrap();
        assert!(check_compiler_compat(&m, "2.0.0").is_ok());
        assert!(check_compiler_compat(&m, "1.3.0").is_ok());
        let err = check_compiler_compat(&m, "1.2.0").unwrap_err();
        assert_eq!(
            err,
            "error: package 'app' requires ferra >= 1.3.0, but this compiler is ferra 1.2.0"
        );
        m.edition = "2".to_string();
        let err = check_compiler_compat(&m, "2.0.0").unwrap_err();
        assert_eq!(
            err,
            "error: package 'app' requires edition 2, but this compiler supports edition 1"
        );
    }

    #[test]
    fn features_section_and_dep_keys_parse() {
        // v4.3.1 (docs/design/V4.3.1.md §2-§4).
        let m = parse(
            "[package]\nname = \"http\"\nversion = \"0.2.0\"\n[dependencies]\ntls = { path = \"../tls\", optional = true }\njson = { path = \"../json\", features = [\"pretty\", \"fast\"], default-features = false }\n[features]\ndefault = [\"json-helpers\"]\njson-helpers = []\ntls = [\"dep:tls\"]\nfull = [\"tls\", \"json/pretty\", \"tls?/ring\"]\n",
        )
        .unwrap();
        assert_eq!(m.features.len(), 4);
        assert_eq!(m.declared_features(), vec!["default", "full", "json-helpers", "tls"]);
        assert!(m.declares_feature("default"));
        assert_eq!(m.feature_enables("tls"), ["dep:tls".to_string()].as_slice());
        let tls = &m.dependencies[0];
        assert!(tls.optional);
        assert!(tls.default_features);
        let json = &m.dependencies[1];
        assert!(!json.optional);
        assert_eq!(json.features, vec!["pretty", "fast"]);
        assert!(!json.default_features);
        // No [features] at all: only the implicit empty default.
        let bare = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n").unwrap();
        assert_eq!(bare.declared_features(), vec!["default"]);
        assert!(bare.feature_enables("default").is_empty());
    }

    #[test]
    fn features_validation_errors() {
        // Unknown plain feature.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\na = [\"nope\"]\n").unwrap_err();
        assert!(err.contains("feature 'a' enables unknown feature 'nope'"), "{err}");
        // dep: naming a non-optional dependency.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { path = \"../x\" }\n[features]\na = [\"dep:x\"]\n").unwrap_err();
        assert!(err.contains("dependency 'x' is not optional"), "{err}");
        // dep: naming a non-dependency.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\na = [\"dep:ghost\"]\n").unwrap_err();
        assert!(err.contains("'ghost' is not a dependency"), "{err}");
        // Weak reference to a non-optional dependency.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { path = \"../x\" }\n[features]\na = [\"x?/f\"]\n").unwrap_err();
        assert!(err.contains("weak references"), "{err}");
        // <dep>/<feature> naming a non-dependency.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\na = [\"ghost/f\"]\n").unwrap_err();
        assert!(err.contains("'ghost' is not a dependency"), "{err}");
        // Malformed entries and names.
        for bad in ["a = [\"dep:\"]", "a = [\"x/y/z\"]", "Bad = []", "a = \"x\""] {
            let text = format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\n{bad}\n");
            assert!(parse(&text).is_err(), "{bad} must be an error");
        }
        // optional / default-features must be booleans; dep
        // `features` entries must be plain feature names.
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { path = \"../x\", optional = \"yes\" }\n").unwrap_err();
        assert!(err.contains("must be 'true' or 'false'"), "{err}");
        let err = parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nx = { path = \"../x\", features = [\"dep:x\"] }\n").unwrap_err();
        assert!(err.contains("invalid feature name 'dep:x'"), "{err}");
        // Feature cycles are legal (fixpoint semantics).
        assert!(parse("[package]\nname = \"app\"\nversion = \"0.1.0\"\n[features]\na = [\"b\"]\nb = [\"a\"]\n").is_ok());
    }

    #[test]
    fn normalize_name_replaces_hyphens() {
        assert_eq!(normalize_name("text-utils"), "text_utils");
        assert_eq!(normalize_name("app"), "app");
    }
}
