#!/usr/bin/env python3
"""Session harness for the Ferra-built `ferra lsp` (G21).

Drives the server binary over stdio with Content-Length frames and
mirrors the seventeen Rust session tests in `tests/lsp_sessions.rs`:
lifecycle, exit-without-shutdown, diagnostics (single file and
project attribution), hover, definition, completion, references,
rename, document symbols, workspace symbols, semantic tokens,
completion resolve, signature help, incremental sync, robustness,
and takes-no-arguments.

Usage:
    check_lsp.py --fixtures DIR -- <binary> [prefix args...]

The server command is `<binary> <prefix args...>` for session
tests (e.g. `ferra lsp` for the full compiler binary, or the bare
binary for a standalone `lsp_main` build). The exit-2 test appends
`--bogus` to the same command. Fixtures are copied to a temp dir
by `check_lsp.sh`; paths in assertions use the temp copies.

Exit code 0 when every case passes, 1 otherwise.
"""
import argparse
import json
import os
import select
import subprocess
import sys
import time

PASS = 0
FAIL = 0
FAILURES = []


def check(name, cond, detail=""):
    global PASS, FAIL
    if cond:
        PASS += 1
        print(f"PASS {name}")
    else:
        FAIL += 1
        FAILURES.append(name)
        print(f"FAIL {name} {detail}")


class Session:
    def __init__(self, argv):
        self.argv = argv
        self.p = subprocess.Popen(
            argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE)
        self.pending = []
        self._rbuf = bytearray()
        # Raw read buffer for the server's stdout. Frames are read
        # ONLY through _read_line/_read_exact below (os.read on the
        # raw fd); `self.p.stdout` (a BufferedReader) is never read
        # from. Mixing select() with a BufferedReader is a bug:
        # select() tests the raw fd, but readline()/read() pull up
        # to 8192 bytes into the reader's userspace buffer in one
        # raw read, so a frame already sitting in that buffer is
        # invisible to select() and _read_frame() times out on it
        # forever. That lost the second of two back-to-back
        # publishDiagnostics frames (the lib diagnostic) whenever
        # both arrived in one pipe chunk — the flaky
        # diag-project.lib-one failure. A correct reader must own
        # its buffer and consult it before select().

    def send_obj(self, obj):
        body = json.dumps(obj).encode()
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.p.stdin.flush()

    def send_raw(self, body):
        if isinstance(body, str):
            body = body.encode()
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.p.stdin.flush()

    def _fill(self, deadline):
        """Read more bytes into _rbuf until the deadline. False on
        timeout or EOF."""
        remaining = deadline - time.time()
        if remaining <= 0:
            return False
        r, _, _ = select.select([self.p.stdout.fileno()], [], [], remaining)
        if not r:
            return False
        chunk = os.read(self.p.stdout.fileno(), 65536)
        if not chunk:
            return False
        self._rbuf += chunk
        return True

    def _read_line(self, deadline):
        """One \n-terminated line from _rbuf, or None on timeout/EOF."""
        while True:
            idx = self._rbuf.find(b"\n")
            if idx >= 0:
                line = bytes(self._rbuf[:idx + 1])
                del self._rbuf[:idx + 1]
                return line
            if not self._fill(deadline):
                return None

    def _read_exact(self, n, deadline):
        """Exactly n bytes from _rbuf, or None on timeout/EOF."""
        while len(self._rbuf) < n:
            if not self._fill(deadline):
                return None
        out = bytes(self._rbuf[:n])
        del self._rbuf[:n]
        return out

    def _read_frame(self, timeout=10):
        deadline = time.time() + timeout
        headers = {}
        while True:
            line = self._read_line(deadline)
            if line is None:
                return None
            line = line.rstrip(b"\r\n")
            if line == b"":
                break
            k, v = line.decode().split(": ", 1)
            headers[k.lower()] = v
        n = int(headers["content-length"])
        data = self._read_exact(n, deadline)
        if data is None:
            return None
        return json.loads(data)

    def next_msg(self, timeout=10):
        if self.pending:
            return self.pending.pop(0)
        return self._read_frame(timeout)

    def _take_pending(self, pred):
        for i, m in enumerate(self.pending):
            if pred(m):
                return self.pending.pop(i)
        return None

    def _expect(self, pred, timeout=10):
        deadline = time.time() + timeout
        while time.time() < deadline:
            m = self._take_pending(pred)
            if m is not None:
                return m
            m = self._read_frame(max(0.1, deadline - time.time()))
            if m is None:
                continue
            if pred(m):
                return m
            self.pending.append(m)
        return None

    def expect_response(self, rid, timeout=10):
        return self._expect(lambda m: m.get("id") == rid, timeout)

    def expect_notification(self, method, timeout=10):
        return self._expect(lambda m: m.get("method") == method, timeout)

    def expect_diagnostics_for(self, uri, timeout=10):
        return self._expect(
            lambda m: m.get("method") == "textDocument/publishDiagnostics"
            and m.get("params", {}).get("uri") == uri, timeout)

    @staticmethod
    def diagnostics_of(msg):
        if msg is None:
            return None
        return msg.get("params", {}).get("diagnostics")

    def initialize(self, root_uri):
        self.send_obj({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                       "params": {"processId": None, "rootUri": root_uri,
                                  "capabilities": {}}})
        return self.expect_response(1)

    def did_open(self, uri, text):
        self.send_obj({"jsonrpc": "2.0", "method": "textDocument/didOpen",
                       "params": {"textDocument": {"uri": uri, "languageId": "ferra",
                                                   "version": 1, "text": text}}})

    def did_change(self, uri, version, text):
        self.send_obj({"jsonrpc": "2.0", "method": "textDocument/didChange",
                       "params": {"textDocument": {"uri": uri, "version": version},
                                  "contentChanges": [{"text": text}]}})

    def did_change_range(self, uri, version, changes):
        # changes: [{"range": {"start": {"line": l, "character": c},
        #                     "end": {"line": l, "character": c}},
        #           "text": "..."}] (one notification, in order).
        self.send_obj({"jsonrpc": "2.0", "method": "textDocument/didChange",
                       "params": {"textDocument": {"uri": uri, "version": version},
                                  "contentChanges": changes}})

    def did_close(self, uri):
        self.send_obj({"jsonrpc": "2.0", "method": "textDocument/didClose",
                       "params": {"textDocument": {"uri": uri}}})

    def request(self, rid, method, params):
        self.send_obj({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        return self.expect_response(rid)

    def hover(self, rid, uri, line, ch):
        return self.request(rid, "textDocument/hover",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch}})

    def definition(self, rid, uri, line, ch):
        return self.request(rid, "textDocument/definition",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch}})

    def completion(self, rid, uri, line, ch):
        return self.request(rid, "textDocument/completion",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch}})

    def references(self, rid, uri, line, ch, include_decl=True):
        return self.request(rid, "textDocument/references",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch},
                             "context": {"includeDeclaration": include_decl}})

    def rename(self, rid, uri, line, ch, new_name):
        return self.request(rid, "textDocument/rename",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch},
                             "newName": new_name})

    def prepare_rename(self, rid, uri, line, ch):
        return self.request(rid, "textDocument/prepareRename",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch}})

    def document_symbols(self, rid, uri):
        return self.request(rid, "textDocument/documentSymbol",
                            {"textDocument": {"uri": uri}})

    def workspace_symbols(self, rid, query):
        return self.request(rid, "workspace/symbol", {"query": query})

    def semantic_tokens(self, rid, uri):
        return self.request(rid, "textDocument/semanticTokens/full",
                            {"textDocument": {"uri": uri}})

    def resolve_item(self, rid, item):
        return self.request(rid, "completionItem/resolve", item)

    def signature_help(self, rid, uri, line, ch):
        return self.request(rid, "textDocument/signatureHelp",
                            {"textDocument": {"uri": uri},
                             "position": {"line": line, "character": ch}})

    def shutdown_and_exit(self):
        self.send_obj({"jsonrpc": "2.0", "id": 900, "method": "shutdown"})
        self.expect_response(900)
        self.send_obj({"jsonrpc": "2.0", "method": "exit"})
        return self.wait_exit()

    def wait_exit(self, timeout=10):
        try:
            return self.p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.p.kill()
            return None

    def read_stderr(self):
        out = b""
        while True:
            r, _, _ = select.select([self.p.stderr], [], [], 0.2)
            if not r:
                break
            chunk = os.read(self.p.stderr.fileno(), 65536)
            if not chunk:
                break
            out += chunk
        return out.decode("utf-8", "replace")


