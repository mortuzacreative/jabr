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
    targs: Any = None  # of a generic function: the types its letters stand for here, set by the type checker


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
    targs: Any = None  # as in Name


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
    generic: bool = False  # its type has type letters: set by Interp.check_type_names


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
class Jump(Node):
    """`break` or `continue`."""
    word: str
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
    default: Any = None  # (expr, source text): the value when a call leaves this argument out


def required_params(d):
    """How many arguments a call must give: those before the first parameter with a default."""
    return sum(p.default is None for p in d.params)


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
    letters: Any = None  # see fn_letters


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
class TKnown(Node):
    """A type the checker worked out (never written): a record or sum type, whatever module it's from."""
    ti: Any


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


def is_letter(name):
    """Is this type name a type letter (`a` in `fn same(x: a) -> a`)?"""
    return len(name) == 1 and "a" <= name <= "z"


def type_parts(t):
    """The types directly inside a written type."""
    c = type(t)
    if c is TList:
        return [t.elem]
    if c is TMap:
        return [t.key, t.value]
    if c is TOpt:
        return [t.inner]
    if c is TResult:
        return [t.ok, t.err]
    if c is TTuple:
        return t.items
    if c is TFn:
        return t.params + [t.ret]
    return []


def type_letters(types):
    """The type letters in these written types, in order."""
    out = []
    for t in types:
        if type(t) is TName:
            found = [t.name] if is_letter(t.name) else []
        else:
            found = type_letters(type_parts(t))
        out += [x for x in found if x not in out]
    return out


def type_key(t):
    """A text that tells types from each other, also two with one name from different modules."""
    if type(t) is TKnown:
        return f"{t.ti.name}@{id(t.ti)}"
    parts = type_parts(t)
    return type(t).__name__ + "(" + ",".join(type_key(x) for x in parts) + ")" if parts else fmt_type(t)


def has_float(t):
    return type(t) is TName and t.name == "float" or any(has_float(x) for x in type_parts(t))


def fn_letters(d):
    """The type letters of a generic function: those in its parameters."""
    if d.letters is None:
        d.letters = type_letters([p.type for p in d.params])
    return d.letters


def subst_type(t, letters):
    """A copy of a written type with its letters replaced by the types they stand for."""
    c = type(t)
    if c is TName:
        return letters.get(t.name, t)
    if c is TList:
        return TList(subst_type(t.elem, letters), t.line, t.col)
    if c is TMap:
        return TMap(subst_type(t.key, letters), subst_type(t.value, letters), t.line, t.col)
    if c is TOpt:
        inner = subst_type(t.inner, letters)
        return inner if type(inner) is TOpt else TOpt(inner, t.line, t.col)
    if c is TResult:
        return TResult(subst_type(t.ok, letters), subst_type(t.err, letters), t.line, t.col)
    if c is TTuple:
        return TTuple([subst_type(x, letters) for x in t.items], t.line, t.col)
    if c is TFn:
        return TFn([subst_type(x, letters) for x in t.params], subst_type(t.ret, letters), t.line, t.col)
    return t


def fmt_type(t):
    if t is None:
        return "?"
    if isinstance(t, TKnown):
        return t.ti.name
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
