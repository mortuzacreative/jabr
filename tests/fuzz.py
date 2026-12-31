"""Random programs, run three ways: the interpreter, native code and WebAssembly must agree on
the output, the error (word for word) and the exit code.

  python tests/fuzz.py [--n 1000] [--seed 1] [--gc-stress] [--jobs 8] [--keep DIR]
  python tests/fuzz.py --one 12345        # show one program, and what each toolchain makes of it

Programs are always well typed: they're made as trees from typed parts (see Gen). A program that
gives different results is made smaller, part by part, for as long as it still does, and printed.
Programs a backend says it doesn't support (E0801) are compared between the others.

Only one difference is allowed: an int where a float is expected prints as `2` in the
interpreter and `2.0` elsewhere, so whole floats are compared without their `.0`.
"""
import argparse
import contextlib
import ctypes
import faulthandler
import io
import os
import random
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from concurrent.futures.process import BrokenProcessPool

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)
JABR = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
RUNNER = os.path.join(ROOT, "jabrc", "wasm", "run.mjs")


# ---------- program trees ----------

class Node:
    """An expression: text and parts, of a type. `simple` is a small value of the same type."""
    __slots__ = ("ty", "parts", "simple")

    def __init__(self, ty, parts, simple=None):
        self.ty, self.parts, self.simple = ty, parts, simple

    def text(self):
        return "".join(p if isinstance(p, str) else p.text() for p in self.parts)

    def nodes(self):
        yield self
        for p in self.parts:
            if isinstance(p, Node):
                yield from p.nodes()


class Stmt:
    """A line (text and expressions), and the blocks under it: [(line after it, statements)]."""

    def __init__(self, parts, blocks=()):
        self.parts, self.blocks = list(parts), [list(b) for b in blocks]

    def lines(self, ind=0):
        pad = "  " * ind
        text = "".join(p if isinstance(p, str) else p.text() for p in self.parts)
        out = [pad + text] if text else []
        for head, body in self.blocks:
            if head:
                out.append(pad + "".join(p if isinstance(p, str) else p.text() for p in head))
            for s in body:
                out += s.lines(ind + 1)
        return out


def program_text(stmts):
    return "\n".join(l for s in stmts for l in s.lines()) + "\n"


# ---------- types ----------
# "int" "float" "bool" "str"  ("list", t)  ("map", k, v)  ("tuple", ts)  ("opt", t)  ("rec", name)
# ("sum", name)  ("fn", ts, t)

def type_text(t):
    if isinstance(t, str):
        return t
    k = t[0]
    if k == "list":
        return f"[{type_text(t[1])}]"
    if k == "map":
        return f"{{{type_text(t[1])}: {type_text(t[2])}}}"
    if k == "tuple":
        return "(" + ", ".join(map(type_text, t[1])) + ")"
    if k == "opt":
        return type_text(t[1]) + "?"
    if k == "fn":
        ps = ", ".join(map(type_text, t[1]))
        return f"({ps}) -> {type_text(t[2])}" if len(t[1]) != 1 or isinstance(t[1][0], tuple) and t[1][0][0] == "tuple" else f"{ps} -> {type_text(t[2])}"
    return t[1]


NAMES = ["a", "b", "c", "x", "y", "z", "item", "total", "word", "left", "right", "best"]
WORDS = ["", "a", "ab", "Hello", "one two", "x,y,z", "héllo wörld", "  pad ", "42", "-7", "line\\nbreak", "q\\\"uote", "tab\\there", "ZZ top", "😀 ok"]


# Generic functions that programs can use: parameters, result, body. ("letter", x) is a type letter.
A, B, C, N = (("letter", x) for x in "abcn")
GENERIC = {
    "first_or": ([("xs", ("list", A)), ("d", A)], A, """
  match first(xs)
    none -> d
    x -> x"""),
    "pick_one": ([("yes", "bool"), ("x", A), ("y", A)], A, " = if yes then x else y"),
    "apply_to": ([("x", A), ("f", ("fn", (A,), B))], B, " = f(x)"),
    "fold_all": ([("xs", ("list", A)), ("start", B), ("f", ("fn", (B, A), B))], B, """
  var acc = start
  for x in xs
    acc = f(acc, x)
  acc"""),
    "map_two": ([("xs", ("list", A)), ("f", ("fn", (A,), B)), ("g", ("fn", (B,), C))], ("list", C), " = xs | map f | map g"),
    "turn": ([("p", ("tuple", (A, B)))], ("tuple", (B, A)), " = (p.1, p.0)"),
    "twice": ([("x", A)], ("list", A), " = [x, x]"),
    "nest": ([("x", A)], ("list", ("list", A)), " = twice(twice(x))"),
    "keep": ([("x", A)], A, """
  let y: a = x
  let all = [y]
  let back = i -> all[i]
  back(0)"""),
    "look": ([("m", ("map", A, B)), ("k", A), ("d", B)], B, " = unwrap_or(get(m, k), d)"),
    "group": ([("xs", ("list", A)), ("key", ("fn", (A,), B))], ("map", B, ("list", A)), """
  var m = {}
  for x in xs
    let k = key(x)
    m[k] = unwrap_or(get(m, k), []) + [x]
  m"""),
    "split_by": ([("xs", ("list", A)), ("f", ("fn", (A,), "bool"))], ("tuple", (("list", A), ("list", A))), """
  var yes = []
  var no: [a] = []
  for x in xs
    if f(x) then
      yes = yes + [x]
    else
      no += [x]
  (yes, no)"""),
    "last_good": ([("xs", ("list", A)), ("f", ("fn", (A,), "bool"))], ("opt", A), """
  match xs
    [] -> none
    [x, ..rest] ->
      let r = last_good(rest, f)
      if r != none then r else if f(x) then x else none"""),
    "total_of": ([("xs", ("list", A)), ("f", ("fn", (A,), N))], N, """
  var t: n = 0
  for x in xs
    t = t * 1 + f(x) % 1000
  t"""),
    "limit": ([("x", N), ("lo", N), ("hi", N)], N, """
  let top = if lo < hi then hi else lo
  if x < lo then lo else if x > top then top else x"""),
}


def match_type(pattern, t, known):
    """Can the letters in `pattern` make it `t`? Fills `known`."""
    if isinstance(pattern, tuple) and pattern[0] == "letter":
        if pattern[1] == "n" and t not in ("int", "float"):
            return False
        return known.setdefault(pattern[1], t) == t
    if isinstance(pattern, str) or isinstance(t, str) or pattern[0] != t[0]:
        return pattern == t
    if pattern[0] == "tuple":
        return len(pattern[1]) == len(t[1]) and all(match_type(p, x, known) for p, x in zip(pattern[1], t[1]))
    return all(match_type(p, x, known) for p, x in zip(pattern[1:], t[1:]))


def fill_type(t, known):
    if isinstance(t, str):
        return t
    if t[0] == "letter":
        return known[t[1]]
    if t[0] == "tuple":
        return ("tuple", tuple(fill_type(x, known) for x in t[1]))
    if t[0] == "fn":
        return ("fn", tuple(fill_type(x, known) for x in t[1]), fill_type(t[2], known))
    return (t[0], *(fill_type(x, known) for x in t[1:]))


def generic_fn(name):
    params, ret, body = GENERIC[name]
    return f"fn {name}(" + ", ".join(f"{n}: {type_text(t)}" for n, t in params) + f") -> {type_text(ret)}{body}"


class Var:
    def __init__(self, name, ty, mutable=False, top=False):
        self.name, self.ty, self.mutable, self.top = name, ty, mutable, top


class Fn:
    def __init__(self, name, params, ret, io, fuel=False, optional=0):
        self.name, self.params, self.ret, self.io, self.fuel = name, params, ret, io, fuel
        self.optional = optional  # how many parameters, from the last, have a default value


