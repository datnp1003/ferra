#!/usr/bin/env python3
"""Session harness for the Ferra-built `ferra lsp` (G21).

Drives the server binary over stdio with Content-Length frames and
mirrors the nine Rust session tests in `tests/lsp_sessions.rs`:
lifecycle, exit-without-shutdown, diagnostics (single file and
project attribution), hover, definition, completion, robustness,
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


def test_lifecycle(cmd, fx):
    s = Session(cmd)
    resp = s.initialize(uri_of(fx))
    caps = resp.get("result", {}).get("capabilities", {})
    check("lifecycle.sync", caps.get("textDocumentSync") == 1, str(caps))
    check("lifecycle.hover", caps.get("hoverProvider") is True)
    check("lifecycle.definition", caps.get("definitionProvider") is True)
    comp = caps.get("completionProvider", {})
    check("lifecycle.triggers", comp.get("triggerCharacters") == [".", ":"])
    check("lifecycle.resolve", comp.get("resolveProvider") is False)
    info = resp.get("result", {}).get("serverInfo", {})
    check("lifecycle.serverInfo", info.get("name") == "ferra-lsp"
          and info.get("version") == "2.1.0", str(info))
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
    resp = s.request(2, "textDocument/references",
                     {"textDocument": {"uri": uri},
                      "position": {"line": 5, "character": 10}})
    err = (resp or {}).get("error", {})
    check("robust.unknown-method", err.get("code") == -32601, str(resp))
    s.send_raw("{bad json")
    time.sleep(0.2)
    # The server stays alive: hover on the `double` call (line 22)
    # still works.
    detail = hover_text(s.hover(3, uri, 22, 14))
    check("robust.alive-after-malformed",
          detail is not None and "fn double" in detail, str(detail))
    s.send_obj({"jsonrpc": "2.0", "method": "textDocument/didChange",
                "params": {"textDocument": {"uri": uri, "version": 2},
                           "contentChanges": [{"range": {"start": {"line": 0, "character": 0},
                                                         "end": {"line": 0, "character": 2}},
                                              "text": "xx"}]}})
    time.sleep(0.2)
    detail = hover_text(s.hover(4, uri, 22, 14))
    check("robust.text-unchanged",
          detail is not None and "fn double" in detail, str(detail))
    code = s.shutdown_and_exit()
    stderr = s.read_stderr()
    check("robust.incremental-logged", "incremental" in stderr, stderr[:500])
    check("robust.exit0", code == 0)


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
    test_robustness(cmd, fx)
    test_no_arguments(cmd, fx)
    print(f"\n{PASS} passed, {FAIL} failed")
    if FAILURES:
        print("failures:", ", ".join(FAILURES))
    return 1 if FAIL else 0


if __name__ == "__main__":
    sys.exit(main())
