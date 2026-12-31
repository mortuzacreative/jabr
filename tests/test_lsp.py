"""Talks to `jabr lsp` (the native language server) the way an editor does.

Run: python -m unittest tests.test_lsp   (build first: cargo build --release in jabrc/)
"""

import json
import os
import subprocess
import tempfile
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

        # hover, go to definition and completion
        doc = ("use mods.geometry (area, Shape, Circle)\n"
               "type User = {name: str, age: int}\n\n"
               "fn greet(u: User) -> str = \"hi {u.name}\"\n\n"
               "let ada = User(\"Ada\", 36)\n"
               "let xs = [1, 2, 3]\n"
               "print(greet(ada), xs, area(Circle(origin, 1.0)))\n")
        doc = doc.replace("origin", "geometry_origin").replace("geometry_origin", "Point(0, 0)")
        doc = doc.replace("(area, Shape, Circle)", "(area, Shape, Circle, Point)")
        uri2 = "file:///" + os.path.join(ROOT, "tests", "native", "scratch_lsp2.jabr").replace("\\", "/")
        c.send("textDocument/didOpen", {"textDocument": {"uri": uri2, "languageId": "jabr", "version": 1, "text": doc}}, request=False)
        self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])
        at = lambda line, ch: {"textDocument": {"uri": uri2}, "position": {"line": line, "character": ch}}
        r = c.request("textDocument/hover", at(7, 13))  # on `ada` in print(greet(ada), ...)
        self.assertIn("ada: User", r["result"]["contents"]["value"])
        r = c.request("textDocument/hover", at(7, 18))  # on `xs`
        self.assertIn("xs: [int]", r["result"]["contents"]["value"])
        r = c.request("textDocument/definition", at(7, 7))  # `greet` -> its fn line
        self.assertEqual((r["result"]["uri"], r["result"]["range"]["start"]["line"]), (uri2, 3))
        r = c.request("textDocument/definition", at(7, 23))  # `area` -> the other module
        self.assertTrue(r["result"]["uri"].endswith("mods/geometry.jabr"), r)

        # names after a dot, in patterns, imports and named arguments
        doc2 = ("use mods.geometry\n"
                "use mods.geometry (Shape, Circle)\n"
                "type User = {name: str, age: int}\n\n"
                "fn older(u: User, by: int) -> int = u.age + by\n\n"
                "let name = [1]\n"
                "let ada = User(\"Ada\", age: 36)\n"
                "print(\"é {ada.name}\", ada.older(by: 2), ada.name.upper(), geometry.area(Circle(geometry.Point(0, 0), 1.0)))\n")
        lines = doc2.split("\n")
        c.send("textDocument/didChange", {"textDocument": {"uri": uri2, "version": 2}, "contentChanges": [{"text": doc2}]}, request=False)
        self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])
        def spot(line, before):
            return at(line, lines[line].index(before) + len(before))
        def definition(line, before):
            r = c.request("textDocument/definition", spot(line, before))["result"]
            return r and (r["uri"].rsplit("/", 1)[1], r["range"]["start"]["line"], r["range"]["start"]["character"])
        def hover(line, before):
            return c.request("textDocument/hover", spot(line, before))["result"]["contents"]["value"].split("\n")[1]
        with open(os.path.join(ROOT, "tests", "native", "mods", "geometry.jabr"), encoding="utf-8") as fh:
            geometry = fh.read().split("\n")
        area = next(i for i, l in enumerate(geometry) if "fn area" in l)
        here = "scratch_lsp2.jabr"
        self.assertEqual(definition(8, "{ada."), (here, 2, 13))             # a field, inside a string
        self.assertEqual(definition(4, "= u."), (here, 2, 24))
        self.assertEqual(definition(8, ", ada."), (here, 4, 3))             # a function called with a dot
        self.assertEqual(definition(8, "older("), (here, 4, 18))            # a named argument
        self.assertEqual(definition(7, '"Ada", '), (here, 2, 24))
        self.assertEqual(definition(8, " geometry."), ("geometry.jabr", area, geometry[area].index("area")))
        self.assertIsNone(definition(8, "ada.name."))                       # a builtin
        self.assertEqual(hover(8, "{ada."), "name: str")
        self.assertIn("(User, int) -> int", hover(8, ", ada."))
        self.assertIn("(Shape) -> float", hover(8, " geometry."))

        # after `|`; and a file's address keeps its capital letters
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "Shapes.jabr"), "w") as fh:
                fh.write("pub fn area(r: int) -> int = r * r\n")
            uri3 = "file:///" + os.path.join(d, "main.jabr").replace("\\", "/")
            text = "use Shapes\n\nprint(1 | Shapes.area)\n"
            c.send("textDocument/didOpen", {"textDocument": {"uri": uri3, "languageId": "jabr", "version": 1, "text": text}}, request=False)
            self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])
            for ch in (17, 21):
                there = {"textDocument": {"uri": uri3}, "position": {"line": 2, "character": ch}}
                r = c.request("textDocument/definition", there)["result"]
                self.assertEqual((r["uri"].rsplit("/", 1)[1], r["range"]["start"]["character"]), ("Shapes.jabr", 7))
                r = c.request("textDocument/hover", there)["result"]
                self.assertIn("area: (int) -> int", r["contents"]["value"])
                self.assertEqual(r["range"]["start"]["character"], 17)

        def labels(text, line, ch):
            c.send("textDocument/didChange", {"textDocument": {"uri": uri2, "version": 2}, "contentChanges": [{"text": text}]}, request=False)
            c.notification("textDocument/publishDiagnostics")
            return [i["label"] for i in c.request("textDocument/completion", at(line, ch))["result"]]

        base = doc.rsplit("print", 1)[0]
        self.assertIn("name", labels(base + "print(ada.)\n", 7, 10))   # fields after `.`
        self.assertIn("upper", labels(base + "print(ada.name.)\n", 7, 15))
        self.assertIn("map", labels(base + "print(xs | )\n", 7, 11))   # pipeline steps after `|`
        # a field with the same name as a variable doesn't change what fits the variable
        self.assertIn("map", labels(doc2 + "print(name.)\n", 9, 11))
        plain = labels(base + "print()\n", 7, 6)
        for name in ("greet", "ada", "xs", "area", "User", "len", "match"):
            self.assertIn(name, plain)

        # a generic function: with its letters where it's used, and the types they became after `let`
        generic = "fn pair(x: a, y: b) -> (a, b) = (x, y)\n\nlet p = pair(1, \"x\")\nprint(p)\n"
        uri4 = uri2.replace("lsp2", "lsp4")
        c.send("textDocument/didOpen", {"textDocument": {"uri": uri4, "languageId": "jabr", "version": 1, "text": generic}}, request=False)
        self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])
        self.assertIn("pair: (a, b) -> (a, b)", c.request("textDocument/hover", dict(at(2, 9), textDocument={"uri": uri4}))["result"]["contents"]["value"])
        self.assertIn("p: (int, str)", c.request("textDocument/hover", dict(at(3, 6), textDocument={"uri": uri4}))["result"]["contents"]["value"])

        # a default value is part of the signature, and names in it can be followed
        default = "let size = 3\n\nfn box(w: int, h: int = w * size) -> int = w * h\n\nprint(box(2))\n"
        uri5 = uri2.replace("lsp2", "lsp5")
        c.send("textDocument/didOpen", {"textDocument": {"uri": uri5, "languageId": "jabr", "version": 1, "text": default}}, request=False)
        self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])
        for col, line, start in ((24, 2, 7), (28, 0, 4)):
            r = c.request("textDocument/definition", dict(at(2, col), textDocument={"uri": uri5}))["result"]
            self.assertEqual(r["range"]["start"], {"line": line, "character": start})
        items = c.request("textDocument/completion", dict(at(4, 0), textDocument={"uri": uri5}))["result"]
        items = items if isinstance(items, list) else items["items"]
        self.assertIn("fn box(w: int, h: int = w * size) -> int", [i.get("detail") for i in items])

        # code actions: a misspelled name gets a quick fix with the suggested one
        typo = "let total = 1\nprint(totl)\n"
        c.send("textDocument/didChange", {"textDocument": {"uri": uri, "version": 3}, "contentChanges": [{"text": typo}]}, request=False)
        self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"][0]["code"], "E0601")
        r = c.request("textDocument/codeAction", {"textDocument": {"uri": uri},
                      "range": {"start": {"line": 1, "character": 6}, "end": {"line": 1, "character": 6}},
                      "context": {"diagnostics": []}})
        action = r["result"][0]
        self.assertEqual((action["title"], action["kind"], action["isPreferred"]), ("Change 'totl' to 'total'", "quickfix", True))
        edit = action["edit"]["changes"][uri][0]
        self.assertEqual((edit["range"]["start"], edit["range"]["end"], edit["newText"]),
                         ({"line": 1, "character": 6}, {"line": 1, "character": 10}, "total"))
        self.assertTrue(caps["codeActionProvider"])

        # an unknown request is an error, not a crash
        r = c.request("textDocument/typeDefinition", {"textDocument": {"uri": uri}, "position": {"line": 0, "character": 0}})
        self.assertEqual(r["error"]["code"], -32601)

        c.request("shutdown", None)
        c.send("exit", None, request=False)
        self.assertEqual(c.p.wait(timeout=10), 0)

    def test_references_and_rename(self):
        with tempfile.TemporaryDirectory() as d:
            files = {"shapes.jabr": "pub fn area(w: int, h: int) -> int = w * h\n",
                     "main.jabr": 'use shapes\n\nprint(shapes.area(2, h: 3), "{shapes.area(1, 1)}")\n',
                     "other.jabr": "use shapes (area)\n\nprint([1, 2] | map (n -> area(n, n)))\n"}
            uris = {}
            for name, text in files.items():
                with open(os.path.join(d, name), "w", encoding="utf-8", newline="\n") as fh:
                    fh.write(text)
                uris[name] = "file:///" + os.path.join(d, name).replace("\\", "/")
            c = Client()
            c.request("initialize", {"processId": None, "rootUri": "file:///" + d.replace("\\", "/"), "capabilities": {}})
            # main.jabr is open with a change that isn't saved: one more use
            text = files["main.jabr"] + "print(shapes.area(5, 5))\n"
            c.send("textDocument/didOpen", {"textDocument": {"uri": uris["main.jabr"], "languageId": "jabr", "version": 1, "text": text}}, request=False)
            self.assertEqual(c.notification("textDocument/publishDiagnostics")["diagnostics"], [])
            at = {"textDocument": {"uri": uris["main.jabr"]}, "position": {"line": 2, "character": 15}}

            def places(result):
                key = lambda u: os.path.basename(u)
                return sorted((key(x["uri"]), x["range"]["start"]["line"], x["range"]["start"]["character"]) for x in result)

            uses = [("main.jabr", 2, 13), ("main.jabr", 2, 37), ("main.jabr", 3, 13), ("other.jabr", 0, 12), ("other.jabr", 2, 25)]
            r = c.request("textDocument/references", {**at, "context": {"includeDeclaration": False}})
            self.assertEqual(places(r["result"]), uses)
            r = c.request("textDocument/references", {**at, "context": {"includeDeclaration": True}})
            self.assertEqual(places(r["result"]), uses + [("shapes.jabr", 0, 7)])
            self.assertEqual(len(c.request("textDocument/documentHighlight", at)["result"]), 3)

            r = c.request("textDocument/prepareRename", at)["result"]
            self.assertEqual((r["placeholder"], r["range"]["start"]), ("area", {"line": 2, "character": 13}))
            r = c.request("textDocument/rename", {**at, "newName": "size"})["result"]["changes"]
            self.assertEqual({os.path.basename(u): len(e) for u, e in r.items()}, {"main.jabr": 3, "other.jabr": 2, "shapes.jabr": 1})
            self.assertIn(uris["main.jabr"], r)  # the editor's own address for the open file

            # what can't be renamed says why
            r = c.request("textDocument/rename", {**at, "newName": "not good"})
            self.assertIn("can't be a name", r["error"]["message"])
            r = c.request("textDocument/prepareRename", {**at, "position": {"line": 2, "character": 2}})
            self.assertIn("no name of yours", r["error"]["message"])
            c.request("shutdown", None)
            c.send("exit", None, request=False)
            self.assertEqual(c.p.wait(timeout=10), 0)


if __name__ == "__main__":
    unittest.main()
