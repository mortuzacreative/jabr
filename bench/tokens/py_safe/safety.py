"""Runtime type checks for the same-safety benchmark.

A small stand-in for libraries like beartype or typeguard: `@typed` on a function checks its
arguments and return value on every call; `@typed` on a dataclass checks its fields when built.
Like Jabr, an int is accepted where a float is expected, but a bool is not an int.

This file is shared by all programs, so the benchmark counts it once, separately.
"""

import collections.abc
import dataclasses
import functools
import inspect
import types
import typing


def ok(v, t):
    if t is typing.Any:
        return True
    if t is None or t is type(None):
        return v is None
    origin = typing.get_origin(t)
    args = typing.get_args(t)
    if origin in (typing.Union, types.UnionType):
        return any(ok(v, a) for a in args)
    if origin is list:
        return type(v) is list and all(ok(x, args[0]) for x in v)
    if origin is dict:
        return type(v) is dict and all(ok(k, args[0]) and ok(x, args[1]) for k, x in v.items())
    if origin is tuple:
        if type(v) is not tuple:
            return False
        if len(args) == 2 and args[1] is Ellipsis:
            return all(ok(x, args[0]) for x in v)
        return len(v) == len(args) and all(ok(x, a) for x, a in zip(v, args))
    if origin is collections.abc.Callable:
        return callable(v)
    if t is float:
        return type(v) in (int, float)
    if t is int:
        return type(v) is int
    if isinstance(t, type):
        return isinstance(v, t)
    return True


def typed(obj):
    if isinstance(obj, type):
        init = obj.__init__
        hints = typing.get_type_hints(obj)

        @functools.wraps(init)
        def __init__(self, *a, **k):
            init(self, *a, **k)
            for f in dataclasses.fields(self):
                v = getattr(self, f.name)
                if not ok(v, hints[f.name]):
                    raise TypeError(f"{obj.__name__}.{f.name}: expected {hints[f.name]}, got {v!r}")

        obj.__init__ = __init__
        return obj

    sig = inspect.signature(obj)
    hints = typing.get_type_hints(obj)

    @functools.wraps(obj)
    def wrapper(*a, **k):
        for name, v in sig.bind(*a, **k).arguments.items():
            if name in hints and not ok(v, hints[name]):
                raise TypeError(f"{obj.__name__}: argument {name} expected {hints[name]}, got {v!r}")
        r = obj(*a, **k)
        if "return" in hints and not ok(r, hints["return"]):
            raise TypeError(f"{obj.__name__}: return value expected {hints['return']}, got {r!r}")
        return r

    return wrapper
