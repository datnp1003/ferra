// The Ferra language server — docs/design/LSP-FMT.md §2, §3.2, §3.3, §4.2.
//
// A single-threaded stdio JSON-RPC server (LSP 3.17 subset):
// `initialize`, `initialized`, `shutdown`, `exit`, document
// sync (full sync only), `publishDiagnostics`, `hover`,
// `definition` and `completion` (snippets + symbols, §2.6).
// It reuses the compiler pipeline verbatim — load, expand,
// typecheck, borrowcheck — and never runs codegen.
//
// Stdout is exclusively protocol traffic. Protocol errors and
// diagnostics go to stderr. The server never exits on a malformed
// message, an unknown method, or a handler error: it logs to
// stderr and keeps running.

use crate::analysis::{
    build_analysis, in_string_or_comment, word_at, Analysis, DocSymbol,
    SEMANTIC_TOKEN_MODIFIERS, SEMANTIC_TOKEN_TYPES,
};
use crate::json::{self, Json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Snippet completions (§2.6): `(label, insertText)`. Tabstops
/// are `$n`, the final cursor is `$0`. `insertTextFormat` is 2
/// (Snippet) and `kind` is 15 for every entry.
const SNIPPETS: &[(&str, &str)] = &[
    ("fn", "fn ${1:name}(${2:args}) -> ${3:Ret} {\n\t$0\n}"),
    ("struct", "struct ${1:Name} {\n\t${2:field}: ${3:Type},\n}"),
    ("enum", "enum ${1:Name} {\n\t${2:Variant},\n}"),
    ("impl", "impl ${1:Type} {\n\t$0\n}"),
    ("trait", "trait ${1:Name} {\n\tfn ${2:method}(&self) -> ${3:Ret};\n}"),
    ("match", "match ${1:expr} {\n\t${2:pattern} => ${3:expr},\n\t_ => ${4:expr},\n}"),
    ("println!", "println!(${1:\"{}\"}${2:, args});"),
    ("eprintln!", "eprintln!(${1:\"{}\"}${2:, args});"),
    ("let", "let ${1:mut }${2:name} = ${3:expr};"),
    ("for", "for ${1:item} in ${2:iter} {\n\t$0\n}"),
    ("while", "while (${1:cond}) {\n\t$0\n}"),
    ("if", "if (${1:cond}) {\n\t$0\n}"),
];

struct Document {
    uri: String,
    text: String,
    version: i64,
}

/// One diagnostic to publish: (file, message, line, col) — the
/// line/col are 1-based, as the compiler reports them.
struct Diagnostic {
    file: PathBuf,
    message: String,
    line: usize,
    col: usize,
}

struct Server {
    initialized: bool,
    shutdown: bool,
    root: Option<PathBuf>,
    documents: HashMap<PathBuf, Document>,
    analysis: Option<Analysis>,
}

impl Server {
    fn new() -> Self {
        Server {
            initialized: false,
            shutdown: false,
            root: None,
            documents: HashMap::new(),
            analysis: None,
        }
    }

    // ---------- transport ----------

    fn send(&self, msg: &Json) {
        let body = msg.to_string();
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = out.flush();
    }

    fn send_result(&self, id: &Json, result: Json) {
        self.send(&json::obj(vec![
            ("jsonrpc", Json::Str("2.0".into())),
            ("id", id.clone()),
            ("result", result),
        ]));
    }

    fn send_error(&self, id: &Json, code: i64, message: &str) {
        self.send(&json::obj(vec![
            ("jsonrpc", Json::Str("2.0".into())),
            ("id", id.clone()),
            (
                "error",
                json::obj(vec![
                    ("code", Json::Num(code as f64)),
                    ("message", Json::Str(message.to_string())),
                ]),
            ),
        ]));
    }

    fn send_notification(&self, method: &str, params: Json) {
        self.send(&json::obj(vec![
            ("jsonrpc", Json::Str("2.0".into())),
            ("method", Json::Str(method.to_string())),
            ("params", params),
        ]));
    }

    fn publish_diagnostics(&self, uri: &str, diagnostics: &[Json]) {
        self.send_notification(
            "textDocument/publishDiagnostics",
            json::obj(vec![
                ("uri", Json::Str(uri.to_string())),
                ("diagnostics", Json::Arr(diagnostics.to_vec())),
            ]),
        );
    }

    // ---------- check pipeline (§3.3) ----------

    /// Run the check pipeline for the document at `trigger` and
    /// publish diagnostics. On success the symbol index is
    /// rebuilt; on failure the previous index is kept (§3.3
    /// step 5), so hover and definition keep working on the last
    /// good state.
    fn check_and_publish(&mut self, trigger: &Path) {
        let overrides: HashMap<PathBuf, String> = self
            .documents
            .iter()
            .map(|(p, d)| (p.clone(), d.text.clone()))
            .collect();
        let outcome = check_document(trigger, &overrides);
        match outcome {
            Ok((prog, info)) => {
                let mut files_text: HashMap<PathBuf, String> = HashMap::new();
                for path in prog.item_files.values() {
                    if let Some(text) = overrides.get(path) {
                        files_text.insert(path.clone(), text.clone());
                    } else if let Ok(text) = std::fs::read_to_string(path) {
                        files_text.insert(path.clone(), text);
                    }
                }
                for (path, text) in &overrides {
                    files_text.entry(path.clone()).or_insert_with(|| text.clone());
                }
                self.analysis = Some(build_analysis(&prog, &info, files_text));
                for doc in self.documents.values() {
                    self.publish_diagnostics(&doc.uri, &[]);
                }
            }
            Err(diag) => {
                let diag_uri = path_to_uri(&diag.file);
                let diag_json = diagnostic_json(&diag);
                for doc in self.documents.values() {
                    if doc.uri == diag_uri {
                        self.publish_diagnostics(&doc.uri, &[diag_json.clone()]);
                    } else {
                        self.publish_diagnostics(&doc.uri, &[]);
                    }
                }
                // The error may belong to a file that is not open
                // (a dependency, §5.2 script 3): publish it for
                // that URI too, so the editor can show it.
                if !self.documents.values().any(|d| d.uri == diag_uri) {
                    self.publish_diagnostics(&diag_uri, &[diag_json]);
                }
            }
        }
    }

    // ---------- requests ----------

    fn handle_initialize(&mut self, params: &Json) -> Json {
        // The first workspace root, from `rootUri` or the first
        // `workspaceFolders` entry (§2.2).
        let mut root: Option<PathBuf> = None;
        if let Some(uri) = params.get("rootUri").and_then(|v| v.as_str()) {
            root = Some(uri_to_path(uri));
        }
        if root.is_none() {
            if let Some(folders) = params.get("workspaceFolders").and_then(|v| v.as_arr()) {
                if let Some(first) = folders.first() {
                    if let Some(uri) = first.get("uri").and_then(|v| v.as_str()) {
                        root = Some(uri_to_path(uri));
                    }
                }
            }
        }
        self.root = root;
        self.initialized = true;
        json::obj(vec![
            (
                "capabilities",
                json::obj(vec![
                    ("textDocumentSync", Json::Num(2.0)),
                    ("hoverProvider", Json::Bool(true)),
                    ("definitionProvider", Json::Bool(true)),
                    ("referencesProvider", Json::Bool(true)),
                    (
                        "renameProvider",
                        json::obj(vec![("prepareProvider", Json::Bool(true))]),
                    ),
                    ("documentSymbolProvider", Json::Bool(true)),
                    ("workspaceSymbolProvider", Json::Bool(true)),
                    (
                        "signatureHelpProvider",
                        json::obj(vec![(
                            "triggerCharacters",
                            Json::Arr(vec![Json::Str("(".into()), Json::Str(",".into())]),
                        )]),
                    ),
                    (
                        "semanticTokensProvider",
                        json::obj(vec![
                            (
                                "legend",
                                json::obj(vec![
                                    (
                                        "tokenTypes",
                                        Json::Arr(
                                            SEMANTIC_TOKEN_TYPES
                                                .iter()
                                                .map(|t| Json::Str(t.to_string()))
                                                .collect(),
                                        ),
                                    ),
                                    (
                                        "tokenModifiers",
                                        Json::Arr(
                                            SEMANTIC_TOKEN_MODIFIERS
                                                .iter()
                                                .map(|t| Json::Str(t.to_string()))
                                                .collect(),
                                        ),
                                    ),
                                ]),
                            ),
                            ("full", Json::Bool(true)),
                        ]),
                    ),
                    (
                        "completionProvider",
                        json::obj(vec![
                            (
                                "triggerCharacters",
                                Json::Arr(vec![Json::Str(".".into()), Json::Str(":".into())]),
                            ),
                            ("resolveProvider", Json::Bool(true)),
                        ]),
                    ),
                ]),
            ),
            (
                "serverInfo",
                json::obj(vec![
                    ("name", Json::Str("ferra-lsp".into())),
                    ("version", Json::Str(crate::VERSION.to_string())),
                ]),
            ),
        ])
    }

    fn doc_path(&self, params: &Json) -> Option<PathBuf> {
        let uri = params
            .get("textDocument")?
            .get("uri")?
            .as_str()?;
        Some(uri_to_path(uri))
    }

    fn position(&self, params: &Json) -> Option<(usize, usize)> {
        let pos = params.get("position")?;
        let line = pos.get("line")?.as_usize()?;
        let character = pos.get("character")?.as_usize()?;
        Some((line + 1, character + 1))
    }

    fn handle_hover(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Null);
        };
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Null);
        };
        let Some(res) = analysis.resolve_at(&path, &doc.text, line, col) else {
            return Ok(Json::Null);
        };
        let Some(detail) = res.detail else {
            return Ok(Json::Null);
        };
        let mut hover = vec![
            (
                "contents",
                json::obj(vec![
                    ("kind", Json::Str("markdown".into())),
                    ("value", Json::Str(format!("```ferra\n{detail}\n```"))),
                ]),
            ),
        ];
        if let Some((word, start, end)) = word_at(&doc.text, line, col) {
            let _ = word;
            hover.push((
                "range",
                json::obj(vec![
                    (
                        "start",
                        json::obj(vec![
                            ("line", Json::Num((line - 1) as f64)),
                            ("character", Json::Num((start - 1) as f64)),
                        ]),
                    ),
                    (
                        "end",
                        json::obj(vec![
                            ("line", Json::Num((line - 1) as f64)),
                            ("character", Json::Num((end - 1) as f64)),
                        ]),
                    ),
                ]),
            ));
        }
        Ok(json::obj(hover))
    }

    fn handle_definition(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Null);
        };
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Null);
        };
        let Some(res) = analysis.resolve_at(&path, &doc.text, line, col) else {
            return Ok(Json::Null);
        };
        let Some((file, l, c)) = res.def else {
            return Ok(Json::Null);
        };
        Ok(json::obj(vec![
            ("uri", Json::Str(path_to_uri(&file))),
            (
                "range",
                json::obj(vec![
                    (
                        "start",
                        json::obj(vec![
                            ("line", Json::Num((l - 1) as f64)),
                            ("character", Json::Num((c - 1) as f64)),
                        ]),
                    ),
                    (
                        "end",
                        json::obj(vec![
                            ("line", Json::Num((l - 1) as f64)),
                            ("character", Json::Num(c as f64)),
                        ]),
                    ),
                ]),
            ),
        ]))
    }

    fn handle_completion(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Arr(vec![]));
        };
        Ok(Json::Arr(self.completion_items(&path, &doc.text, line, col)))
    }

    // ---------- references / rename (v4.1, §1.2-1.3) ----------

    fn handle_references(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let include_decl = params
            .get("context")
            .and_then(|c| c.get("includeDeclaration"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Arr(vec![]));
        };
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Arr(vec![]));
        };
        let refs = analysis.references_of(&path, &doc.text, line, col, include_decl);
        let mut out = Vec::new();
        for (file, l, c, len) in refs {
            let text = analysis.file_text(&file).unwrap_or("");
            out.push(location_json(&file, text, l, c, len));
        }
        Ok(Json::Arr(out))
    }

    fn handle_rename(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let new_name = params
            .get("newName")
            .and_then(|v| v.as_str())
            .ok_or("missing newName")?;
        if !is_valid_rename(new_name) {
            return Err(format!("'{new_name}' is not a valid Ferra identifier"));
        }
        let Some(doc) = self.documents.get(&path) else {
            return Err("document is not open".to_string());
        };
        let Some(analysis) = &self.analysis else {
            return Err("no analysis available".to_string());
        };
        let Some(res) = analysis.resolve_at(&path, &doc.text, line, col) else {
            return Err("not a renameable symbol".to_string());
        };
        if res
            .identity
            .as_deref()
            .map_or(true, |id| id.starts_with("builtin:"))
        {
            return Err("builtin methods cannot be renamed".to_string());
        }
        let refs = analysis.references_of(&path, &doc.text, line, col, true);
        let mut changes: Vec<(String, Vec<Json>)> = Vec::new();
        for (file, l, c, len) in refs {
            let uri = path_to_uri(&file);
            let text = analysis.file_text(&file).unwrap_or("");
            let edit = json::obj(vec![
                ("range", lsp_range(text, l, c, len)),
                ("newText", Json::Str(new_name.to_string())),
            ]);
            if let Some((_, edits)) = changes.iter_mut().find(|(u, _)| *u == uri) {
                edits.push(edit);
            } else {
                changes.push((uri, vec![edit]));
            }
        }
        Ok(json::obj(vec![(
            "changes",
            Json::Obj(
                changes
                    .into_iter()
                    .map(|(u, e)| (u, Json::Arr(e)))
                    .collect(),
            ),
        )]))
    }

    fn handle_prepare_rename(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Null);
        };
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Null);
        };
        let Some((word, start, end)) = word_at(&doc.text, line, col) else {
            return Ok(Json::Null);
        };
        let Some(res) = analysis.resolve_at(&path, &doc.text, line, col) else {
            return Ok(Json::Null);
        };
        if res
            .identity
            .as_deref()
            .map_or(true, |id| id.starts_with("builtin:"))
        {
            return Ok(Json::Null);
        }
        Ok(json::obj(vec![
            ("range", lsp_range(&doc.text, line, start, end - start)),
            ("placeholder", Json::Str(word)),
        ]))
    }

    // ---------- document / workspace symbols (v4.1, §1.4-1.5) ----------

    fn handle_document_symbols(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Arr(vec![]));
        };
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Arr(vec![]));
        };
        let items = analysis.document_symbols(&path);
        Ok(Json::Arr(
            items
                .iter()
                .map(|s| doc_symbol_json(&doc.text, s))
                .collect(),
        ))
    }

    fn handle_workspace_symbols(&self, params: &Json) -> Result<Json, String> {
        let query = params.get("query").and_then(|v| v.as_str()).unwrap_or("");
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Arr(vec![]));
        };
        let mut out = Vec::new();
        for s in analysis.workspace_symbols(query) {
            let text = analysis.file_text(&s.file).unwrap_or("");
            out.push(json::obj(vec![
                ("name", Json::Str(s.name.clone())),
                (
                    "kind",
                    Json::Num(s.kind.lsp_symbol_kind() as f64),
                ),
                (
                    "location",
                    location_json(&s.file, text, s.line, s.col, s.name.chars().count()),
                ),
                ("containerName", Json::Str(s.module.clone())),
            ]));
        }
        Ok(Json::Arr(out))
    }

    // ---------- semantic tokens (v4.1, §1.6) ----------

    fn handle_semantic_tokens(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let empty = || json::obj(vec![("data", Json::Arr(vec![]))]);
        let Some(doc) = self.documents.get(&path) else {
            return Ok(empty());
        };
        let Some(analysis) = &self.analysis else {
            return Ok(empty());
        };
        let tokens = analysis.semantic_tokens(&path, &doc.text);
        let mut data: Vec<Json> = Vec::new();
        let mut prev_line = 0usize;
        let mut prev_col = 0usize;
        for t in tokens {
            let line_text = doc.text.lines().nth(t.line - 1).unwrap_or("");
            let line0 = t.line - 1;
            let col0 = char_col_to_utf16(line_text, t.col);
            let len = utf16_len(line_text, t.col, t.len);
            if len == 0 {
                continue;
            }
            let delta_line = line0 - prev_line;
            let delta_start = if delta_line == 0 {
                col0 - prev_col
            } else {
                col0
            };
            data.push(Json::Num(delta_line as f64));
            data.push(Json::Num(delta_start as f64));
            data.push(Json::Num(len as f64));
            data.push(Json::Num(t.ty as f64));
            data.push(Json::Num(t.modifiers as f64));
            prev_line = line0;
            prev_col = col0;
        }
        Ok(json::obj(vec![("data", Json::Arr(data))]))
    }

    // ---------- signature help (v4.1, §1.10) ----------

    fn handle_signature_help(&self, params: &Json) -> Result<Json, String> {
        let path = self.doc_path(params).ok_or("missing textDocument.uri")?;
        let (line, col) = self.position(params).ok_or("missing position")?;
        let Some(doc) = self.documents.get(&path) else {
            return Ok(Json::Null);
        };
        let Some(analysis) = &self.analysis else {
            return Ok(Json::Null);
        };
        let Some(sig) = analysis.signature_at(&path, &doc.text, line, col) else {
            return Ok(Json::Null);
        };
        let parameters: Vec<Json> = sig
            .params
            .iter()
            .map(|p| json::obj(vec![("label", Json::Str(p.clone()))]))
            .collect();
        Ok(json::obj(vec![
            (
                "signatures",
                Json::Arr(vec![json::obj(vec![
                    ("label", Json::Str(sig.label)),
                    ("parameters", Json::Arr(parameters)),
                ])]),
            ),
            ("activeSignature", Json::Num(0.0)),
            ("activeParameter", Json::Num(sig.active_param as f64)),
        ]))
    }

    /// Completion items at (line, col) (§2.6).
    fn completion_items(&self, file: &Path, text: &str, line: usize, col: usize) -> Vec<Json> {
        // No completion inside a string literal or a comment.
        if in_string_or_comment(text, line, col) {
            return vec![];
        }
        let line_text = text.lines().nth(line.saturating_sub(1)).unwrap_or("");
        let prefix: String = line_text.chars().take(col.saturating_sub(1)).collect();
        // The word being typed: the trailing `[A-Za-z0-9_]` run
        // of the prefix. (`word_at` would also match the word
        // *before* a `.`, which is the receiver, not the prefix.)
        let word: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let analysis = self.analysis.as_ref();

        // --- after `.`: methods of the receiver, and only those.
        // Any prefix ending in `.` is a dot context, even when
        // the receiver is not a plain identifier (`f().`) — then
        // the receiver type is unknown and nothing is offered
        // (§2.6: the server never guesses a method list).
        let after_dot = {
            let t = prefix
                .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
            t.trim_end().ends_with('.')
        };
        if after_dot {
            let Some(analysis) = analysis else {
                return vec![];
            };
            let Some(recv) = receiver_before_dot(&prefix) else {
                return vec![];
            };
            let Some(recv_ty) = receiver_type_of(analysis, file, line, &recv) else {
                return vec![];
            };
            // No prefix filtering here: the client filters by
            // the partial method name it already typed (e.g.
            // after `s.l` it still wants `push_str` offered).
            // Filtering server-side would hide valid methods.
            let _ = &word;
            return analysis
                .methods_of(&recv_ty)
                .into_iter()
                .map(|(name, detail, _)| completion_item(&name, 2, &detail, &name, 1))
                .collect();
        }

        // --- after `::`: items of the named package / module.
        if let Some(segments) = path_before_coloncolon(&prefix) {
            let Some(analysis) = analysis else {
                return vec![];
            };
            return self.coloncolon_items(analysis, file, &segments, &word);
        }

        // --- statement / item position: snippets + symbols.
        // A statement position is an empty line, a line ending
        // in `{` / `;` / `}`, or a line holding only a partial
        // word so far (`fn`, `println`) — the user is starting a
        // new statement. Any other prefix (an operator, `=`,
        // a call argument, ...) is an expression position.
        let trimmed = prefix.trim_end();
        let bare = trimmed.strip_suffix('!').unwrap_or(trimmed);
        // `bare` may carry indentation (`    fn`): only the
        // word itself decides whether this is a fresh statement.
        let at_statement_pos = trimmed.is_empty()
            || trimmed.ends_with('{')
            || trimmed.ends_with(';')
            || trimmed.ends_with('}')
            || bare.trim_start().chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        let mut items: Vec<Json> = Vec::new();
        if at_statement_pos {
            for (label, insert) in SNIPPETS {
                let key = label.trim_end_matches('!');
                if word.is_empty() || key.starts_with(&word) || label.starts_with(&word) {
                    items.push(completion_item(label, 15, "snippet", insert, 2));
                }
            }
        }
        if let Some(analysis) = analysis {
            let viewer_pkg = analysis.file_package(file);
            // Locals and parameters of the enclosing function.
            for local in analysis.locals_at(file, line) {
                if word.is_empty() || local.info.name.starts_with(&word) {
                    items.push(completion_item(
                        &local.info.name,
                        local.kind().completion_kind(),
                        &local.detail,
                        &local.info.name,
                        1,
                    ));
                }
            }
            for sym in analysis.visible_symbols(file) {
                if matches!(sym.kind, crate::analysis::SymbolKind::Method | crate::analysis::SymbolKind::Module) {
                    continue;
                }
                let label = if !sym.package.is_empty() && sym.package != viewer_pkg {
                    sym.qualified.clone()
                } else {
                    sym.name.clone()
                };
                let filter_key = label.rsplit("::").next().unwrap_or(&label);
                if !word.is_empty() && !filter_key.starts_with(&word) {
                    continue;
                }
                if items.iter().any(|it| it.get("label").and_then(|l| l.as_str()) == Some(label.as_str())) {
                    continue;
                }
                items.push(completion_item(
                    &label,
                    sym.kind.completion_kind(),
                    &sym.detail_for(&viewer_pkg),
                    &label,
                    1,
                ));
            }
        }
        // Snippets first, then symbols, alphabetical within each
        // group (§2.6: no ranking beyond the LSP default).
        items.sort_by(|a, b| {
            let ka = a.get("kind").and_then(|k| k.as_i64()).unwrap_or(0);
            let kb = b.get("kind").and_then(|k| k.as_i64()).unwrap_or(0);
            let group = |k: i64| if k == 15 { 0 } else { 1 };
            group(ka)
                .cmp(&group(kb))
                .then_with(|| {
                    a.get("label")
                        .and_then(|l| l.as_str())
                        .unwrap_or("")
                        .cmp(b.get("label").and_then(|l| l.as_str()).unwrap_or(""))
                })
        });
        items
    }

    fn coloncolon_items(
        &self,
        analysis: &Analysis,
        file: &Path,
        segments: &[String],
        word: &str,
    ) -> Vec<Json> {
        let viewer_pkg = analysis.file_package(file);
        let mut items: Vec<Json> = Vec::new();
        if segments.is_empty() {
            return items;
        }
        // `pkg::...` — the first segment names a package
        // (normalized name, as written in source).
        if let Some(orig) = analysis.pkg_original(&segments[0]) {
            let orig = orig.to_string();
            if segments.len() == 1 {
                for sym in analysis.pub_items_of_package(&orig) {
                    let label = format!("{}::{}", segments[0], sym.name);
                    if !word.is_empty() && !sym.name.starts_with(word) {
                        continue;
                    }
                    items.push(completion_item(
                        &label,
                        sym.kind.completion_kind(),
                        &sym.detail_for(&viewer_pkg),
                        &label,
                        1,
                    ));
                }
                return items;
            }
            // `pkg::mod::...`
            let module = segments[1..].join("::");
            for sym in analysis.pub_items_of_package(&orig) {
                if sym.module != module {
                    continue;
                }
                let label = format!("{}::{}", segments.join("::"), sym.name);
                if !word.is_empty() && !sym.name.starts_with(word) {
                    continue;
                }
                items.push(completion_item(
                    &label,
                    sym.kind.completion_kind(),
                    &sym.detail_for(&viewer_pkg),
                    &label,
                    1,
                ));
            }
            return items;
        }
        // `mod::...` — a module of the current package.
        let module = segments.join("::");
        for sym in analysis.visible_symbols(file) {
            if sym.module == module || sym.module.starts_with(&format!("{module}::")) {
                if !word.is_empty() && !sym.name.starts_with(word) {
                    continue;
                }
                items.push(completion_item(
                    &sym.name,
                    sym.kind.completion_kind(),
                    &sym.detail_for(&viewer_pkg),
                    &sym.name,
                    1,
                ));
            }
        }
        items
    }
}

