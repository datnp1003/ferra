// The symbol index — docs/design/LSP-FMT.md §3.4.
//
// Built from a successfully checked program plus the type
// checker's recorded locals and method-call sites (§6.4). It is
// the shared data structure behind hover, go-to-definition and
// completion.
//
// A note on positions: the AST stores no per-expression columns
// (docs/design/LSP-FMT.md §6.2 defers spans), so a checker-recorded *use*
// would carry a line but no column — not enough to match a
// (line, col) cursor. Uses are therefore resolved here, by
// re-lexing each file's text: identifier tokens carry exact
// line/col, and the checker's locals (name, type, definition
// line, enclosing function) plus the program's items decide what
// each token refers to. The checker still records the facts a
// token scan cannot know: local types, and receiver types at
// method-call sites.

use crate::ast::{type_to_string, Item, Program};
use crate::lexer::{lex, lex_with_comments, Token, TokenKind};
use crate::typecheck::{LocalInfo, MethodCallInfo, ProgramInfo};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ---------- semantic tokens (v4.1, §1.6) ----------
//
// Token type indices into the legend advertised by `initialize`
// (standard LSP order). Modifier bits likewise.

pub const SEMANTIC_TOKEN_TYPES: &[&str] = &[
    "namespace", "type", "class", "enum", "interface", "struct", "typeParameter",
    "parameter", "variable", "property", "enumMember", "event", "function",
    "method", "macro", "keyword", "modifier", "comment", "string", "number",
    "regexp", "operator",
];
pub const SEMANTIC_TOKEN_MODIFIERS: &[&str] = &[
    "declaration", "definition", "readonly", "static", "deprecated", "abstract",
    "async", "modification", "documentation", "defaultLibrary",
];

pub const ST_NAMESPACE: i64 = 0;
pub const ST_TYPE: i64 = 1;
pub const ST_ENUM: i64 = 3;
pub const ST_INTERFACE: i64 = 4;
pub const ST_STRUCT: i64 = 5;
pub const ST_PARAMETER: i64 = 7;
pub const ST_VARIABLE: i64 = 8;
pub const ST_PROPERTY: i64 = 9;
pub const ST_ENUM_MEMBER: i64 = 10;
pub const ST_FUNCTION: i64 = 12;
pub const ST_METHOD: i64 = 13;
pub const ST_MACRO: i64 = 14;
pub const ST_KEYWORD: i64 = 15;
pub const ST_COMMENT: i64 = 17;
pub const ST_STRING: i64 = 18;
pub const ST_NUMBER: i64 = 19;
pub const ST_OPERATOR: i64 = 21;

pub const STM_DECLARATION: i64 = 1;
pub const STM_READONLY: i64 = 4;

/// One semantic token: 1-based char line/col and char length;
/// the LSP layer converts to 0-based UTF-16 deltas.
#[derive(Debug, Clone)]
pub struct SemanticToken {
    pub line: usize,
    pub col: usize,
    pub len: usize,
    pub ty: i64,
    pub modifiers: i64,
}

/// One document symbol: LSP `SymbolKind` in `kind`, 1-based char
/// line/col of the name token, char length of the name.
#[derive(Debug, Clone)]
pub struct DocSymbol {
    pub name: String,
    pub kind: i64,
    pub line: usize,
    pub col: usize,
    pub len: usize,
    pub children: Vec<DocSymbol>,
}

/// Signature help for one call site.
#[derive(Debug, Clone)]
pub struct SignatureInfo {
    pub label: String,
    pub params: Vec<String>,
    pub active_param: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    Struct,
    Enum,
    Trait,
    Const,
    Method,
    Local,
    Param,
    Module,
}

impl SymbolKind {
    /// LSP `CompletionItemKind` for this symbol kind (§2.6).
    pub fn completion_kind(&self) -> i64 {
        match self {
            SymbolKind::Function => 3,
            SymbolKind::Struct => 22,
            SymbolKind::Enum => 13,
            SymbolKind::Trait => 8,
            SymbolKind::Const => 21,
            SymbolKind::Method => 2,
            SymbolKind::Local | SymbolKind::Param => 6,
            SymbolKind::Module => 9,
        }
    }

