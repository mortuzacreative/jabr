"""JSON for Jabr: parse_json, to_json and json_get.

Hand-written (not Python's json module) so that the native runtime (jabrc/rt/src/rt.rs) can
follow exactly the same rules and give exactly the same results and error messages.

Values are the prelude type
    Json = JNull | JBool(value: bool) | JNum(value: float) | JStr(value: str)
         | JList(items: [Json]) | JObj(fields: {str: Json})
Every number is a float. Objects keep their key order; a repeated key keeps its first place
and its last value.
"""

from .values import Struct

WS = " \t\n\r"
ESCAPES = {'"': '"', "\\": "\\", "/": "/", "b": "\b", "f": "\f", "n": "\n", "r": "\r", "t": "\t"}


class BadJson(Exception):
    def __init__(self, msg, pos):
        self.msg, self.pos = msg, pos


def j(ti, ctor, **fields):
    return Struct("Json", ctor, fields, ti)


def parse(text, ti):
    """A Json value, or raises BadJson(msg, pos); pos counts characters from 0."""
    p = Parser(text, ti)
    p.ws()
    v = p.value()
    p.ws()
    if p.i < len(text):
        raise BadJson("extra text after the JSON value", p.i)
    return v


class Parser:
    def __init__(self, s, ti):
        self.s, self.i, self.ti = s, 0, ti

    def ws(self):
        while self.i < len(self.s) and self.s[self.i] in WS:
            self.i += 1

    def peek(self):
        return self.s[self.i] if self.i < len(self.s) else ""

    def value(self):
        c = self.peek()
        if c == "{":
            return self.obj()
        if c == "[":
            return self.arr()
        if c == '"':
            return j(self.ti, "JStr", value=self.string())
        for word, v in (("null", None), ("true", True), ("false", False)):
            if self.s.startswith(word, self.i):
                self.i += len(word)
                return j(self.ti, "JNull") if v is None else j(self.ti, "JBool", value=v)
        if c == "-" or (c.isdigit() and c.isascii()):
            return j(self.ti, "JNum", value=self.number())
        raise BadJson("expected a value", self.i)

    def number(self):
        start = self.i
        s = self.s
        if self.peek() == "-":
            self.i += 1
        if self.peek() == "0":
            self.i += 1
        elif self.peek().isdigit() and self.peek().isascii():
            while self.peek().isdigit() and self.peek().isascii():
                self.i += 1
        else:
            raise BadJson("expected a digit", self.i)
        if self.peek() == ".":
            self.i += 1
            if not (self.peek().isdigit() and self.peek().isascii()):
                raise BadJson("expected a digit", self.i)
            while self.peek().isdigit() and self.peek().isascii():
                self.i += 1
        if self.peek() in ("e", "E"):
            self.i += 1
            if self.peek() in ("+", "-"):
                self.i += 1
            if not (self.peek().isdigit() and self.peek().isascii()):
                raise BadJson("expected a digit", self.i)
            while self.peek().isdigit() and self.peek().isascii():
                self.i += 1
        return float(s[start:self.i])

    def string(self):
        start = self.i
        self.i += 1  # the opening quote
        out = []
        s = self.s
        while True:
            if self.i >= len(s):
                raise BadJson("unterminated string", start)
            c = s[self.i]
            if c == '"':
                self.i += 1
                return "".join(out)
            if ord(c) < 0x20:
                raise BadJson("control character in a string", self.i)
            if c == "\\":
                e = s[self.i + 1] if self.i + 1 < len(s) else ""
                if e in ESCAPES:
                    out.append(ESCAPES[e])
                    self.i += 2
                elif e == "u":
                    code = self.hex4(self.i + 2)
                    self.i += 6
                    if 0xD800 <= code < 0xDC00 and s.startswith("\\u", self.i):
                        low = self.hex4(self.i + 2)
                        if 0xDC00 <= low < 0xE000:
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00)
                            self.i += 6
                    out.append(chr(code) if not 0xD800 <= code < 0xE000 else "\ufffd")
                else:
                    raise BadJson("invalid escape in a string", self.i)
                continue
            out.append(c)
            self.i += 1

    def hex4(self, at):
        digits = self.s[at:at + 4]
        if len(digits) < 4 or any(d not in "0123456789abcdefABCDEF" for d in digits):
            raise BadJson("invalid \\u escape in a string", at - 2)
        return int(digits, 16)

    def arr(self):
        self.i += 1
        items = []
        self.ws()
        if self.peek() == "]":
            self.i += 1
            return j(self.ti, "JList", items=items)
        while True:
            self.ws()
            items.append(self.value())
            self.ws()
            c = self.peek()
            if c == ",":
                self.i += 1
            elif c == "]":
                self.i += 1
                return j(self.ti, "JList", items=items)
            else:
                raise BadJson("expected ',' or ']'", self.i)

    def obj(self):
        self.i += 1
        fields = {}
        self.ws()
        if self.peek() == "}":
            self.i += 1
            return j(self.ti, "JObj", fields=fields)
        while True:
            self.ws()
            if self.peek() != '"':
                raise BadJson("expected a string key", self.i)
            key = self.string()
            self.ws()
            if self.peek() != ":":
                raise BadJson("expected ':'", self.i)
            self.i += 1
            self.ws()
            fields[key] = self.value()  # a repeated key keeps its place and takes the new value
            self.ws()
            c = self.peek()
            if c == ",":
                self.i += 1
            elif c == "}":
                self.i += 1
                return j(self.ti, "JObj", fields=fields)
            else:
                raise BadJson("expected ',' or '}'", self.i)


def quote(s):
    out = ['"']
    for c in s:
        if c == '"':
            out.append('\\"')
        elif c == "\\":
            out.append("\\\\")
        elif c == "\n":
            out.append("\\n")
        elif c == "\r":
            out.append("\\r")
        elif c == "\t":
            out.append("\\t")
        elif c == "\b":
            out.append("\\b")
        elif c == "\f":
            out.append("\\f")
        elif ord(c) < 0x20:
            out.append(f"\\u{ord(c):04x}")
        else:
            out.append(c)
    out.append('"')
    return "".join(out)


def number(f):
    if f != f or f in (float("inf"), float("-inf")):
        return "null"  # JSON has no NaN or infinity
    if f == int(f) and abs(f) < 1e16:
        return str(int(f))
    return repr(f)


def dump(v):
    """Compact JSON text: no spaces, keys in their order."""
    c = v.ctor
    if c == "JNull":
        return "null"
    if c == "JBool":
        return "true" if v.fields["value"] else "false"
    if c == "JNum":
        return number(v.fields["value"])
    if c == "JStr":
        return quote(v.fields["value"])
    if c == "JList":
        return "[" + ",".join(dump(x) for x in v.fields["items"]) + "]"
    return "{" + ",".join(quote(k) + ":" + dump(x) for k, x in v.fields["fields"].items()) + "}"