def uri_of(path):
    return "file://" + path


def hover_text(resp):
    try:
        return resp["result"]["contents"]["value"]
    except (KeyError, TypeError):
        return None


def completion_items(resp):
    out = []
    try:
        for it in resp["result"]:
            out.append((it.get("label", ""), it.get("kind", 0),
                        it.get("insertText", ""), it.get("insertTextFormat", 0),
                        it.get("detail", "")))
    except (KeyError, TypeError):
        pass
    return out


def find_label(items, label):
    for it in items:
        if it[0] == label:
            return it
    return None


def ref_locations(resp):
    """References/rename result as [(basename, line, start, end)]."""
    out = []
    try:
        for loc in resp["result"]:
            r = loc["range"]
            out.append((os.path.basename(loc["uri"]),
                        r["start"]["line"], r["start"]["character"],
                        r["end"]["character"]))
    except (KeyError, TypeError):
        pass
    return out


def decode_semantic_tokens(resp):
    """Delta-encoded semantic tokens as absolute
    [(line, start, length, type, modifiers)]."""
    out = []
    try:
        data = resp["result"]["data"]
    except (KeyError, TypeError):
        return out
    assert len(data) % 5 == 0, f"token data length {len(data)} not a multiple of 5"
    line = 0
    col = 0
    for i in range(0, len(data), 5):
        dline, dcol, length, ty, mods = data[i:i + 5]
        line += dline
        col = dcol if dline else col + dcol
        out.append((line, col, length, ty, mods))
    return out


def find_token(tokens, line, col):
    for tok in tokens:
        if tok[0] == line and tok[1] == col:
            return tok
    return None


def expected_version(cmd):
    # The server reports its own version in serverInfo; both servers
    # derive it from the compiler version (Rust: crate::VERSION,
    # Ferra: driver_compiler_version()), so derive the expectation
    # from `<binary> --version` ("ferra X.Y.Z") instead of a literal
    # that rots at every version bump (it still said 3.1.0 at 3.2.0).
    # A bare standalone lsp binary may not accept --version; then
    # fall back to the current release version.
    try:
        out = subprocess.run(
            [cmd[0], "--version"], stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            timeout=10, text=True)
        if out.returncode == 0:
            tok = out.stdout.strip().split()[-1]
            if tok and tok[0].isdigit():
                return tok
    except Exception:
        pass
    return "3.2.0"