    /// LSP `SymbolKind` for document / workspace symbols (§1.4).
    pub fn lsp_symbol_kind(&self) -> i64 {
        match self {
            SymbolKind::Function => 12,
            SymbolKind::Struct => 23,
            SymbolKind::Enum => 10,
            SymbolKind::Trait => 11,
            SymbolKind::Const => 14,
            SymbolKind::Method => 6,
            SymbolKind::Local | SymbolKind::Param => 13,
            SymbolKind::Module => 2,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Symbol {
    /// Bare name, e.g. `double`.
    pub name: String,
    /// Qualified display name, e.g. `text_utils::double`
    /// (the bare name in single-file mode).
    pub qualified: String,
    pub kind: SymbolKind,
    pub file: PathBuf,
    /// 1-based definition line / column of the *name* token.
    pub line: usize,
    pub col: usize,
    /// Hover detail string (§2.5), without any package line.
    pub detail: String,
    /// Original package name (`text-utils`), "" in single-file mode.
    pub package: String,
    pub is_pub: bool,
    /// Dotted module path ("" for the root file).
    pub module: String,
    /// Receiver type for methods (`Point`, `Vec<i32>`, ...).
    pub receiver: Option<String>,
    /// Trait name for trait-impl methods.
    pub trait_name: Option<String>,
    /// Resolved file for `mod` symbols (the definition target).
    pub target_file: Option<PathBuf>,
    /// Enum variant names (enums only).
    pub variants: Vec<String>,
    /// Struct fields `(name, type)` (structs only).
    pub fields: Vec<(String, String)>,
    /// `#[test]` function (v4.5): indexed for symbols/hover,
    /// never offered in completion (not callable).
    pub is_test: bool,
}

impl Symbol {
    /// The hover detail, with the package line appended when the
    /// symbol comes from another package than the viewer's
    /// (§2.5): `fn double(x: i32) -> i32` plus
    /// ` — package 'text-utils'` on a second line.
    pub fn detail_for(&self, viewer_package: &str) -> String {
        let mut d = self.detail.clone();
        if !self.package.is_empty() && self.package != viewer_package {
            d.push_str(&format!("\n — package '{}'", self.package));
        }
        if self.kind == SymbolKind::Module {
            if let Some(target) = &self.target_file {
                d.push_str(&format!("\n{}", target.display()));
            }
        }
        d
    }
}

/// A local binding with its definition token resolved.
#[derive(Debug, Clone)]
pub struct LocalSym {
    pub info: LocalInfo,
    /// 1-based definition line / column of the name token.
    pub line: usize,
    pub col: usize,
    pub detail: String,
}

impl LocalSym {
    pub fn kind(&self) -> SymbolKind {
        if self.info.is_param {
            SymbolKind::Param
        } else {
            SymbolKind::Local
        }
    }
}

/// The result of resolving a cursor position.
#[derive(Debug, Clone)]
pub struct Resolution {
    /// The symbol, when the position resolves to an indexed one.
    pub symbol: Option<usize>,
    /// Definition location, when one is known.
    pub def: Option<(PathBuf, usize, usize)>,
    /// Hover text, when one is known.
    pub detail: Option<String>,
    /// Stable identity of the resolved thing (v4.1, docs/design/V4.1.md
    /// §1.1): two tokens refer to the same thing iff their identities
    /// are equal (both `Some` and equal). `sym:<file>:<line>:<col>`
    /// for items/methods/modules, `local:<file>:<line>:<col>` for
    /// bindings, `field:<Struct>:<field>` for field accesses,
    /// `variant:<Enum>:<Variant>` for variants,
    /// `builtin:<ReceiverTy>:<method>` for builtin methods,
    /// `self:<file>:<impl line>` for `self`.
    pub identity: Option<String>,
    /// Kind of the resolved symbol, when it is an indexed one.
    pub kind: Option<SymbolKind>,
}

/// One parsed file, as the index sees it.
#[derive(Debug, Clone)]
struct FileInfo {
    text: String,
    /// The file parsed on its own (may be `None` when it does not
    /// parse — its symbols still come from the merged program).
    prog: Option<Program>,
    /// Package the file belongs to ("" in single-file mode).
    package: String,
}

pub struct Analysis {
    pub symbols: Vec<Symbol>,
    pub locals: Vec<LocalSym>,
    pub method_calls: Vec<MethodCallInfo>,
    /// Struct field definitions `(struct, field, file, line, col)`
    /// (v4.1): fields are not symbols, but references and rename
    /// need to resolve the definition token of a field, so their
    /// positions are recorded while the index is built.
    pub field_defs: Vec<(String, String, PathBuf, usize, usize)>,
    files: HashMap<PathBuf, FileInfo>,
    /// Normalized package name -> original package name
    /// (`text_utils` -> `text-utils`), from the program.
    pkg_names: HashMap<String, String>,
    /// Internal (mangled) item name -> qualified display name
    /// (`__ferra__app__Point` -> `app::Point`), from the
    /// program. Used to demangle the checker's recorded type
    /// strings back to source names.
    display_names: HashMap<String, String>,
}

impl Analysis {
    pub fn file_package(&self, file: &Path) -> String {
        self.files
            .get(file)
            .map(|f| f.package.clone())
            .unwrap_or_default()
    }

    /// Locals visible at a position: bindings of the enclosing
    /// function whose definition is on or before the line.
    pub fn locals_at(&self, file: &Path, line: usize) -> Vec<&LocalSym> {
        let Some(enclosing) = self.enclosing_fn(file, line) else {
            return Vec::new();
        };
        let mut out: Vec<&LocalSym> = self
            .locals
            .iter()
            .filter(|l| {
                l.info.file.as_deref() == Some(file)
                    && l.info.fn_line == enclosing
                    && l.line <= line
            })
            .collect();
        out.sort_by_key(|l| (l.line, l.col));
        out
    }

    /// The line of the `fn` keyword of the function (or method)
    /// whose body contains `line` in `file`, if any.
    pub fn enclosing_fn(&self, file: &Path, line: usize) -> Option<usize> {
        let info = self.files.get(file)?;
        let prog = info.prog.as_ref()?;
        let mut fns: Vec<usize> = Vec::new();
        for item in &prog.items {
            match item {
                Item::Fn(f) => fns.push(f.line),
                Item::Impl { methods, .. } => {
                    for m in methods {
                        fns.push(m.line);
                    }
                }
                _ => {}
            }
        }
        fns.sort_unstable();
        fns.iter().rev().find(|&&l| l <= line).copied()
    }

    /// The `impl` target type whose block contains `line` in
    /// `file`, if any (for `self` receivers).
    pub fn enclosing_impl_target(&self, file: &Path, line: usize) -> Option<(String, usize, usize)> {
        let info = self.files.get(file)?;
        let prog = info.prog.as_ref()?;
        let mut impls: Vec<(usize, String, usize, usize)> = Vec::new();
        for item in &prog.items {
            if let Item::Impl { target, line, .. } = item {
                impls.push((*line, type_to_string(target), *line, 1));
            }
        }
        impls.sort_by_key(|(l, _, _, _)| *l);
        impls
            .iter()
            .rev()
            .find(|(l, _, _, _)| *l <= line)
            .map(|(_, t, l, c)| (t.clone(), *l, *c))
    }

    // ---------- resolution ----------

    /// Resolve the symbol under the cursor (1-based line/col) in
    /// the document text. Returns `None` when the cursor is not
    /// on a known symbol.
    pub fn resolve_at(&self, file: &Path, text: &str, line: usize, col: usize) -> Option<Resolution> {
        let tokens = lex(text).ok()?;
        let idx = tokens.iter().position(|t| {
            t.line == line
                && matches!(&t.kind, TokenKind::Ident(name) if {
                    let len = name.chars().count();
                    col >= t.col && col < t.col + len
                })
        })?;
        self.resolve_token(file, &tokens, idx)
    }

    /// Resolve the identifier token at `tokens[idx]` — the inner
    /// form of `resolve_at`, for callers that already lexed the
    /// file (references, semantic tokens, signature help scan one
    /// lex per file, not one per token).
    pub fn resolve_token(&self, file: &Path, tokens: &[Token], idx: usize) -> Option<Resolution> {
        let name = match &tokens[idx].kind {
            TokenKind::Ident(n) => n.clone(),
            _ => return None,
        };
        let line = tokens[idx].line;
        let prev = if idx > 0 { Some(&tokens[idx - 1].kind) } else { None };
        let next = tokens.get(idx + 1).map(|t| &t.kind);

        // `recv.method` / `recv.field`
        if matches!(prev, Some(TokenKind::Dot)) {
            return self.resolve_dot(file, tokens, idx, &name);
        }
        // `pkg::item`, `mod::item`, `Enum::Variant`
        if matches!(prev, Some(TokenKind::ColonColon)) {
            return self.resolve_qualified(file, tokens, idx, &name);
        }
        // A path prefix (`pkg::...`, `mod::...`): the module, if
        // it names one; otherwise nothing.
        if matches!(next, Some(TokenKind::ColonColon)) {
            if let Some(sym) = self
                .symbols
                .iter()
                .position(|s| s.kind == SymbolKind::Module && s.name == name)
            {
                let s = &self.symbols[sym];
                return Some(Resolution {
                    symbol: Some(sym),
                    def: s.target_file.as_ref().map(|f| (f.clone(), 1, 1)),
                    detail: Some(s.detail_for(&self.file_package(file))),
                    identity: Some(format!("mod:{}:{}", s.file.display(), s.name)),
                    kind: Some(SymbolKind::Module),
                });
            }
            return None;
        }
        // A struct field definition (`x: i32` in `struct Point`):
        // the field itself is the symbol here, so references and
        // rename work from the definition site too (§1.2).
        if let Some((struct_name, field_name)) = self.field_def_at(file, line, tokens[idx].col) {
            return Some(Resolution {
                symbol: None,
                def: Some((file.to_path_buf(), line, tokens[idx].col)),
                detail: Some(format!("{struct_name}.{field_name}")),
                identity: Some(format!("field:{struct_name}:{field_name}")),
                kind: None,
            });
        }
        // A field name in a struct literal (`Point { x: 1 }`): the
        // identifier before the literal's `{` names the struct.
        if matches!(next, Some(TokenKind::Colon)) {
            if let Some(struct_name) = struct_literal_name(tokens, idx) {
                if let Some(sym) = self
                    .symbols
                    .iter()
                    .find(|s| s.kind == SymbolKind::Struct && s.name == struct_name)
                {
                    let def = self
                        .field_defs
                        .iter()
                        .find(|(st, f, _, _, _)| *st == struct_name && f == &name)
                        .map(|(_, _, f, l, c)| (f.clone(), *l, *c))
                        .unwrap_or_else(|| (sym.file.clone(), sym.line, sym.col));
                    return Some(Resolution {
                        symbol: None,
                        def: Some(def),
                        detail: Some(format!("{struct_name}.{name}")),
                        identity: Some(format!("field:{struct_name}:{name}")),
                        kind: None,
                    });
                }
            }
        }
        // `self` — the enclosing impl's receiver type.
        if name == "self" {
            if let Some((target, l, c)) = self.enclosing_impl_target(file, line) {
                return Some(Resolution {
                    symbol: None,
                    def: Some((file.to_path_buf(), l, c)),
                    detail: Some(target),
                    identity: Some(format!("self:{}:{l}", file.display())),
                    kind: None,
                });
            }
            return None;
        }
        // A local of the enclosing function.
        if let Some(local) = self.local_at(file, line, &name) {
            return Some(Resolution {
                symbol: None,
                def: Some((file.to_path_buf(), local.line, local.col)),
                detail: Some(local.detail.clone()),
                identity: Some(format!(
                    "local:{}:{}:{}",
                    file.display(),
                    local.line,
                    local.col
                )),
                kind: Some(local.kind()),
            });
        }
        // A top-level item by bare name (same file first, then
        // same package, then any package).
        if let Some(sym) = self.find_item(&name, Some(file)) {
            let s = &self.symbols[sym];
            return Some(Resolution {
                symbol: Some(sym),
                def: Some((s.file.clone(), s.line, s.col)),
                detail: Some(s.detail_for(&self.file_package(file))),
                identity: Some(format!("sym:{}:{}:{}", s.file.display(), s.line, s.col)),
                kind: Some(s.kind),
            });
        }
        // An enum variant used bare.
        if let Some(sym) = self
            .symbols
            .iter()
            .position(|s| s.kind == SymbolKind::Enum && s.variants.iter().any(|v| v == &name))
        {
            let s = &self.symbols[sym];
            return Some(Resolution {
                symbol: Some(sym),
                def: Some((s.file.clone(), s.line, s.col)),
                detail: Some(s.detail_for(&self.file_package(file))),
                identity: Some(format!("variant:{}:{}", s.name, name)),
                kind: Some(SymbolKind::Enum),
            });
        }
        None
    }

    /// The local named `name` visible at `line` in `file`: the
    /// latest definition on or before that line in the enclosing
    /// function.
    pub fn local_at(&self, file: &Path, line: usize, name: &str) -> Option<&LocalSym> {
        let enclosing = self.enclosing_fn(file, line)?;
        self.locals
            .iter()
            .filter(|l| {
                l.info.file.as_deref() == Some(file)
                    && l.info.fn_line == enclosing
                    && l.info.name == name
                    && l.line <= line
            })
            .max_by_key(|l| (l.line, l.col, l.info.depth))
    }

    /// Find a top-level item (not a local/module) by bare name.
    /// `prefer_file` wins, then the same package, then any.
    pub fn find_item(&self, name: &str, prefer_file: Option<&Path>) -> Option<usize> {
        let mut best: Option<usize> = None;
        let mut best_score = -1i32;
        for (i, s) in self.symbols.iter().enumerate() {
            if s.name != name || matches!(s.kind, SymbolKind::Local | SymbolKind::Param | SymbolKind::Module) {
                continue;
            }
            let score = if prefer_file.map(|f| s.file == f).unwrap_or(false) {
                2
            } else if prefer_file
                .map(|f| s.package == self.file_package(f) && !s.package.is_empty())
                .unwrap_or(false)
            {
                1
            } else {
                0
            };
            if score > best_score {
                best_score = score;
                best = Some(i);
            }
        }
        best
    }

    fn resolve_qualified(
        &self,
        file: &Path,
        tokens: &[Token],
        idx: usize,
        name: &str,
    ) -> Option<Resolution> {
        // Collect the `a :: b :: c` segments to the left.
        let mut segments: Vec<String> = vec![name.to_string()];
        let mut i = idx;
        while i >= 2 {
            if matches!(tokens[i - 1].kind, TokenKind::ColonColon) {
                if let TokenKind::Ident(prev) = &tokens[i - 2].kind {
                    segments.insert(0, prev.clone());
                    i -= 2;
                    continue;
                }
            }
            break;
        }
        let joined = segments.join("::");
        // `pkg::item` / `pkg::mod::item` — the qualified display name.
        if let Some(sym) = self.symbols.iter().position(|s| s.qualified == joined) {
            let s = &self.symbols[sym];
            return Some(Resolution {
                symbol: Some(sym),
                def: Some((s.file.clone(), s.line, s.col)),
                detail: Some(s.detail_for(&self.file_package(file))),
                identity: Some(format!("sym:{}:{}:{}", s.file.display(), s.line, s.col)),
                kind: Some(s.kind),
            });
        }
        // `mod::item` — a module path inside the current package.
        if segments.len() >= 2 {
            let module = segments[..segments.len() - 1].join("::");
            let last = segments.last().unwrap();
            if let Some(sym) = self.symbols.iter().position(|s| {
                s.name == *last && (s.module == module || s.module.starts_with(&format!("{module}::")))
            }) {
                let s = &self.symbols[sym];
                return Some(Resolution {
                    symbol: Some(sym),
                    def: Some((s.file.clone(), s.line, s.col)),
                    detail: Some(s.detail_for(&self.file_package(file))),
                    identity: Some(format!("sym:{}:{}:{}", s.file.display(), s.line, s.col)),
                    kind: Some(s.kind),
                });
            }
            // `Enum::Variant` — the enum itself.
            if let Some(sym) = self.symbols.iter().position(|s| {
                s.kind == SymbolKind::Enum && s.name == segments[0] && s.variants.iter().any(|v| v == last)
            }) {
                let s = &self.symbols[sym];
                return Some(Resolution {
                    symbol: Some(sym),
                    def: Some((s.file.clone(), s.line, s.col)),
                    detail: Some(s.detail_for(&self.file_package(file))),
                    identity: Some(format!("variant:{}:{}", s.name, last)),
                    kind: Some(SymbolKind::Enum),
                });
            }
        }
        None
    }

    fn resolve_dot(
        &self,
        file: &Path,
        tokens: &[Token],
        idx: usize,
        name: &str,
    ) -> Option<Resolution> {
        let line = tokens[idx].line;
        // Is this a call (`recv.method(...)`) or a field access?
        let is_call = matches!(tokens.get(idx + 1).map(|t| &t.kind), Some(TokenKind::LParen));
        let receiver_ty = self.receiver_type(file, line, tokens, idx, name)?;
        let base = base_type(&receiver_ty);
        if is_call {
            // A user-defined method on this receiver type.
            if let Some(sym) = self.symbols.iter().position(|s| {
                s.kind == SymbolKind::Method
                    && s.name == name
                    && s.receiver.as_deref().map(base_type).as_deref() == Some(base.as_str())
            }) {
                let s = &self.symbols[sym];
                return Some(Resolution {
                    symbol: Some(sym),
                    def: Some((s.file.clone(), s.line, s.col)),
                    detail: Some(s.detail_for(&self.file_package(file))),
                    identity: Some(format!("sym:{}:{}:{}", s.file.display(), s.line, s.col)),
                    kind: Some(SymbolKind::Method),
                });
            }
            // A builtin method: hover shows the signature, but
            // there is no Ferra source to jump to.
            if let Some(detail) = builtin_method_detail(&receiver_ty, name) {
                return Some(Resolution {
                    symbol: None,
                    def: None,
                    detail: Some(detail),
                    identity: Some(format!("builtin:{}:{}", self.source_ty(&receiver_ty), name)),
                    kind: None,
                });
            }
            return None;
        }
        // Field access on a struct value.
        if let Some(sym) = self.symbols.iter().position(|s| {
            s.kind == SymbolKind::Struct && (s.name == base || s.qualified.ends_with(&format!("::{base}")))
        }) {
            let s = &self.symbols[sym];
            if let Some((_, fty)) = s.fields.iter().find(|(f, _)| f == name) {
                return Some(Resolution {
                    symbol: Some(sym),
                    def: Some((s.file.clone(), s.line, s.col)),
                    detail: Some(format!("{}.{}: {}", s.name, name, fty)),
                    identity: Some(format!("field:{}:{}", s.name, name)),
                    kind: None,
                });
            }
        }
        None
    }

    /// The receiver type of a `.name` at `tokens[idx]`, from the
    /// checker's recorded call sites first, then from the
    /// receiver identifier's local type.
    fn receiver_type(
        &self,
        file: &Path,
        line: usize,
        tokens: &[Token],
        idx: usize,
        method: &str,
    ) -> Option<String> {
        // The checker recorded this exact call site (by statement
        // line and method name).
        if let Some(call) = self.method_calls.iter().find(|c| {
            c.method == method && c.line == line && c.file.as_deref() == Some(file)
        }) {
            return Some(call.receiver_ty.clone());
        }
        // The receiver is the identifier just before the `.`.
        if idx >= 2 {
            if let TokenKind::Ident(recv) = &tokens[idx - 2].kind {
                if recv == "self" {
                    return self.enclosing_impl_target(file, line).map(|(t, _, _)| t);
                }
                if let Some(local) = self.local_at(file, line, recv) {
                    return Some(local.info.ty.clone());
                }
                // A type name used as a value (e.g. `Point::new`
                // is `::`, not `.`) — no receiver type.
                return None;
            }
        }
        None
    }

    // ---------- completion support ----------

    /// Demangle a checker-recorded type string to source
    /// names: every word that is a mangled internal name
    /// (`__ferra__app__Point`) becomes its last display
    /// segment (`Point`). Builtin types (`String`, `Vec<T>`)
    /// and unmangled names pass through unchanged. Without
    /// this, project-mode locals carry mangled types that
    /// match no symbol, so field hover/definition and `.`
    /// completion on struct values silently return nothing.
    pub fn source_ty(&self, ty: &str) -> String {
        let mut out = String::with_capacity(ty.len());
        let mut word = String::new();
        let flush = |word: &mut String, out: &mut String| {
            if !word.is_empty() {
                if let Some(disp) = self.display_names.get(word.as_str()) {
                    out.push_str(disp.rsplit("::").next().unwrap_or(disp));
                } else {
                    out.push_str(word);
                }
                word.clear();
            }
        };
        for c in ty.chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                word.push(c);
            } else {
                flush(&mut word, &mut out);
                out.push(c);
            }
        }
        flush(&mut word, &mut out);
        out
    }

    /// Methods offered after `.` on a value of `receiver_ty`
    /// (§2.6): user-defined methods of that type, then the
    /// builtin methods the checker accepts for it. Each entry is
    /// `(label, detail, definition)`.
    pub fn methods_of(&self, receiver_ty: &str) -> Vec<(String, String, Option<(PathBuf, usize, usize)>)> {
        let receiver_ty = self.source_ty(receiver_ty);
        let base = base_type(&receiver_ty);
        let mut out: Vec<(String, String, Option<(PathBuf, usize, usize)>)> = Vec::new();
        for s in &self.symbols {
            if s.kind == SymbolKind::Method
                && s.name != "new"
                && s.receiver.as_deref().map(base_type).as_deref() == Some(base.as_str())
            {
                out.push((
                    s.name.clone(),
                    s.detail.clone(),
                    Some((s.file.clone(), s.line, s.col)),
                ));
            }
        }
        for (name, detail) in builtin_methods(&receiver_ty) {
            if !out.iter().any(|(n, _, _)| n == &name) {
                out.push((name, detail, None));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Symbols visible at a position for plain (non-dot,
    /// non-`::`) completion: items from the current file, items
    /// from other files of the same package, and `pub` items
    /// from dependency packages. The caller adds locals and
    /// filters by prefix.
    pub fn visible_symbols(&self, file: &Path) -> Vec<&Symbol> {
        let pkg = self.file_package(file);
        let mut out: Vec<&Symbol> = Vec::new();
        for s in &self.symbols {
            if matches!(s.kind, SymbolKind::Local | SymbolKind::Param) || s.is_test {
                continue;
            }
            if s.file == file {
                out.push(s);
            } else if !pkg.is_empty() && s.package == pkg {
                out.push(s);
            } else if !s.package.is_empty() && s.package != pkg && s.is_pub {
                out.push(s);
            }
        }
        out
    }

    /// `pub` items of a package (by original name), for `pkg::`
    /// completion.
    pub fn pub_items_of_package(&self, pkg_orig: &str) -> Vec<&Symbol> {
        self.symbols
            .iter()
            .filter(|s| {
                s.package == pkg_orig
                    && s.is_pub
                    && !s.is_test
                    && !matches!(s.kind, SymbolKind::Local | SymbolKind::Param | SymbolKind::Module | SymbolKind::Method)
            })
            .collect()
    }

    /// The original package name for a normalized name as
    /// written in source (`text_utils` -> `text-utils`).
    pub fn pkg_original(&self, normalized: &str) -> Option<&str> {
        self.pkg_names.get(normalized).map(|s| s.as_str())
    }

    /// The current text of a file in the index, if it is one.
    pub fn file_text(&self, file: &Path) -> Option<&str> {
        self.files.get(file).map(|f| f.text.as_str())
    }

    /// The `(struct, field)` defined at this exact token, if the
    /// token is a struct field definition.
    pub fn field_def_at(&self, file: &Path, line: usize, col: usize) -> Option<(String, String)> {
        self.field_defs
            .iter()
            .find(|(_, _, f, l, c)| f == file && *l == line && *c == col)
            .map(|(s, f, _, _, _)| (s.clone(), f.clone()))
    }

    // ---------- references / rename (v4.1, §1.2-1.3) ----------

    /// Every use of the symbol under the cursor, as
    /// `(file, line, col, len)` (1-based line/col, char length),
    /// in file order then source order — the definition site
    /// included, unless `include_decl` is false. The cursor must
    /// resolve to a symbol; otherwise the result is empty.
    pub fn references_of(
        &self,
        file: &Path,
        text: &str,
        line: usize,
        col: usize,
        include_decl: bool,
    ) -> Vec<(PathBuf, usize, usize, usize)> {
        let Some(target) = self.resolve_at(file, text, line, col) else {
            return Vec::new();
        };
        let Some(identity) = target.identity.clone() else {
            return Vec::new();
        };
        let def_loc = target.def.clone();
        let mut out: Vec<(PathBuf, usize, usize, usize)> = Vec::new();
        let mut files: Vec<PathBuf> = self.files.keys().cloned().collect();
        files.sort();
        for f in &files {
            let Some(ftext) = self.file_text(f) else {
                continue;
            };
            let Ok(tokens) = lex(ftext) else {
                continue;
            };
            for (i, tok) in tokens.iter().enumerate() {
                let TokenKind::Ident(name) = &tok.kind else {
                    continue;
                };
                let Some(res) = self.resolve_token(f, &tokens, i) else {
                    continue;
                };
                if res.identity.as_deref() == Some(identity.as_str()) {
                    let len = name.chars().count();
                    out.push((f.clone(), tok.line, tok.col, len));
                }
            }
        }
        if !include_decl {
            if let Some((df, dl, dc)) = def_loc {
                out.retain(|(f, l, c, _)| !(f == &df && *l == dl && *c == dc));
            }
        }
        out
    }

    // ---------- document / workspace symbols (v4.1, §1.4-1.5) ----------

    /// Document symbols for one file: top-level items defined in
    /// it, in source order, with struct fields / enum variants /
    /// function locals as children.
    pub fn document_symbols(&self, file: &Path) -> Vec<DocSymbol> {
        let mut items: Vec<&Symbol> = self
            .symbols
            .iter()
            .filter(|s| s.file == file)
            .collect();
        items.sort_by_key(|s| (s.line, s.col));
        let mut out: Vec<DocSymbol> = Vec::new();
        for s in items {
            let mut children: Vec<DocSymbol> = Vec::new();
            match s.kind {
                SymbolKind::Struct => {
                    let mut fields: Vec<&(String, String, PathBuf, usize, usize)> = self
                        .field_defs
                        .iter()
                        .filter(|(st, _, f, _, _)| *st == s.name && f == file)
                        .collect();
                    fields.sort_by_key(|(_, _, _, l, c)| (*l, *c));
                    for (_, fname, _, fline, fcol) in fields {
                        children.push(DocSymbol {
                            name: fname.clone(),
                            kind: 8,
                            line: *fline,
                            col: *fcol,
                            len: fname.chars().count(),
                            children: vec![],
                        });
                    }
                }
                SymbolKind::Enum => {
                    let text = self.file_text(file).unwrap_or("");
                    for variant in &s.variants {
                        if let Some((vline, vcol)) =
                            enum_variant_token(text, s.line, variant)
                        {
                            children.push(DocSymbol {
                                name: variant.clone(),
                                kind: 22,
                                line: vline,
                                col: vcol,
                                len: variant.chars().count(),
                                children: vec![],
                            });
                        }
                    }
                }
                SymbolKind::Function | SymbolKind::Method => {
                    let mut locals: Vec<&LocalSym> = self
                        .locals
                        .iter()
                        .filter(|l| {
                            l.info.file.as_deref() == Some(file) && l.info.fn_line == s.line
                        })
                        .collect();
                    locals.sort_by_key(|l| (l.line, l.col));
                    for l in locals {
                        children.push(DocSymbol {
                            name: l.info.name.clone(),
                            kind: 13,
                            line: l.line,
                            col: l.col,
                            len: l.info.name.chars().count(),
                            children: vec![],
                        });
                    }
                }
                _ => {}
            }
            out.push(DocSymbol {
                name: s.name.clone(),
                kind: s.kind.lsp_symbol_kind(),
                line: s.line,
                col: s.col,
                len: s.name.chars().count(),
                children,
            });
        }
        out
    }

    /// Workspace symbols matching `query` (case-insensitive
    /// substring of the bare name), top-level items only, capped
    /// at 100, in file then source order.
    pub fn workspace_symbols(&self, query: &str) -> Vec<&Symbol> {
        let q = query.to_lowercase();
        let mut out: Vec<&Symbol> = self
            .symbols
            .iter()
            .filter(|s| {
                !matches!(s.kind, SymbolKind::Local | SymbolKind::Param)
                    && (q.is_empty() || s.name.to_lowercase().contains(&q))
            })
            .collect();
        out.sort_by_key(|s| (s.file.clone(), s.line, s.col));
        out.truncate(100);
        out
    }

    // ---------- semantic tokens (v4.1, §1.6) ----------

    /// Semantic tokens for one open document: `(line, col, len,
    /// token type, modifiers)` with 1-based char line/col, in
    /// source order. The caller converts to LSP's 0-based UTF-16
    /// delta encoding.
    pub fn semantic_tokens(&self, file: &Path, text: &str) -> Vec<SemanticToken> {
        let Ok(tokens) = lex_with_comments(text) else {
            return Vec::new();
        };
        let mut out: Vec<SemanticToken> = Vec::new();
        for (i, tok) in tokens.iter().enumerate() {
            match &tok.kind {
                TokenKind::Eof => {}
                TokenKind::LineComment(t) => {
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: 2 + t.chars().count(),
                        ty: ST_COMMENT,
                        modifiers: 0,
                    });
                }
                TokenKind::BlockComment(t) => {
                    // A multi-line comment is one token per line:
                    // LSP tokens never span lines.
                    let newlines = t.matches('\n').count();
                    let mut line = tok.line;
                    let mut first = true;
                    for (n, segment) in t.split('\n').enumerate() {
                        let len = if first {
                            2 + segment.chars().count()
                        } else if n == newlines {
                            segment.chars().count() + 2
                        } else {
                            segment.chars().count()
                        };
                        out.push(SemanticToken {
                            line,
                            col: if first { tok.col } else { 1 },
                            len,
                            ty: ST_COMMENT,
                            modifiers: 0,
                        });
                        line += 1;
                        first = false;
                    }
                }
                TokenKind::Int(_) | TokenKind::Float(_) => {
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: token_len(&tok.kind),
                        ty: ST_NUMBER,
                        modifiers: 0,
                    });
                }
                TokenKind::Str(s) => {
                    // The token holds the decoded string; its
                    // source length is the raw literal, recovered
                    // from the line text.
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: str_literal_len(text, tok.line, tok.col, s),
                        ty: ST_STRING,
                        modifiers: 0,
                    });
                }
                TokenKind::Char(_) => {
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: token_len(&tok.kind),
                        ty: ST_STRING,
                        modifiers: 0,
                    });
                }
                TokenKind::Ident(name) => {
                    let (ty, modifiers) = self.classify_ident(file, &tokens, i, name);
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: name.chars().count(),
                        ty,
                        modifiers,
                    });
                }
                k if is_keyword_kind(k) => {
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: token_len(k),
                        ty: ST_KEYWORD,
                        modifiers: 0,
                    });
                }
                TokenKind::Not => {
                    // `!` after an identifier is a macro bang
                    // (`println!`); otherwise it is the not operator.
                    let ty = if i > 0 && matches!(tokens[i - 1].kind, TokenKind::Ident(_)) {
                        ST_MACRO
                    } else {
                        ST_OPERATOR
                    };
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: 1,
                        ty,
                        modifiers: 0,
                    });
                }
                k if is_operator_kind(k) => {
                    out.push(SemanticToken {
                        line: tok.line,
                        col: tok.col,
                        len: token_len(k),
                        ty: ST_OPERATOR,
                        modifiers: 0,
                    });
                }
                _ => {}
            }
        }
        out
    }

    /// The semantic token type + modifiers for one identifier
    /// token, from the same resolution hover uses.
    fn classify_ident(&self, file: &Path, tokens: &[Token], idx: usize, name: &str) -> (i64, i64) {
        let mut modifiers = 0i64;
        if let Some(res) = self.resolve_token(file, tokens, idx) {
            if let Some((df, dl, dc)) = &res.def {
                if df == file && *dl == tokens[idx].line && *dc == tokens[idx].col {
                    modifiers |= STM_DECLARATION;
                }
            }
            if let Some(id) = &res.identity {
                if id.starts_with("field:") {
                    return (ST_PROPERTY, modifiers);
                }
                if id.starts_with("variant:") {
                    return (ST_ENUM_MEMBER, modifiers);
                }
                if id.starts_with("builtin:") {
                    return (ST_METHOD, modifiers);
                }
                if id.starts_with("mod:") {
                    return (ST_NAMESPACE, modifiers);
                }
            }
            if let Some(kind) = res.kind {
                return (
                    match kind {
                        SymbolKind::Function => ST_FUNCTION,
                        SymbolKind::Method => ST_METHOD,
                        SymbolKind::Struct => ST_STRUCT,
                        SymbolKind::Enum => ST_ENUM,
                        SymbolKind::Trait => ST_INTERFACE,
                        SymbolKind::Const => ST_VARIABLE,
                        SymbolKind::Local => ST_VARIABLE,
                        SymbolKind::Param => ST_PARAMETER,
                        SymbolKind::Module => ST_NAMESPACE,
                    },
                    if kind == SymbolKind::Const {
                        modifiers | STM_READONLY
                    } else {
                        modifiers
                    },
                );
            }
            return (ST_VARIABLE, modifiers);
        }
        // Unresolved: a macro name (`foo!`), a builtin type
        // (`Vec`, `String`, `i32`), a call callee, or a plain
        // unknown identifier.
        let next = tokens.get(idx + 1).map(|t| &t.kind);
        if matches!(next, Some(TokenKind::Not)) {
            return (ST_MACRO, modifiers);
        }
        if is_builtin_type(name) {
            return (ST_TYPE, modifiers);
        }
        if matches!(next, Some(TokenKind::LParen)) {
            return (ST_FUNCTION, modifiers);
        }
        (ST_VARIABLE, modifiers)
    }

    // ---------- signature help (v4.1, §1.10) ----------

    /// Signature help for the innermost unclosed call at the
    /// cursor: `(label, parameter labels, active parameter)`.
    /// `None` when the cursor is not inside a call, or the callee
    /// does not resolve.
    pub fn signature_at(&self, file: &Path, text: &str, line: usize, col: usize) -> Option<SignatureInfo> {
        let (pline, pcol) = innermost_open_paren(text, line, col)?;
        let tokens = lex(text).ok()?;
        let open_idx = tokens
            .iter()
            .position(|t| t.line == pline && t.col == pcol && t.kind == TokenKind::LParen)?;
        // The callee name is the identifier just before the `(`.
        let mut name_idx = open_idx.checked_sub(1)?;
        while matches!(
            tokens[name_idx].kind,
            TokenKind::LineComment(_) | TokenKind::BlockComment(_)
        ) {
            name_idx = name_idx.checked_sub(1)?;
        }
        let TokenKind::Ident(_) = &tokens[name_idx].kind else {
            return None;
        };
        let label = match self.resolve_at(
            file,
            text,
            tokens[name_idx].line,
            tokens[name_idx].col,
        ) {
            Some(res) => res.detail?,
            None => {
                // A builtin associated function (`String::from`,
                // `Vec::new`, ...) has no index entry; its
                // signature comes from the checker-side table.
                let path = qualified_path_before(&tokens, name_idx);
                assoc_fn_detail(&path)?
            }
        };
        let params = split_signature_params(&label);
        // The active parameter is the number of top-level commas
        // between the call's `(` and the cursor.
        let mut active = 0usize;
        let mut depth = 0i32;
        for tok in tokens.iter().skip(open_idx + 1) {
            if tok.line > line || (tok.line == line && tok.col >= col) {
                break;
            }
            match tok.kind {
                TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
                TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => depth -= 1,
                TokenKind::Comma if depth == 0 => active += 1,
                _ => {}
            }
        }
        Some(SignatureInfo {
            label,
            params,
            active_param: active,
        })
    }
}

