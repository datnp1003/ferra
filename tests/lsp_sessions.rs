// Scripted JSON-RPC sessions driving the real `ferra lsp`
// binary over stdio (docs/design/LSP-FMT.md §5.2). No test double, no
// in-process harness: each test spawns `target/debug/ferra lsp`,
// writes framed messages to its stdin, reads framed responses
// from its stdout, and asserts on the parsed JSON.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------- minimal JSON value + parser (std only) ----------

#[derive(Debug, Clone, PartialEq)]
enum JVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl JVal {
    fn get(&self, key: &str) -> Option<&JVal> {
        match self {
            JVal::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            JVal::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_i64(&self) -> Option<i64> {
        match self {
            JVal::Num(n) if n.fract() == 0.0 => Some(*n as i64),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&[JVal]> {
        match self {
            JVal::Arr(items) => Some(items),
            _ => None,
        }
    }
}

fn parse_json(input: &str) -> Result<JVal, String> {
    let bytes = input.as_bytes();
    let mut p = JParser { bytes, pos: 0 };
    p.skip_ws();
    let v = p.value()?;
    p.skip_ws();
    if p.pos != bytes.len() {
        return Err("trailing characters".into());
    }
    Ok(v)
}

struct JParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r') {
            self.pos += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn value(&mut self) -> Result<JVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                self.pos += 1;
                let mut fields = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(JVal::Obj(fields));
                }
                loop {
                    self.skip_ws();
                    let key = self.string()?;
                    self.skip_ws();
                    if self.peek() != Some(b':') {
                        return Err("expected ':'".into());
                    }
                    self.pos += 1;
                    let v = self.value()?;
                    fields.push((key, v));
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(JVal::Obj(fields));
                        }
                        _ => return Err("expected ',' or '}'".into()),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                let mut items = Vec::new();
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(JVal::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(JVal::Arr(items));
                        }
                        _ => return Err("expected ',' or ']'".into()),
                    }
                }
            }
            Some(b'"') => Ok(JVal::Str(self.string()?)),
            Some(b't') => self.lit("true", JVal::Bool(true)),
            Some(b'f') => self.lit("false", JVal::Bool(false)),
            Some(b'n') => self.lit("null", JVal::Null),
            Some(b'-') | Some(b'0'..=b'9') => {
                let start = self.pos;
                while matches!(self.peek(), Some(b'0'..=b'9') | Some(b'-') | Some(b'+') | Some(b'.') | Some(b'e') | Some(b'E')) {
                    self.pos += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
                text.parse::<f64>().map(JVal::Num).map_err(|_| "bad number".into())
            }
            _ => Err("unexpected character".into()),
        }
    }
    fn lit(&mut self, lit: &str, v: JVal) -> Result<JVal, String> {
        if self.bytes.len() - self.pos < lit.len() || &self.bytes[self.pos..self.pos + lit.len()] != lit.as_bytes() {
            return Err(format!("expected {lit}"));
        }
        self.pos += lit.len();
        Ok(v)
    }
    fn string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected string".into());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else {
                return Err("unterminated string".into());
            };
            match c {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or("bad escape")?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let mut cp: u32 = 0;
                            for _ in 0..4 {
                                let d = self.peek().ok_or("bad \\u")?;
                                let v = match d {
                                    b'0'..=b'9' => (d - b'0') as u32,
                                    b'a'..=b'f' => (d - b'a' + 10) as u32,
                                    b'A'..=b'F' => (d - b'A' + 10) as u32,
                                    _ => return Err("bad hex".into()),
                                };
                                cp = cp * 16 + v;
                                self.pos += 1;
                            }
                            if (0xD800..0xDC00).contains(&cp) {
                                if self.peek() == Some(b'\\') && self.bytes.get(self.pos + 1) == Some(&b'u') {
                                    self.pos += 2;
                                    let mut lo: u32 = 0;
                                    for _ in 0..4 {
                                        let d = self.peek().ok_or("bad \\u")?;
                                        let v = match d {
                                            b'0'..=b'9' => (d - b'0') as u32,
                                            b'a'..=b'f' => (d - b'a' + 10) as u32,
                                            b'A'..=b'F' => (d - b'A' + 10) as u32,
                                            _ => return Err("bad hex".into()),
                                        };
                                        lo = lo * 16 + v;
                                        self.pos += 1;
                                    }
                                    let c = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                    out.push(char::from_u32(c).ok_or("bad surrogate")?);
                                } else {
                                    return Err("unpaired surrogate".into());
                                }
                            } else {
                                out.push(char::from_u32(cp).ok_or("bad \\u")?);
                            }
                        }
                        _ => return Err("bad escape".into()),
                    }
                }
                _ => {
                    let rest = &self.bytes[self.pos..];
                    let text = std::str::from_utf8(rest).map_err(|_| "bad utf-8")?;
                    let ch = text.chars().next().ok_or("unterminated")?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }
}