fn completion_item(label: &str, kind: i64, detail: &str, insert_text: &str, insert_format: i64) -> Json {
    json::obj(vec![
        ("label", Json::Str(label.to_string())),
        ("kind", Json::Num(kind as f64)),
        ("detail", Json::Str(detail.to_string())),
        ("insertText", Json::Str(insert_text.to_string())),
        ("insertTextFormat", Json::Num(insert_format as f64)),
    ])
}

/// The receiver identifier before a `.` at the end of `prefix`
/// (after stripping a partial method name): `p.len` -> `p`,
/// `p.` -> `p`, `x + y.` -> `y`.
fn receiver_before_dot(prefix: &str) -> Option<String> {
    let trimmed = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let trimmed = trimmed.trim_end();
    if !trimmed.ends_with('.') {
        return None;
    }
    let before = &trimmed[..trimmed.len() - 1];
    let ident: String = before
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if ident.is_empty() {
        None
    } else {
        Some(ident)
    }
}

/// The `a :: b` segments typed before the cursor, when the
/// prefix ends with `::` (after stripping a partial name).
fn path_before_coloncolon(prefix: &str) -> Option<Vec<String>> {
    let trimmed = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let trimmed = trimmed.trim_end();
    if !trimmed.ends_with("::") {
        return None;
    }
    let path = &trimmed[..trimmed.len() - 2];
    let run: String = path
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let segments: Vec<String> = run
        .split("::")
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    if segments.is_empty() {
        None
    } else {
        Some(segments)
    }
}