def test_lifecycle(cmd, fx):
    s = Session(cmd)
    resp = s.initialize(uri_of(fx))
    caps = resp.get("result", {}).get("capabilities", {})
    check("lifecycle.sync", caps.get("textDocumentSync") == 2, str(caps))
    check("lifecycle.hover", caps.get("hoverProvider") is True)
    check("lifecycle.definition", caps.get("definitionProvider") is True)
    check("lifecycle.references", caps.get("referencesProvider") is True)
    rn = caps.get("renameProvider", {})
    check("lifecycle.rename", rn.get("prepareProvider") is True, str(rn))
    check("lifecycle.documentSymbol", caps.get("documentSymbolProvider") is True)
    check("lifecycle.workspaceSymbol", caps.get("workspaceSymbolProvider") is True)
    sh = caps.get("signatureHelpProvider", {})
    check("lifecycle.signatureHelp",
          sh.get("triggerCharacters") == ["(", ","], str(sh))
    st = caps.get("semanticTokensProvider", {})
    legend = st.get("legend", {})
    check("lifecycle.semanticTokens",
          len(legend.get("tokenTypes", [])) == 22
          and len(legend.get("tokenModifiers", [])) == 10
          and st.get("full") is True, str(st))
    comp = caps.get("completionProvider", {})
    check("lifecycle.triggers", comp.get("triggerCharacters") == [".", ":"])
    check("lifecycle.resolve", comp.get("resolveProvider") is True)
    info = resp.get("result", {}).get("serverInfo", {})
    check("lifecycle.serverInfo", info.get("name") == "ferra-lsp"
          and info.get("version") == expected_version(cmd), str(info))
    check("lifecycle.exit0", s.shutdown_and_exit() == 0)


def test_exit_without_shutdown(cmd, fx):
    s = Session(cmd)
    s.send_obj({"jsonrpc": "2.0", "method": "exit"})
    check("exit-no-shutdown.is1", s.wait_exit() == 1)


def test_diagnostics_single(cmd, fx):
    bad = open(os.path.join(fx, "diag-bad.fer")).read()
    path = os.path.join(fx, "diag-bad.fer")
    uri = uri_of(path)
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, bad)
    notif = s.expect_diagnostics_for(uri)
    diags = Session.diagnostics_of(notif)
    check("diag-single.one", diags is not None and len(diags) == 1, str(diags))
    if diags:
        check("diag-single.severity", diags[0].get("severity") == 1)
        check("diag-single.source", diags[0].get("source") == "ferra")
        check("diag-single.message", "mismatched" in diags[0].get("message", ""),
              diags[0].get("message", ""))
        check("diag-single.line", diags[0].get("range", {}).get("start", {}).get("line") == 1,
              str(diags[0].get("range")))
    fixed = bad.replace('"s"', "5")
    started = time.time()
    s.did_change(uri, 2, fixed)
    notif = s.expect_diagnostics_for(uri)
    elapsed_ms = (time.time() - started) * 1000
    print(f"  didChange->publish: {elapsed_ms:.0f} ms (bound 500 ms)")
    check("diag-single.timing", elapsed_ms < 500, f"{elapsed_ms:.0f} ms")
    check("diag-single.fixed", Session.diagnostics_of(notif) == [], str(notif))
    s.did_close(uri)
    notif = s.expect_diagnostics_for(uri)
    check("diag-single.close", Session.diagnostics_of(notif) == [], str(notif))
    check("diag-single.exit0", s.shutdown_and_exit() == 0)


def test_diagnostics_project(cmd, fx):
    base = os.path.join(fx, "project-bad")
    main_file = os.path.join(base, "app", "src", "main.fer")
    lib_file = os.path.join(base, "text-utils", "src", "lib.fer")
    main_uri, lib_uri = uri_of(main_file), uri_of(lib_file)
    main_text = open(main_file).read()
    s = Session(cmd)
    s.initialize(uri_of(os.path.join(base, "app")))
    s.did_open(main_uri, main_text)
    notif = s.expect_diagnostics_for(lib_uri)
    diags = Session.diagnostics_of(notif)
    check("diag-project.lib-one", diags is not None and len(diags) == 1, str(diags))
    if diags:
        check("diag-project.lib-msg", "double" in diags[0].get("message", ""),
              diags[0].get("message", ""))
    notif = s.expect_diagnostics_for(main_uri)
    check("diag-project.main-empty", Session.diagnostics_of(notif) == [], str(notif))
    check("diag-project.exit0", s.shutdown_and_exit() == 0)


def test_hover(cmd, fx):
    base = os.path.join(fx, "project-good")
    main_file = os.path.join(base, "app", "src", "main.fer")
    uri = uri_of(main_file)
    text = open(main_file).read()
    s = Session(cmd)
    s.initialize(uri_of(os.path.join(base, "app")))
    s.did_open(uri, text)
    s.expect_diagnostics_for(uri)
    detail = hover_text(s.hover(2, uri, 13, 14))
    check("hover.fn", detail is not None and "fn double(x: i32) -> i32" in detail,
          str(detail))
    detail = hover_text(s.hover(3, uri, 15, 38))
    check("hover.local", detail is not None and "let v: i32" in detail, str(detail))
    detail = hover_text(s.hover(4, uri, 15, 32))
    check("hover.qualified", detail is not None
          and "fn double(x: i32) -> i32" in detail
          and "package 'text-utils'" in detail, str(detail))
    resp = s.hover(5, uri, 1, 0)
    check("hover.whitespace-null", resp.get("result") is None, str(resp))
    check("hover.exit0", s.shutdown_and_exit() == 0)


