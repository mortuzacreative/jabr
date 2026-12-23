"""AST node classes for Jabr. Every node carries line and col for error messages."""

from dataclasses import dataclass
from typing import Any


class Node:
    pass


def node(cls):
    return dataclass(eq=False)(cls)


# ---------- expressions ----------

@node
class Lit(Node):
    value: Any
    line: int = 0
    col: int = 0


@node
class Str(Node):
    parts: list  # str or expression nodes
    line: int = 0
    col: int = 0


@node
class Name(Node):
    id: str
    line: int = 0
    col: int = 0


@node
class ListLit(Node):
    items: list
    line: int = 0
    col: int = 0


@node
class MapLit(Node):
    pairs: list
    line: int = 0
    col: int = 0


@node
class TupleLit(Node):
    items: list
    line: int = 0
    col: int = 0


@node
class Lambda(Node):
    params: list
    body: Any
    line: int = 0
    col: int = 0
    later: Any = ()  # names it uses that are declared after it: it sees the outer ones


@node
class Call(Node):
    fn: Any
    args: list
    kwargs: list
    line: int = 0
    col: int = 0


@node
class Attr(Node):
    obj: Any
    name: Any  # str field name, or int tuple index
    line: int = 0
    col: int = 0
    as_fn: bool = False  # `x.f` is f(x): set by the type checker, even if x is a record with a field f in an optional


@node
class Index(Node):
    obj: Any
    index: Any
    line: int = 0
    col: int = 0


@node
class Unary(Node):
    op: str
    operand: Any
    line: int = 0
    col: int = 0


@node
class Binary(Node):
    op: str
    left: Any
    right: Any
    line: int = 0
    col: int = 0


@node
class Pipe(Node):
    left: Any
    fn: Any
    args: list
    line: int = 0
    col: int = 0


@node
class With(Node):
    obj: Any
    updates: list  # [(field, expr)]
    line: int = 0
    col: int = 0


@node
class If(Node):
    cond: Any
    then: Any
    else_: Any
    line: int = 0
    col: int = 0


@node
class Match(Node):
    subject: Any
    arms: list  # [(pattern, body)]
    line: int = 0
    col: int = 0


@node
class Try(Node):
    expr: Any
    line: int = 0
    col: int = 0


@node
class Block(Node):
    stmts: list
    line: int = 0
    col: int = 0


# ---------- statements ----------

@node
class Let(Node):
    pattern: Any
    mutable: bool
    type: Any
    value: Any
    line: int = 0
    col: int = 0


@node
class Assign(Node):
    target: Any
    op: str
    value: Any
    line: int = 0
    col: int = 0


@node
class For(Node):
    pattern: Any
    iter: Any
    body: Any
    line: int = 0
    col: int = 0


@node
class While(Node):
    cond: Any
    body: Any
    line: int = 0
    col: int = 0


@node
class Return(Node):
    value: Any
    line: int = 0
    col: int = 0


# ---------- top-level items ----------

@node
class Param(Node):
    name: str
    type: Any
    line: int = 0
    col: int = 0


@node
class FnDef(Node):
    name: str
    params: list
    ret: Any
    effects: list
    requires: list  # [(expr, source text)]
    ensures: list
    body: Any
    pub: bool
    line: int = 0
    col: int = 0


@node
class TypeDef(Node):
    name: str
    kind: str  # "record" | "sum" | "alias"
    fields: Any  # record: [(name, type)]
    variants: Any  # sum: [(name, [(field, type)])]
    base: Any  # alias: base type
    refine: Any  # alias: (expr, source text) or None
    pub: bool
    line: int = 0
    col: int = 0


@node
class TestDef(Node):
    name: str
    body: Any
    line: int = 0
    col: int = 0


@node
class Use(Node):
    path: list
    names: Any
    line: int = 0
    col: int = 0


@node
class Module(Node):
    items: list
    line: int = 0
    col: int = 0


# ---------- patterns ----------

@node
class PWild(Node):
    line: int = 0
    col: int = 0


@node
class PBind(Node):
    name: str
    line: int = 0
    col: int = 0


@node
class PLit(Node):
    value: Any
    line: int = 0
    col: int = 0


@node
class PCtor(Node):
    name: str
    args: list
    line: int = 0
    col: int = 0


@node
class PTuple(Node):
    items: list
    line: int = 0
    col: int = 0


@node
class PList(Node):
    """`[a, b]` (exactly two items) or `[a, ..rest]` (one or more; rest is the list after
    them). rest is None without `..`, "_" for a bare `..`."""
    items: list
    rest: Any
    line: int = 0
    col: int = 0


@node
class PGuard(Node):
    """`pattern if cond`: an arm that applies only when cond is true (only at the top of an arm)."""
    pattern: Any
    cond: Any
    line: int = 0
    col: int = 0


# ---------- types ----------

@node
class TName(Node):
    name: str
    line: int = 0
    col: int = 0


@node
class TList(Node):
    elem: Any
    line: int = 0
    col: int = 0


@node
class TMap(Node):
    key: Any
    value: Any
    line: int = 0
    col: int = 0


@node
class TOpt(Node):
    inner: Any
    line: int = 0
    col: int = 0


@node
class TResult(Node):
    ok: Any
    err: Any
    line: int = 0
    col: int = 0


@node
class TTuple(Node):
    items: list
    line: int = 0
    col: int = 0


@node
class TFn(Node):
    params: list
    ret: Any
    line: int = 0
    col: int = 0


def fmt_type(t):
    if t is None:
        return "?"
    if isinstance(t, TName):
        return t.name
    if isinstance(t, TList):
        return f"[{fmt_type(t.elem)}]"
    if isinstance(t, TMap):
        return f"{{{fmt_type(t.key)}: {fmt_type(t.value)}}}"
    if isinstance(t, TOpt):
        return f"{fmt_type(t.inner)}?"
    if isinstance(t, TResult):
        return f"{fmt_type(t.ok)} ! {fmt_type(t.err)}"
    if isinstance(t, TTuple):
        return "(" + ", ".join(fmt_type(x) for x in t.items) + ")"
    if isinstance(t, TFn):
        return "(" + ", ".join(fmt_type(x) for x in t.params) + ") -> " + fmt_type(t.ret)
    return str(t)