/// The type of a receiver identifier at a position, from the
/// enclosing function's locals (or `self`'s impl target).
fn receiver_type_of(analysis: &Analysis, file: &Path, line: usize, recv: &str) -> Option<String> {
    if recv == "self" {
        return analysis.enclosing_impl_target(file, line).map(|(t, _, _)| t);
    }
    analysis.local_at(file, line, recv).map(|l| l.info.ty.clone())
}

fn diagnostic_json(diag: &Diagnostic) -> Json {
    let line = diag.line.saturating_sub(1);
    let col = diag.col.saturating_sub(1);
    json::obj(vec![
        (
            "range",
            json::obj(vec![
                (
                    "start",
                    json::obj(vec![
                        ("line", Json::Num(line as f64)),
                        ("character", Json::Num(col as f64)),
                    ]),
                ),
                (
                    "end",
                    json::obj(vec![
                        ("line", Json::Num(line as f64)),
                        ("character", Json::Num((col + 1) as f64)),
                    ]),
                ),
            ]),
        ),
        ("severity", Json::Num(1.0)),
        ("source", Json::Str("ferra".into())),
        ("message", Json::Str(diag.message.clone())),
    ])
}

/// A 0-based LSP range object.
fn range_json(sl: usize, sc: usize, el: usize, ec: usize) -> Json {
    json::obj(vec![
        (
            "start",
            json::obj(vec![
                ("line", Json::Num(sl as f64)),
                ("character", Json::Num(sc as f64)),
            ]),
        ),
        (
            "end",
            json::obj(vec![
                ("line", Json::Num(el as f64)),
                ("character", Json::Num(ec as f64)),
            ]),
        ),
    ])
}