/// Escape a string as a JSON string literal.
fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------- session harness ----------

struct Session {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<JVal>,
    pending: VecDeque<JVal>,
    stderr_lines: Arc<Mutex<Vec<String>>>,
}

impl Session {
    fn start() -> Session {
        let bin = env!("CARGO_BIN_EXE_ferra");
        let mut child = Command::new(bin)
            .arg("lsp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ferra lsp");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = channel::<JVal>();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut content_length: Option<usize> = None;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => return,
                        Ok(_) => {}
                        Err(_) => return,
                    }
                    let line = line.trim_end_matches(['\r', '\n']);
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.trim().eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().ok();
                        }
                    }
                }
                let Some(len) = content_length else { continue };
                let mut buf = vec![0u8; len];
                if reader.read_exact(&mut buf).is_err() {
                    return;
                }
                let Ok(text) = String::from_utf8(buf) else { continue };
                let Ok(msg) = parse_json(&text) else { continue };
                if tx.send(msg).is_err() {
                    return;
                }
            }
        });
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let lines_clone = stderr_lines.clone();
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines() {
                if let Ok(l) = line {
                    lines_clone.lock().unwrap().push(l);
                }
            }
        });
        Session {
            child,
            stdin,
            rx,
            pending: VecDeque::new(),
            stderr_lines,
        }
    }

    fn send_raw(&mut self, body: &str) {
        let framed = format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        self.stdin.write_all(framed.as_bytes()).unwrap();
        self.stdin.flush().unwrap();
    }

    fn send(&mut self, body: String) {
        self.send_raw(&body);
    }

    /// The next message from the server. This reads only the
    /// live channel: the `expect_*` loops scan `pending` first
    /// via `take_from_pending`, so popping `pending` here would
    /// re-deliver a buffered non-matching message forever and
    /// starve every later message.
    fn next_msg(&mut self, timeout: Duration) -> Option<JVal> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Some(m),
            Err(_) => None,
        }
    }

    /// Remove the first buffered message matching `pred`, if
    /// any. The other buffered messages stay buffered.
    fn take_from_pending(&mut self, pred: impl Fn(&JVal) -> bool) -> Option<JVal> {
        let mut i = 0;
        while i < self.pending.len() {
            if pred(&self.pending[i]) {
                return self.pending.remove(i);
            }
            i += 1;
        }
        None
    }

    fn expect_response(&mut self, id: i64) -> JVal {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(msg) =
                self.take_from_pending(|m| m.get("id").and_then(|v| v.as_i64()) == Some(id))
            {
                return msg;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for response {id}");
            let Some(msg) = self.next_msg(remaining) else {
                panic!("timed out waiting for response {id}");
            };
            if msg.get("id").and_then(|v| v.as_i64()) == Some(id) {
                return msg;
            }
            self.pending.push_back(msg);
        }
    }

    fn expect_notification(&mut self, method: &str) -> JVal {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(msg) = self.take_from_pending(|m| {
                m.get("method").and_then(|v| v.as_str()) == Some(method)
            }) {
                return msg;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for notification {method}");
            let Some(msg) = self.next_msg(remaining) else {
                panic!("timed out waiting for notification {method}");
            };
            if msg.get("method").and_then(|v| v.as_str()) == Some(method) {
                return msg;
            }
            self.pending.push_back(msg);
        }
    }

    /// The next `publishDiagnostics` for one URI (other
    /// diagnostics are buffered for later assertions).
    fn expect_diagnostics_for(&mut self, uri: &str) -> JVal {
        let is_wanted = |msg: &JVal| {
            msg.get("method").and_then(|v| v.as_str()) == Some("textDocument/publishDiagnostics")
                && msg
                    .get("params")
                    .and_then(|p| p.get("uri"))
                    .and_then(|u| u.as_str())
                    == Some(uri)
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(msg) = self.take_from_pending(&is_wanted) {
                return msg;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for diagnostics for {uri}");
            let Some(msg) = self.next_msg(remaining) else {
                panic!("timed out waiting for diagnostics for {uri}");
            };
            if is_wanted(&msg) {
                return msg;
            }
            self.pending.push_back(msg);
        }
    }

    fn diagnostics_of(msg: &JVal) -> Vec<JVal> {
        msg.get("params")
            .and_then(|p| p.get("diagnostics"))
            .and_then(|d| d.as_arr())
            .map(|a| a.to_vec())
            .unwrap_or_default()
    }

    fn initialize(&mut self, root_uri: &str) -> JVal {
        self.send(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"rootUri\":{},\"capabilities\":{{}}}}}}",
            json_str(root_uri)
        ));
        let resp = self.expect_response(1);
        self.send("{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}".to_string());
        resp
    }

    fn did_open(&mut self, uri: &str, text: &str) {
        self.send(format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didOpen\",\"params\":{{\"textDocument\":{{\"uri\":{},\"languageId\":\"ferra\",\"version\":1,\"text\":{}}}}}}}",
            json_str(uri),
            json_str(text)
        ));
    }

    fn did_change(&mut self, uri: &str, version: i64, text: &str) {
        self.send(format!(
            "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didChange\",\"params\":{{\"textDocument\":{{\"uri\":{},\"version\":{}}},\"contentChanges\":[{{\"text\":{}}}]}}}}",
            json_str(uri),
            version,
            json_str(text)
        ));
    }

    fn request(&mut self, id: i64, method: &str, params: String) -> JVal {
        self.send(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":{method},\"params\":{params}}}",
            method = json_str(method),
        ));
        self.expect_response(id)
    }

    fn hover(&mut self, id: i64, uri: &str, line: i64, character: i64) -> JVal {
        self.request(
            id,
            "textDocument/hover",
            format!(
                "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{line},\"character\":{character}}}}}",
                json_str(uri)
            ),
        )
    }

    fn definition(&mut self, id: i64, uri: &str, line: i64, character: i64) -> JVal {
        self.request(
            id,
            "textDocument/definition",
            format!(
                "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{line},\"character\":{character}}}}}",
                json_str(uri)
            ),
        )
    }

    fn completion(&mut self, id: i64, uri: &str, line: i64, character: i64) -> JVal {
        self.request(
            id,
            "textDocument/completion",
            format!(
                "{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":{line},\"character\":{character}}}}}",
                json_str(uri)
            ),
        )
    }

    fn shutdown_and_exit(&mut self) -> i32 {
        self.send("{\"jsonrpc\":\"2.0\",\"id\":900,\"method\":\"shutdown\",\"params\":null}".to_string());
        let resp = self.expect_response(900);
        assert_eq!(resp.get("result"), Some(&JVal::Null), "shutdown must return null");
        self.send("{\"jsonrpc\":\"2.0\",\"method\":\"exit\"}".to_string());
        self.wait_exit()
    }

    fn wait_exit(&mut self) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(Some(status)) = self.child.try_wait() {
                return status.code().unwrap_or(-1);
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("server did not exit in time");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir()
        .join(format!("ferra-lsp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

fn uri_of(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn hover_text(resp: &JVal) -> Option<String> {
    resp.get("result")?
        .get("contents")?
        .get("value")?
        .as_str()
        .map(|s| s.to_string())
}

fn completion_labels(resp: &JVal) -> Vec<(String, i64, String, i64)> {
    // (label, kind, insertText, insertTextFormat)
    let mut out = Vec::new();
    if let Some(items) = resp.get("result").and_then(|r| r.as_arr()) {
        for it in items {
            let label = it.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let kind = it.get("kind").and_then(|v| v.as_i64()).unwrap_or(0);
            let insert = it.get("insertText").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let format = it.get("insertTextFormat").and_then(|v| v.as_i64()).unwrap_or(0);
            out.push((label, kind, insert, format));
        }
    }
    out
}

// ---------- session script 1: lifecycle ----------

#[test]
fn lsp_lifecycle() {
    let dir = temp_dir("lifecycle");
    let mut s = Session::start();
    let resp = s.initialize(&uri_of(&dir));
    let caps = resp.get("result").and_then(|r| r.get("capabilities")).expect("capabilities");
    assert_eq!(caps.get("textDocumentSync").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(caps.get("hoverProvider"), Some(&JVal::Bool(true)));
    assert_eq!(caps.get("definitionProvider"), Some(&JVal::Bool(true)));
    let completion = caps.get("completionProvider").expect("completionProvider");
    assert_eq!(
        completion.get("triggerCharacters").and_then(|v| v.as_arr()).map(|a| a.len()),
        Some(2)
    );
    assert_eq!(completion.get("resolveProvider"), Some(&JVal::Bool(false)));
    assert_eq!(
        resp.get("result")
            .and_then(|r| r.get("serverInfo"))
            .and_then(|i| i.get("name"))
            .and_then(|v| v.as_str()),
        Some("ferra-lsp")
    );
    assert_eq!(s.shutdown_and_exit(), 0);
}

#[test]
fn lsp_exit_without_shutdown_is_1() {
    let mut s = Session::start();
    s.send("{\"jsonrpc\":\"2.0\",\"method\":\"exit\"}".to_string());
    assert_eq!(s.wait_exit(), 1);
}

// ---------- session script 2: diagnostics, single file ----------

#[test]
fn lsp_diagnostics_single_file() {
    let dir = temp_dir("diag-single");
    let file = dir.join("bad.fer");
    let bad = "fn main() {\n    let x: i32 = \"s\";\n    println!(\"{}\", x);\n}\n";
    write(&file, bad);
    let uri = uri_of(&file);
    let mut s = Session::start();
    s.initialize(&uri_of(&dir));
    s.did_open(&uri, bad);
    let notif = s.expect_diagnostics_for(&uri);
    let diags = Session::diagnostics_of(&notif);
    assert_eq!(diags.len(), 1, "exactly one diagnostic, got {diags:?}");
    assert_eq!(diags[0].get("severity").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(diags[0].get("source").and_then(|v| v.as_str()), Some("ferra"));
    let msg = diags[0].get("message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg.contains("mismatched"), "message names the mismatch: {msg}");
    assert_eq!(
        diags[0].get("range").and_then(|r| r.get("start")).and_then(|p| p.get("line")).and_then(|v| v.as_i64()),
        Some(1),
        "diagnostic on the `let` line (0-based 1)"
    );

    // Fix it: the didChange -> diagnostics round trip must be
    // under 500 ms for a small file (§5.2 timing smoke bound).
    let fixed = "fn main() {\n    let x: i32 = 5;\n    println!(\"{}\", x);\n}\n";
    let started = Instant::now();
    s.did_change(&uri, 2, fixed);
    let notif = s.expect_diagnostics_for(&uri);
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(500), "diagnostics took {elapsed:?}");
    assert!(Session::diagnostics_of(&notif).is_empty(), "fixed file has no diagnostics");

    // didClose clears the markers.
    s.send(format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didClose\",\"params\":{{\"textDocument\":{{\"uri\":{}}}}}}}",
        json_str(&uri)
    ));
    let notif = s.expect_diagnostics_for(&uri);
    assert!(Session::diagnostics_of(&notif).is_empty());
    assert_eq!(s.shutdown_and_exit(), 0);
}

// ---------- session script 3: diagnostics, project ----------

fn project_with_lib_error(dir: &Path) -> (PathBuf, PathBuf) {
    let app = dir.join("app");
    let lib = dir.join("text-utils");
    write(
        &app.join("ferra.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\ntext-utils = { path = \"../text-utils\", version = \"^0.1.0\" }\n",
    );
    write(
        &app.join("src/main.fer"),
        "fn main() {\n    println!(\"{}\", text_utils::double(21));\n}\n",
    );
    write(
        &lib.join("ferra.toml"),
        "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[lib]\n",
    );
    write(
        &lib.join("src/lib.fer"),
        "pub fn double(x: i32) -> i32 {\n    \"s\"\n}\n",
    );
    (app.join("src/main.fer"), lib.join("src/lib.fer"))
}

#[test]
fn lsp_diagnostics_project_file_attribution() {
    let dir = temp_dir("diag-project");
    let (main_file, lib_file) = project_with_lib_error(&dir);
    let main_uri = uri_of(&main_file);
    let lib_uri = uri_of(&lib_file);
    let main_text = std::fs::read_to_string(&main_file).unwrap();
    let mut s = Session::start();
    s.initialize(&uri_of(&dir.join("app")));
    s.did_open(&main_uri, &main_text);
    // The error is in the library: the diagnostic must be
    // published for the library's URI, not the open file's.
    let notif = s.expect_diagnostics_for(&lib_uri);
    let diags = Session::diagnostics_of(&notif);
    assert_eq!(diags.len(), 1, "one diagnostic for the library, got {diags:?}");
    let msg = diags[0].get("message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(msg.contains("double"), "message names the failing item: {msg}");
    // ... and the open file itself gets an empty array.
    let notif = s.expect_diagnostics_for(&main_uri);
    assert!(Session::diagnostics_of(&notif).is_empty());
    assert_eq!(s.shutdown_and_exit(), 0);
}

// ---------- shared project fixture for hover/definition/completion ----------

fn hover_project(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let app = dir.join("app");
    let lib = dir.join("text-utils");
    write(
        &app.join("ferra.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[dependencies]\ntext-utils = { path = \"../text-utils\", version = \"^0.1.0\" }\n",
    );
    write(
        &app.join("src/cli.fer"),
        "pub fn helper() -> i32 {\n    7\n}\n",
    );
    write(
        &app.join("src/main.fer"),
        "mod cli;\n\nfn double(x: i32) -> i32 {\n    x * 2\n}\n\nstruct Point {\n    x: i32,\n    y: i32,\n}\n\nfn main() {\n    let p = Point { x: 1, y: 2 };\n    let v = double(p.x);\n    let h = cli::helper();\n    println!(\"{}\", text_utils::double(v + h));\n}\n",
    );
    write(
        &lib.join("ferra.toml"),
        "[package]\nname = \"text-utils\"\nversion = \"0.1.0\"\nedition = \"1\"\n\n[lib]\n",
    );
    write(
        &lib.join("src/lib.fer"),
        "pub fn double(x: i32) -> i32 {\n    x * 2\n}\n\nfn helper() -> i32 {\n    1\n}\n",
    );
    (app.join("src/main.fer"), app.join("src/cli.fer"), lib.join("src/lib.fer"))
}

// ---------- session script 4: hover ----------

#[test]
fn lsp_hover() {
    let dir = temp_dir("hover");
    let (main_file, _cli, _lib) = hover_project(&dir);
    let uri = uri_of(&main_file);
    let text = std::fs::read_to_string(&main_file).unwrap();
    let mut s = Session::start();
    s.initialize(&uri_of(&dir.join("app")));
    s.did_open(&uri, &text);
    let _ = s.expect_diagnostics_for(&uri);

    // `double` call, line 13 (0-based): `    let v = double(p.x);`
    let resp = s.hover(2, &uri, 13, 14);
    let detail = hover_text(&resp).expect("hover on double");
    assert!(detail.contains("fn double(x: i32) -> i32"), "fn signature: {detail}");

    // `v` use, line 15: `println!("{}", text_utils::double(v + h));`
    // `v` is at character 38.
    let resp = s.hover(3, &uri, 15, 38);
    let detail = hover_text(&resp).expect("hover on local v");
    assert!(detail.contains("let v: i32"), "local type: {detail}");

    // Qualified call `text_utils::double`, line 15: `double` at 31.
    let resp = s.hover(4, &uri, 15, 32);
    let detail = hover_text(&resp).expect("hover on qualified call");
    assert!(detail.contains("fn double(x: i32) -> i32"), "qualified signature: {detail}");
    assert!(detail.contains("package 'text-utils'"), "package line: {detail}");

    // Whitespace: blank line 1 -> null.
    let resp = s.hover(5, &uri, 1, 0);
    assert_eq!(resp.get("result"), Some(&JVal::Null), "hover on whitespace is null");
    assert_eq!(s.shutdown_and_exit(), 0);
}

// ---------- session script 5: definition ----------

#[test]
fn lsp_definition() {
    let dir = temp_dir("definition");
    let (main_file, cli_file, lib_file) = hover_project(&dir);
    let uri = uri_of(&main_file);
    let cli_uri = uri_of(&cli_file);
    let lib_uri = uri_of(&lib_file);
    let text = std::fs::read_to_string(&main_file).unwrap();
    let mut s = Session::start();
    s.initialize(&uri_of(&dir.join("app")));
    s.did_open(&uri, &text);
    let _ = s.expect_diagnostics_for(&uri);

    // `cli::helper()` call, line 14: `helper` at character 17.
    let resp = s.definition(2, &uri, 14, 18);
    let result = resp.get("result").expect("definition result");
    assert_eq!(result.get("uri").and_then(|v| v.as_str()), Some(cli_uri.as_str()));
    assert_eq!(
        result.get("range").and_then(|r| r.get("start")).and_then(|p| p.get("line")).and_then(|v| v.as_i64()),
        Some(0),
        "helper is defined on line 0 of cli.fer"
    );

    // Local `v` use, line 15 character 38 -> its `let` on line 13.
    let resp = s.definition(3, &uri, 15, 38);
    let result = resp.get("result").expect("definition result");
    assert_eq!(result.get("uri").and_then(|v| v.as_str()), Some(uri.as_str()));
    assert_eq!(
        result.get("range").and_then(|r| r.get("start")).and_then(|p| p.get("line")).and_then(|v| v.as_i64()),
        Some(13),
        "v is defined on line 13"
    );

    // Cross-package `text_utils::double`, line 15: `double` at 31.
    let resp = s.definition(4, &uri, 15, 32);
    let result = resp.get("result").expect("definition result");
    assert_eq!(result.get("uri").and_then(|v| v.as_str()), Some(lib_uri.as_str()));
    assert_eq!(
        result.get("range").and_then(|r| r.get("start")).and_then(|p| p.get("line")).and_then(|v| v.as_i64()),
        Some(0),
        "lib double is defined on line 0 of lib.fer"
    );

    // `println!` (line 15, character 5) has no Ferra source -> null.
    let resp = s.definition(5, &uri, 15, 5);
    assert_eq!(resp.get("result"), Some(&JVal::Null), "definition on println! is null");
    assert_eq!(s.shutdown_and_exit(), 0);
}

// ---------- session script 6: completion ----------

const COMPLETION_SRC: &str = "struct Point {\n    x: i32,\n    y: i32,\n}\n\nimpl Point {\n    fn get_x(&self) -> i32 {\n        self.x\n    }\n}\n\nfn double(x: i32) -> i32 {\n    x * 2\n}\n\nfn make_point() -> Point {\n    Point { x: 0, y: 0 }\n}\n\nfn main() {\n    let p = Point { x: 1, y: 2 };\n    let s = String::from(\"hi\");\n    let v = double(p.x);\n}\n";

#[test]
fn lsp_completion() {
    let dir = temp_dir("completion");
    let file = dir.join("main.fer");
    write(&file, COMPLETION_SRC);
    let uri = uri_of(&file);
    let mut s = Session::start();
    s.initialize(&uri_of(&dir));
    s.did_open(&uri, COMPLETION_SRC);
    let _ = s.expect_diagnostics_for(&uri);

    // (a) Snippet after typing `fn` at the start of a new line
    // inside main. The file no longer parses, but snippets need
    // no analysis, so they still work.
    let with_fn = COMPLETION_SRC.replace("    let v = double(p.x);\n}", "    let v = double(p.x);\n    fn\n}");
    s.did_change(&uri, 2, &with_fn);
    let _ = s.expect_diagnostics_for(&uri);
    let resp = s.completion(2, &uri, 23, 6);
    let items = completion_labels(&resp);
    let fn_snippet = items.iter().find(|(l, _, _, _)| l == "fn").expect("fn snippet");
    assert_eq!(fn_snippet.1, 15, "snippet kind is 15");
    assert_eq!(fn_snippet.3, 2, "snippet insertTextFormat is 2");
    assert_eq!(fn_snippet.2, "fn ${1:name}(${2:args}) -> ${3:Ret} {\n\t$0\n}", "fn snippet insertText");

    // (b) Snippet after typing `println`.
    let with_println = COMPLETION_SRC.replace("    let v = double(p.x);\n}", "    let v = double(p.x);\n    println\n}");
    s.did_change(&uri, 3, &with_println);
    let _ = s.expect_diagnostics_for(&uri);
    let resp = s.completion(3, &uri, 23, 11);
    let items = completion_labels(&resp);
    let println_snippet = items.iter().find(|(l, _, _, _)| l == "println!").expect("println! snippet");
    assert_eq!(println_snippet.1, 15);
    assert_eq!(println_snippet.3, 2);
    assert_eq!(println_snippet.2, "println!(${1:\"{}\"}${2:, args});", "println! snippet insertText");

    // (c) Symbol completions at an empty expression position:
    // a blank line inside main (line 23, col 4) in the good file.
    let with_blank = COMPLETION_SRC.replace("    let v = double(p.x);\n}", "    let v = double(p.x);\n    \n}");
    s.did_change(&uri, 4, &with_blank);
    let _ = s.expect_diagnostics_for(&uri);
    let resp = s.completion(4, &uri, 23, 4);
    let items = completion_labels(&resp);
    let labels: Vec<&str> = items.iter().map(|(l, _, _, _)| l.as_str()).collect();
    for want in ["double", "Point", "p", "v", "s", "make_point"] {
        assert!(labels.contains(&want), "symbol {want} offered, got {labels:?}");
    }
    let double = items.iter().find(|(l, _, _, _)| l == "double").unwrap();
    assert_eq!(double.1, 3, "function kind is 3");
    let point = items.iter().find(|(l, _, _, _)| l == "Point").unwrap();
    assert_eq!(point.1, 22, "struct kind is 22");
    let p = items.iter().find(|(l, _, _, _)| l == "p").unwrap();
    assert_eq!(p.1, 6, "variable kind is 6");
    // Snippets come first.
    assert_eq!(items.first().map(|(l, _, _, _)| l.as_str()), Some("enum").or(Some("fn")).or(Some("for")).or(Some("if")).or(Some("impl")).or(Some("let")).or(Some("match")).or(Some("struct")).or(Some("trait")).or(Some("while")));

    // (d) Method completion after `.` on a known receiver:
    // `p.` inside `double(p.x)` — cursor between `.` and `x`
    // (line 22, character 21).
    s.did_change(&uri, 5, COMPLETION_SRC);
    let _ = s.expect_diagnostics_for(&uri);
    let resp = s.completion(5, &uri, 22, 21);
    let items = completion_labels(&resp);
    assert!(
        items.iter().any(|(l, k, _, _)| l == "get_x" && *k == 2),
        "Point method get_x offered after `p.`, got {items:?}"
    );

    // Method completion on a String: `s.` — cursor inside
    // `String::from("hi")` is a string; use a fresh line instead:
    // `let n = s.len();` — cursor between `.` and `len`.
    let with_len = COMPLETION_SRC.replace(
        "    let v = double(p.x);\n}",
        "    let v = double(p.x);\n    let n = s.len();\n}",
    );
    s.did_change(&uri, 6, &with_len);
    let _ = s.expect_diagnostics_for(&uri);
    let resp = s.completion(6, &uri, 23, 15);
    let items = completion_labels(&resp);
    assert!(
        items.iter().any(|(l, _, _, _)| l == "len"),
        "String method len offered after `s.`, got {items:?}"
    );
    assert!(
        items.iter().any(|(l, _, _, _)| l == "push_str"),
        "String method push_str offered after `s.`, got {items:?}"
    );

    // (e) No method items after `.` on an unknown receiver:
    // `make_point().` — the receiver is a call result, not a
    // recorded local, so the server must not guess.
    let with_call = COMPLETION_SRC.replace(
        "    let v = double(p.x);\n}",
        "    let v = double(p.x);\n    let q = make_point().get_x();\n}",
    );
    s.did_change(&uri, 7, &with_call);
    let _ = s.expect_diagnostics_for(&uri);
    // Cursor between `.` and `get_x` (line 23): `    let q = make_point().get_x();`
    // `make_point` starts at 12, `()` at 22-23, `.` at 24, `get_x` at 25.
    let resp = s.completion(7, &uri, 23, 25);
    let items = completion_labels(&resp);
    assert!(items.is_empty(), "no method items for an unknown receiver, got {items:?}");

    // (f) No snippet items inside a string literal: cursor on
    // the `h` of `"hi"` (line 21, character 26).
    s.did_change(&uri, 8, COMPLETION_SRC);
    let _ = s.expect_diagnostics_for(&uri);
    let resp = s.completion(8, &uri, 21, 26);
    let items = completion_labels(&resp);
    assert!(items.is_empty(), "no completion inside a string, got {items:?}");

    assert_eq!(s.shutdown_and_exit(), 0);
}

// ---------- session script 7: robustness ----------

#[test]
fn lsp_robustness() {
    let dir = temp_dir("robustness");
    let file = dir.join("main.fer");
    let src = "fn double(x: i32) -> i32 {\n    x * 2\n}\n\nfn main() {\n    let v = double(21);\n    println!(\"{}\", v);\n}\n";
    write(&file, src);
    let uri = uri_of(&file);
    let mut s = Session::start();

    // A request before initialize -> -32002.
    let resp = s.hover(1, &uri, 5, 13);
    assert_eq!(
        resp.get("error").and_then(|e| e.get("code")).and_then(|v| v.as_i64()),
        Some(-32002),
        "request before initialize: {resp:?}"
    );

    s.initialize(&uri_of(&dir));
    s.did_open(&uri, src);
    let _ = s.expect_diagnostics_for(&uri);

    // An unknown method -> -32601, server stays alive.
    let resp = s.request(2, "textDocument/references", format!("{{\"textDocument\":{{\"uri\":{}}},\"position\":{{\"line\":5,\"character\":10}}}}", json_str(&uri)));
    assert_eq!(
        resp.get("error").and_then(|e| e.get("code")).and_then(|v| v.as_i64()),
        Some(-32601),
        "unknown method: {resp:?}"
    );

    // A malformed JSON frame -> the server stays alive and
    // answers the next well-formed request.
    let body = "{bad json";
    s.send_raw(&format!("Content-Length: {}\r\n\r\n{}", body.len(), body));
    std::thread::sleep(Duration::from_millis(200));
    let resp = s.hover(3, &uri, 5, 13);
    assert!(hover_text(&resp).map(|d| d.contains("fn double")).unwrap_or(false), "server alive after malformed frame: {resp:?}");

    // didChange with a range (incremental edit) is rejected
    // cleanly: logged to stderr, document keeps its text.
    s.send(format!(
        "{{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/didChange\",\"params\":{{\"textDocument\":{{\"uri\":{},\"version\":2}},\"contentChanges\":[{{\"range\":{{\"start\":{{\"line\":0,\"character\":0}},\"end\":{{\"line\":0,\"character\":2}}}},\"text\":\"xx\"}}]}}}}",
        json_str(&uri)
    ));
    std::thread::sleep(Duration::from_millis(200));
    let stderr = s.stderr_lines.lock().unwrap().join("\n");
    assert!(stderr.contains("incremental"), "incremental edit logged to stderr: {stderr}");
    // Hover still resolves against the unchanged text.
    let resp = s.hover(4, &uri, 5, 13);
    assert!(hover_text(&resp).map(|d| d.contains("fn double")).unwrap_or(false), "text unchanged after ranged didChange: {resp:?}");

    assert_eq!(s.shutdown_and_exit(), 0);
}

#[test]
fn lsp_takes_no_arguments() {
    let bin = env!("CARGO_BIN_EXE_ferra");
    let status = Command::new(bin).arg("lsp").arg("--bogus").status().unwrap();
    assert_eq!(status.code(), Some(2));
}