class Gen:
    def __init__(self, seed):
        self.r = random.Random(seed)
        self.records, self.sums, self.fns = {}, {}, []
        self.scopes = [[]]
        self.n = 0
        self.lambda_depth = 0
        self.ret = None  # return type of the function being written
        self.can_io = True
        # ints among floats print differently in the interpreter: only in some programs, and then
        # without turning floats into text
        self.mix = self.r.random() < 0.15
        self.hazard = self.r.choice([0, 0, 0.01, 0.05])
        self.generic = self.r.random() < 0.6  # use generic functions

    # ----- small helpers -----

    def pick(self, xs):
        return self.r.choice(xs)

    def chance(self, p):
        return self.r.random() < p

    def fresh(self, block_names=()):
        # now and then the name of a variable further out, to test hiding
        outer = [v.name for s in self.scopes[1:-1] for v in s if not v.top]
        if outer and self.chance(0.12):
            n = self.pick(outer)
            if n not in [v.name for v in self.scopes[-1]] and n not in block_names:
                return n
        self.n += 1
        return f"{self.pick(NAMES)}{self.n}"

    def vars(self, pred):
        seen, out = set(), []
        for s in reversed(self.scopes):
            for v in reversed(s):
                if v.name not in seen:
                    seen.add(v.name)
                    if pred(v):
                        out.append(v)
        return out

    def type(self, depth=2, key=False):
        r = self.r.random()
        if key:
            return self.pick(["int", "str", "str", "bool", ("tuple", ("int", "str"))])
        if depth == 0 or r < 0.55:
            return self.pick(["int", "int", "int", "str", "str", "bool", "float"])
        if r < 0.75:
            return ("list", self.type(depth - 1))
        if r < 0.81:
            return ("map", self.type(0, key=True), self.type(depth - 1))
        if r < 0.88:
            return ("tuple", tuple(self.type(depth - 1) for _ in range(self.pick([2, 2, 3]))))
        if r < 0.92:
            t = self.type(depth - 1)
            return t if isinstance(t, tuple) and t[0] == "opt" else ("opt", t)
        if r < 0.96 and self.records:
            return ("rec", self.pick(sorted(self.records)))
        if self.sums:
            return ("sum", self.pick(sorted(self.sums)))
        return "int"

    def sortable(self, t):
        return t in ("int", "str") or (t == "float" and not self.mix)

    def comparable(self, t):
        """Can == compare it (no functions inside)?"""
        if isinstance(t, str):
            return True
        if t[0] == "fn":
            return False
        if t[0] == "tuple":
            return all(map(self.comparable, t[1]))
        return t[0] in ("rec", "sum") or all(map(self.comparable, t[1:]))

    def has_float(self, t):
        if isinstance(t, str):
            return t == "float"
        if t[0] == "rec":
            return any(self.has_float(ft) for _, ft in self.records[t[1]])
        if t[0] == "sum":
            return any(self.has_float(ft) for _, fs in self.sums[t[1]] for ft in fs)
        if t[0] == "tuple":
            return any(map(self.has_float, t[1]))
        return any(map(self.has_float, t[1:])) if t[0] != "fn" else False

    # ----- expressions -----

    def simple(self, t):
        """The smallest value of a type, as text."""
        if isinstance(t, str):
            return {"int": "0", "float": "0.5", "bool": "true", "str": '"a"'}[t]
        k = t[0]
        if k == "list":
            return "[" + self.simple(t[1]) + "]"
        if k == "map":
            return "{" + self.simple(t[1]) + ": " + self.simple(t[2]) + "}"
        if k == "tuple":
            return "(" + ", ".join(map(self.simple, t[1])) + ")"
        if k == "opt":
            return "get([" + self.simple(t[1]) + "], 0)"
        if k == "rec":
            return t[1] + "(" + ", ".join(self.simple(ft) for _, ft in self.records[t[1]]) + ")"
        if k == "sum":
            v, fs = self.sums[t[1]][0]
            return v + ("(" + ", ".join(map(self.simple, fs)) + ")" if fs else "")
        ps = [f"p{i}" for i in range(len(t[1]))]
        return "(" + (ps[0] if len(ps) == 1 else "(" + ", ".join(ps) + ")") + " -> " + self.simple(t[2]) + ")"

    def node(self, t, *parts):
        return Node(t, list(parts), self.simple(t))

    def leaf(self, t):
        vs = self.vars(lambda v: v.ty == t)
        if vs and self.chance(0.75):
            return self.node(t, self.pick(vs).name)
        if t == "int":
            return self.node(t, str(self.pick([0, 1, 2, 3, 5, 7, 10, 42, 100, 999]))) if self.chance(0.97) else self.node(t, self.pick(["9223372036854775807", "4611686018427387904", "(0 - 9223372036854775807)"]))
        if t == "float":
            if self.mix and self.chance(0.3):
                return self.node(t, str(self.r.randrange(9)))
            return self.node(t, self.pick(["0.5", "1.5", "2.25", "0.1", "3.0", "100.0", "1e-3", "0.0"]))
        if t == "bool":
            return self.node(t, self.pick(["true", "false"]))
        if t == "str":
            return self.node(t, '"' + self.pick(WORDS) + '"')
        k = t[0]
        if k == "list":
            return self.node(t, "[]") if self.chance(0.04) else self.node(t, "[", self.leaf(t[1]), "]")
        return self.build(t, 0)

    def arg(self, t, depth):
        """A value where its type is expected: an optional can be a plain value or none."""
        if isinstance(t, tuple) and t[0] == "opt" and self.chance(0.4):
            return self.node(t, "none") if self.chance(0.3) else self.node(t, self.expr(t[1], depth))
        return self.expr(t, depth)

    def many(self, t, depth, n):
        parts = []
        for i in range(n):
            if i:
                parts.append(", ")
            parts.append(self.expr(t, depth))
        return parts

    def seq(self, ts, depth, expected=False):
        parts = []
        for i, t in enumerate(ts):
            if i:
                parts.append(", ")
            parts.append((self.arg if expected else self.expr)(t, depth))
        return parts

    def build(self, t, depth):
        """A value of a compound type from its parts."""
        k = t[0]
        if k == "list":
            return self.node(t, "[", *self.many(t[1], depth, self.pick([0, 1, 1, 1, 2, 2, 2, 3, 3]) if self.chance(0.4) else self.r.randrange(1, 4)), "]")
        if k == "map":
            parts = []
            for i in range(self.r.randrange(1, 4)):
                parts += [", "] if i else []
                parts += [self.expr(t[1], min(depth, 1)), ": ", self.expr(t[2], depth)]
            return self.node(t, "{", *parts, "}")
        if k == "tuple":
            return self.node(t, "(", *self.seq(t[1], depth), ")")
        if k == "opt":
            # (a plain value or `none` is an optional only where one is expected: see arg)
            return self.node(t, "get([", self.expr(t[1], depth), "], ", self.pick(["0", "0", "9"]), ")")
        if k == "rec":
            fs = self.records[t[1]]
            if self.chance(0.4):
                order = fs[:]
                self.r.shuffle(order)
                parts = []
                for i, (n, ft) in enumerate(order):
                    parts += ([", "] if i else []) + [n + ": ", self.expr(ft, depth)]
                return self.node(t, t[1] + "(", *parts, ")")
            return self.node(t, t[1] + "(", *self.seq([ft for _, ft in fs], depth, True), ")")
        if k == "sum":
            v, fs = self.pick(self.sums[t[1]])
            return self.node(t, v + "(", *self.seq(fs, depth, True), ")") if fs else self.node(t, v)
        return self.lam(t[1], t[2], depth)

    def lam(self, ps, ret, depth, inline=False):
        """A lambda; `inline` when it's an argument of a pipeline step."""
        names = []
        self.scopes.append([])
        for p in ps:
            n = self.fresh()
            names.append(n)
            self.scopes[-1].append(Var(n, p))
        self.lambda_depth += not inline
        body = self.expr(ret, depth)
        self.lambda_depth -= not inline
        self.scopes.pop()
        head = names[0] if len(names) == 1 else "(" + ", ".join(names) + ")"
        return Node(("fn", tuple(ps), ret), ["(" + head + " -> ", body, ")"], None)

    def expr(self, t, depth):
        if depth <= 0 or self.chance(0.12):
            return self.leaf(t)
        d = depth - 1
        name = t if isinstance(t, str) else t[0]
        # a function has to be written where its type is known: not inside other expressions
        opts = ([] if name == "fn" else self.common(t, d)) + getattr(self, "x_" + name)(t, d)
        for _ in range(8):
            e = self.pick(opts)()
            if e is not None:
                return e
        return self.leaf(t)

    def common(self, t, d):
        def if_():
            return self.node(t, "(if ", self.expr("bool", d), " then ", self.expr(t, d), " else ", self.expr(t, d), ")")

        def call():
            fs = [f for f in self.fns if f.ret == t and (self.can_io or not f.io) and (not self.lambda_depth or not f.io)]
            if not fs:
                return None
            f = self.pick(fs)
            args = [("int", None)] if f.fuel else []
            parts = []
            for i, (n, p) in enumerate(f.params):
                a = Node("int", [str(self.r.randrange(0, 6))], "0") if f.fuel and i == 0 else self.arg(p, d)
                parts += ([", "] if i else []) + [a]
            if f.optional and self.chance(0.6):  # leave some arguments out
                if self.chance(0.3):
                    named = [(n, parts[2 * i]) for i, (n, _) in enumerate(f.params)
                             if i < len(f.params) - f.optional or self.chance(0.5)]
                    return self.node(t, f.name + "(", *[x for i, (n, a) in enumerate(named) for x in ([", "] if i else []) + [n + ": ", a]], ")")
                left = len(f.params) - self.r.randrange(1, f.optional + 1)
                parts = parts[:max(2 * left - 1, 0)]
                if left == 1 and self.chance(0.3):
                    return self.node(t, "(", parts[0], self.pick([")." + f.name, " | " + f.name + ")"]))
                return self.node(t, f.name + "(", *parts, ")")
            if self.chance(0.15) and len(f.params) > 1 and not f.fuel:
                # named arguments
                named = [(n, parts[2 * i]) for i, (n, _) in enumerate(f.params)]
                self.r.shuffle(named)
                parts = [x for i, (n, a) in enumerate(named) for x in ([", "] if i else []) + [n + ": ", a]]
            elif self.chance(0.2) and f.params and not f.fuel:
                return self.node(t, "(", parts[0], ")." + f.name + "(", *parts[2:], ")") if len(f.params) > 1 else self.node(t, "(", parts[0], ")." + f.name)
            return self.node(t, f.name + "(", *parts, ")")

        def callv():
            vs = self.vars(lambda v: isinstance(v.ty, tuple) and v.ty[0] == "fn" and v.ty[2] == t)
            if not vs:
                return None
            v = self.pick(vs)
            return self.node(t, v.name + "(", *self.seq(v.ty[1], d), ")")

        def field():
            rs = [(n, f) for n, fs in self.records.items() for f, ft in fs if ft == t]
            if not rs:
                return None
            n, f = self.pick(rs)
            return self.node(t, "(", self.expr(("rec", n), d), ")." + f)

        def item():
            return self.node(t, "unwrap_or(", self.expr(("opt", t), d), ", ", self.expr(t, d), ")") if not (isinstance(t, tuple) and t[0] == "opt") else None

        def tup():
            other = self.type(1)
            i = self.r.randrange(2)
            ts = (t, other) if i == 0 else (other, t)
            return self.node(t, "(", self.expr(("tuple", ts), d), f").{i}")

        def last():
            # an index that's always inside, or (rarely) one that may not be
            xs = self.vars(lambda v: v.ty == ("list", t))
            if xs and self.chance(self.hazard * 4):
                return self.node(t, self.pick(xs).name + "[", self.expr("int", 0), "]")
            return self.node(t, "([", self.expr(t, d), ", ", self.expr(t, d), "])[", self.pick(["0", "1", "-1", "-2"]), "]")

        def reduce_():
            u = self.type(1)
            f = self.lam((t, u), t, d, inline=True)
            return self.node(t, "(", self.expr(("list", u), d), " | reduce ", Node(t, ["(", self.expr(t, d), ")"], None), " ", f, ")")

        def match_():
            return self.match(t, d)

        def generic():
            name = self.pick(sorted(GENERIC))
            params, ret, _ = GENERIC[name]
            known = {}
            if not match_type(ret, t, known):
                return None
            keys = {"look": "a", "group": "b"}.get(name)  # (letters for map keys)
            for x in "abcn":
                if x not in known:
                    known[x] = self.pick(["int", "float"]) if x == "n" else self.type(0 if x == keys else 1, key=x == keys)
            if self.mix and "float" in known.values():
                return None
            args = []
            for _, p in params:
                p = fill_type(p, known)
                args.append(self.lam(p[1], p[2], d, inline=True) if p[0] == "fn" else self.expr(p, d))
            if self.chance(0.25):
                rest = [x for a in args[1:] for x in (" ", Node(a.ty, ["(", a, ")"], None))]
                return self.node(t, "(", args[0], f" | {name}", *rest, ")")
            if self.chance(0.25):
                rest = [x for i, a in enumerate(args[1:]) for x in ([", "] if i else []) + [a]]
                return self.node(t, "(", args[0], f").{name}", *(["(", *rest, ")"] if rest else []))
            return self.node(t, name + "(", *[x for i, a in enumerate(args) for x in ([", "] if i else []) + [a]], ")")

        return [if_, call, call, callv, field, item, tup, last, reduce_, match_] + [generic] * (3 * self.generic)

    def match(self, t, d):
        """A match on something, as a block-shaped expression can't be nested: a tuple of cases."""
        return None  # (written as statements: see s_match)

    def x_int(self, t, d):
        i = lambda: self.expr("int", d)
        small = lambda: self.node(t, "(", i(), " % ", self.pick(["7", "10", "100", "1000"]), ")")

        def arith():
            op = self.pick(["+", "-", "*"])
            if self.chance(self.hazard):
                return self.node(t, "(", i(), f" {op} ", i(), ")")
            return self.node(t, "(", small(), f" {op} ", small(), ")")

        def div():
            by = i() if self.chance(self.hazard) else self.node(t, str(self.pick([1, 2, 3, 7, 10])))
            return self.node(t, self.pick(["div(", "div("]), i(), ", ", by, ")")

        def mod():
            by = i() if self.chance(self.hazard) else Node(t, [self.pick(["3", "5", "(0 - 4)", "10"])], None)
            return self.node(t, "(", i(), " % ", by, ")")

        def len_():
            u = self.pick(["str", ("list", self.type(1)), ("map", self.type(0, True), self.type(0))])
            return self.node(t, "len(", self.expr(u, d), ")")

        def sum_():
            return self.node(t, "(", self.expr(("list", "int"), d), " | map ", self.lam(("int",), "int", 0, True), " | map (k -> k % 1000) | sum)")

        def count():
            u = self.type(1)
            return self.node(t, "(", self.expr(("list", u), d), " | count ", self.lam((u,), "bool", d, True), ")")

        def minmax():
            f = self.pick(["min", "max"])
            if self.chance(0.3):
                return self.node(t, "(([", i(), "] + ", self.expr(("list", "int"), d), f") | {f})")
            return self.node(t, f + "(", i(), ", ", i(), ")")

        def neg():
            return self.node(t, "(-", small(), ")")

        def abs_():
            return self.node(t, "abs(", small(), ")")

        def rnd():
            return self.node(t, self.pick(["floor", "ceil", "round"]) + "(", self.expr("float", d), " % 1000.0)") if not self.mix else None

        def parse():
            return self.node(t, "int(str(", i(), "))")

        return [arith, arith, arith, div, mod, len_, sum_, count, minmax, neg, abs_, rnd, parse, small]

    def x_float(self, t, d):
        f = lambda: self.expr("float", d)

        def arith():
            return self.node(t, "(", f(), f" {self.pick(['+', '-', '*'])} ", f(), ")")

        def with_int():
            return self.node(t, "(", f(), f" {self.pick(['+', '-', '*'])} ", self.expr("int", 0), ")")

        def div():
            return self.node(t, "(", self.expr("int", d), " / ", self.pick(["4", "3", "7"]), ")")

        def fdiv():
            return self.node(t, "(", f(), " / (abs(", f(), ") + 1.0))")

        def fmod():
            return self.node(t, "(", f(), " % ", self.pick(["2.5", "7.0", "(-3.5)"]), ")")

        def conv():
            return self.node(t, "float(", self.expr("int", d), ")")

        def sqrt():
            return self.node(t, "sqrt(abs(", f(), "))")

        def rnd():
            return self.node(t, "round(", f(), ", ", self.pick(["0", "1", "2", "3"]), ")") if not self.mix else None

        def sum_():
            return self.node(t, "(", self.expr(("list", "float"), d), " | sum)")

        return [arith, with_int, div, fdiv, fmod, conv, sqrt, rnd, sum_, lambda: self.node(t, "(-", f(), ")")]

    def x_bool(self, t, d):
        def cmp():
            u = self.type(1)
            if not self.comparable(u):
                return None
            return self.node(t, "(", self.expr(u, d), f" {self.pick(['==', '!='])} ", self.expr(u, d), ")")

        def order():
            u = self.pick(["int", "int", "str", "float"])
            return self.node(t, "(", self.expr(u, d), f" {self.pick(['<', '>', '<=', '>='])} ", self.expr(u, d), ")")

        def logic():
            return self.node(t, "(", self.expr(t, d), f" {self.pick(['and', 'or'])} ", self.expr(t, d), ")")

        def in_():
            u = self.type(1)
            return self.node(t, "(", self.expr(u, d), " in ", self.expr(("list", u), d), ")") if self.comparable(u) else None

        def in_map():
            k = self.type(0, True)
            return self.node(t, "(", self.expr(k, d), " in ", self.expr(("map", k, self.type(0)), d), ")")

        def anyall():
            u = self.type(1)
            return self.node(t, "(", self.expr(("list", u), d), f" | {self.pick(['any', 'all'])} ", self.lam((u,), "bool", d, True), ")")

        def text():
            f = self.pick(["contains", "starts_with", "ends_with"])
            return self.node(t, f + "(", self.expr("str", d), ", ", self.expr("str", d), ")")

        def is_():
            return self.node(t, self.pick(["is_digits", "is_letters", "is_empty"]) + "(", self.expr("str", d), ")")

        def none():
            return self.node(t, "(", self.expr(("opt", self.type(1)), d), f" {self.pick(['==', '!='])} none)")

        return [cmp, cmp, order, order, logic, in_, in_map, anyall, text, is_, none, lambda: self.node(t, "(not ", self.expr(t, d), ")")]

    def x_str(self, t, d):
        s = lambda: self.expr("str", d)

        def interp():
            u = self.type(1)
            if self.mix and self.has_float(u):
                return None
            vs = self.vars(lambda v: v.ty == u) if self.comparable(u) else []
            if not vs:
                return None
            return self.node(t, '"' + self.pick(["", "<", "got "]) + "{" + self.pick(vs).name + "}" + self.pick(["", ">", " {1 + 1}"]) + '"')

        def show():
            u = self.type(1)
            return self.node(t, "str(", self.expr(u, d), ")") if self.comparable(u) and not (self.mix and self.has_float(u)) else None

        def fix():
            return self.node(t, self.pick(["upper", "lower", "trim", "reverse"]) + "(", s(), ")")

        def join():
            return self.node(t, "(", self.expr(("list", "str"), d), " | join ", self.pick(['","', '""', '" - "']), ")")

        def replace():
            return self.node(t, "replace(", s(), ", ", self.pick(['"a"', '" "', '"l"']), ", ", s(), ")")

        def cut():
            return self.node(t, "(", s(), " | chars | take ", self.pick(["1", "3", "20"]), " | join)")

        def index():
            return self.node(t, "(", s(), ' + "end")[', self.pick(["0", "-1", "-3", "2"]), "]")

        def add():
            return self.node(t, "(", s(), " + ", s(), ")")

        def type_of():
            return self.node(t, "type_of(", self.expr(self.pick(["int", "str", ("list", "int")]), d), ")")

        return [interp, interp, show, fix, join, replace, cut, index, add, type_of]

    def x_list(self, t, d):
        u = t[1]
        xs = lambda: self.expr(t, d)

        def build():
            return self.build(t, d)

        def add():
            return self.node(t, "(", xs(), " + ", xs(), ")")

        def map_():
            v = self.type(1)
            return self.node(t, "(", self.expr(("list", v), d), " | map ", self.lam((v,), u, d, True), ")")

        def map2():
            a, b = self.type(0), self.type(0)
            f = self.lam((a, b), u, d, True)
            return self.node(t, "(", self.expr(("list", ("tuple", (a, b))), d), " | map ", f, ")")

        def map_name():
            fs = [f for f in self.fns if f.ret == u and len(f.params) == 1 and not f.io and not f.fuel]
            if not fs:
                return None
            f = self.pick(fs)
            return self.node(t, "(", self.expr(("list", f.params[0][1]), d), f" | map {f.name})")

        def where():
            return self.node(t, "(", xs(), " | where ", self.lam((u,), "bool", d, True), ")")

        def cut():
            return self.node(t, "(", xs(), f" | {self.pick(['take', 'skip'])} ", self.pick(["0", "1", "2", "10"]), ")")

        def order():
            k = self.pick(["int", "str"])
            f = self.pick(["sort_by", "sort_desc_by"])
            return self.node(t, "(", xs(), f" | {f} ", self.lam((u,), k, d, True), ")")

        def sort():
            return self.node(t, "(", xs(), f" | {self.pick(['sort', 'sort_desc'])})") if self.sortable(u) else None

        def turn():
            return self.node(t, "(", xs(), " | reverse)")

        def unique():
            return self.node(t, "(", xs(), " | unique)") if self.comparable(u) else None

        def flat():
            return self.node(t, "(", self.expr(("list", t), d), " | flat)")

        def somes():
            if isinstance(u, tuple) and u[0] == "opt":
                return None
            return self.node(t, "(", self.expr(("list", ("opt", u)), d), " | somes)")

        def values():
            return self.node(t, "values(", self.expr(("map", self.type(0, True), u), d), ")")

        out = [build, build, add, map_, map_, map2, map_name, where, cut, order, sort, turn, unique, flat, somes, values]
        if u == "int":
            out += [lambda: self.node(t, "range(", self.pick(["0", "3", "5", "2, 6", "5, 0, -2", "0, 10, 3"]), ")")] * 2
        if u == "str":
            out += [lambda: self.node(t, self.pick(["chars", "split", "lines"]) + "(", self.expr("str", d), ")"), lambda: self.node(t, "split(", self.expr("str", d), ', ",")')]
        if u in ("int", "str", "bool", ("tuple", ("int", "str"))):
            out.append(lambda: self.node(t, "keys(", self.expr(("map", u, self.type(0)), d), ")"))
        if isinstance(u, tuple) and u[0] == "tuple" and len(u[1]) == 2:
            a, b = u[1]
            out.append(lambda: self.node(t, "(", self.expr(("list", a), d), " | zip ", Node(("list", b), ["(", self.expr(("list", b), d), ")"], None), ")"))
            if a in ("int", "str", "bool"):
                out.append(lambda: self.node(t, "items(", self.expr(("map", a, b), d), ")"))
            if a == "int":
                out.append(lambda: self.node(t, "(", self.expr(("list", b), d), " | enumerate)"))
        return out

    def x_map(self, t, d):
        _, k, v = t
        out = [lambda: self.build(t, d)] * 2
        out.append(lambda: self.node(t, "put(", self.expr(t, d), ", ", self.expr(k, 0), ", ", self.expr(v, d), ")"))
        out.append(lambda: self.node(t, "remove(", self.expr(t, d), ", ", self.expr(k, 0), ")"))
        out.append(lambda: self.node(t, "to_map(", self.expr(("list", ("tuple", (k, v))), d), ")"))
        if v == "int":
            out.append(lambda: self.node(t, "(", self.expr(("list", k), d), " | count_by)"))

            def by():
                u = self.type(1)
                return self.node(t, "(", self.expr(("list", u), d), " | count_by ", self.lam((u,), k, d, True), ")")
            out.append(by)
        if isinstance(v, tuple) and v[0] == "list":
            out += [lambda: self.node(t, "(", self.expr(v, d), " | group_by ", self.lam((v[1],), k, d, True), ")")] * 2
        return out

    def x_tuple(self, t, d):
        return [lambda: self.build(t, d)]

    def x_rec(self, t, d):
        def with_():
            f, ft = self.pick(self.records[t[1]])
            return self.node(t, "(", self.expr(t, d), f" with {f}: ", self.expr(ft, d), ")")
        return [lambda: self.build(t, d), with_]

    def x_sum(self, t, d):
        return [lambda: self.build(t, d)]

    def x_opt(self, t, d):
        u = t[1]

        def get():
            return self.node(t, "get(", self.expr(("list", u), d), ", ", self.pick(["0", "1", "-1", "9", "-9"]), ")")

        def ends():
            return self.node(t, "(", self.expr(("list", u), d), f" | {self.pick(['first', 'last'])})")

        def find():
            return self.node(t, "(", self.expr(("list", u), d), " | find ", self.lam((u,), "bool", d, True), ")")

        def get_map():
            k = self.type(0, True)
            return self.node(t, "get(", self.expr(("map", k, u), d), ", ", self.expr(k, 0), ")")

        return [get, ends, find, get_map]

    def x_fn(self, t, d):
        def named():
            fs = [f for f in self.fns if tuple(p for _, p in f.params) == t[1] and f.ret == t[2] and not f.io and not f.fuel]
            return self.node(t, self.pick(fs).name) if fs else None
        return [lambda: self.build(t, d), named]

    # ----- statements -----

    def block(self, n, depth):
        self.scopes.append([])
        out = [s for _ in range(n) for s in [self.stmt(depth)] if s]
        self.scopes.pop()
        return out or [Stmt(["let _ = 0"])]

    def declare(self, t, mutable):
        n = self.fresh()
        v = Var(n, t, mutable, top=len(self.scopes) == 1)
        return n, v

    def stmt(self, depth):
        kinds = ["let"] * 5 + ["var"] * 3 + ["assign"] * 5 + ["call"] * 4 + ["print"] * (3 if self.can_io else 0)
        if depth > 0:
            kinds += ["if"] * 2 + ["for"] * 3 + ["while", "match", "match", "destructure"]
            kinds += [] if self.in_block_lambda else ["return"]
            kinds += ["jump"] * 4 if self.in_loop else []
            kinds += ["none"] if self.can_io else []
        for _ in range(6):
            s = getattr(self, "s_" + self.pick(kinds))(depth)
            if s:
                return s
        return self.s_let(depth)

    def s_let(self, depth, mutable=False):
        t = self.type()
        if not mutable and not self.in_block_lambda and self.chance(0.15):
            t = ("fn", tuple(self.type(0) for _ in range(self.pick([1, 1, 2]))), self.type(1))
            if self.chance(0.5):
                return self.block_lambda(t)
        e = self.expr(t, 3)
        n, v = self.declare(t, mutable)
        # what `[]` or `none` holds has to be written
        ann = f": {type_text(t)}" if self.chance(0.3) or t[0] == "fn" or needs_type(t, e.text()) else ""
        self.scopes[-1].append(v)
        return Stmt([f"{'var' if mutable else 'let'} {n}{ann} = ", e])

    def block_lambda(self, t):
        """`let f: ... = x ->` and statements that mostly change variables around it."""
        n = self.fresh()
        names, can_io = [], self.can_io
        self.can_io, self.in_block_lambda = False, True
        in_loop, self.in_loop = self.in_loop, False
        self.lambda_depth += 1
        self.scopes.append([])
        for p in t[1]:
            names.append(self.fresh())
            self.scopes[-1].append(Var(names[-1], p))
        self.scopes.append([])
        body = [s for _ in range(self.pick([1, 1, 2, 3]))
                for s in [self.s_assign(1) if self.chance(0.7) else self.stmt(1)] if s]
        body.append(Stmt([self.expr(t[2], 2)]))
        self.scopes.pop()
        self.scopes.pop()
        self.lambda_depth -= 1
        self.can_io, self.in_block_lambda, self.in_loop = can_io, False, in_loop
        self.scopes[-1].append(Var(n, t, False, top=len(self.scopes) == 1))
        head = names[0] if len(names) == 1 else "(" + ", ".join(names) + ")"
        return Stmt([f"let {n}: {type_text(t)} = {head} ->"], [("", body)])

    in_block_lambda = False
    in_loop = False

    def s_none(self, depth):
        """Values that are always none, and items of lists that are always empty."""
        xs, e = self.fresh(), self.expr(self.type(1), 1)
        c = self.expr("bool", 1)
        kind = self.r.randrange(10)
        if kind == 0:
            i = self.fresh()
            return Stmt([f"for {i} in [none, none]"], [("", [Stmt([f"print({i}, {i} == none, ", e, ")"])])])
        if kind == 1:
            return Stmt([f"let {xs} = (none, ", e, ", [none])"], [])
        if kind == 2:
            return Stmt(["print([", e, "] | map (", xs, " -> none))"])
        if kind == 3:
            return Stmt(["print(if ", c, " then none else none, {", self.expr("int", 1), ": none})"])
        if kind == 4:
            return Stmt([f"match get([], ", self.expr("int", 1), ")"],
                        [("", [Stmt(["none -> print(", e, ")"]), Stmt([f"{xs} -> print({xs} + 1)"])])])
        if kind == 5:
            return Stmt(["print([[]] | map (", xs, f" -> get({xs}, 0)), none in [none], [none] == [none])"])
        if kind == 6:
            return Stmt([f"for {xs} in [[]]"], [("", [Stmt(["if ", c], [("", [Stmt([f"print({xs}, len({xs}))"])])])])])
        if kind >= 8:  # a map whose values hold `[]`, and one more value
            item = self.type(1)
            old, new, wrap = self.pick([("[]", ("list", item), "{}"), ("(1, [])", ("list", item), "(2, {})"),
                                        ("[[]]", ("list", item), "[{}]"), ("{}", ("map", "int", item), "{}")])
            start = f'{{"a": {old}}}'
            before, after = wrap.split("{}")
            v = self.expr(new, 1)
            if kind == 8:
                return Stmt([f"print(put({start}, \"b\", {before}", v, f"{after}))"])
            return Stmt([f"print([1, 2] | reduce {start} (({xs}, n{xs}) -> put({xs}, str(n{xs}), {before}", v, f"{after})))"])
        if not self.chance(self.hazard):
            return None
        use = self.pick(["{}[0]", "{}[0] + 1", "len({}[0])", "-{}[0]", "({}[0], 1)", "[{}[0]]", "{}[0] == 1", "str({}[0])", "{}[0] | map (q -> q)"])
        return Stmt([f"for {xs} in [[]]"], [("", [Stmt(["print(" + use.format(xs) + ")"])])])

    def s_call(self, depth):
        """Call a function held in a variable: it may change others."""
        fs = self.vars(lambda v: isinstance(v.ty, tuple) and v.ty[0] == "fn")
        if not fs:
            return None
        f = self.pick(fs)
        parts = [f.name, "("]
        for i, t in enumerate(f.ty[1]):
            parts += [", "] * (i > 0) + [self.expr(t, 1)]
        ret, call = f.ty[2], Node(f.ty[2], parts + [")"])
        same = [v for v in self.vars(lambda v: v.mutable) if v.ty == ret]
        if same and self.chance(0.4):
            v = self.pick(same)
            if ret in ("int", "str") and self.chance(0.6):
                # what's read before the call, and what after it
                e = [v.name, " + ", call] if self.chance(0.5) else [call, " + ", v.name]
                if ret == "str":
                    return Stmt([f"{v.name} = "] + e)
                return Stmt([f"{v.name} = (", *e, ") % 1000"])
            return Stmt([f"{v.name} = ", call])
        plain = self.vars(lambda v: v.ty[0] != "fn")
        if self.can_io and plain and self.chance(0.5):
            v = self.pick(plain)
            return Stmt([f"print({v.name}, ", call, f", {v.name})"])
        return Stmt(["let _ = ", call])

    def s_var(self, depth):
        return self.s_let(depth, mutable=True)

    def s_destructure(self, depth):
        ts = (self.type(1), self.type(1))
        e = self.expr(("tuple", ts), 2)
        if needs_type(("tuple", ts), e.text()):
            return None
        a, va = self.declare(ts[0], False)
        self.scopes[-1].append(va)
        b, vb = self.declare(ts[1], False)
        if b == a:
            self.scopes[-1].pop()
            return None
        self.scopes[-1].append(vb)
        return Stmt([f"let ({a}, {b}) = ", e])

    def s_assign(self, depth):
        vs = self.vars(lambda v: v.mutable)
        if not vs:
            return None
        v = self.pick(vs)
        t = v.ty
        if t in ("int", "str", "float") and self.chance(0.4):
            e = self.expr(t, 1)
            return Stmt([f"{v.name} += ", Node("int", ["(", e, " % 100)"], "1") if t == "int" else e])
        if isinstance(t, tuple):
            if t[0] == "list" and self.chance(0.6):
                r = self.r.random()
                if r < 0.4:
                    return Stmt([f"{v.name} = {v.name} + [", self.expr(t[1], 2), "]"])
                if r < 0.5:
                    return Stmt([f"{v.name} += [", self.expr(t[1], 2), "]"])
                i = self.pick(["0", "-1"])
                body = Stmt([f"{v.name}[{i}]" + (" += " if t[1] in ("int", "str") and self.chance(0.4) else " = "), self.expr(t[1], 2)])
                return body if self.chance(self.hazard) else Stmt([f"if len({v.name}) > 0"], [("", [body])])
            if t[0] == "map" and self.chance(0.7):
                if t[2] in ("int", "str") and self.chance(0.4):
                    k = self.expr(t[1], 0).text()
                    return Stmt([f"if {k} in {v.name}"], [("", [Stmt([f"{v.name}[{k}] += ", self.expr(t[2], 1)])])])
                return Stmt([f"{v.name}[", self.expr(t[1], 1), "] = ", self.expr(t[2], 2)])
            if t[0] == "rec" and self.chance(0.6):
                f, ft = self.pick(self.records[t[1]])
                return Stmt([f"{v.name}.{f} = ", self.expr(ft, 2)])
        return Stmt([f"{v.name} = ", self.expr(t, 2)])

    def s_print(self, depth):
        parts = []
        for i in range(self.pick([1, 1, 2, 3])):
            t = self.type()
            parts += ([", "] if i else []) + [self.expr(t, 2)]
        return Stmt(["print(", *parts, ")"])

    def s_if(self, depth):
        c = self.expr("bool", 2)
        blocks = [("", self.block(self.r.randrange(1, 3), depth - 1))]
        if self.chance(0.3):
            blocks.append((["else if ", self.expr("bool", 2)], self.block(1, depth - 1)))
        if self.chance(0.5):
            blocks.append((["else"], self.block(self.r.randrange(1, 3), depth - 1)))
        return Stmt(["if ", c], blocks)

    def s_for(self, depth):
        t = self.type(1)
        r = self.r.random()
        n = self.fresh()
        if r < 0.3:
            head, vs = [f"for {n} in range(", self.pick(["3", "5", "1, 4", "6, 0, -2"]), ")"], [Var(n, "int")]
        elif r < 0.6:
            e = self.expr(("list", t), 2)
            if needs_type(("list", t), e.text()):
                return None
            head, vs = [f"for {n} in ", e], [Var(n, t)]
        elif r < 0.7:
            head, vs = [f"for {n} in ", self.expr("str", 2)], [Var(n, "str")]
        else:
            m = self.fresh()
            if m == n:
                return None
            k = self.type(0, True)
            e = self.expr(self.pick([("map", k, t), ("list", ("tuple", (k, t)))]), 2)
            if needs_type(("list", ("tuple", (k, t))), e.text()):
                return None
            head, vs = [f"for ({n}, {m}) in ", e], [Var(n, k), Var(m, t)]
        self.scopes.append(vs)
        body = self.loop_body(self.r.randrange(1, 4), depth)
        self.scopes.pop()
        return Stmt(head, [("", body)])

    def loop_body(self, n, depth):
        saved, self.in_loop = self.in_loop, True
        body = self.block(n, depth - 1)
        if self.chance(0.3):
            self.scopes.append([])
            body.insert(self.r.randrange(len(body) + 1), self.s_jump(depth))
            self.scopes.pop()
        self.in_loop = saved
        return body

    def s_jump(self, depth):
        """`break` or `continue`, in the ways one can be written."""
        word = self.pick(["break", "continue"])
        r = self.r.random()
        if r < 0.4:
            return Stmt(["if ", self.expr("bool", 1), f" then {word}"])
        if r < 0.7:
            return Stmt(["if ", self.expr("bool", 1)], [("", [self.s_assign(1) or self.s_let(1), Stmt([word])])])
        if r < 0.75:
            return Stmt([word])
        t = self.type(1)
        e = self.expr(t, 1)
        n, v = self.declare(t, False)
        s = Stmt([f"let {n}: {type_text(t)} = if ", self.expr("bool", 1), " then ", e, f" else {word}"])
        self.scopes[-1].append(v)
        return s

    def s_while(self, depth):
        n = f"i{self.n}"
        self.n += 1
        body = self.loop_body(self.r.randrange(1, 3), depth)
        up = Stmt([f"{n} += 1"])
        first = any("continue" in l for s in body for l in s.lines())
        loop = Stmt([f"while {n} < {self.r.randrange(1, 5)}"], [("", [up] + body if first else body + [up])])
        return Stmt(["if true"], [("", [Stmt([f"var {n} = 0"]), loop])])

    def pattern(self, t, depth):
        """A pattern for type t, the variables it binds, and whether it always matches."""
        r = self.r.random()
        if r < 0.15 or depth == 0 and r < 0.4:
            return "_", [], True
        if r < 0.4 or depth == 0:
            n = f"m{self.n}"
            self.n += 1
            return n, [Var(n, t)], True
        if t in ("int", "str", "bool"):
            return self.pick({"int": ["0", "1", "42"], "str": ['"a"', '""', '"ab"'], "bool": ["true", "false"]}[t]), [], False
        if t == "float" or t[0] in ("map", "fn", "rec", "opt"):
            n = f"m{self.n}"
            self.n += 1
            return n, [Var(n, t)], True
        if t[0] == "tuple":
            ps = [self.pattern(x, depth - 1) for x in t[1]]
            return "(" + ", ".join(p[0] for p in ps) + ")", [v for p in ps for v in p[1]], all(p[2] for p in ps)
        if t[0] == "sum":
            v, fs = self.pick(self.sums[t[1]])
            ps = [self.pattern(x, depth - 1) for x in fs]
            return v + ("(" + ", ".join(p[0] for p in ps) + ")" if fs else ""), [x for p in ps for x in p[1]], False
        ps = [self.pattern(t[1], depth - 1) for _ in range(self.r.randrange(0, 3))]
        vs = [v for p in ps for v in p[1]]
        text = [p[0] for p in ps]
        if ps and self.chance(0.6):
            if self.chance(0.7):
                n = f"rest{self.n}"
                self.n += 1
                text.append(".." + n)
                vs.append(Var(n, t))
            else:
                text.append("..")
        return "[" + ", ".join(text) + "]", vs, False

    def arms(self, t, body):
        """Arms for a match on type t, ending in one that always matches."""
        out = []
        if isinstance(t, tuple) and t[0] == "opt":
            out.append(("none", []))
            t = t[1]
        for _ in range(self.r.randrange(1, 4)):
            p, vs, always = self.pattern(t, 2)
            guard = None
            if self.chance(0.25):
                self.scopes.append(vs)
                guard = self.expr("bool", 1)
                self.scopes.pop()
            out.append((p, vs, guard))
            if always and guard is None:
                break
        else:
            out.append(("_", [], None))
        arms = []
        for p, vs, *g in out:
            self.scopes.append(list(vs))
            head = [p] + ([" if ", g[0]] if g and g[0] else [])
            arms.append((head, body()))
            self.scopes.pop()
        return arms

    def s_match(self, depth):
        t = self.pick([self.type(), ("tuple", (self.type(1), self.type(1))), ("list", self.type(0)), ("opt", self.type(0))] + [("sum", s) for s in self.sums] * 2)
        if isinstance(t, tuple) and t[0] == "opt" and isinstance(t[1], tuple) and t[1][0] == "opt":
            return None
        e = self.expr(t, 2)
        if needs_type(t, e.text()):
            return None
        if self.chance(0.4):
            # as a value: `let x = match e`, one line per arm
            u = self.type(1)
            arms = self.arms(t, lambda: self.expr(u, 1))
            if self.in_loop and len(arms) > 1 and self.chance(0.4):
                i = self.r.randrange(len(arms))
                arms[i] = (arms[i][0], Node(u, [self.pick(["break", "continue"])], None))
            if any(needs_type(u, b.text()) for _, b in arms):
                ann = f": {type_text(u)}"
            else:
                ann = ""
            n, v = self.declare(u, False)
            self.scopes[-1].append(v)
            return Stmt([f"let {n}{ann} = match ", e], [("", [Stmt(h + [" -> ", b]) for h, b in arms])])
        arms = self.arms(t, lambda: self.block(self.r.randrange(1, 3), depth - 1))
        return Stmt(["match ", e], [("", [Stmt(h + [" ->"], [("", b)]) for h, b in arms])])

    def s_return(self, depth):
        if self.ret is None or len(self.scopes) < 3:
            return None
        return Stmt(["if ", self.expr("bool", 1)], [("", [Stmt(["return ", self.expr(self.ret, 2)])])])

    # ----- a whole program -----

    def function(self):
        name = f"f{len(self.fns)}"
        fuel = self.chance(0.2)
        params = [(f"p{i}", self.type()) for i in range(self.r.randrange(0, 4))]
        if fuel:
            params = [("fuel", "int")] + params[:2]
        ret = self.type()
        io = not fuel and self.chance(0.15)
        optional = self.r.randrange(0, len(params) + 1 - fuel) if params and self.chance(0.35) else 0
        f = Fn(name, params, ret, io, fuel, optional)
        saved, self.can_io = self.can_io, io
        self.scopes.append([])
        head = [f"fn {name}("]
        for i, (n, t) in enumerate(params):
            head.append(f"{', ' if i else ''}{n}: {type_text(t)}")
            if i >= len(params) - optional:  # (it can use the parameters before it)
                head += [" = ", self.simple(t) if self.chance(0.3) else self.expr(t, 1)]
            self.scopes[-1].append(Var(n, t))
        head.append(f") -> {type_text(ret)}" + (" uses io" if io else ""))
        self.ret = ret
        contracts = []
        ints = [n for n, t in params if t == "int"]
        if ints and self.chance(0.3):
            # one that nearly always holds, or one that may not
            c = f"{self.pick(ints)} < {self.pick(['9000000000000000000', '50' if self.hazard else '9000000000000000000'])}"
            contracts.append(Stmt([f"  requires {c}"]))
        if self.chance(0.25):
            self.scopes.append([Var("result", ret)])
            c = Node("bool", ["(", self.expr("bool", 1), " or true)"], "true") if not self.chance(self.hazard * 3) else self.expr("bool", 1)
            self.scopes.pop()
            contracts.append(Stmt(["  ensures ", c]))
        if fuel:
            rest = [self.expr(t, 1) for _, t in params[1:]]
            again = Node(ret, [name + "(fuel - 1", *[x for a in rest for x in (", ", a)], ")"], self.simple(ret))
            self.scopes.append([Var("again", ret)])
            step = self.expr(ret, 2)
            self.scopes.pop()
            body = [Stmt(["if fuel <= 0"], [("", [Stmt(["return ", self.expr(ret, 1)])])]), Stmt([f"let again: {type_text(ret)} = ", again]), Stmt([step])]
        else:
            self.scopes.append([])
            body = [s for _ in range(self.r.randrange(0, 4)) for s in [self.stmt(1)] if s]
            body.append(Stmt([self.expr(ret, 3)]))
            self.scopes.pop()
        self.scopes.pop()
        self.can_io, self.ret = saved, None
        self.fns.append(f)
        return Stmt(head, [("", body)]) if not contracts else Contracted(head, contracts, body)

    def program(self):
        out = []
        for i in range(self.r.randrange(0, 3)):
            n = f"Rec{i}"
            fs = [(f"f{j}", self.type(1)) for j in range(self.r.randrange(1, 4))]
            self.records[n] = fs
            out.append(Stmt([f"type {n} = {{" + ", ".join(f"{f}: {type_text(t)}" for f, t in fs) + "}"]))
        for i in range(self.r.randrange(0, 3)):
            n = f"Sum{i}"
            vs = [(f"{'ABCD'[j]}{i}", [self.type(1) for _ in range(self.r.randrange(0, 3))]) for j in range(self.r.randrange(2, 5))]
            self.sums[n] = vs
            text = " | ".join(v + ("(" + ", ".join(f"g{k}: {type_text(t)}" for k, t in enumerate(fs)) + ")" if fs else "") for v, fs in vs)
            out.append(Stmt([f"type {n} = {text}"]))
        if self.generic:
            out += [Stmt([generic_fn(name)]) for name in GENERIC]
        # some top-level variables that functions can use
        for _ in range(self.r.randrange(0, 4)):
            out.append(self.s_let(0, mutable=self.chance(0.5)))
        for _ in range(self.r.randrange(0, 5)):
            out.append(self.function())
        for _ in range(self.r.randrange(3, 14)):
            out.append(self.stmt(3))
        shown = [v.name for v in self.scopes[0] if self.comparable(v.ty)]
        out += [Stmt([f"print({n})"]) for n in shown]
        return out