/// The 0-based UTF-16 column of a 1-based char column on one line.
fn char_col_to_utf16(line_text: &str, char_col: usize) -> usize {
    let mut units = 0usize;
    for (i, c) in line_text.chars().enumerate() {
        if i + 1 >= char_col {
            break;
        }
        units += if (c as u32) > 0xFFFF { 2 } else { 1 };
    }
    units
}

/// The number of UTF-16 code units of `char_len` chars starting at
/// the 1-based char column `char_col` on one line.
fn utf16_len(line_text: &str, char_col: usize, char_len: usize) -> usize {
    line_text
        .chars()
        .skip(char_col.saturating_sub(1))
        .take(char_len)
        .map(|c| if (c as u32) > 0xFFFF { 2 } else { 1 })
        .sum()
}

/// The char index of a 0-based UTF-16 column on one line (clamped
/// to the end of the line).
fn utf16_col_to_char_idx(line_text: &str, utf16_col: usize) -> usize {
    let mut units = 0usize;
    for (i, c) in line_text.chars().enumerate() {
        if units >= utf16_col {
            return i;
        }
        units += if (c as u32) > 0xFFFF { 2 } else { 1 };
    }
    line_text.chars().count()
}

/// A 0-based LSP range for a 1-based char (line, col, len) span in
/// `text`, with columns converted to UTF-16 code units.
fn lsp_range(text: &str, line: usize, col: usize, len: usize) -> Json {
    let line_text = text.lines().nth(line.saturating_sub(1)).unwrap_or("");
    let start = char_col_to_utf16(line_text, col);
    let end = char_col_to_utf16(line_text, col + len);
    range_json(line - 1, start, line - 1, end)
}