def test_definition(cmd, fx):
    base = os.path.join(fx, "project-good")
    main_file = os.path.join(base, "app", "src", "main.fer")
    cli_file = os.path.join(base, "app", "src", "cli.fer")
    lib_file = os.path.join(base, "text-utils", "src", "lib.fer")
    uri, cli_uri, lib_uri = uri_of(main_file), uri_of(cli_file), uri_of(lib_file)
    text = open(main_file).read()
    s = Session(cmd)
    s.initialize(uri_of(os.path.join(base, "app")))
    s.did_open(uri, text)
    s.expect_diagnostics_for(uri)
    resp = s.definition(2, uri, 14, 18)
    res = resp.get("result") or {}
    check("def.cli", res.get("uri") == cli_uri
          and res.get("range", {}).get("start", {}).get("line") == 0, str(resp))
    resp = s.definition(3, uri, 15, 38)
    res = resp.get("result") or {}
    check("def.local", res.get("uri") == uri
          and res.get("range", {}).get("start", {}).get("line") == 13, str(resp))
    resp = s.definition(4, uri, 15, 32)
    res = resp.get("result") or {}
    check("def.cross-package", res.get("uri") == lib_uri
          and res.get("range", {}).get("start", {}).get("line") == 0, str(resp))
    resp = s.definition(5, uri, 15, 5)
    check("def.println-null", resp.get("result") is None, str(resp))
    check("def.exit0", s.shutdown_and_exit() == 0)


def test_completion(cmd, fx):
    src = open(os.path.join(fx, "completion.fer")).read()
    path = os.path.join(fx, "completion.fer")
    uri = uri_of(path)
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)

    # (a) Snippet after typing `fn` in a now-broken file: snippets
    # need no analysis, so they still work.
    with_fn = src.replace("    let v = double(p.x);\n}",
                          "    let v = double(p.x);\n    fn\n}")
    s.did_change(uri, 2, with_fn)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(2, uri, 23, 6))
    fn_snip = find_label(items, "fn")
    check("completion.fn-snippet", fn_snip is not None
          and fn_snip[1] == 15 and fn_snip[3] == 2
          and fn_snip[2] == "fn ${1:name}(${2:args}) -> ${3:Ret} {\n\t$0\n}",
          str(fn_snip))

    # (b) Snippet after typing `println`.
    with_println = src.replace("    let v = double(p.x);\n}",
                               "    let v = double(p.x);\n    println\n}")
    s.did_change(uri, 3, with_println)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(3, uri, 23, 11))
    pl_snip = find_label(items, "println!")
    check("completion.println-snippet", pl_snip is not None
          and pl_snip[1] == 15 and pl_snip[3] == 2
          and pl_snip[2] == 'println!(${1:"{}"}${2:, args});',
          str(pl_snip))

    # All 12 snippets at a statement position in the good file.
    with_blank = src.replace("    let v = double(p.x);\n}",
                             "    let v = double(p.x);\n    \n}")
    s.did_change(uri, 5, with_blank)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(5, uri, 23, 4))
    labels = [it[0] for it in items]
    for want in ["double", "Point", "p", "v", "s", "make_point"]:
        check(f"completion.symbol-{want}", want in labels, str(labels))
    dbl = find_label(items, "double")
    check("completion.double-kind", dbl is not None and dbl[1] == 3, str(dbl))
    pt = find_label(items, "Point")
    check("completion.point-kind", pt is not None and pt[1] == 22, str(pt))
    pv = find_label(items, "p")
    check("completion.local-kind", pv is not None and pv[1] == 6, str(pv))
    snippets = [it[0] for it in items if it[1] == 15]
    check("completion.twelve-snippets", len(snippets) == 12, str(snippets))
    check("completion.snippets-first",
          items and items[0][1] == 15, str([it[0] for it in items[:3]]))
    # The `let` snippet is only offered where its label matches the
    # typed word (here the word is empty, so all 12 appear).
    let_snip = find_label(items, "let")
    check("completion.let-snippet", let_snip is not None
          and let_snip[2] == "let ${1:mut }${2:name} = ${3:expr};",
          str(let_snip))
    # Enum variants after `Color::` (improvement over the Rust
    # server, which completes nothing there).
    basic = open(os.path.join(fx, "basic.fer")).read()
    basic_uri = uri_of(os.path.join(fx, "basic.fer"))
    s.did_open(basic_uri, basic)
    s.expect_diagnostics_for(basic_uri)
    items = completion_items(s.completion(6, basic_uri, 26, 19))
    check("completion.enum-variants",
          find_label(items, "Red") is not None
          and find_label(items, "Green") is not None, str(items))

    # (d) Method completion after `p.`.
    s.did_change(uri, 7, src)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(7, uri, 22, 21))
    gx = find_label(items, "get_x")
    check("completion.dot-method", gx is not None and gx[1] == 2, str(items))
    # Dotted receiver `p.x.` (improvement over the Rust server,
    # which only takes the last identifier before the dot and so
    # returns nothing here): `p.x` is i32, so i32 methods apply.
    with_dotted = src.replace("    let v = double(p.x);\n}",
                              "    let v = double(p.x);\n    let w = p.x.\n}")
    s.did_change(uri, 8, with_dotted)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(8, uri, 23, 16))
    check("completion.dot-dotted",
          find_label(items, "to_string") is not None, str(items))

    # (e) String methods after `s.`.
    with_len = src.replace("    let v = double(p.x);\n}",
                           "    let v = double(p.x);\n    let n = s.len();\n}")
    s.did_change(uri, 9, with_len)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(9, uri, 23, 15))
    check("completion.string-len", find_label(items, "len") is not None, str(items))
    check("completion.string-push_str",
          find_label(items, "push_str") is not None, str(items))

    # (f) No method items after `.` on an unknown receiver.
    with_call = src.replace("    let v = double(p.x);\n}",
                            "    let v = double(p.x);\n    let q = make_point().get_x();\n}")
    s.did_change(uri, 10, with_call)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(10, uri, 23, 25))
    check("completion.unknown-receiver-empty", items == [], str(items))

    # (g) No completion inside a string literal.
    s.did_change(uri, 11, src)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(11, uri, 21, 26))
    check("completion.in-string-empty", items == [], str(items))
    check("completion.exit0", s.shutdown_and_exit() == 0)