class Contracted(Stmt):
    """A function with contracts: they come between its first line and its body."""

    def __init__(self, head, contracts, body):
        super().__init__(head, [("", contracts), ("", body)])

    def lines(self, ind=0):
        contracts = [l.strip() for s in self.blocks[0][1] for l in s.lines()]
        return Stmt(self.parts).lines()[:1] + ["  " + c for c in contracts] + [l for s in self.blocks[1][1] for l in s.lines(1)]


def needs_type(t, text):
    """Might the type not follow from the text (an empty list or map, none)?"""
    return any(x in text for x in ("[]", "{}", "none")) or (isinstance(t, tuple) and "opt" in str(t))


# ---------- running ----------

class TooBig(Exception):
    pass


def start_worker():
    faulthandler.enable()  # says where, if the interpreter takes the whole process down
    limit_memory()


def limit_memory(mb=1024):
    """This process and each one it starts gets at most this much memory (on Windows): a program
    like `t = (t, t)` in a loop is small until it's printed."""
    if os.name != "nt":
        return
    from ctypes import wintypes as w

    class Basic(ctypes.Structure):
        _fields_ = [("process_time", ctypes.c_int64), ("job_time", ctypes.c_int64), ("flags", w.DWORD),
                    ("min_set", ctypes.c_size_t), ("max_set", ctypes.c_size_t), ("processes", w.DWORD),
                    ("affinity", ctypes.c_size_t), ("priority", w.DWORD), ("scheduling", w.DWORD)]

    class Extended(ctypes.Structure):
        _fields_ = [("basic", Basic), ("io", ctypes.c_uint64 * 6), ("process_memory", ctypes.c_size_t),
                    ("job_memory", ctypes.c_size_t), ("peak_process", ctypes.c_size_t), ("peak_job", ctypes.c_size_t)]

    k = ctypes.WinDLL("kernel32", use_last_error=True)
    k.CreateJobObjectW.restype = k.GetCurrentProcess.restype = w.HANDLE
    k.CreateJobObjectW.argtypes = [ctypes.c_void_p, w.LPCWSTR]
    k.SetInformationJobObject.argtypes = [w.HANDLE, ctypes.c_int, ctypes.c_void_p, w.DWORD]
    k.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
    job = k.CreateJobObjectW(None, None)
    info = Extended()
    info.basic.flags = 0x100  # JOB_OBJECT_LIMIT_PROCESS_MEMORY
    info.process_memory = mb << 20
    if not (k.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info))
            and k.AssignProcessToJobObject(job, k.GetCurrentProcess())):
        raise ctypes.WinError(ctypes.get_last_error())


