"""Talks to `jabr lsp` (the native language server) the way an editor does.

Run: python -m unittest tests.test_lsp   (build first: cargo build --release in jabrc/)
"""

import json
import os
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")


class Client:
    def __init__(self):
        self.p = subprocess.Popen([NATIVE, "lsp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.next_id = 0

    def send(self, method, params, request=True):
        msg = {"jsonrpc": "2.0", "method": method, "params": params}
        if request:
            self.next_id += 1
            msg["id"] = self.next_id
        body = json.dumps(msg).encode("utf-8")
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.p.stdin.flush()
        return msg.get("id")

    def read(self):
        length = None
        while True:
            line = self.p.stdout.readline().decode("ascii").strip()
            if not line:
                break
            if line.lower().startswith("content-length:"):
                length = int(line.split(":")[1])
        return json.loads(self.p.stdout.read(length).decode("utf-8"))

    def request(self, method, params):
        id_ = self.send(method, params)
        while True:
            msg = self.read()
            if msg.get("id") == id_:
                return msg

    def notification(self, method):
        while True:
            msg = self.read()
            if msg.get("method") == method:
                return msg["params"]


@unittest.skipUnless(os.path.exists(NATIVE), "build the native toolchain first")
class Lsp(unittest.TestCase):
    def test_editor_session(self):
        c = Client()
        uri = "file:///" + os.path.join(ROOT, "scratch_lsp.jabr").replace("\\", "/")
        init = c.request("initialize", {"processId": None, "rootUri": None, "capabilities": {}})
        caps = init["result"]["capabilities"]
        self.assertTrue(caps["documentFormattingProvider"])
        c.send("initialized", {}, request=False)

        # an error while typing: shown at its place (0-based line, UTF-16 column)
        bad = 'let é = 1\nfn f(x: int) -> str = x + 1\n'
        c.send("textDocument/didOpen", {"textDocument": {"uri": uri, "languageId": "jabr", "version": 1, "text": bad}}, request=False)
        d = c.notification("textDocument/publishDiagnostics")["diagnostics"]
        self.assertEqual(len(d), 1)
        self.assertEqual(d[0]["code"], "E0401")
        self.assertEqual(d[0]["range"]["start"], {"line": 1, "character": 24})

        # fixed: the error goes away
        good = "fn f(x:int)->int=x+1\nprint(f(1))\n"
        c.send("textDocument/didChange", {"textDocument": {"uri": uri, "version": 2}, "contentChanges": [{"text": good}]}, request=False)
        self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])

        # formatting gives one edit with the canonical layout
        r = c.request("textDocument/formatting", {"textDocument": {"uri": uri}, "options": {"tabSize": 2, "insertSpaces": True}})
        self.assertEqual(r["result"][0]["newText"], "fn f(x: int) -> int = x + 1\nprint(f(1))\n")

        # the outline
        r = c.request("textDocument/documentSymbol", {"textDocument": {"uri": uri}})
        self.assertEqual([(s["name"], s["kind"]) for s in r["result"]], [("f", 12)])

        # an unknown request is an error, not a crash
        r = c.request("textDocument/hover", {"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}})
        self.assertEqual(r["error"]["code"], -32601)

        c.request("shutdown", None)
        c.send("exit", None, request=False)
        self.assertEqual(c.p.wait(timeout=10), 0)


if __name__ == "__main__":
    unittest.main()