/// The source name of an item: the last segment of its
/// qualified display name (`app::double` -> `double`). In
/// single-file mode there is no display name and the internal
/// name already is the source name. Without this, project-mode
/// symbols would carry mangled names (`__ferra__app__double`)
/// and no bare-name lookup could ever find them.
fn source_name(prog: &Program, internal: &str) -> String {
    let bare = prog
        .display_names
        .get(internal)
        .and_then(|d| d.rsplit("::").next().map(|s| s.to_string()))
        .unwrap_or_else(|| internal.to_string());
    crate::ast::strip_test_prefix(&bare)
}

/// Build the index from a checked program. `prog` is the merged
/// program *before* expansion (so `impl` items are still items);
/// `info` is the `ProgramInfo` from checking the expanded
/// program; `files_text` maps every file in the program to its
/// current text (open buffers win over disk).
pub fn build_analysis(
    prog: &Program,
    info: &ProgramInfo,
    files_text: HashMap<PathBuf, String>,
) -> Analysis {
    let mut files: HashMap<PathBuf, FileInfo> = HashMap::new();
    for (path, text) in &files_text {
        files.insert(
            path.clone(),
            FileInfo {
                text: text.clone(),
                prog: crate::parser::parse(text).ok(),
                package: String::new(),
            },
        );
    }
    let mut symbols: Vec<Symbol> = Vec::new();
    let push = |symbols: &mut Vec<Symbol>, sym: Symbol| {
        if !symbols.iter().any(|s| s.name == sym.name && s.file == sym.file && s.kind == sym.kind && s.line == sym.line) {
            symbols.push(sym);
        }
    };

    let vis = |name: &str| prog.visibility.get(name);
    let file_of = |internal: &str, fallback: &PathBuf| -> PathBuf {
        prog.item_files
            .get(internal)
            .cloned()
            .unwrap_or_else(|| fallback.clone())
    };
    let first_file: PathBuf = files_text.keys().next().cloned().unwrap_or_default();

    for item in &prog.items {
        match item {
            Item::Fn(f) => {
                let v = vis(&f.name);
                let file = file_of(&f.name, &first_file);
                let src = source_name(prog, &f.name);
                let detail = match info.fns.get(&f.name) {
                    Some(sig) => fn_detail(&src, &f.type_params, &sig.params, &sig.ret),
                    None => fn_detail_ast(f, &src),
                };
                let (line, col) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), f.line, TokenKind::KwFn, &src, f.col);
                push(&mut symbols, Symbol {
                    name: source_name(prog, &f.name),
                    qualified: crate::ast::strip_test_prefix(&prog.display_names.get(&f.name).cloned().unwrap_or_else(|| f.name.clone())),
                    kind: SymbolKind::Function,
                    file: file.clone(),
                    line,
                    col,
                    detail,
                    package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                    is_pub: v.map(|v| v.public).unwrap_or(false),
                    module: v.map(|v| v.module.clone()).unwrap_or_default(),
                    receiver: None,
                    trait_name: None,
                    target_file: None,
                    variants: vec![],
                    fields: vec![],
                    is_test: crate::ast::is_test_fn_name(&f.name),
                });
                if let Some(fi) = files.get_mut(&file) {
                    if fi.package.is_empty() {
                        fi.package = v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default();
                    }
                }
            }
            Item::Struct(s) => {
                let v = vis(&s.name);
                let file = file_of(&s.name, &first_file);
                let fields: Vec<(String, String)> = s
                    .fields
                    .iter()
                    .map(|(n, t)| (n.clone(), type_to_string(t)))
                    .collect();
                let src = source_name(prog, &s.name);
                let detail = format!(
                    "struct {} {{ {} }}",
                    src,
                    fields.iter().map(|(n, t)| format!("{n}: {t}")).collect::<Vec<_>>().join(", ")
                );
                let (line, col) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), s.line, TokenKind::KwStruct, &src, s.col);
                push(&mut symbols, Symbol {
                    name: source_name(prog, &s.name),
                    qualified: prog.display_names.get(&s.name).cloned().unwrap_or_else(|| s.name.clone()),
                    kind: SymbolKind::Struct,
                    file: file.clone(),
                    line,
                    col,
                    detail,
                    package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                    is_pub: v.map(|v| v.public).unwrap_or(false),
                    module: v.map(|v| v.module.clone()).unwrap_or_default(),
                    receiver: None,
                    trait_name: None,
                    target_file: None,
                    variants: vec![],
                    fields,
                    is_test: false,
                });
                if let Some(fi) = files.get_mut(&file) {
                    if fi.package.is_empty() {
                        fi.package = v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default();
                    }
                }
            }
            Item::Enum(e) => {
                let v = vis(&e.name);
                let file = file_of(&e.name, &first_file);
                let variants: Vec<String> = e.variants.iter().map(|var| var.name.clone()).collect();
                let src = source_name(prog, &e.name);
                let detail = format!(
                    "enum {} {{ {} }}",
                    src,
                    e.variants
                        .iter()
                        .map(|var| {
                            if var.fields.is_empty() {
                                var.name.clone()
                            } else {
                                format!(
                                    "{}({})",
                                    var.name,
                                    var.fields.iter().map(type_to_string).collect::<Vec<_>>().join(", ")
                                )
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let (line, col) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), e.line, TokenKind::KwEnum, &src, e.col);
                push(&mut symbols, Symbol {
                    name: source_name(prog, &e.name),
                    qualified: prog.display_names.get(&e.name).cloned().unwrap_or_else(|| e.name.clone()),
                    kind: SymbolKind::Enum,
                    file: file.clone(),
                    line,
                    col,
                    detail,
                    package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                    is_pub: v.map(|v| v.public).unwrap_or(false),
                    module: v.map(|v| v.module.clone()).unwrap_or_default(),
                    receiver: None,
                    trait_name: None,
                    target_file: None,
                    variants,
                    fields: vec![],
                    is_test: false,
                });
            }
            Item::Const(c) => {
                let v = vis(&c.name);
                let file = file_of(&c.name, &first_file);
                let ty = match &c.ty {
                    Some(t) => type_to_string(t),
                    None => info
                        .consts
                        .get(&c.name)
                        .map(|t| t.to_string())
                        .unwrap_or_default(),
                };
                let value = const_value_text(
                    &files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(),
                    c.line,
                    &c.name,
                );
                let src = source_name(prog, &c.name);
                let detail = format!("const {}: {} = {}", src, ty, value);
                let (line, col) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), c.line, TokenKind::KwConst, &src, c.col);
                push(&mut symbols, Symbol {
                    name: source_name(prog, &c.name),
                    qualified: prog.display_names.get(&c.name).cloned().unwrap_or_else(|| c.name.clone()),
                    kind: SymbolKind::Const,
                    file: file.clone(),
                    line,
                    col,
                    detail,
                    package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                    is_pub: v.map(|v| v.public).unwrap_or(false),
                    module: v.map(|v| v.module.clone()).unwrap_or_default(),
                    receiver: None,
                    trait_name: None,
                    target_file: None,
                    variants: vec![],
                    fields: vec![],
                    is_test: false,
                });
            }
            Item::Trait { name, methods, line, .. } => {
                let v = vis(name);
                let file = file_of(name, &first_file);
                let src = source_name(prog, name);
                let detail = format!(
                    "trait {} {{ {} }}",
                    src,
                    methods
                        .iter()
                        .map(|m| {
                            let params = render_params(&m.params);
                            let ret = m.ret.as_ref().map(|r| format!(" -> {}", type_to_string(r))).unwrap_or_default();
                            format!("fn {}({}){}", m.name, params, ret)
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                );
                let (line, col) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), *line, TokenKind::KwTrait, &src, 1);
                push(&mut symbols, Symbol {
                    name: source_name(prog, name),
                    qualified: prog.display_names.get(name).cloned().unwrap_or_else(|| name.clone()),
                    kind: SymbolKind::Trait,
                    file: file.clone(),
                    line,
                    col,
                    detail,
                    package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                    is_pub: v.map(|v| v.public).unwrap_or(false),
                    module: v.map(|v| v.module.clone()).unwrap_or_default(),
                    receiver: None,
                    trait_name: None,
                    target_file: None,
                    variants: vec![],
                    fields: vec![],
                    is_test: false,
                });
                // Trait methods (for hovering the declaration).
                for m in methods {
                    let params = render_params(&m.params);
                    let ret = m.ret.as_ref().map(|r| format!(" -> {}", type_to_string(r))).unwrap_or_default();
                    let (mline, mcol) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), m.line, TokenKind::KwFn, &m.name, 1);
                    push(&mut symbols, Symbol {
                        name: m.name.clone(),
                        qualified: format!("{src}::{}", m.name),
                        kind: SymbolKind::Method,
                        file: file.clone(),
                        line: mline,
                        col: mcol,
                        detail: format!("fn {src}::{}({}){}", m.name, params, ret),
                        package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                        is_pub: v.map(|v| v.public).unwrap_or(false),
                        module: v.map(|v| v.module.clone()).unwrap_or_default(),
                        receiver: Some(src.clone()),
                        trait_name: Some(src.clone()),
                        target_file: None,
                        variants: vec![],
                        fields: vec![],
                        is_test: false,
                    });
                }
            }
            Item::Impl { target, trait_name, methods, line, .. } => {
                // The merged program's impl target is the
                // rewritten (mangled) type in project mode
                // (`__ferra__app__Point`); the method symbol's
                // receiver, detail and qualified name all want
                // the source spelling (`Point`), or no receiver
                // match ever succeeds. (The `vis` / `file`
                // lookups below still use the raw target, since
                // the generated free-function names are built
                // from it.)
                let target_s = source_ty_of(prog, &type_to_string(target));
                let file = prog
                    .item_files
                    .get(&crate::ast::method_fn_name(target, &methods.first().map(|m| m.name.as_str()).unwrap_or("")))
                    .cloned()
                    .unwrap_or_else(|| first_file.clone());
                let _ = line;
                for m in methods {
                    let params = render_params(&m.params);
                    let ret = m.ret.as_ref().map(|r| format!(" -> {}", type_to_string(r))).unwrap_or_default();
                    let (mline, mcol) = name_token(&files.get(&file).map(|fi| fi.text.clone()).unwrap_or_default(), m.line, TokenKind::KwFn, &m.name, m.col);
                    let v = vis(&crate::ast::method_fn_name(target, &m.name));
                    push(&mut symbols, Symbol {
                        name: m.name.clone(),
                        qualified: format!("{target_s}::{}", m.name),
                        kind: SymbolKind::Method,
                        file: file.clone(),
                        line: mline,
                        col: mcol,
                        detail: format!("fn {target_s}::{}({}){}", m.name, params, ret),
                        package: v.map(|v| prog.package_names.get(&v.package).cloned().unwrap_or_else(|| v.package.clone())).unwrap_or_default(),
                        is_pub: v.map(|v| v.public).unwrap_or(false),
                        module: v.map(|v| v.module.clone()).unwrap_or_default(),
                        receiver: Some(target_s.clone()),
                        trait_name: trait_name.clone(),
                        target_file: None,
                        variants: vec![],
                        fields: vec![],
                        is_test: false,
                    });
                }
            }
            Item::Mod { .. } => {}
        }
    }

    // Module symbols, from each file's own parse.
    for (path, fi) in files.iter() {
        if let Some(fp) = &fi.prog {
            for item in &fp.items {
                if let Item::Mod { name, line } = item {
                    let resolved = path.parent().unwrap_or_else(|| Path::new(".")).join(format!("{name}.fer"));
                    let (l, c) = name_token(&fi.text, *line, TokenKind::KwMod, name, 1);
                    push(&mut symbols, Symbol {
                        name: name.clone(),
                        qualified: name.clone(),
                        kind: SymbolKind::Module,
                        file: path.clone(),
                        line: l,
                        col: c,
                        detail: format!("mod {name}"),
                        package: fi.package.clone(),
                        is_pub: true,
                        module: String::new(),
                        receiver: None,
                        trait_name: None,
                        target_file: Some(resolved),
                        variants: vec![],
                        fields: vec![],
                        is_test: false,
                    });
                }
            }
        }
    }

    // Package per file: from any symbol defined in that file.
    for sym in &symbols {
        if let Some(fi) = files.get_mut(&sym.file) {
            if fi.package.is_empty() && !sym.package.is_empty() {
                fi.package = sym.package.clone();
            }
        }
    }

    // Locals, from the checker's records, with definition
    // columns resolved by a token scan of the defining file.
    let mut locals: Vec<LocalSym> = Vec::new();
    for info_local in &info.check_info.locals {
        let Some(file) = &info_local.file else { continue };
        let Some(fi) = files.get(file) else { continue };
        // Demangle the recorded type: in project mode the
        // checker sees mangled names, but hover text and
        // receiver matching both want the source spelling.
        let mut info_local = info_local.clone();
        info_local.ty = source_ty_of(prog, &info_local.ty);
        let (line, col) = local_def_token(&fi.text, &info_local);
        let detail = if info_local.is_param {
            format!("param {}: {}", info_local.name, info_local.ty)
        } else if info_local.mutable {
            format!("let mut {}: {}", info_local.name, info_local.ty)
        } else {
            format!("let {}: {}", info_local.name, info_local.ty)
        };
        locals.push(LocalSym {
            info: info_local,
            line,
            col,
            detail,
        });
    }
    // Deduplicate locals (the checker may record the same binding
    // twice for a `for` variable seen in two passes — it does not,
    // but be safe): keep the first per (fn, name, line).
    locals.dedup_by(|a, b| {
        a.info.fn_name == b.info.fn_name && a.info.name == b.info.name && a.line == b.line
    });

    let mut method_calls = info.check_info.method_calls.clone();
    for call in &mut method_calls {
        call.receiver_ty = source_ty_of(prog, &call.receiver_ty);
    }
    // Struct field definitions, by a token scan of each struct's
    // declaring block (§1.2).
    let mut field_defs: Vec<(String, String, PathBuf, usize, usize)> = Vec::new();
    for s in &symbols {
        if s.kind != SymbolKind::Struct {
            continue;
        }
        if let Some(fi) = files.get(&s.file) {
            for (fname, fline, fcol) in struct_field_defs(&fi.text, s.line) {
                field_defs.push((s.name.clone(), fname, s.file.clone(), fline, fcol));
            }
        }
    }
    Analysis {
        symbols,
        locals,
        method_calls,
        field_defs,
        files,
        pkg_names: prog.package_names.clone(),
        display_names: prog.display_names.clone(),
    }
}