def interpret(src, path):
    """(kind, output, error, code) from the interpreter, in this process, without the prover."""
    import jabr.prove
    jabr.prove.available = lambda: False
    import jabr.interp
    from jabr.errors import JabrError
    from jabr.interp import Interp
    jabr.interp.MAX_DEPTH = 300  # (each toolchain has its own limit: see verdict)

    class Limited(Interp):
        """Stops programs that run or grow without end (shrinking makes some)."""
        steps = 0

        def eval(self, n, env):
            self.steps += 1
            if self.steps > 400_000:
                raise TooBig
            return Interp.eval(self, n, env)

        def binop(self, op, a, b, n):
            if op == "+" and isinstance(a, (str, list)) and isinstance(b, (str, list)) and len(a) + len(b) > 20_000:
                raise TooBig
            return Interp.binop(self, op, a, b, n)

        def assign_to(self, t, v, env, node):
            if isinstance(v, (str, list, dict)) and len(v) > 20_000:
                raise TooBig
            return Interp.assign_to(self, t, v, env, node)

    out = io.StringIO()
    interp = Limited(out=out)
    try:
        m = interp.load_main(src, path)
        static = interp.static_errors
    except JabrError as e:
        static = [e]
    except (RecursionError, TooBig, MemoryError):
        return "invalid", "", "", 1
    if static:
        return "invalid", "", static[0].format(interp.sources.get(path)), 1
    try:
        interp.run_main(m)
    except JabrError as e:
        return "ran", out.getvalue(), e.format(interp.sources.get(e.file)), 1
    except (TooBig, MemoryError):
        return "invalid", "", "too much work", 1
    return "ran", out.getvalue(), "", 0