def test_references(cmd, fx):
    base = os.path.join(fx, "project-good")
    main_file = os.path.join(base, "app", "src", "main.fer")
    cli_file = os.path.join(base, "app", "src", "cli.fer")
    uri, cli_uri = uri_of(main_file), uri_of(cli_file)
    text = open(main_file).read()
    s = Session(cmd)
    s.initialize(uri_of(os.path.join(base, "app")))
    s.did_open(uri, text)
    s.expect_diagnostics_for(uri)
    main_base = os.path.basename(main_file)
    cli_base = os.path.basename(cli_file)
    # `double`: definition + call in main.fer; the lib `double` is
    # a different symbol and is excluded.
    locs = ref_locations(s.references(2, uri, 13, 14))
    check("refs.double", locs == [(main_base, 2, 3, 9), (main_base, 13, 12, 18)],
          str(locs))
    locs = ref_locations(s.references(3, uri, 13, 14, include_decl=False))
    check("refs.double-no-decl", locs == [(main_base, 13, 12, 18)], str(locs))
    # Local `v`: definition + use.
    locs = ref_locations(s.references(4, uri, 13, 8))
    check("refs.local", locs == [(main_base, 13, 8, 9), (main_base, 15, 38, 39)],
          str(locs))
    # Cross-file `cli::helper`: the call (main.fer) comes first —
    # the Ferra server scans files in index order, not sorted order.
    locs = ref_locations(s.references(5, uri, 14, 18))
    check("refs.cross-file",
          locs == [(main_base, 14, 17, 23), (cli_base, 0, 7, 13)], str(locs))
    # `Point`: definition + construction.
    locs = ref_locations(s.references(6, uri, 12, 13))
    check("refs.struct", locs == [(main_base, 6, 7, 12), (main_base, 12, 12, 17)],
          str(locs))
    # Field `x`: definition + literal field + `p.x` use.
    locs = ref_locations(s.references(7, uri, 12, 20))
    check("refs.field",
          locs == [(main_base, 7, 4, 5), (main_base, 12, 20, 21),
                   (main_base, 13, 21, 22)], str(locs))
    resp = s.references(8, uri, 1, 0)
    check("refs.whitespace", resp.get("result") == [], str(resp))
    check("refs.exit0", s.shutdown_and_exit() == 0)


def test_rename(cmd, fx):
    base = os.path.join(fx, "project-good")
    main_file = os.path.join(base, "app", "src", "main.fer")
    uri = uri_of(main_file)
    text = open(main_file).read()
    s = Session(cmd)
    s.initialize(uri_of(os.path.join(base, "app")))
    s.did_open(uri, text)
    s.expect_diagnostics_for(uri)
    resp = s.rename(2, uri, 13, 14, "triple")
    changes = (resp.get("result") or {}).get("changes", {})
    check("rename.double-files", list(changes.keys()) == [uri], str(changes))
    edits = changes.get(uri, [])
    check("rename.double-edits", len(edits) == 2, str(edits))
    if len(edits) == 2:
        ranges = [(e["range"]["start"]["line"], e["range"]["start"]["character"],
                   e["range"]["end"]["character"]) for e in edits]
        check("rename.double-ranges", ranges == [(2, 3, 9), (13, 12, 18)],
              str(ranges))
        check("rename.double-newtext",
              all(e.get("newText") == "triple" for e in edits), str(edits))
    resp = s.rename(3, uri, 13, 14, "not-an-ident")
    check("rename.invalid-name", resp.get("error", {}).get("code") == -32602,
          str(resp))
    resp = s.rename(4, uri, 13, 14, "fn")
    check("rename.keyword", resp.get("error", {}).get("code") == -32602, str(resp))
    resp = s.prepare_rename(5, uri, 13, 14)
    res = resp.get("result") or {}
    check("rename.prepare",
          res.get("placeholder") == "double"
          and res.get("range", {}).get("start") == {"line": 13, "character": 12}
          and res.get("range", {}).get("end") == {"line": 13, "character": 18},
          str(resp))
    resp = s.prepare_rename(6, uri, 1, 0)
    check("rename.prepare-whitespace", resp.get("result") is None, str(resp))
    # A builtin method cannot be renamed.
    basic = open(os.path.join(fx, "basic.fer")).read()
    basic_uri = uri_of(os.path.join(fx, "basic.fer"))
    s.did_open(basic_uri, basic)
    s.expect_diagnostics_for(basic_uri)
    resp = s.rename(7, basic_uri, 24, 15, "length")
    check("rename.builtin", resp.get("error", {}).get("code") == -32602, str(resp))
    resp = s.prepare_rename(8, basic_uri, 24, 15)
    check("rename.prepare-builtin", resp.get("result") is None, str(resp))
    check("rename.exit0", s.shutdown_and_exit() == 0)


