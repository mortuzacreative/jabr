"""Turns Jabr source text into tokens, including INDENT / DEDENT for blocks."""

from dataclasses import dataclass

from .errors import JabrError

KEYWORDS = {
    "fn", "let", "var", "if", "then", "else", "match", "for", "in", "while",
    "return", "type", "use", "pub", "requires", "ensures", "where", "test",
    "uses", "with", "break", "continue", "true", "false", "none", "and", "or", "not",
}
TWO_CHAR_OPS = ("->", "==", "!=", "<=", ">=", "+=", "-=", "*=", "/=")
ONE_CHAR_OPS = set("+-*/%<>=|.,:()[]{}?!")
OPEN = "([{"
CLOSE = ")]}"
ESCAPES = {"n": "\n", "t": "\t", '"': '"', "\\": "\\", "{": "{", "}": "}", "r": "\r", "0": "\0"}


@dataclass
class Token:
    kind: str  # INT FLOAT STR IDENT KW OP NEWLINE INDENT DEDENT EOF
    value: object
    line: int
    col: int
    pos: int = 0
    end: int = 0

    def is_(self, kind, value=None):
        return self.kind == kind and (value is None or self.value == value)


def describe(tok):
    k = tok.kind
    if k == "NEWLINE":
        return "end of line"
    if k == "INDENT":
        return "an indented block"
    if k == "DEDENT":
        return "end of block"
    if k == "EOF":
        return "end of file"
    if k == "STR":
        return "a string"
    if k in ("INT", "FLOAT"):
        return f"number {tok.value}"
    if k == "KW":
        return f"keyword '{tok.value}'"
    return f"'{tok.value}'"


