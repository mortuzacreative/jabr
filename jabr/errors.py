"""Error type shared by every stage of Jabr (lexer, parser, checker, runtime)."""

# Error code ranges:
#   E01xx lexer      E02xx parser     E03xx contracts   E04xx types
#   E05xx effects    E06xx names      E07xx runtime


class JabrError(Exception):
    def __init__(self, msg, line=0, col=0, code="E0000", fix=None, extra=None):
        super().__init__(msg)
        self.msg = msg
        self.line = line
        self.col = col
        self.code = code
        self.fix = fix
        self.extra = extra or {}
        self.file = None
        self.trace = []

    def to_dict(self):
        d = {
            "file": self.file,
            "line": self.line,
            "col": self.col,
            "code": self.code,
            "msg": self.msg,
        }
        if self.fix:
            d["fix"] = self.fix
        d.update(self.extra)
        if self.trace:
            d["trace"] = self.trace
        return d

    def format(self, src=None):
        loc = f"{self.file or '<input>'}:{self.line}:{self.col}"
        out = [f"{loc}: error[{self.code}]: {self.msg}"]
        if src and self.line > 0:
            lines = src.split("\n")
            if self.line <= len(lines):
                num = str(self.line)
                out.append(f"  {num} | {lines[self.line - 1]}")
                out.append(f"  {' ' * len(num)} | {' ' * (max(self.col, 1) - 1)}^")
        for key, value in self.extra.items():
            if isinstance(value, dict):
                value = ", ".join(f"{k} = {v}" for k, v in value.items())
            out.append(f"  {key}: {value}")
        if self.fix:
            out.append(f"  fix: {self.fix}")
        for t in self.trace:
            out.append(f"  in {t}")
        return "\n".join(out)

    def __str__(self):
        return self.format()