/// Demangle one type string against a program's display
/// names (the free form of `Analysis::source_ty`, used while
/// building the index).
fn source_ty_of(prog: &Program, ty: &str) -> String {
    let mut out = String::with_capacity(ty.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            if let Some(disp) = prog.display_names.get(word.as_str()) {
                out.push_str(disp.rsplit("::").next().unwrap_or(disp));
            } else {
                out.push_str(word);
            }
            word.clear();
        }
    };
    for c in ty.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// The base type of a (possibly referenced / generic) type
/// string: `&mut Vec<i32>` -> `Vec`, `[i32]` -> `[i32]`.
pub fn base_type(ty: &str) -> String {
    let t = ty.trim().trim_start_matches("&mut ").trim_start_matches('&').trim();
    if t.starts_with('[') {
        return t.to_string();
    }
    t.split('<').next().unwrap_or(t).trim().to_string()
}

/// Render a function signature from checker info.
fn fn_detail(name: &str, type_params: &[crate::ast::TypeParam], params: &[(String, crate::typecheck::Ty)], ret: &crate::typecheck::Ty) -> String {
    let tps = if type_params.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> = type_params
            .iter()
            .map(|tp| {
                if tp.bounds.is_empty() {
                    tp.name.clone()
                } else {
                    format!("{}: {}", tp.name, tp.bounds.join(" + "))
                }
            })
            .collect();
        format!("<{}>", parts.join(", "))
    };
    let params_s = params
        .iter()
        .map(|(n, t)| format!("{n}: {t}"))
        .collect::<Vec<_>>()
        .join(", ");
    let ret_s = if matches!(ret, crate::typecheck::Ty::Unit) {
        String::new()
    } else {
        format!(" -> {ret}")
    };
    format!("fn {name}{tps}({params_s}){ret_s}")
}