class Lexer:
    def __init__(self, src, line=1, col=1, expr_mode=False):
        self.src = src.replace("\r\n", "\n").replace("\r", "\n")
        self.i = 0
        self.line = line
        self.col = col
        self.toks = []
        self.indents = [0]
        self.expr_mode = expr_mode  # inside "{...}" of a string: no indentation rules
        self.base_depth = 1 if expr_mode else 0
        self.depth = self.base_depth

    def err(self, msg, code="E0101", line=None, col=None):
        raise JabrError(msg, line or self.line, col or self.col, code)

    def peek(self, k=0):
        j = self.i + k
        return self.src[j] if j < len(self.src) else ""

    def adv(self, n=1):
        for _ in range(n):
            if self.i >= len(self.src):
                return
            if self.src[self.i] == "\n":
                self.line += 1
                self.col = 1
            else:
                self.col += 1
            self.i += 1

    def add(self, kind, value, line, col, start):
        self.toks.append(Token(kind, value, line, col, start, self.i))

    def tokenize(self):
        line_start = not self.expr_mode
        pending_nl = False
        while True:
            if line_start and self.depth == 0:
                line_start = False
                width = 0
                while self.peek() in (" ", "\t"):
                    if self.peek() == "\t":
                        self.err("tabs are not allowed for indentation; use 2 spaces", "E0102")
                    width += 1
                    self.adv()
                c = self.peek()
                if c == "":
                    break
                if c in ("\n", "#"):  # blank or comment-only line
                    while self.peek() not in ("\n", ""):
                        self.adv()
                    self.adv()
                    line_start = True
                    continue
                if c == "|" and pending_nl:
                    pending_nl = False  # a line starting with | continues the previous line
                else:
                    if pending_nl:
                        last = self.toks[-1]
                        self.toks.append(Token("NEWLINE", None, last.line, last.col, last.end, last.end))
                        pending_nl = False
                    if width > self.indents[-1]:
                        if not self.toks:
                            self.err("unexpected indentation at the start of the file", "E0103")
                        self.indents.append(width)
                        self.add("INDENT", width, self.line, self.col, self.i)
                    elif width < self.indents[-1]:
                        while width < self.indents[-1]:
                            self.indents.pop()
                            self.add("DEDENT", None, self.line, self.col, self.i)
                        if width != self.indents[-1]:
                            self.err("this line's indentation doesn't match any outer block", "E0104")

            c = self.peek()
            if c == "":
                break
            if c == "\n":
                self.adv()
                if self.depth == 0:
                    pending_nl = True
                    line_start = True
                continue
            if c in (" ", "\t"):
                self.adv()
                continue
            if c == "#":
                while self.peek() not in ("\n", ""):
                    self.adv()
                continue

            line, col, start = self.line, self.col, self.i
            if c.isdigit():
                self.number()
                continue
            if c == "r" and self.peek(1) == '"':
                self.adv()
                self.string(True, line, col, start)
                continue
            if c.isalpha() or c == "_":
                while self.peek().isalnum() or self.peek() == "_":
                    self.adv()
                word = self.src[start:self.i]
                self.add("KW" if word in KEYWORDS else "IDENT", word, line, col, start)
                continue
            if c == '"':
                self.string(False, line, col, start)
                continue
            two = self.src[self.i:self.i + 2]
            if two in TWO_CHAR_OPS:
                self.adv(2)
                self.add("OP", two, line, col, start)
                continue
            if c in ONE_CHAR_OPS:
                if c in OPEN:
                    self.depth += 1
                elif c in CLOSE:
                    if self.depth == self.base_depth:
                        self.err(f"unmatched '{c}'", "E0105")
                    self.depth -= 1
                self.adv()
                self.add("OP", c, line, col, start)
                continue
            if c == "&":
                self.err("unexpected '&': Jabr writes `and` instead of `&&`", "E0106")
            self.err(f"unexpected character {c!r}", "E0106")

        if self.depth != self.base_depth:
            self.err("a bracket was opened but never closed", "E0105")
        if not self.expr_mode:
            if self.toks and self.toks[-1].kind != "NEWLINE":
                last = self.toks[-1]
                self.toks.append(Token("NEWLINE", None, last.line, last.col, last.end, last.end))
            while len(self.indents) > 1:
                self.indents.pop()
                self.add("DEDENT", None, self.line, self.col, self.i)
        self.add("EOF", None, self.line, self.col, self.i)
        return self.toks

    def number(self):
        line, col, start = self.line, self.col, self.i
        after_dot = bool(self.toks) and self.toks[-1].is_("OP", ".") and self.toks[-1].end == start
        if self.peek() == "0" and self.peek(1) in ("x", "X"):
            self.adv(2)
            s = self.i
            while self.peek().isalnum() or self.peek() == "_":
                self.adv()
            try:
                value = int(self.src[s:self.i].replace("_", ""), 16)
            except ValueError:
                self.err("invalid hex number", "E0110", line, col)
            self.add("INT", value, line, col, start)
            return
        while self.peek().isdigit() or self.peek() == "_":
            self.adv()
        is_float = False
        if not after_dot and self.peek() == "." and self.peek(1).isdigit():
            is_float = True
            self.adv()
            while self.peek().isdigit() or self.peek() == "_":
                self.adv()
        if not after_dot and self.peek() in ("e", "E") and (
            self.peek(1).isdigit() or (self.peek(1) in ("+", "-") and self.peek(2).isdigit())
        ):
            is_float = True
            self.adv()
            if self.peek() in ("+", "-"):
                self.adv()
            while self.peek().isdigit():
                self.adv()
        if self.peek().isalpha() or self.peek() == "_":
            self.err("invalid number literal", "E0110", line, col)
        text = self.src[start:self.i].replace("_", "")
        if is_float:
            self.add("FLOAT", float(text), line, col, start)
        else:
            self.add("INT", int(text), line, col, start)

    def string(self, raw, line, col, start):
        triple = self.src.startswith('"""', self.i)
        q = '"""' if triple else '"'
        self.adv(len(q))
        parts, buf = [], []
        while True:
            if self.i >= len(self.src):
                self.err("unterminated string", "E0107", line, col)
            if self.src.startswith(q, self.i):
                self.adv(len(q))
                break
            c = self.peek()
            if c == "\n" and not triple:
                self.err('unterminated string (use """ for multi-line strings)', "E0107", line, col)
            if c == "\\" and not raw:
                n = self.peek(1)
                if n not in ESCAPES:
                    self.err(f"unknown escape '\\{n}'", "E0108")
                buf.append(ESCAPES[n])
                self.adv(2)
                continue
            if c == "{" and not raw:
                if buf:
                    parts.append("".join(buf))
                    buf = []
                self.adv()
                eline, ecol, s = self.line, self.col, self.i
                depth = 1
                while True:
                    if self.i >= len(self.src):
                        self.err("unterminated '{' inside string", "E0109", eline, ecol)
                    ch = self.peek()
                    if ch == '"':  # a string inside the interpolation
                        self.adv()
                        while self.i < len(self.src) and self.peek() != '"':
                            if self.peek() == "\\":
                                self.adv()
                            self.adv()
                        self.adv()
                        continue
                    if ch == "{":
                        depth += 1
                    elif ch == "}":
                        depth -= 1
                        if depth == 0:
                            break
                    self.adv()
                expr_src = self.src[s:self.i]
                self.adv()
                if not expr_src.strip():
                    self.err("empty {} in string; write \\{ for a literal brace", "E0109", eline, ecol)
                parts.append((expr_src, eline, ecol))
                continue
            buf.append(c)
            self.adv()
        if buf or not parts:
            parts.append("".join(buf))
        self.add("STR", parts, line, col, start)
