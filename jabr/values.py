"""Runtime values and how they are displayed."""

import math

from .nodes import required_params

MISSING = object()
NUM = (int, float)


class Struct:
    """A record value, a sum-type variant, or a Result (Ok / Err)."""

    __slots__ = ("tname", "ctor", "fields", "ti")

    def __init__(self, tname, ctor, fields, ti=None):
        self.tname = tname
        self.ctor = ctor
        self.fields = fields
        self.ti = ti

    def __eq__(self, o):
        return (isinstance(o, Struct) and self.tname == o.tname
                and self.ctor == o.ctor and self.fields == o.fields)

    def __hash__(self):
        return hash((self.tname, self.ctor, freeze(tuple(self.fields.values()))))

    def __repr__(self):
        return show(self, True)


def freeze(v):
    if isinstance(v, list):
        return ("[]",) + tuple(freeze(x) for x in v)
    if isinstance(v, tuple):
        return tuple(freeze(x) for x in v)
    if isinstance(v, dict):
        return frozenset((freeze(k), freeze(x)) for k, x in v.items())
    return v


def ok(v):
    return Struct("Result", "Ok", {"value": v})


def err(e):
    return Struct("Result", "Err", {"error": e})


def is_result(v):
    return type(v) is Struct and v.tname == "Result"


class Fn:
    __slots__ = ()


class Builtin(Fn):
    __slots__ = ("name", "f", "min", "max", "effects")

    def __init__(self, name, f, lo, hi, effects):
        self.name, self.f, self.min, self.max, self.effects = name, f, lo, hi, effects


class UserFn(Fn):
    __slots__ = ("d", "module", "effset", "letters")

    def __init__(self, d, module):
        self.d = d
        self.module = module
        self.effset = frozenset(d.effects)
        self.letters = None  # in a copy of a generic function: what they stand for (Interp.copy_of)


class Closure(Fn):
    __slots__ = ("params", "body", "env", "module")

    def __init__(self, params, body, env, module):
        self.params, self.body, self.env, self.module = params, body, env, module


class Ctor(Fn):
    __slots__ = ("ti", "name", "fields")

    def __init__(self, ti, name, fields):
        self.ti, self.name, self.fields = ti, name, fields


class Bound(Fn):
    """A function with its first argument filled in: `s.split` -> split(s, ...)."""

    __slots__ = ("fn", "first")

    def __init__(self, fn, first):
        self.fn, self.first = fn, first


class ModuleVal:
    __slots__ = ("name", "module")

    def __init__(self, name, module):
        self.name, self.module = name, module


def fn_name(f):
    if isinstance(f, Builtin):
        return f.name
    if isinstance(f, UserFn):
        return f.d.name
    if isinstance(f, Ctor):
        return f.name
    if isinstance(f, Bound):
        return fn_name(f.fn)
    return "lambda"


def min_arity(f):
    if isinstance(f, Builtin):
        return f.min
    if isinstance(f, UserFn):
        return len(f.d.params)
    if isinstance(f, Closure):
        return len(f.params)
    if isinstance(f, Ctor):
        return len(f.fields)
    if isinstance(f, Bound):
        return max(min_arity(f.fn) - 1, 0)
    return 0


def called_by_dot(f):
    """Is `x.f` the call f(x)? (Else it needs more arguments: `x.f(y)`.)"""
    if isinstance(f, UserFn):
        return bool(f.d.params) and required_params(f.d) <= 1
    if isinstance(f, Builtin) and f.min == 0 and f.max is None:  # print
        return True
    return min_arity(f) == 1


def kind(v):
    if v is None:
        return "none"
    t = type(v)
    if t is bool:
        return "bool"
    if t is int:
        return "int"
    if t is float:
        return "float"
    if t is str:
        return "str"
    if t is list:
        return "list"
    if t is dict:
        return "map"
    if t is tuple:
        return "tuple"
    if t is Struct:
        return "result" if v.tname == "Result" else v.tname
    if isinstance(v, Fn):
        return "fn"
    if t is ModuleVal:
        return "module"
    return t.__name__


def quote(s):
    return '"' + (s.replace("\\", "\\\\").replace('"', '\\"')
                  .replace("\n", "\\n").replace("\t", "\\t")) + '"'


def show(v, nested=False):
    if v is None:
        return "none"
    t = type(v)
    if t is bool:
        return "true" if v else "false"
    if t is int:
        return str(v)
    if t is float:
        if math.isnan(v):
            return "nan"
        if math.isinf(v):
            return "inf" if v > 0 else "-inf"
        return repr(v)
    if t is str:
        return quote(v) if nested else v
    if t is list:
        return "[" + ", ".join(show(x, True) for x in v) + "]"
    if t is tuple:
        inner = ", ".join(show(x, True) for x in v)
        return "(" + inner + ("," if len(v) == 1 else "") + ")"
    if t is dict:
        return "{" + ", ".join(f"{show(k, True)}: {show(x, True)}" for k, x in v.items()) + "}"
    if t is Struct:
        if v.tname == "Result":
            return f"{v.ctor}({show(next(iter(v.fields.values())), True)})"
        if not v.fields:
            return v.ctor
        return v.ctor + "(" + ", ".join(f"{k}: {show(x, True)}" for k, x in v.fields.items()) + ")"
    if isinstance(v, Fn):
        return f"<fn {fn_name(v)}>"
    if t is ModuleVal:
        return f"<module {v.name}>"
    return str(v)


def short(v, limit=60):
    s = show(v, True)
    return s if len(s) <= limit else s[:limit - 3] + "..."