/// Render a function signature from the AST alone. `name` is
/// the source (display) name, never a mangled internal name.
fn fn_detail_ast(f: &crate::ast::FnItem, name: &str) -> String {
    let tps = if f.type_params.is_empty() {
        String::new()
    } else {
        let parts: Vec<String> = f
            .type_params
            .iter()
            .map(|tp| {
                if tp.bounds.is_empty() {
                    tp.name.clone()
                } else {
                    format!("{}: {}", tp.name, tp.bounds.join(" + "))
                }
            })
            .collect();
        format!("<{}>", parts.join(", "))
    };
    let params = render_params(&f.params);
    let ret = f.ret.as_ref().map(|r| format!(" -> {}", type_to_string(r))).unwrap_or_default();
    format!("fn {name}{tps}({params}){ret}")
}

/// Render a parameter list. A `self` parameter is rendered as
/// `self` / `&self` / `&mut self` from its type.
fn render_params(params: &[crate::ast::Param]) -> String {
    params
        .iter()
        .map(|p| {
            if p.name == "self" {
                match crate::ast::self_kind_of(&p.ty) {
                    Some(crate::ast::SelfKind::ByValue) => "self".to_string(),
                    Some(crate::ast::SelfKind::Ref) => "&self".to_string(),
                    Some(crate::ast::SelfKind::RefMut) => "&mut self".to_string(),
                    // `&self` in an `impl` is typed `&<Target>`,
                    // so `self_kind_of` misses it: the reference
                    // shape alone decides.
                    None => match &p.ty {
                        crate::ast::Type::Ref { mutable, .. } => {
                            if *mutable { "&mut self".to_string() } else { "&self".to_string() }
                        }
                        _ => "self".to_string(),
                    },
                }
            } else {
                format!("{}: {}", p.name, type_to_string(&p.ty))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The struct named by the identifier before the `{` that opens
/// the brace group containing the token at `idx` — the struct of
/// a struct literal (`Point { x: 1 }`). `None` when the token is
/// not inside a struct literal.
fn struct_literal_name(tokens: &[Token], idx: usize) -> Option<String> {
    let mut depth = 0i32;
    let mut j = idx;
    while j > 0 {
        j -= 1;
        match &tokens[j].kind {
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => depth += 1,
            TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => {
                if depth == 0 {
                    if tokens[j].kind != TokenKind::LBrace {
                        return None;
                    }
                    let mut k = j;
                    while k > 0 {
                        k -= 1;
                        match &tokens[k].kind {
                            TokenKind::Ident(n) => return Some(n.clone()),
                            TokenKind::LineComment(_) | TokenKind::BlockComment(_) => continue,
                            _ => return None,
                        }
                    }
                    return None;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
}

/// Field definitions of the struct declared at `struct_line`:
/// `(field name, line, col)` for each `name:` at the top level of
/// the struct's `{...}` block. Comments are skipped, so a comment
/// before the first field does not hide it.
fn struct_field_defs(text: &str, struct_line: usize) -> Vec<(String, usize, usize)> {
    let Ok(tokens) = lex(text) else {
        return Vec::new();
    };
    let Some(open) = tokens
        .iter()
        .position(|t| t.line >= struct_line && t.kind == TokenKind::LBrace)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut i = open + 1;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                depth -= 1;
                if depth < 0 {
                    break;
                }
            }
            TokenKind::Ident(name) if depth == 0 => {
                if let Some(TokenKind::Colon) = tokens.get(i + 1).map(|t| &t.kind) {
                    out.push((name.clone(), tokens[i].line, tokens[i].col));
                }
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// The definition token of one enum variant: the `Ident(variant)`
/// at the top level of the enum's `{...}` block.
fn enum_variant_token(text: &str, enum_line: usize, variant: &str) -> Option<(usize, usize)> {
    let Ok(tokens) = lex(text) else {
        return None;
    };
    let open = tokens
        .iter()
        .position(|t| t.line >= enum_line && t.kind == TokenKind::LBrace)?;
    let mut depth = 0i32;
    let mut i = open + 1;
    while i < tokens.len() {
        match &tokens[i].kind {
            TokenKind::LBrace | TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RBrace | TokenKind::RParen | TokenKind::RBracket => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            TokenKind::Ident(name) if depth == 0 && name == variant => {
                return Some((tokens[i].line, tokens[i].col));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The (line, col) of the name token of an item: scan the file's
/// tokens for the keyword on `line`, then the following
/// identifier equal to `name`. Falls back to (`line`,
/// `fallback_col`).
fn name_token(text: &str, line: usize, keyword: TokenKind, name: &str, fallback_col: usize) -> (usize, usize) {
    let Ok(tokens) = lex(text) else {
        return (line, fallback_col);
    };
    for (i, tok) in tokens.iter().enumerate() {
        if tok.line == line && tok.kind == keyword {
            // The name is the next identifier token after the
            // keyword (generics come after the name, not before).
            for next in tokens.iter().skip(i + 1) {
                if next.line != line {
                    break;
                }
                if let TokenKind::Ident(n) = &next.kind {
                    if n == name {
                        return (next.line, next.col);
                    }
                    break;
                }
                break;
            }
        }
    }
    (line, fallback_col)
}

/// The definition token of a local: scan the definition line for
/// the binding name after `let` / `mut` / `for` / `(`, or in the
/// enclosing function's parameter list.
fn local_def_token(text: &str, local: &LocalInfo) -> (usize, usize) {
    let Ok(tokens) = lex(text) else {
        return (local.line, 1);
    };
    // Parameters: the name inside the `fn` header, which
    // starts on `fn_line` and may span several lines. Scan from
    // the `fn` keyword until the parameter list closes or the
    // body `{` opens.
    if local.is_param {
        let mut seen_fn = false;
        let mut depth = 0i32;
        for tok in &tokens {
            if tok.line < local.fn_line {
                continue;
            }
            match &tok.kind {
                TokenKind::KwFn if tok.line == local.fn_line => seen_fn = true,
                TokenKind::LParen if seen_fn => depth += 1,
                TokenKind::RParen if seen_fn => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                TokenKind::LBrace if seen_fn => break,
                TokenKind::Ident(n) if seen_fn && depth >= 1 && n == &local.name => {
                    return (tok.line, tok.col);
                }
                _ => {}
            }
        }
        return (local.fn_line, 1);
    }
    // `let` / `let mut` / `let (a, b)` / `for x in ...`: the first
    // identifier equal to the name on the definition line.
    for tok in &tokens {
        if tok.line == local.line {
            if let TokenKind::Ident(n) = &tok.kind {
                if n == &local.name {
                    return (tok.line, tok.col);
                }
            }
        }
    }
    (local.line, 1)
}

/// The source text of a `const` value: the text after `=` on the
/// declaration line, up to `;`.
fn const_value_text(text: &str, line: usize, name: &str) -> String {
    let Some(line_text) = text.lines().nth(line.saturating_sub(1)) else {
        return String::new();
    };
    let Some(eq) = line_text.find('=') else {
        return String::new();
    };
    let after = &line_text[eq + 1..];
    let value = after.split(';').next().unwrap_or(after).trim();
    if value.is_empty() {
        return name.to_string();
    }
    value.to_string()
}

/// The word at a 1-based (line, col) in `text`: the maximal
/// `[A-Za-z0-9_]` run containing the cursor, plus its start/end
/// columns (1-based, end exclusive).
pub fn word_at(text: &str, line: usize, col: usize) -> Option<(String, usize, usize)> {
    let line_text = text.lines().nth(line.saturating_sub(1))?;
    let chars: Vec<char> = line_text.chars().collect();
    let idx = col.saturating_sub(1);
    if idx >= chars.len() || !is_word_char(chars[idx]) {
        // The cursor may sit just after the word.
        if idx == 0 || idx > chars.len() || !is_word_char(chars[idx - 1]) {
            return None;
        }
        let mut start = idx - 1;
        while start > 0 && is_word_char(chars[start - 1]) {
            start -= 1;
        }
        let word: String = chars[start..idx].iter().collect();
        return Some((word, start + 1, idx + 1));
    }
    let mut start = idx;
    while start > 0 && is_word_char(chars[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while end < chars.len() && is_word_char(chars[end]) {
        end += 1;
    }
    let word: String = chars[start..end].iter().collect();
    Some((word, start + 1, end + 1))
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// True when the (line, col) position is inside a string literal
/// or a comment in `text`. Line-based, so it works on text that
/// does not lex (mid-edit).
pub fn in_string_or_comment(text: &str, line: usize, col: usize) -> bool {
    let mut in_block_comment = false;
    let mut in_string = false;
    let mut escaped = false;
    for (i, line_text) in text.lines().enumerate() {
        let lineno = i + 1;
        let chars: Vec<char> = line_text.chars().collect();
        let limit = if lineno == line { col.saturating_sub(1) } else { chars.len() };
        let mut j = 0usize;
        while j < limit.min(chars.len()) {
            let c = chars[j];
            if in_block_comment {
                if c == '*' && j + 1 < chars.len() && chars[j + 1] == '/' {
                    in_block_comment = false;
                    j += 2;
                    continue;
                }
                j += 1;
                continue;
            }
            if in_string {
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
                j += 1;
                continue;
            }
            if c == '/' && j + 1 < chars.len() && chars[j + 1] == '/' {
                if lineno == line {
                    return true;
                }
                break;
            }
            if c == '/' && j + 1 < chars.len() && chars[j + 1] == '*' {
                in_block_comment = true;
                j += 2;
                continue;
            }
            if c == '"' {
                in_string = true;
                j += 1;
                continue;
            }
            j += 1;
        }
        if lineno == line {
            return in_block_comment || in_string;
        }
    }
    false
}

// ---------- builtin methods ----------
//
// The methods the type checker accepts on builtin types
// (`src/typecheck.rs`, `infer_call`). Used for hover on a
// builtin method call (no Ferra source to jump to) and for
// completion after `.` when the receiver type is a builtin.
// Signatures are the checker's: `len() -> i32`, `push(x: T)`,
// and so on. Only methods the checker actually accepts are
// listed — a wrong method list is worse than none (§8 Q2).

fn builtin_methods(receiver_ty: &str) -> Vec<(String, String)> {
    let base = base_type(receiver_ty);
    let mut out: Vec<(String, String)> = Vec::new();
    let add = |out: &mut Vec<(String, String)>, name: &str, params: &str, ret: &str| {
        let ret_s = if ret.is_empty() { String::new() } else { format!(" -> {ret}") };
        out.push((name.to_string(), format!("fn {base}::{name}({params}){ret_s}")));
    };
    match base.as_str() {
        "String" | "str" => {
            add(&mut out, "len", "&self", "i32");
            add(&mut out, "is_empty", "&self", "bool");
            add(&mut out, "contains", "&self, needle: &str", "bool");
            add(&mut out, "starts_with", "&self, prefix: &str", "bool");
            add(&mut out, "ends_with", "&self, suffix: &str", "bool");
            add(&mut out, "find", "&self, needle: &str", "i32");
            add(&mut out, "trim", "&self", "String");
            add(&mut out, "trim_start", "&self", "String");
            add(&mut out, "trim_end", "&self", "String");
            add(&mut out, "split", "&self, sep: &str", "Vec<String>");
            add(&mut out, "to_string", "&self", "String");
            add(&mut out, "to_lowercase", "&self", "String");
            add(&mut out, "to_uppercase", "&self", "String");
            add(&mut out, "clone", "&self", "String");
            add(&mut out, "lines", "&self", "Vec<String>");
            if base == "String" {
                add(&mut out, "push", "&mut self, c: char", "");
                add(&mut out, "push_str", "&mut self, s: &str", "");
                add(&mut out, "push_byte", "&mut self, b: u8", "");
                add(&mut out, "capacity", "&self", "i32");
                add(&mut out, "reserve", "&mut self, additional: i32", "");
            }
        }
        "Vec" => {
            let elem = generic_arg(receiver_ty, 0).unwrap_or_else(|| "T".to_string());
            add(&mut out, "len", "&self", "i32");
            add(&mut out, "push", &format!("&mut self, x: {elem}"), "");
            add(&mut out, "sort", "&mut self", "");
            add(&mut out, "pop", "&mut self", &format!("Option<{elem}>"));
            add(&mut out, "insert", &format!("&mut self, index: i32, x: {elem}"), "");
            add(&mut out, "remove", "&mut self, index: i32", &elem);
            add(&mut out, "swap_remove", "&mut self, index: i32", &elem);
            add(&mut out, "truncate", "&mut self, len: i32", "");
            add(&mut out, "clear", "&mut self", "");
            add(&mut out, "capacity", "&self", "i32");
            add(&mut out, "reserve", "&mut self, additional: i32", "");
            add(&mut out, "sort_by", &format!("&mut self, cmp: fn(&{elem}, &{elem}) -> i32"), "");
            add(&mut out, "map", "&self, f: fn(T) -> U", "Vec<U>");
            add(&mut out, "filter", "&self, f: fn(T) -> bool", &format!("Vec<{elem}>"));
            add(&mut out, "fold", "&self, init: A, f: fn(A, T) -> A", "A");
            add(&mut out, "collect", "&self", &format!("Vec<{elem}>"));
        }
        "BufReader" => {
            add(&mut out, "read_line", "&mut self", "Result<String, String>");
            add(&mut out, "read_bytes", "&mut self, n: i32", "Result<String, String>");
        }
        "BufWriter" => {
            add(&mut out, "write", "&mut self, s: &str", "Result<(), String>");
            add(&mut out, "write_line", "&mut self, s: &str", "Result<(), String>");
            add(&mut out, "flush", "&mut self", "Result<(), String>");
        }
        "HashMap" => {
            let v = generic_arg(receiver_ty, 1).unwrap_or_else(|| "V".to_string());
            add(&mut out, "len", "&self", "i32");
            add(&mut out, "insert", &format!("&mut self, key: &str, value: {v}"), "");
            add(&mut out, "get", "key: &str", &format!("Option<{v}>"));
            add(&mut out, "contains", "key: &str", "bool");
            add(&mut out, "remove", "&mut self, key: &str", "bool");
            add(&mut out, "keys", "&self", "Vec<String>");
            add(&mut out, "values", "&self", &format!("Vec<{v}>"));
            add(&mut out, "entries", "&self", &format!("Vec<(String, {v})>"));
        }
        "Sender" => {
            let t = generic_arg(receiver_ty, 0).unwrap_or_else(|| "T".to_string());
            add(&mut out, "send", &format!("&self, value: {t}"), "");
            add(&mut out, "clone", "&self", &format!("Sender<{t}>"));
        }
        "Receiver" => {
            let t = generic_arg(receiver_ty, 0).unwrap_or_else(|| "T".to_string());
            add(&mut out, "recv", "&self", &format!("Option<{t}>"));
        }
        "Mutex" => {
            let t = generic_arg(receiver_ty, 0).unwrap_or_else(|| "T".to_string());
            add(&mut out, "lock", "&self", &format!("MutexGuard<{t}>"));
        }
        "JoinHandle" => {
            let t = generic_arg(receiver_ty, 0).unwrap_or_else(|| "T".to_string());
            add(&mut out, "join", "self", &t);
        }
        // v4.8: SIMD vector methods (docs/design/V4.8.md §3-§5).
        "f32x4" | "f64x2" | "i32x4" | "i64x2" => {
            let lane = match base.as_str() {
                "f32x4" => "f32",
                "f64x2" => "f64",
                "i32x4" => "i32",
                _ => "i64",
            };
            add(&mut out, "extract", "&self, index: i32", lane);
            add(
                &mut out,
                "insert",
                &format!("&self, index: i32, value: {lane}"),
                &base,
            );
            add(&mut out, "reduce_add", "&self", lane);
            for m in ["cmp_eq", "cmp_ne", "cmp_lt", "cmp_le", "cmp_gt", "cmp_ge"] {
                add(&mut out, m, &format!("&self, other: {base}"), &base);
            }
            add(&mut out, "any", "&self", "bool");
            add(&mut out, "all", "&self", "bool");
            add(
                &mut out,
                "select",
                &format!("&self, then: {base}, else: {base}"),
                &base,
            );
            add(
                &mut out,
                "store",
                &format!("&self, data: &mut Vec<{lane}>, offset: i32"),
                "",
            );
        }
        "f32" | "f64" => {
            add(&mut out, "to_string", "&self", "String");
            for m in ["sqrt", "exp", "log", "sin", "cos", "tan", "floor", "ceil", "round", "abs"] {
                add(&mut out, m, "&self", &base);
            }
            add(&mut out, "pow", &format!("&self, y: {base}"), &base);
        }
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "isize" | "usize" | "bool" => {
            add(&mut out, "to_string", "&self", "String");
        }
        "char" => {
            add(&mut out, "to_string", "&self", "String");
            add(&mut out, "to_ascii_lowercase", "&self", "char");
            add(&mut out, "to_ascii_uppercase", "&self", "char");
        }
        _ => {
            // Arrays and slices (`[i32; 3]`, `[i32]`): only `len`.
            if base.starts_with('[') {
                add(&mut out, "len", "&self", "i32");
            }
        }
    }
    out
}

/// The hover detail of one builtin method call, if the checker
/// accepts that method on this receiver type.
pub fn builtin_method_detail(receiver_ty: &str, method: &str) -> Option<String> {
    builtin_methods(receiver_ty)
        .into_iter()
        .find(|(n, _)| n == method)
        .map(|(_, d)| d)
}

/// The `n`-th generic argument of a type string (`Vec<i32>` -> `i32`).
fn generic_arg(ty: &str, n: usize) -> Option<String> {
    let inner = ty.split('<').nth(1)?.trim_end_matches('>').trim();
    inner.split(',').nth(n).map(|s| s.trim().to_string())
}

/// The source length (in chars) of a token kind with fixed
/// spelling, for semantic tokens. Identifiers, strings and
/// comments are measured by the caller.
fn token_len(k: &TokenKind) -> usize {
    match k {
        TokenKind::Int(s) | TokenKind::Float(s) => s.chars().count(),
        TokenKind::Char(c) => {
            // `'x'` is 3 chars; an escape like `'\n'` is 4.
            if *c == '\'' || *c == '\\' {
                4
            } else {
                3
            }
        }
        TokenKind::KwFn => 2,
        TokenKind::KwLet | TokenKind::KwMut | TokenKind::KwFor => 3,
        TokenKind::KwMod => 3,
        TokenKind::KwIf | TokenKind::KwAs => 2,
        TokenKind::KwIn => 2,
        TokenKind::KwConst | TokenKind::KwWhile | TokenKind::KwBreak | TokenKind::KwTrait
        | TokenKind::KwImpl => 5,
        TokenKind::KwStruct => 6,
        TokenKind::KwEnum | TokenKind::KwElse | TokenKind::KwLoop | TokenKind::KwTrue
        | TokenKind::KwFalse => 4,
        TokenKind::KwMatch => 5,
        TokenKind::KwContinue => 8,
        TokenKind::KwReturn => 6,
        TokenKind::KwUnsafe => 6,
        TokenKind::KwPub => 3,
        TokenKind::Plus
        | TokenKind::Minus
        | TokenKind::Star
        | TokenKind::Slash
        | TokenKind::Percent
        | TokenKind::Eq
        | TokenKind::Lt
        | TokenKind::Gt
        | TokenKind::Not
        | TokenKind::Amp
        | TokenKind::Pipe
        | TokenKind::Caret
        | TokenKind::Question
        | TokenKind::Comma
        | TokenKind::Semi
        | TokenKind::Colon
        | TokenKind::Dot => 1,
        TokenKind::PlusEq
        | TokenKind::MinusEq
        | TokenKind::StarEq
        | TokenKind::SlashEq
        | TokenKind::PercentEq
        | TokenKind::EqEq
        | TokenKind::NotEq
        | TokenKind::LtEq
        | TokenKind::GtEq
        | TokenKind::AndAnd
        | TokenKind::OrOr
        | TokenKind::Shl
        | TokenKind::Shr
        | TokenKind::DotDot
        | TokenKind::Arrow
        | TokenKind::FatArrow
        | TokenKind::ColonColon => 2,
        TokenKind::LParen
        | TokenKind::RParen
        | TokenKind::LBracket
        | TokenKind::RBracket
        | TokenKind::LBrace
        | TokenKind::RBrace => 1,
        _ => 1,
    }
}

/// The source length of a string literal starting at
/// (line, col): scan the line for the closing quote, honouring
/// escapes. Falls back to the decoded length + 2.
fn str_literal_len(text: &str, line: usize, col: usize, decoded: &str) -> usize {
    let Some(line_text) = text.lines().nth(line.saturating_sub(1)) else {
        return decoded.chars().count() + 2;
    };
    let chars: Vec<char> = line_text.chars().collect();
    let mut i = col.saturating_sub(1);
    if i >= chars.len() || chars[i] != '"' {
        return decoded.chars().count() + 2;
    }
    i += 1;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '"' => return i - (col - 1) + 1,
            _ => i += 1,
        }
    }
    decoded.chars().count() + 2
}

fn is_keyword_kind(k: &TokenKind) -> bool {
    matches!(
        k,
        TokenKind::KwFn
            | TokenKind::KwLet
            | TokenKind::KwMut
            | TokenKind::KwConst
            | TokenKind::KwStruct
            | TokenKind::KwEnum
            | TokenKind::KwIf
            | TokenKind::KwElse
            | TokenKind::KwMatch
            | TokenKind::KwLoop
            | TokenKind::KwWhile
            | TokenKind::KwFor
            | TokenKind::KwIn
            | TokenKind::KwBreak
            | TokenKind::KwContinue
            | TokenKind::KwReturn
            | TokenKind::KwTrue
            | TokenKind::KwFalse
            | TokenKind::KwAs
            | TokenKind::KwUnsafe
            | TokenKind::KwPub
            | TokenKind::KwMod
            | TokenKind::KwImpl
            | TokenKind::KwTrait
    )
}

fn is_operator_kind(k: &TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
            | TokenKind::Eq
            | TokenKind::PlusEq
            | TokenKind::MinusEq
            | TokenKind::StarEq
            | TokenKind::SlashEq
            | TokenKind::PercentEq
            | TokenKind::EqEq
            | TokenKind::NotEq
            | TokenKind::Lt
            | TokenKind::LtEq
            | TokenKind::Gt
            | TokenKind::GtEq
            | TokenKind::AndAnd
            | TokenKind::OrOr
            | TokenKind::Amp
            | TokenKind::Pipe
            | TokenKind::Caret
            | TokenKind::Shl
            | TokenKind::Shr
            | TokenKind::Question
            | TokenKind::DotDot
            | TokenKind::Arrow
            | TokenKind::FatArrow
    )
}

/// Builtin type names: not symbols, but they are types, so a
/// semantic token for one is `type`, not `variable`.
fn is_builtin_type(name: &str) -> bool {
    matches!(
        name,
        "String" | "str" | "Vec" | "HashMap" | "Option" | "Result" | "Box" | "Mutex"
            | "Sender" | "Receiver" | "JoinHandle" | "Condvar" | "MutexGuard" | "TcpListener"
            | "TcpStream" | "UdpSocket" | "i8" | "i16" | "i32" | "i64" | "u8" | "u16"
            | "u32" | "u64" | "isize" | "usize" | "f32" | "f64" | "bool" | "char"
            | "f32x4" | "f64x2" | "i32x4" | "i64x2"
    )
}

/// The (line, col) of the innermost `(` that is still open at the
/// cursor (1-based), from a forward scan that skips strings,
/// line comments and block comments. `None` when the cursor is
/// not inside a call.
fn innermost_open_paren(text: &str, line: usize, col: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut in_string = false;
    let mut in_char = false;
    let mut escaped = false;
    let mut in_block_comment = false;
    let mut in_line_comment = false;
    let mut cur_line = 1usize;
    let mut cur_col = 1usize;
    let mut i = 0usize;
    while i < chars.len() {
        if cur_line > line || (cur_line == line && cur_col >= col) {
            break;
        }
        let c = chars[i];
        if c == '\n' {
            in_line_comment = false;
            cur_line += 1;
            cur_col = 1;
            i += 1;
            continue;
        }
        if in_line_comment {
            cur_col += 1;
            i += 1;
            continue;
        }
        if in_block_comment {
            if c == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                in_block_comment = false;
                cur_col += 2;
                i += 2;
                continue;
            }
            cur_col += 1;
            i += 1;
            continue;
        }
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            cur_col += 1;
            i += 1;
            continue;
        }
        if in_char {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '\'' {
                in_char = false;
            }
            cur_col += 1;
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            in_line_comment = true;
            cur_col += 2;
            i += 2;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            in_block_comment = true;
            cur_col += 2;
            i += 2;
            continue;
        }
        if c == '"' {
            in_string = true;
            cur_col += 1;
            i += 1;
            continue;
        }
        if c == '\'' {
            in_char = true;
            cur_col += 1;
            i += 1;
            continue;
        }
        if c == '(' {
            stack.push((cur_line, cur_col));
        } else if c == ')' {
            stack.pop();
        }
        cur_col += 1;
        i += 1;
    }
    stack.pop()
}

/// The `a::b::c` path ending at the identifier token `idx`
/// (segments joined with `::`), for builtin associated-function
/// lookup.
fn qualified_path_before(tokens: &[Token], idx: usize) -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut i = idx;
    loop {
        match &tokens[i].kind {
            TokenKind::Ident(n) => segments.insert(0, n.clone()),
            _ => return segments.join("::"),
        }
        if i < 2 {
            return segments.join("::");
        }
        if !matches!(tokens[i - 1].kind, TokenKind::ColonColon) {
            return segments.join("::");
        }
        i -= 2;
    }
}

/// Signatures of the checker's builtin associated functions and
/// std functions (the exact spellings `src/typecheck.rs`
/// accepts). Only these exist: a name that is not here has no
/// signature to show.
fn assoc_fn_detail(path: &str) -> Option<String> {
    let detail = match path {
        "String::from" => "fn String::from(s: &str) -> String",
        "String::from_utf8" => "fn String::from_utf8(bytes: Vec<u8>) -> Result<String, String>",
        "Vec::new" => "fn Vec::new() -> Vec<T>",
        "HashMap::new" => "fn HashMap::new() -> HashMap<String, V>",
        "Box::new" => "fn Box::new(value: T) -> Box<T>",
        "Box::from_raw" => "fn Box::from_raw(ptr: *mut T) -> Box<T>",
        "Mutex::new" => "fn Mutex::new(value: T) -> Mutex<T>",
        // v4.8: SIMD associated functions.
        "f32x4::splat" => "fn f32x4::splat(x: f32) -> f32x4",
        "f32x4::new" => "fn f32x4::new(a: f32, b: f32, c: f32, d: f32) -> f32x4",
        "f32x4::load" => "fn f32x4::load(data: &[f32], offset: i32) -> f32x4",
        "f64x2::splat" => "fn f64x2::splat(x: f64) -> f64x2",
        "f64x2::new" => "fn f64x2::new(a: f64, b: f64) -> f64x2",
        "f64x2::load" => "fn f64x2::load(data: &[f64], offset: i32) -> f64x2",
        "i32x4::splat" => "fn i32x4::splat(x: i32) -> i32x4",
        "i32x4::new" => "fn i32x4::new(a: i32, b: i32, c: i32, d: i32) -> i32x4",
        "i32x4::load" => "fn i32x4::load(data: &[i32], offset: i32) -> i32x4",
        "i64x2::splat" => "fn i64x2::splat(x: i64) -> i64x2",
        "i64x2::new" => "fn i64x2::new(a: i64, b: i64) -> i64x2",
        "i64x2::load" => "fn i64x2::load(data: &[i64], offset: i32) -> i64x2",
        "Condvar::new" | "std::sync::Condvar::new" => "fn Condvar::new() -> Condvar",
        "std::env::args" => "fn std::env::args() -> Vec<String>",
        "std::fs::read_to_string" => {
            "fn std::fs::read_to_string(path: &str) -> Result<String, String>"
        }
        "std::fs::read_bytes" => {
            "fn std::fs::read_bytes(path: &str) -> Result<Vec<u8>, String>"
        }
        "std::fs::read_up_to" => {
            "fn std::fs::read_up_to(path: &str, n: i32) -> Result<Vec<u8>, String>"
        }
        "std::time::unix_now" => "fn std::time::unix_now() -> i64",
        "std::time::unix_now_parts" => {
            "fn std::time::unix_now_parts() -> (i64, i32)"
        }
        "std::time::unix_now_millis" => {
            "fn std::time::unix_now_millis() -> i64"
        }
        "std::time::monotonic_nanos" => {
            "fn std::time::monotonic_nanos() -> i64"
        }
        "std::time::elapsed_nanos" => {
            "fn std::time::elapsed_nanos(start: i64) -> i64"
        }
        "std::time::elapsed_millis" => {
            "fn std::time::elapsed_millis(start: i64) -> i64"
        }
        "std::fs::append" => {
            "fn std::fs::append(path: &str, content: &str) -> Result<(), String>"
        }
        "std::fs::append_bytes" => {
            "fn std::fs::append_bytes(path: &str, bytes: Vec<u8>) -> Result<(), String>"
        }
        "std::io::read_stdin_line" => "fn std::io::read_stdin_line() -> Result<String, String>",
        "std::io::read_stdin_bytes" => "fn std::io::read_stdin_bytes(n: i32) -> Result<String, String>",
        "std::io::read_all" => "fn std::io::read_all() -> Result<String, String>",
        "std::io::read_fd" => "fn std::io::read_fd(fd: i32, n: i32) -> Result<String, String>",
        "std::io::write_fd" => "fn std::io::write_fd(fd: i32, s: &str) -> Result<(), String>",
        "std::io::close_fd" => "fn std::io::close_fd(fd: i32) -> Result<(), String>",
        "std::io::buf_reader_stdin" => "fn std::io::buf_reader_stdin() -> BufReader",
        "std::io::buf_reader_file" => "fn std::io::buf_reader_file(path: &str) -> Result<BufReader, String>",
        "std::io::buf_writer_stdout" => "fn std::io::buf_writer_stdout() -> BufWriter",
        "std::io::buf_writer_stderr" => "fn std::io::buf_writer_stderr() -> BufWriter",
        "std::io::buf_writer_file" => "fn std::io::buf_writer_file(path: &str) -> Result<BufWriter, String>",
        "std::io::buf_writer_append" => "fn std::io::buf_writer_append(path: &str) -> Result<BufWriter, String>",
        "std::process::run_capture" => "fn std::process::run_capture(path: &str, arg: &str, capture: &str) -> i32",
        "std::process::spawn" => "fn std::process::spawn(path: &str, arg: &str) -> Result<i64, String>",
        "std::process::wait" => "fn std::process::wait(pid: i64) -> Result<i32, String>",
        "std::process::spawn_pipe" => "fn std::process::spawn_pipe(path: &str, arg: &str) -> Result<(i64, i32), String>",
        "std::process::id" => "fn std::process::id() -> i64",
        "std::process::exit" => "fn std::process::exit(code: i32) -> i32",
        "std::path::join" => "fn std::path::join(a: &str, b: &str) -> String",
        "std::path::parent" => "fn std::path::parent(path: &str) -> String",
        "std::path::file_name" => "fn std::path::file_name(path: &str) -> String",
        "std::path::stem" => "fn std::path::stem(path: &str) -> String",
        "std::path::extension" => "fn std::path::extension(path: &str) -> String",
        "std::path::split" => "fn std::path::split(path: &str) -> Vec<String>",
        "std::path::is_absolute" => "fn std::path::is_absolute(path: &str) -> bool",
        "std::math::pi" => "fn std::math::pi() -> f64",
        "std::math::e" => "fn std::math::e() -> f64",
        _ => return None,
    };
    Some(detail.to_string())
}

/// Parameter labels of a signature detail string
/// (`fn double(x: i32) -> i32` -> `["x: i32"]`): the items
/// between the first `(` and its match, split on top-level
/// commas (commas inside `<...>` or nested `(...)` do not split).
fn split_signature_params(detail: &str) -> Vec<String> {
    let Some(open) = detail.find('(') else {
        return Vec::new();
    };
    let chars: Vec<char> = detail.chars().collect();
    let mut depth = 0i32;
    let mut angle = 0i32;
    let mut close = chars.len();
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    close = i;
                    break;
                }
            }
            '<' => angle += 1,
            '>' => angle -= 1,
            _ => {}
        }
        i += 1;
    }
    let inner: String = chars[open + 1..close].iter().collect();
    if inner.trim().is_empty() {
        return Vec::new();
    }
    let mut params = Vec::new();
    let mut cur = String::new();
    let mut d = 0i32;
    let mut a = 0i32;
    for c in inner.chars() {
        match c {
            '(' | '[' | '{' => {
                d += 1;
                cur.push(c);
            }
            ')' | ']' | '}' => {
                d -= 1;
                cur.push(c);
            }
            '<' => {
                a += 1;
                cur.push(c);
            }
            '>' => {
                a -= 1;
                cur.push(c);
            }
            ',' if d == 0 && a == 0 => {
                params.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        params.push(cur.trim().to_string());
    }
    params
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typecheck;

    fn checked(src: &str) -> (Program, ProgramInfo) {
        let prog = crate::parser::parse(src).unwrap();
        let info = typecheck::check_with_info(&prog).unwrap();
        (prog, info)
    }

    fn analysis_for(src: &str) -> Analysis {
        // The checker attributes locals to files via
        // `item_files`; the direct-parse path leaves it empty,
        // so fill it here the way the loader would, or every
        // local would be recorded with no file and dropped.
        let mut prog = crate::parser::parse(src).unwrap();
        let file = PathBuf::from("/tmp/t.fer");
        for item in &prog.items {
            if let Item::Fn(f) = item {
                prog.item_files.insert(f.name.clone(), file.clone());
            }
        }
        let info = typecheck::check_with_info(&prog).unwrap();
        let mut files = HashMap::new();
        files.insert(file, src.to_string());
        build_analysis(&prog, &info, files)
    }

    #[test]
    fn hover_strings() {
        let a = analysis_for(
            "struct Point { x: i32, y: i32 }\nfn double(x: i32) -> i32 { x * 2 }\nfn main() { let p = Point { x: 1, y: 2 }; println!(\"{}\", double(p.x)); }\n",
        );
        let f = a.symbols.iter().find(|s| s.name == "double").unwrap();
        assert_eq!(f.detail, "fn double(x: i32) -> i32");
        let s = a.symbols.iter().find(|s| s.name == "Point").unwrap();
        assert_eq!(s.detail, "struct Point { x: i32, y: i32 }");
    }

    #[test]
    fn resolve_local_and_fn() {
        let src = "fn double(x: i32) -> i32 { x * 2 }\nfn main() {\n    let v = 3;\n    println!(\"{}\", double(v));\n}\n";
        let a = analysis_for(src);
        let file = PathBuf::from("/tmp/t.fer");
        // `v` use on line 4 (col 27).
        let r = a.resolve_at(&file, src, 4, 27).unwrap();
        assert_eq!(r.detail.as_deref(), Some("let v: i32"));
        assert_eq!(r.def, Some((file.clone(), 3, 9)));
        // `double` call on line 4 (cols 20-25).
        let r = a.resolve_at(&file, src, 4, 22).unwrap();
        assert_eq!(r.detail.as_deref(), Some("fn double(x: i32) -> i32"));
        assert_eq!(r.def.map(|(_, l, _)| l), Some(1));
    }

    #[test]
    fn methods_of_string_and_struct() {
        let src = "struct Point { x: i32 }\nimpl Point {\n    fn get_x(&self) -> i32 { self.x }\n}\nfn main() { let s = String::from(\"hi\"); let n = s.len(); }\n";
        let a = analysis_for(src);
        let methods = a.methods_of("Point");
        assert!(methods.iter().any(|(n, d, _)| n == "get_x" && d == "fn Point::get_x(&self) -> i32"));
        let sm = a.methods_of("String");
        assert!(sm.iter().any(|(n, _, _)| n == "len"));
        assert!(sm.iter().any(|(n, _, _)| n == "push_str"));
    }

    #[test]
    fn word_at_and_string_detection() {
        let src = "fn main() {\n    let s = \"hello\";\n    // a comment\n}\n";
        assert_eq!(word_at(src, 2, 10).map(|(w, _, _)| w), Some("s".to_string()));
        assert!(in_string_or_comment(src, 2, 16));
        assert!(in_string_or_comment(src, 3, 8));
        assert!(!in_string_or_comment(src, 2, 6));
    }
}
