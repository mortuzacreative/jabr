"""Static checks that run before any code executes.

Phase 1 checks effects: a fn that calls something with `uses io` must declare `uses io` itself.
Calls through variables (lambdas passed around) are still checked at runtime.
"""

from dataclasses import fields as dc_fields

from .errors import JabrError
from .nodes import Call, FnDef, Name, Node, Pipe

EFFECT_NAMES = ("fs", "net", "io", "db")


def walk(x):
    if isinstance(x, Node):
        yield x
        for f in dc_fields(x):
            yield from walk(getattr(x, f.name))
    elif isinstance(x, (list, tuple)):
        for item in x:
            yield from walk(item)


def check_module(ast, globals_env, m):
    from .stdlib import EFFECTFUL
    from .values import UserFn

    errors = []
    for d in ast.items:
        if not isinstance(d, FnDef):
            continue
        for e in d.effects:
            if e not in EFFECT_NAMES:
                errors.append(JabrError(f"unknown effect '{e}' on fn {d.name}", d.line, d.col, "E0502",
                                        fix="the effects are: " + ", ".join(EFFECT_NAMES)))
        declared = set(d.effects)
        params = {p.name for p in d.params}
        reported = set()
        for node in walk([d.body, d.requires, d.ensures]):
            if isinstance(node, Call) and isinstance(node.fn, Name):
                callee = node.fn.id
            elif isinstance(node, Pipe) and isinstance(node.fn, Name):
                callee = node.fn.id
            else:
                continue
            if callee in params or callee in reported:
                continue
            target = m.env.vars.get(callee)
            if isinstance(target, UserFn):
                needed = set(target.d.effects)
            else:
                needed = set(EFFECTFUL.get(callee, ()))
            missing = needed - declared
            if missing:
                reported.add(callee)
                errors.append(JabrError(
                    f"fn {d.name} uses {', '.join(sorted(missing))} (via {callee}) but doesn't declare it",
                    node.line, node.col, "E0501",
                    fix=f"add `uses {', '.join(sorted(declared | missing))}` to fn {d.name}"))
    return errors