/// A `Location` for a 1-based char span in `text`.
fn location_json(file: &Path, text: &str, line: usize, col: usize, len: usize) -> Json {
    json::obj(vec![
        ("uri", Json::Str(path_to_uri(file))),
        ("range", lsp_range(text, line, col, len)),
    ])
}

/// A document symbol as LSP `DocumentSymbol` JSON.
fn doc_symbol_json(text: &str, s: &DocSymbol) -> Json {
    let range = lsp_range(text, s.line, s.col, s.len);
    json::obj(vec![
        ("name", Json::Str(s.name.clone())),
        ("kind", Json::Num(s.kind as f64)),
        ("range", range.clone()),
        ("selectionRange", range),
        (
            "children",
            Json::Arr(
                s.children
                    .iter()
                    .map(|c| doc_symbol_json(text, c))
                    .collect(),
            ),
        ),
    ])
}

/// Whether `name` is a valid rename target: a Ferra identifier
/// that is not a keyword and not `self`.
fn is_valid_rename(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    !matches!(
        name,
        "fn" | "let" | "mut" | "const" | "struct" | "enum" | "if" | "else" | "match"
            | "loop" | "while" | "for" | "in" | "break" | "continue" | "return" | "true"
            | "false" | "as" | "unsafe" | "pub" | "mod" | "impl" | "trait" | "self"
    )
}