def test_document_symbols(cmd, fx):
    src = open(os.path.join(fx, "completion.fer")).read()
    uri = uri_of(os.path.join(fx, "completion.fer"))
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)
    resp = s.document_symbols(2, uri)
    syms = resp.get("result") or []
    tops = [(sy["name"], sy["kind"]) for sy in syms]
    check("docsym.top-level",
          tops == [("Point", 23), ("get_x", 6), ("double", 12),
                   ("make_point", 12), ("main", 12)], str(tops))
    by_name = {sy["name"]: sy for sy in syms}
    check("docsym.point-children",
          [c["name"] for c in by_name["Point"].get("children", [])] == ["x", "y"]
          and all(c["kind"] == 8
                  for c in by_name["Point"].get("children", [])),
          str(by_name.get("Point")))
    check("docsym.double-children",
          [c["name"] for c in by_name["double"].get("children", [])] == ["x"]
          and by_name["double"]["children"][0]["kind"] == 13,
          str(by_name.get("double")))
    check("docsym.main-children",
          [c["name"] for c in by_name["main"].get("children", [])] == ["p", "s", "v"]
          and all(c["kind"] == 13
                  for c in by_name["main"].get("children", [])),
          str(by_name.get("main")))
    check("docsym.make-point-no-children",
          "children" not in by_name["make_point"], str(by_name.get("make_point")))
    check("docsym.point-range",
          by_name["Point"].get("selectionRange", {}).get("start")
          == {"line": 0, "character": 7}, str(by_name.get("Point")))
    check("docsym.exit0", s.shutdown_and_exit() == 0)


def test_workspace_symbols(cmd, fx):
    base = os.path.join(fx, "project-good")
    main_file = os.path.join(base, "app", "src", "main.fer")
    uri = uri_of(main_file)
    text = open(main_file).read()
    s = Session(cmd)
    s.initialize(uri_of(os.path.join(base, "app")))
    s.did_open(uri, text)
    s.expect_diagnostics_for(uri)
    resp = s.workspace_symbols(2, "doub")
    names = [it["name"] for it in resp.get("result") or []]
    check("wsym.doub", names == ["double", "double"], str(names))
    resp = s.workspace_symbols(3, "POINT")
    res = resp.get("result") or []
    check("wsym.case-insensitive",
          len(res) == 1 and res[0]["name"] == "Point"
          and res[0]["kind"] == 23 and res[0].get("containerName") == "",
          str(res))
    resp = s.workspace_symbols(4, "helper")
    names = [it["name"] for it in resp.get("result") or []]
    check("wsym.helper", names == ["helper", "helper"], str(names))
    resp = s.workspace_symbols(5, "")
    names = sorted(it["name"] for it in resp.get("result") or [])
    check("wsym.empty",
          names == ["Point", "cli", "double", "double", "helper", "helper", "main"],
          str(names))
    resp = s.workspace_symbols(6, "zzz-no-such-symbol")
    check("wsym.none", resp.get("result") == [], str(resp))
    check("wsym.exit0", s.shutdown_and_exit() == 0)


def test_semantic_tokens(cmd, fx):
    src = open(os.path.join(fx, "completion.fer")).read()
    uri = uri_of(os.path.join(fx, "completion.fer"))
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)
    resp = s.semantic_tokens(2, uri)
    tokens = decode_semantic_tokens(resp)
    check("semtok.nonempty", len(tokens) > 0, str(tokens[:5]))
    check("semtok.all-positive", all(t[2] > 0 for t in tokens), str(tokens))
    positions = [(t[0], t[1]) for t in tokens]
    check("semtok.increasing", positions == sorted(positions), str(positions[:10]))
    check("semtok.keyword", find_token(tokens, 0, 0) == (0, 0, 6, 15, 0),
          str(find_token(tokens, 0, 0)))
    check("semtok.struct-def", find_token(tokens, 0, 7) == (0, 7, 5, 5, 1),
          str(find_token(tokens, 0, 7)))
    check("semtok.fn-def", find_token(tokens, 11, 3) == (11, 3, 6, 12, 1),
          str(find_token(tokens, 11, 3)))
    check("semtok.fn-call", find_token(tokens, 22, 12) == (22, 12, 6, 12, 0),
          str(find_token(tokens, 22, 12)))
    check("semtok.method-def", find_token(tokens, 6, 7) == (6, 7, 5, 13, 1),
          str(find_token(tokens, 6, 7)))
    check("semtok.self", find_token(tokens, 7, 8) == (7, 8, 4, 8, 0),
          str(find_token(tokens, 7, 8)))
    check("semtok.property-self", find_token(tokens, 7, 13) == (7, 13, 1, 9, 0),
          str(find_token(tokens, 7, 13)))
    check("semtok.property-dot", find_token(tokens, 22, 21) == (22, 21, 1, 9, 0),
          str(find_token(tokens, 22, 21)))
    check("semtok.variable", find_token(tokens, 22, 19) == (22, 19, 1, 8, 0),
          str(find_token(tokens, 22, 19)))
    check("semtok.type", find_token(tokens, 21, 12) == (21, 12, 6, 1, 0),
          str(find_token(tokens, 21, 12)))
    check("semtok.string", find_token(tokens, 21, 25) == (21, 25, 4, 18, 0),
          str(find_token(tokens, 21, 25)))
    check("semtok.number", find_token(tokens, 20, 23) == (20, 23, 1, 19, 0),
          str(find_token(tokens, 20, 23)))
    check("semtok.exit0", s.shutdown_and_exit() == 0)