def command(cmd, stress):
    env = dict(os.environ, JABR_GC_STRESS="1" if stress else "0")
    try:
        r = subprocess.run(cmd, capture_output=True, timeout=10, env=env)
    except subprocess.TimeoutExpired:
        return "ran", "", "timed out", -1
    return "ran", r.stdout.decode("utf-8", "replace").replace("\r\n", "\n"), r.stderr.decode("utf-8", "replace").replace("\r\n", "\n").strip(), r.returncode


def normal(text):
    # (an int among floats prints as `2`, and has no `-0`)
    text = re.sub(r"(?<![\w.])(-?\d+)\.0(?!\d)", r"\1", text)
    return re.sub(r"(?<![\w.])-0(?![\w.])", "0", text)


def outcomes(src, folder, stress=False):
    path = os.path.join(folder, f"p{os.getpid()}.jabr").replace("\\", "/")
    with open(path, "w", encoding="utf-8", newline="\n") as fh:
        fh.write(src)
    result = []

    def go():
        result.append(interpret(src, path))
    # (deep Python recursion needs a deep stack)
    t = threading.Thread(target=go)
    t.start()
    t.join()
    if not result:
        return {"interpreter": ("crashed", "", "the interpreter crashed", 70)}
    if result[0][0] == "invalid":
        return {"interpreter": result[0]}
    out = {"interpreter": result[0], "native": command([JABR, "run", path], stress)}
    built = command([JABR, "build", path, "--wasm", "-o", path + ".wasm"], False)
    out["wasm"] = command(["node", RUNNER, path + ".wasm"], stress) if built[3] == 0 else built
    return out