/// Byte offset of a 0-based LSP (line, UTF-16 character) position
/// in `text`; clamps the character to the line end, fails when
/// the line does not exist.
fn lsp_pos_to_byte(text: &str, line: usize, character: usize) -> Option<usize> {
    let mut byte = 0usize;
    for (i, line_text) in text.split('\n').enumerate() {
        if i == line {
            let char_idx = utf16_col_to_char_idx(line_text, character);
            let bytes: usize = line_text
                .chars()
                .take(char_idx)
                .map(|c| c.len_utf8())
                .sum();
            return Some(byte + bytes);
        }
        byte += line_text.len() + 1;
    }
    None
}

/// Apply a `didChange` change list to the document text
/// (incremental sync, §1.8). A change without a `range` replaces
/// the whole text; a change with a `range` splices. Returns
/// `None` (and the caller keeps the old text) when a range cannot
/// be resolved.
fn apply_incremental(text: &str, changes: &[Json]) -> Option<String> {
    let mut cur = text.to_string();
    for change in changes {
        let Some(new_text) = change.get("text").and_then(|v| v.as_str()) else {
            return None;
        };
        match change.get("range") {
            None => cur = new_text.to_string(),
            Some(range) => {
                let start = range.get("start")?;
                let end = range.get("end")?;
                let sl = start.get("line")?.as_usize()?;
                let sc = start.get("character")?.as_usize()?;
                let el = end.get("line")?.as_usize()?;
                let ec = end.get("character")?.as_usize()?;
                let start = lsp_pos_to_byte(&cur, sl, sc)?;
                let end = lsp_pos_to_byte(&cur, el, ec)?;
                if end < start {
                    return None;
                }
                cur.replace_range(start..end, new_text);
            }
        }
    }
    Some(cur)
}

/// `completionItem/resolve` (§1.7): enrich an item the server
/// sent with `documentation`. Symbol items get their hover detail
/// as a Markdown code block; snippets get a one-line description.
/// Items the server did not create (unknown label, no `detail`)
/// are returned unchanged.
fn resolve_completion_item(params: &Json) -> Json {
    let mut item = params.clone();
    let Json::Obj(fields) = &mut item else {
        return item;
    };
    if fields.iter().any(|(k, _)| k == "documentation") {
        return item;
    }
    let detail = fields
        .iter()
        .find(|(k, _)| k == "detail")
        .and_then(|(_, v)| v.as_str())
        .unwrap_or("")
        .to_string();
    let label = fields
        .iter()
        .find(|(k, _)| k == "label")
        .and_then(|(_, v)| v.as_str())
        .unwrap_or("")
        .to_string();
    let kind = fields
        .iter()
        .find(|(k, _)| k == "kind")
        .and_then(|(_, v)| v.as_i64())
        .unwrap_or(0);
    let doc = if kind == 15 {
        format!("Snippet: `{label}`")
    } else if !detail.is_empty() && detail != "snippet" {
        format!("```ferra\n{detail}\n```")
    } else {
        String::new()
    };
    if !doc.is_empty() {
        fields.push((
            "documentation".to_string(),
            json::obj(vec![
                ("kind", Json::Str("markdown".into())),
                ("value", Json::Str(doc)),
            ]),
        ));
    }
    item
}