def test_completion_resolve(cmd, fx):
    src = open(os.path.join(fx, "completion.fer")).read()
    uri = uri_of(os.path.join(fx, "completion.fer"))
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)
    with_blank = src.replace("    let v = double(p.x);\n}",
                             "    let v = double(p.x);\n    \n}")
    s.did_change(uri, 2, with_blank)
    s.expect_diagnostics_for(uri)
    resp = s.completion(3, uri, 23, 4)
    items = resp.get("result") or []
    dbl = find_label(
        [(it.get("label", ""), it.get("kind", 0), it.get("insertText", ""),
          it.get("insertTextFormat", 0), it.get("detail", "")) for it in items],
        "double")
    dbl_raw = next((it for it in items if it.get("label") == "double"), None)
    check("resolve.have-double", dbl_raw is not None, str([it.get("label") for it in items]))
    if dbl_raw is not None:
        resp = s.resolve_item(4, dbl_raw)
        doc = (resp.get("result") or {}).get("documentation", {})
        check("resolve.symbol-doc",
              doc.get("kind") == "markdown"
              and "fn double(x: i32) -> i32" in doc.get("value", ""), str(resp))
    fn_raw = next((it for it in items if it.get("label") == "fn"), None)
    check("resolve.have-fn-snippet", fn_raw is not None)
    if fn_raw is not None:
        resp = s.resolve_item(5, fn_raw)
        doc = (resp.get("result") or {}).get("documentation", {})
        check("resolve.snippet-doc", doc.get("value") == "Snippet: `fn`", str(resp))
    resp = s.resolve_item(6, {"label": "x", "kind": 6})
    check("resolve.no-detail-unchanged",
          "documentation" not in (resp.get("result") or {}), str(resp))
    resp = s.resolve_item(7, {"label": "double", "kind": 3,
                              "detail": "fn double(x: i32) -> i32",
                              "documentation": {"kind": "markdown",
                                                "value": "custom"}})
    doc = (resp.get("result") or {}).get("documentation", {})
    check("resolve.existing-doc-kept", doc.get("value") == "custom", str(resp))
    check("resolve.exit0", s.shutdown_and_exit() == 0)


def test_signature_help(cmd, fx):
    src = open(os.path.join(fx, "signature.fer")).read()
    uri = uri_of(os.path.join(fx, "signature.fer"))
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)
    resp = s.signature_help(2, uri, 17, 16)
    res = resp.get("result") or {}
    sigs = res.get("signatures", [])
    check("sig.add-label",
          len(sigs) == 1 and sigs[0].get("label") == "fn add(a: i32, b: i32) -> i32",
          str(resp))
    if sigs:
        params = [p.get("label") for p in sigs[0].get("parameters", [])]
        check("sig.add-params", params == ["a: i32", "b: i32"], str(params))
    check("sig.add-active0", res.get("activeParameter") == 0, str(res))
    resp = s.signature_help(3, uri, 17, 19)
    check("sig.add-active1",
          (resp.get("result") or {}).get("activeParameter") == 1, str(resp))
    resp = s.signature_help(4, uri, 18, 20)
    sigs = (resp.get("result") or {}).get("signatures", [])
    check("sig.method",
          len(sigs) == 1
          and sigs[0].get("label") == "fn Point::get_x(&self) -> i32"
          and (resp.get("result") or {}).get("activeParameter") == 0, str(resp))
    resp = s.signature_help(5, uri, 19, 25)
    sigs = (resp.get("result") or {}).get("signatures", [])
    check("sig.string-from",
          len(sigs) == 1
          and sigs[0].get("label") == "fn String::from(s: &str) -> String",
          str(resp))
    resp = s.signature_help(6, uri, 16, 4)
    check("sig.outside-null", resp.get("result") is None, str(resp))
    check("sig.exit0", s.shutdown_and_exit() == 0)


def _range(sline, schar, eline, echar, text):
    return {"range": {"start": {"line": sline, "character": schar},
                      "end": {"line": eline, "character": echar}},
            "text": text}


def test_incremental_sync(cmd, fx):
    src = open(os.path.join(fx, "completion.fer")).read()
    uri = uri_of(os.path.join(fx, "completion.fer"))
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)
    # Ranged `1` -> `2` on line 20 (`x: 1`): still clean, hover works.
    s.did_change_range(uri, 2, [_range(20, 23, 20, 24, "2")])
    notif = s.expect_diagnostics_for(uri)
    check("incr.clean", Session.diagnostics_of(notif) == [], str(notif))
    detail = hover_text(s.hover(3, uri, 22, 14))
    check("incr.hover", detail is not None and "fn double" in detail, str(detail))
    # Break `double` -> `doubl`: exactly one diagnostic.
    s.did_change_range(uri, 4, [_range(22, 12, 22, 18, "doubl")])
    notif = s.expect_diagnostics_for(uri)
    diags = Session.diagnostics_of(notif)
    check("incr.break-one", diags is not None and len(diags) == 1, str(diags))
    # Fix it back: clean again.
    s.did_change_range(uri, 5, [_range(22, 12, 22, 17, "double")])
    notif = s.expect_diagnostics_for(uri)
    check("incr.fixed", Session.diagnostics_of(notif) == [], str(notif))
    # Two ranged changes in one notification apply in order: the
    # first inserts a character (`1` -> `10`), so the second
    # change's range is in post-first-change coordinates (the `2`
    # moved from character 29 to 30). Applied in order the file
    # stays clean; applied in reverse order it would corrupt the
    # line and publish a diagnostic.
    s.did_change_range(uri, 6, [_range(20, 23, 20, 24, "10"),
                                _range(20, 30, 20, 31, "3")])
    notif = s.expect_diagnostics_for(uri)
    check("incr.two-in-order", Session.diagnostics_of(notif) == [], str(notif))
    # Out-of-range change: logged, document unchanged.
    s.did_change_range(uri, 7, [_range(99, 0, 99, 1, "x")])
    time.sleep(0.2)
    detail = hover_text(s.hover(8, uri, 22, 14))
    check("incr.out-of-range-ignored",
          detail is not None and "fn double" in detail, str(detail))
    code = s.shutdown_and_exit()
    stderr = s.read_stderr()
    check("incr.out-of-range-logged", "could not be applied" in stderr,
          stderr[:500])
    check("incr.exit0", code == 0)


