"""Static checks that run before any code executes.

Phase 1 checks effects: a fn that calls something with `uses io` must declare `uses io` itself.
Calls through variables (lambdas passed around) are still checked at runtime.
"""

from dataclasses import fields as dc_fields

from .errors import JabrError
from .nodes import Attr, Block, Call, FnDef, Lambda, Let, Module, Name, Node, PBind, Pipe

EFFECT_NAMES = ("fs", "net", "io", "db")


def walk(x):
    if isinstance(x, Node):
        yield x
        for f in dc_fields(x):
            yield from walk(getattr(x, f.name))
    elif isinstance(x, (list, tuple)):
        for item in x:
            yield from walk(item)


def mark_later(ast):
    """Tell each lambda which of the names it uses are declared after it, in a block around it."""
    def go(x, later):
        if isinstance(x, (Block, Module)):
            stmts = x.stmts if isinstance(x, Block) else x.items
            names = [{p.name for p in walk(s.pattern) if isinstance(p, PBind)} if isinstance(s, Let) else set()
                     for s in stmts]
            after = set(later)
            for s, new in reversed(list(zip(stmts, names))):
                after |= new
                go(s, frozenset(after))
            return
        if isinstance(x, Lambda) and later:
            used = {n.id if isinstance(n, Name) else n.name for n in walk(x.body) if isinstance(n, (Name, Attr))}
            x.later = tuple(sorted(n for n in used if n in later))
        if isinstance(x, Node):
            for f in dc_fields(x):
                go(getattr(x, f.name), later)
        elif isinstance(x, (list, tuple)):
            for item in x:
                go(item, later)
    go(ast, frozenset())


def check_module(ast, globals_env, m):
    from .stdlib import EFFECTFUL
    from .values import UserFn

    mark_later(ast)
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
        for node in walk([[p.default for p in d.params], d.body, d.requires, d.ensures]):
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