/// Check one document: load (project or standalone, with open
/// buffers substituted), expand, typecheck, borrowcheck. On
/// success returns the merged program and its `ProgramInfo`; on
/// failure the first error, attributed to its file (§6.5).
fn check_document(
    trigger: &Path,
    overrides: &HashMap<PathBuf, String>,
) -> Result<(crate::ast::Program, crate::typecheck::ProgramInfo), Diagnostic> {
    let err = |message: String, file: Option<PathBuf>, line: usize, col: usize| Diagnostic {
        file: file.unwrap_or_else(|| trigger.to_path_buf()),
        message,
        line: line.max(1),
        col: col.max(1),
    };
    let prog = match find_manifest(trigger) {
        Some(manifest_path) => check_project(trigger, &manifest_path, overrides)?,
        None => crate::modules::load_program_with_features_tests(trigger, overrides, &[], true).map_err(|e| {
            err(e.message, e.file, e.line, e.col)
        })?,
    };
    let expanded = crate::expand::expand_program(&prog).map_err(|e| {
        err(e.message, None, e.line, e.col)
    })?;
    let info = crate::typecheck::check_with_info(&expanded).map_err(|e| {
        err(e.message, e.file, e.line, e.col)
    })?;
    crate::borrowck::check(&expanded, &info).map_err(|e| {
        err(e.message, e.file, e.line, e.col)
    })?;
    Ok((prog, info))
}

/// Walk up from `trigger`'s directory looking for `ferra.toml`
/// (§3.3 step 1), like project-mode `ferra check`.
fn find_manifest(trigger: &Path) -> Option<PathBuf> {
    let mut dir = trigger.parent().map(|p| p.to_path_buf())?;
    loop {
        let candidate = dir.join("ferra.toml");
        if candidate.exists() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Project-mode check: resolve the graph (read-only — the LSP
/// never writes `ferra.lock`), pick the target containing the
/// open document, load it with open buffers substituted.
fn check_project(
    trigger: &Path,
    manifest_path: &Path,
    overrides: &HashMap<PathBuf, String>,
) -> Result<crate::ast::Program, Diagnostic> {
    let err = |message: String| Diagnostic {
        file: trigger.to_path_buf(),
        message,
        line: 1,
        col: 1,
    };
    let manifest = crate::manifest::parse_manifest_file(manifest_path).map_err(|e| err(e))?;
    let (manifest, lockfile_dir) = if manifest.has_package {
        let dir = manifest.dir.clone();
        (manifest, dir)
    } else {
        // A virtual workspace: the member containing the open
        // document, else the first member.
        let members = manifest.workspace_members.clone().unwrap_or_default();
        let root_dir = manifest.dir.clone();
        let member_dirs = crate::resolve::expand_workspace_members(&root_dir, &members)
            .map_err(|e| err(e))?;
        let mut chosen: Option<PathBuf> = None;
        for dir in &member_dirs {
            if trigger.starts_with(dir) {
                chosen = Some(dir.clone());
                break;
            }
        }
        let dir = chosen.or_else(|| member_dirs.first().cloned()).ok_or_else(|| {
            err("workspace has no members".to_string())
        })?;
        let m = crate::manifest::parse_manifest_file(&dir.join("ferra.toml")).map_err(|e| err(e))?;
        (m, root_dir)
    };
    let graph = crate::resolve::resolve(manifest_path, &lockfile_dir).map_err(|e| err(e))?;
    let selected_norm = manifest.normalized_name();
    let specs = crate::targets_for(&manifest, true);
    let trigger_canon = std::fs::canonicalize(trigger).unwrap_or_else(|_| trigger.to_path_buf());
    let spec = specs
        .iter()
        .find(|s| {
            std::fs::canonicalize(&s.root).unwrap_or_else(|_| s.root.clone()) == trigger_canon
        })
        .or_else(|| specs.iter().find(|s| !s.is_lib))
        .or_else(|| specs.first())
        .ok_or_else(|| err("package has no targets to check".to_string()))?;
    let roots = crate::project_roots_tests(&graph, &selected_norm, spec, true, true).map_err(|e| err(e))?;
    crate::modules::load_project_with_overrides(&roots, overrides).map_err(|e| {
        Diagnostic {
            file: e.file.unwrap_or_else(|| trigger.to_path_buf()),
            message: e.message,
            line: e.line.max(1),
            col: e.col.max(1),
        }
    })
}

/// `file:///abs/path` -> `/abs/path` (percent-decoded).
pub fn uri_to_path(uri: &str) -> PathBuf {
    let stripped = uri.strip_prefix("file://").unwrap_or(uri);
    PathBuf::from(percent_decode(stripped))
}

/// `/abs/path` -> `file:///abs/path` (spaces and friends encoded).
pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut out = String::from("file://");
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `ferra lsp` (§4.2): no arguments, no flags. Reads JSON-RPC
/// on stdin, writes it on stdout, logs to stderr. Exits on the
/// `exit` notification: 0 after `shutdown`, 1 otherwise. EOF on
/// stdin exits 1. Never exits on a malformed message, an unknown
/// method, or a handler error.
pub fn run_lsp(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        eprintln!("error: 'ferra lsp' takes no arguments");
        return ExitCode::from(2);
    }
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut server = Server::new();
    loop {
        let msg = match read_message(&mut reader) {
            ReadResult::Message(text) => text,
            ReadResult::Eof => return ExitCode::from(1),
            ReadResult::BadHeader => {
                eprintln!("ferra-lsp: malformed header; skipping");
                continue;
            }
        };
        let parsed = match json::parse(&msg) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("ferra-lsp: parse error: {e}; staying alive");
                continue;
            }
        };
        let Json::Obj(_) = parsed else {
            eprintln!("ferra-lsp: message is not a JSON object; ignoring");
            continue;
        };
        let method = parsed.get("method").and_then(|m| m.as_str()).map(|s| s.to_string());
        let id = parsed.get("id").cloned();
        let params = parsed.get("params").cloned().unwrap_or(Json::Null);
        let Some(method) = method else {
            // A response from the client (we never send requests):
            // ignore it.
            if id.is_some() {
                eprintln!("ferra-lsp: ignoring client response");
            }
            continue;
        };
        // `exit` works before `initialize` too (exits 1).
        if method == "exit" {
            return if server.shutdown {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            };
        }
        if !server.initialized && method != "initialize" {
            if let Some(id) = &id {
                server.send_error(id, -32002, "Server not initialized");
            }
            continue;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dispatch(&mut server, &method, &params)
        }));
        match result {
            Ok(Ok(Some(reply))) => {
                if let Some(id) = &id {
                    server.send_result(id, reply);
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(code)) => {
                if let Some(id) = &id {
                    let (code, message) = code;
                    server.send_error(id, code, &message);
                }
            }
            Err(_) => {
                eprintln!("ferra-lsp: handler panicked; staying alive");
                if let Some(id) = &id {
                    server.send_error(id, -32603, "internal error");
                }
            }
        }
    }
}