def test_robustness(cmd, fx):
    src = open(os.path.join(fx, "completion.fer")).read()
    uri = uri_of(os.path.join(fx, "completion.fer"))
    s = Session(cmd)
    resp = s.hover(1, uri, 5, 13)
    err = (resp or {}).get("error", {})
    check("robust.before-init", err.get("code") == -32002, str(resp))
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    s.expect_diagnostics_for(uri)
    resp = s.request(2, "textDocument/foldingRange",
                     {"textDocument": {"uri": uri}})
    err = (resp or {}).get("error", {})
    check("robust.unknown-method", err.get("code") == -32601, str(resp))
    s.send_raw("{bad json")
    time.sleep(0.2)
    # The server stays alive: hover on the `double` call (line 22)
    # still works.
    detail = hover_text(s.hover(3, uri, 22, 14))
    check("robust.alive-after-malformed",
          detail is not None and "fn double" in detail, str(detail))
    # A ranged didChange is now APPLIED (incremental sync): replace
    # the `1` in `x: 1` (line 20) with `2`; hover still resolves.
    s.did_change_range(uri, 2, [_range(20, 23, 20, 24, "2")])
    time.sleep(0.2)
    detail = hover_text(s.hover(4, uri, 22, 14))
    check("robust.ranged-applied",
          detail is not None and "fn double" in detail, str(detail))
    code = s.shutdown_and_exit()
    stderr = s.read_stderr()
    check("robust.no-full-sync-only", "full sync only" not in stderr, stderr[:500])
    check("robust.exit0", code == 0)



def test_unit_tests(cmd, fx):
    # v4.5: #[test] functions are included for diagnostics and
    # document symbols under their source name, but completion
    # must not offer them (not callable).
    src = open(os.path.join(fx, "test-attr.fer")).read()
    uri = uri_of(os.path.join(fx, "test-attr.fer"))
    s = Session(cmd)
    s.initialize(uri_of(fx))
    s.did_open(uri, src)
    notif = s.expect_diagnostics_for(uri)
    diags = Session.diagnostics_of(notif)
    check("unittest.no-diags", diags == [], str(diags))
    resp = s.document_symbols(2, uri)
    syms = resp.get("result") or []
    names = [sy["name"] for sy in syms]
    check("unittest.docsym", names == ["add", "adds", "main"], str(names))
    detail = hover_text(s.hover(3, uri, 5, 4))
    check("unittest.hover", detail is not None and "fn adds" in detail
          and "__ferra_test__" not in detail, str(detail))
    with_blank = src.replace('    println!("{}", add(1, 2));\n}',
                             '    println!("{}", add(1, 2));\n    \n}')
    s.did_change(uri, 2, with_blank)
    s.expect_diagnostics_for(uri)
    items = completion_items(s.completion(4, uri, 11, 4))
    check("unittest.completion-has-add",
          find_label(items, "add") is not None,
          str([it[0] for it in items]))
    check("unittest.completion-excludes-test",
          find_label(items, "adds") is None
          and all("__ferra_test__" not in it[0] for it in items),
          str([it[0] for it in items]))
    broken = src.replace("assert_eq!(add(2, 3), 5);",
                         "assert_eq!(add(2, 3), \"five\");")
    s.did_change(uri, 3, broken)
    notif = s.expect_diagnostics_for(uri)
    diags = Session.diagnostics_of(notif)
    check("unittest.broken-test-diagnosed", len(diags) > 0, str(diags))
    check("unittest.exit0", s.shutdown_and_exit() == 0)

def test_no_arguments(cmd, fx):
    p = subprocess.run(cmd + ["--bogus"], capture_output=True, timeout=10)
    check("no-args.exit2", p.returncode == 2, str(p.returncode))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fixtures", required=True)
    ap.add_argument("cmd", nargs=argparse.REMAINDER)
    args = ap.parse_args()
    if not args.cmd or args.cmd[0] == "--":
        args.cmd = args.cmd[1:] if args.cmd else []
    if not args.cmd:
        print("usage: check_lsp.py --fixtures DIR -- <binary> [prefix...]")
        return 1
    cmd = args.cmd
    fx = args.fixtures
    print(f"server: {' '.join(cmd)}")
    print(f"fixtures: {fx}")
    test_lifecycle(cmd, fx)
    test_exit_without_shutdown(cmd, fx)
    test_diagnostics_single(cmd, fx)
    test_diagnostics_project(cmd, fx)
    test_hover(cmd, fx)
    test_definition(cmd, fx)
    test_completion(cmd, fx)
    test_references(cmd, fx)
    test_rename(cmd, fx)
    test_document_symbols(cmd, fx)
    test_workspace_symbols(cmd, fx)
    test_semantic_tokens(cmd, fx)
    test_completion_resolve(cmd, fx)
    test_signature_help(cmd, fx)
    test_incremental_sync(cmd, fx)
    test_robustness(cmd, fx)
    test_unit_tests(cmd, fx)
    test_no_arguments(cmd, fx)
    print(f"\n{PASS} passed, {FAIL} failed")
    if FAILURES:
        print("failures:", ", ".join(FAILURES))
    return 1 if FAIL else 0


if __name__ == "__main__":
    sys.exit(main())