def verdict(got):
    """None if they agree (or the program isn't valid); else a short name for the difference."""
    first = got["interpreter"]
    if first[0] == "invalid":
        return None
    if first[0] == "crashed":
        return "interpreter crashes"
    if "E0711" in first[2] or first[2].startswith("RecursionError"):
        return None  # the toolchains allow different depths
    if re.search(r"E0405\]: '\w+' holds a int, can't assign a float", first[2]):
        return None  # an int that came from among floats (`2` for `2.0`): only the interpreter has those
    ran = {k: v for k, v in got.items() if "E0801" not in v[2]}
    view = {k: (normal(v[1]), normal(v[2]), v[3]) for k, v in ran.items()}
    ref = view["interpreter"]
    bad = sorted(k for k, v in view.items() if v != ref)
    if not bad:
        return None
    what = []
    for k in bad:
        code = re.search(r"error\[(E\d+)\]", view[k][1])
        if "panicked" in view[k][1] or "error" in view[k][1] and not code:
            what.append(f"{k} crashes")
        elif view[k][2] != ref[2] or code:
            what.append(f"{k} gives {code.group(1) if code else 'no error'}")
        else:
            what.append(f"{k} prints something else")
    return ", ".join(what)


# ---------- making a failing program smaller ----------

def smaller(stmts, fails, budget=700):
    """Remove and simplify parts for as long as `fails(text)`."""
    left = [budget]
    end = time.monotonic() + 40

    def ok(s=stmts):
        if left[0] <= 0 or time.monotonic() > end:
            return False
        left[0] -= 1
        return fails(program_text(s))

    def lists(ss):
        yield ss
        for s in ss:
            for _, body in s.blocks:
                yield from lists(body)

    def exprs(ss):
        for s in ss:
            holders = [s.parts] + [h for h, _ in s.blocks if isinstance(h, list)]
            for parts in holders:
                for i, p in enumerate(parts):
                    if isinstance(p, Node):
                        yield parts, i
                        yield from inside(p)
            for _, body in s.blocks:
                yield from exprs(body)

    def inside(n):
        for i, p in enumerate(n.parts):
            if isinstance(p, Node):
                yield n.parts, i
                yield from inside(p)

    changed = True
    while changed and left[0] > 0:
        changed = False
        # whole statements, several at a time first
        for body in list(lists(stmts)):
            size = max(1, len(body) // 2)
            while size:
                i = 0
                while i < len(body):
                    cut = body[i:i + size]
                    if len(body) == len(cut) and body is not stmts:
                        break
                    del body[i:i + size]
                    if ok():
                        changed = True
                    else:
                        body[i:i] = cut
                        i += size
                size //= 2
            # a block in place of the statement around it
            for i, s in enumerate(list(body)):
                for _, inner in s.blocks:
                    if s in body and not isinstance(s, Contracted) and not (s.parts and str(s.parts[0]).startswith("fn ")):
                        at = body.index(s)
                        body[at:at + 1] = inner
                        if ok():
                            changed = True
                            break
                        body[at:at + len(inner)] = [s]
        for parts, i in list(exprs(stmts)):
            n = parts[i]
            if not isinstance(n, Node):
                continue
            tries = []
            if n.simple is not None and n.text() != n.simple:
                tries.append(Node(n.ty, [n.simple], n.simple))
            tries += [k for k in n.nodes() if k is not n and k.ty == n.ty][:6]
            for t in tries:
                parts[i] = t
                if ok():
                    changed = True
                    break
                parts[i] = n
    return program_text(stmts)


# ---------- the loop ----------

def one(job):
    seed, stress, folder, shrink = job
    sys.setrecursionlimit(60000)
    threading.stack_size(128 * 1024 * 1024)
    tree = Gen(seed).program()
    src = program_text(tree)
    got = outcomes(src, folder, stress)
    if got["interpreter"][0] == "invalid":
        code = re.search(r"error\[(E\d+)\]", got["interpreter"][2])
        return seed, "invalid", code.group(1) if code else "?", ""
    kind = verdict(got)
    if kind is None:
        skips = [k for k, v in got.items() if "E0801" in v[2]]
        return seed, "error" if got["interpreter"][3] else "fine", " ".join(skips), ""
    if shrink:
        src = smaller(tree, lambda text: verdict(outcomes(text, folder, stress)) == kind)
    return seed, "DIFFERENT", kind, src


def show(src, got):
    print(src)
    for k, v in got.items():
        print(f"--- {k} (exit {v[3]})\n{v[1]}{v[2]}".rstrip())


@contextlib.contextmanager
def crash_report(folder):
    try:
        yield
    except BrokenProcessPool:
        for f in sorted(os.listdir(folder)):
            if f.endswith(".jabr"):
                with open(os.path.join(folder, f), encoding="utf-8") as src:
                    print(f"\n=== a worker crashed; one of these did it: {f}\n{src.read()}")
        sys.exit(2)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--n", type=int, default=1000)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--jobs", type=int, default=max(2, min(6, (os.cpu_count() or 4) // 2)))
    ap.add_argument("--gc-stress", action="store_true")
    ap.add_argument("--no-shrink", action="store_true")
    ap.add_argument("--max", type=int, default=8, help="stop after this many different programs")
    ap.add_argument("--one", type=int)
    ap.add_argument("--seeds", help="only these, like 5,17,204")
    args = ap.parse_args()
    for s in (sys.stdout, sys.stderr):
        s.reconfigure(encoding="utf-8")
    with tempfile.TemporaryDirectory(prefix="jabr_fuzz_") as folder:
        if args.one is not None:
            src = program_text(Gen(args.one).program())
            show(src, outcomes(src, folder, args.gc_stress))
            return
        count, skipped, invalid, bad, kinds = Counter(), Counter(), Counter(), 0, Counter()
        jobs = [(args.seed + i, args.gc_stress, folder, not args.no_shrink) for i in range(args.n)]
        if args.seeds:
            jobs = [(int(x), args.gc_stress, folder, not args.no_shrink) for x in args.seeds.split(",")]
        # (if a worker dies, the programs being run are still in the folder)
        with crash_report(folder), ProcessPoolExecutor(args.jobs, initializer=start_worker) as pool:
            for seed, status, detail, src in pool.map(one, jobs):
                count[status] += 1
                if status == "invalid":
                    invalid[detail] += 1
                elif detail and status != "DIFFERENT":
                    skipped[detail] += 1
                if status == "DIFFERENT":
                    bad += 1
                    kinds[detail] += 1
                    if kinds[detail] <= 3:
                        print(f"\n=== seed {seed}: {detail}")
                        show(src, outcomes(src, folder, args.gc_stress))
                    if bad >= args.max:
                        pool.shutdown(cancel_futures=True)
                        break
        print(f"\n{sum(count.values())} programs: {count['fine']} ran, {count['error']} ended in the same error, {bad} DIFFERENT, {count['invalid']} not valid {dict(invalid.most_common(6)) if invalid else ''}")
        if skipped:
            print("not supported by:", dict(skipped))
        sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