enum ReadResult {
    Message(String),
    Eof,
    BadHeader,
}

/// Read one `Content-Length`-framed message from the reader.
fn read_message(reader: &mut BufReader<std::io::StdinLock<'_>>) -> ReadResult {
    let mut content_length: Option<usize> = None;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => return ReadResult::Eof,
            Ok(_) => {}
            Err(_) => return ReadResult::Eof,
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse::<usize>().ok();
            }
            // `Content-Type` and anything else is ignored (§3.2).
        } else {
            return ReadResult::BadHeader;
        }
    }
    let Some(len) = content_length else {
        return ReadResult::BadHeader;
    };
    let mut buf = vec![0u8; len];
    match reader.read_exact(&mut buf) {
        Ok(()) => match String::from_utf8(buf) {
            Ok(text) => ReadResult::Message(text),
            Err(_) => {
                eprintln!("ferra-lsp: message is not valid UTF-8; skipping");
                ReadResult::BadHeader
            }
        },
        Err(_) => ReadResult::Eof,
    }
}

/// Dispatch one method. `Ok(Some(json))` is a result to send,
/// `Ok(None)` is a notification (no reply),
/// `Err((code, message))` is a JSON-RPC error.
fn dispatch(server: &mut Server, method: &str, params: &Json) -> Result<Option<Json>, (i64, String)> {
    match method {
        "initialize" => Ok(Some(server.handle_initialize(params))),
        "initialized" => Ok(None),
        "shutdown" => {
            server.shutdown = true;
            Ok(Some(Json::Null))
        }
        "textDocument/didOpen" => {
            let doc = params
                .get("textDocument")
                .ok_or((-32602, "missing textDocument".to_string()))?;
            let uri = doc.get("uri").and_then(|v| v.as_str()).ok_or((-32602, "missing uri".to_string()))?;
            let text = doc
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or((-32602, "missing text".to_string()))?
                .to_string();
            let version = doc.get("version").and_then(|v| v.as_i64()).unwrap_or(0);
            let path = uri_to_path(uri);
            let canon = std::fs::canonicalize(&path).unwrap_or(path.clone());
            server.documents.insert(
                canon.clone(),
                Document {
                    uri: uri.to_string(),
                    text,
                    version,
                },
            );
            server.check_and_publish(&canon);
            Ok(None)
        }
        "textDocument/didChange" => {
            let doc = params
                .get("textDocument")
                .ok_or((-32602, "missing textDocument".to_string()))?;
            let uri = doc.get("uri").and_then(|v| v.as_str()).ok_or((-32602, "missing uri".to_string()))?;
            let version = doc.get("version").and_then(|v| v.as_i64()).unwrap_or(0);
            let path = uri_to_path(uri);
            let canon = std::fs::canonicalize(&path).unwrap_or(path.clone());
            let Some(changes) = params.get("contentChanges").and_then(|v| v.as_arr()) else {
                return Err((-32602, "missing contentChanges".to_string()));
            };
            if changes.is_empty() {
                return Ok(None);
            }
            // Incremental sync (§1.8): apply each change in order.
            // A change without a `range` is a full-text replace;
            // a change with a `range` splices. An unresolvable
            // range keeps the previous text and is logged.
            let current = server
                .documents
                .get(&canon)
                .map(|d| d.text.clone())
                .unwrap_or_default();
            let Some(text) = apply_incremental(&current, changes) else {
                eprintln!("ferra-lsp: didChange range could not be applied; document text unchanged");
                return Ok(None);
            };
            if let Some(doc) = server.documents.get_mut(&canon) {
                doc.text = text;
                doc.version = version;
            } else {
                server.documents.insert(
                    canon.clone(),
                    Document {
                        uri: uri.to_string(),
                        text,
                        version,
                    },
                );
            }
            server.check_and_publish(&canon);
            Ok(None)
        }
        "textDocument/didClose" => {
            let doc = params
                .get("textDocument")
                .ok_or((-32602, "missing textDocument".to_string()))?;
            let uri = doc.get("uri").and_then(|v| v.as_str()).ok_or((-32602, "missing uri".to_string()))?;
            let path = uri_to_path(uri);
            let canon = std::fs::canonicalize(&path).unwrap_or(path.clone());
            server.documents.remove(&canon);
            // Clear the editor's markers for the document (§2.2).
            server.publish_diagnostics(uri, &[]);
            Ok(None)
        }
        "textDocument/hover" => server.handle_hover(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/definition" => server.handle_definition(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/completion" => server.handle_completion(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/references" => server.handle_references(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/rename" => server.handle_rename(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/prepareRename" => server.handle_prepare_rename(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/documentSymbol" => server.handle_document_symbols(params).map(Some).map_err(|m| (-32602, m)),
        "workspace/symbol" => server.handle_workspace_symbols(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/semanticTokens/full" => server.handle_semantic_tokens(params).map(Some).map_err(|m| (-32602, m)),
        "textDocument/signatureHelp" => server.handle_signature_help(params).map(Some).map_err(|m| (-32602, m)),
        "completionItem/resolve" => Ok(Some(resolve_completion_item(params))),
        _ => Err((-32601, format!("Method not found: {method}"))),
    }
}
