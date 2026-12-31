"""Contract proofs with the Z3 theorem prover (Phase 3).

Three kinds of obligations are checked for every possible input, not just the ones a test tries:
- `ensures`: does the function body always satisfy it, given `requires` and the parameter types?
- `requires` at each call site: do the arguments always satisfy it?
- refinement types (`type Pos = int where it > 0`) for arguments and record fields.

Each obligation ends up as one of:
- proven     true for all inputs. A proven `ensures` is no longer checked at runtime.
- fails      Z3 found a counterexample. Reported as an error before running.
- runtime    couldn't be decided (strings, lists, floats, loops...). The runtime check stays.

What it reasons about: int and bool values, records of them, arithmetic, comparisons,
and/or/not, if/else, `with`, `let`, and calls to other functions through their contracts
(a call's result is assumed to satisfy the callee's `ensures`). Floats are left to runtime,
because Z3's real numbers don't round like machine floats do.

Errors are only reported when every condition on the path is understood; inside loops,
match arms and lambdas a counterexample might be impossible in reality, so those stay runtime.
"""

from .checker import walk
from .errors import JabrError
from .nodes import (
    Assign, Attr, Binary, Block, Call, For, If, Jump, Let, Lit, Match, Name, PBind, Pipe, Return,
    TName, TResult, Unary, While, With,
)
from .values import Builtin, Ctor, UserFn, called_by_dot, show

try:
    import z3
except ImportError:  # proofs are optional: without Z3 every contract is checked at runtime
    z3 = None

INT_MIN, INT_MAX = -(2 ** 63), 2 ** 63 - 1
TIMEOUT_MS = 2000


def available():
    return z3 is not None


class Opaque:
    """A value the prover can't reason about (a string, list, float...)."""

    __slots__ = ("value",)

    def __init__(self, value=None):
        self.value = value


OPAQUE = Opaque()


class Rec:
    __slots__ = ("ti", "fields")

    def __init__(self, ti, fields):
        self.ti, self.fields = ti, fields


class State:
    __slots__ = ("path", "complete", "pure")

    def __init__(self, path=(), complete=True, pure=False):
        self.path, self.complete, self.pure = path, complete, pure

    def with_path(self, cond):
        return State(self.path + (cond,), self.complete, self.pure)

    def incomplete(self):
        return State(self.path, False, self.pure)


class Obligation:
    __slots__ = ("kind", "node", "phi", "path", "complete", "desc", "code", "values", "fname", "text", "alias")

    def __init__(self, kind, node, phi, st, desc, code, values, fname, text, alias=None):
        self.kind, self.node, self.phi = kind, node, phi
        self.path, self.complete = st.path, st.complete
        self.desc, self.code, self.values = desc, code, values
        self.fname, self.text, self.alias = fname, text, alias


def is_z3(v):
    return z3 is not None and isinstance(v, z3.ExprRef)


def is_int(v):
    return is_z3(v) and z3.is_int(v)


def is_bool(v):
    return is_z3(v) and z3.is_bool(v)


def prove_module(interp, m):
    """Returns (errors, report). report: [(line, status, description)]."""
    if z3 is None:
        return [], []
    return Prover(interp, m).run()


class Prover:
    def __init__(self, interp, m):
        self.I, self.m = interp, m
        self.errors, self.report = [], []
        self.counter = 0
        self.assumptions, self.obligations = [], []
        self.saw_return = False

    # ---------- entry ----------

    def run(self):
        from .nodes import FnDef
        for item in self.m.ast.items:
            if isinstance(item, FnDef):
                self.prove_fn(item)
        self.prove_toplevel()
        self.report.sort(key=lambda r: r[0])
        return self.errors, self.report

    def new_unit(self):
        self.assumptions, self.obligations = [], []
        self.saw_return = False

    def prove_fn(self, d):
        self.new_unit()
        env, complete = {}, True
        for p in d.params:
            v, cons, ok = self.symbol(p.name, p.type, self.m)
            env[p.name] = v
            self.assumptions += cons
            complete = complete and ok
        for expr, _ in d.requires:
            phi = self.formula(expr, env, self.m)
            if phi is None:
                complete = False
            else:
                self.assumptions.append(phi)
        st = State((), complete)
        body = self.tr(d.body, env, st)
        whole = State((), complete)
        known = not isinstance(body, Opaque) and not self.saw_return and not isinstance(d.ret, TResult)
        if known and d.ret is not None:
            self.refinement(d.ret, self.m, body, d, whole, f"return value of fn {d.name}",
                            dict(env, result=body))
        for expr, text in d.ensures:
            desc = f"fn {d.name}: ensures {text}"
            phi = self.formula(expr, dict(env, result=body), self.m) if known else None
            if phi is None:
                self.report.append((expr.line, "runtime", desc))
                continue
            self.oblige("ensures", expr, phi, whole, desc, "E0302", dict(env, result=body), d.name, text)
        proven_ensures = self.solve()
        if d.ensures and proven_ensures == len(d.ensures):
            d.proven = True  # proven for every input, so the interpreter skips this runtime check

    def prove_toplevel(self):
        self.new_unit()
        env = {}
        st = State()
        for s in self.m.stmts:
            st = self.statement(s, env, st)
        for t in self.m.tests:
            self.tr(t.body, dict(env), st)
        self.solve()

    # ---------- symbols for parameters and call results ----------

    def fresh(self, base):
        self.counter += 1
        return f"{base}#{self.counter}"

    def resolve(self, tnode, module):
        """Follow aliases: returns (TypeInfo or primitive name, [(refine expr, text, module, alias name)])."""
        refines = []
        while isinstance(tnode, TName):
            n = tnode.name
            if n in ("int", "bool", "float", "str", "none", "bytes", "any"):
                return n, refines
            ti = (module.types.get(n) if module else None) or self.I.prelude_types.get(n)
            if ti is None:
                return None, refines
            if ti.kind != "alias":
                return ti, refines
            if ti.refine is not None:
                refines.append((ti.refine[0], ti.refine[1], ti.module, ti.name))
            tnode, module = ti.base, ti.module
        return None, refines

    def symbol(self, name, tnode, module):
        """A symbolic value of a written type. Returns (value, constraints, complete)."""
        base, refines = self.resolve(tnode, module)
        cons, complete = [], True
        if base == "int":
            v = z3.Int(name)
            cons += [v >= INT_MIN, v <= INT_MAX]
        elif base == "bool":
            v = z3.Bool(name)
        elif base is not None and not isinstance(base, str) and base.kind == "record":
            fields = {}
            for fname, ftype in base.fields:
                fv, fc, fok = self.symbol(f"{name}.{fname}", ftype, base.module)
                fields[fname] = fv
                cons += fc
                complete = complete and fok
            v = Rec(base, fields)
        else:
            return OPAQUE, cons, complete
        for expr, _, rmod, _ in refines:
            phi = self.formula(expr, {"it": v}, rmod)
            if phi is None:
                complete = False
            else:
                cons.append(phi)
        return v, cons, complete

    # ---------- translation ----------

    def formula(self, expr, env, module):
        """Translate a contract expression to a Z3 bool, or None if it can't be."""
        v = self.pure(expr, env, module)
        return v if is_bool(v) else None

    def pure(self, expr, env, module):
        saved = self.m
        self.m = module
        try:
            return self.tr(expr, dict(env), State(pure=True))
        finally:
            self.m = saved

    def statement(self, s, env, st):
        """Translate one statement of a block, updating env. Returns the state for what follows."""
        if isinstance(s, Let):
            v = self.tr(s.value, env, st)
            if s.mutable:
                v = OPAQUE
            if isinstance(s.pattern, PBind):
                env[s.pattern.name] = v
            else:
                for n in walk(s.pattern):
                    if isinstance(n, PBind):
                        env[n.name] = OPAQUE
            return st
        if (isinstance(s, If) and s.else_ is None and isinstance(s.then, Block)
                and s.then.stmts and isinstance(s.then.stmts[-1], Return)):
            cond = self.tr(s.cond, env, st)  # guard: `if bad` + `return` means `not bad` afterwards
            if is_bool(cond):
                self.tr(s.then, env, st.with_path(cond))
                return st.with_path(z3.Not(cond))
            self.tr(s.then, env, st.incomplete())
            return st.incomplete()
        self.tr(s, env, st)
        if not isinstance(s, Return) and any(isinstance(n, Return) for n in walk(s)):
            return st.incomplete()
        return st

    def tr(self, e, env, st):
        c = type(e)
        if c is Lit:
            v = e.value
            if type(v) is bool:
                return z3.BoolVal(v)
            if type(v) is int:
                return z3.IntVal(v)
            return Opaque(v)
        if c is Name:
            return env.get(e.id, OPAQUE)
        if c is Attr:
            o = self.tr(e.obj, env, st)
            if type(e.name) is str:
                if isinstance(o, Rec) and e.name in o.fields:
                    return o.fields[e.name]
                target = self.lookup_fn(e.name, env)  # `x.f` calls f(x)
                if isinstance(target, UserFn) and called_by_dot(target):
                    return self.call_user(target, [o], e, st)
            return OPAQUE
        if c is Unary:
            v = self.tr(e.operand, env, st)
            if e.op == "-" and is_int(v):
                return -v
            if e.op == "not" and is_bool(v):
                return z3.Not(v)
            return OPAQUE
        if c is Binary:
            return self.binary(e, env, st)
        if c is If:
            cond = self.tr(e.cond, env, st)
            if not is_bool(cond):
                self.tr(e.then, env, st.incomplete())
                if e.else_ is not None:
                    self.tr(e.else_, env, st.incomplete())
                return OPAQUE
            t = self.tr(e.then, env, st.with_path(cond))
            if e.else_ is None:
                return OPAQUE
            f = self.tr(e.else_, env, st.with_path(z3.Not(cond)))
            return self.ite(cond, t, f)
        if c is With:
            o = self.tr(e.obj, env, st)
            vals = [(n, self.tr(v, env, st)) for n, v in e.updates]
            if not isinstance(o, Rec):
                return OPAQUE
            fields = dict(o.fields)
            decl = dict(o.ti.fields or [])
            for (n, v), (_, vexpr) in zip(vals, e.updates):
                if n in decl:
                    self.refinement(decl[n], o.ti.module, v, vexpr, st, f"field '{n}' of {o.ti.name}", {n: v})
                fields[n] = v
            return Rec(o.ti, fields)
        if c is Call:
            return self.call(e, env, st)
        if c is Pipe:
            left = self.tr(e.left, env, st)
            args = [left] + [self.tr(a, env, st) for a in e.args]
            if type(e.fn) is Name:
                return self.apply(self.lookup_fn(e.fn.id, env), args, e, st)
            self.tr(e.fn, env, st)
            return OPAQUE
        if c is Block:
            env2 = dict(env)
            last = OPAQUE
            for s in e.stmts:
                if isinstance(s, (Let, If, For, While, Assign, Return)) and not (
                        isinstance(s, If) and s is e.stmts[-1]):
                    st = self.statement(s, env2, st)
                    last = OPAQUE
                else:
                    last = self.tr(s, env2, st)
            return last
        if c is Jump:
            return OPAQUE
        if c is Return:
            self.saw_return = True
            if e.value is not None:
                self.tr(e.value, env, st)
            return OPAQUE
        if c is For:
            self.tr(e.iter, env, st)
            env2 = dict(env)
            for n in walk(e.pattern):
                if isinstance(n, PBind):
                    env2[n.name] = OPAQUE
            self.tr(e.body, env2, st.incomplete())
            return OPAQUE
        if c is While:
            self.tr(e.cond, env, st.incomplete())
            self.tr(e.body, env, st.incomplete())
            return OPAQUE
        if c is Match:
            self.tr(e.subject, env, st)
            for pat, body in e.arms:
                env2 = dict(env)
                for n in walk(pat):
                    if isinstance(n, PBind):
                        env2[n.name] = OPAQUE
                    elif type(n).__name__ == "PList" and n.rest not in (None, "_"):
                        env2[n.rest] = OPAQUE
                self.tr(body, env2, st.incomplete())
            return OPAQUE
        if c is Assign:
            self.tr(e.value, env, st)
            return OPAQUE
        if c is Let:
            self.statement(e, env, st)
            return OPAQUE
        if c.__name__ == "Lambda":
            env2 = dict(env)
            for p in e.params:
                env2[p] = OPAQUE
            self.tr(e.body, env2, st.incomplete())
            return OPAQUE
        # strings, lists, maps, tuples, indexing, `?`: look inside for calls, but the value is opaque
        for child in self.children(e):
            self.tr(child, env, st)
        return OPAQUE

    def children(self, e):
        from dataclasses import fields as dc_fields
        from .nodes import Node
        out = []
        for f in dc_fields(e):
            v = getattr(e, f.name)
            if isinstance(v, Node):
                out.append(v)
            elif isinstance(v, (list, tuple)):
                for x in v:
                    if isinstance(x, Node):
                        out.append(x)
                    elif isinstance(x, tuple):
                        out += [y for y in x if isinstance(y, Node)]
        return out

    def binary(self, e, env, st):
        op = e.op
        left = self.tr(e.left, env, st)
        right = self.tr(e.right, env, st)
        if op in ("and", "or"):
            if is_bool(left) and is_bool(right):
                return z3.And(left, right) if op == "and" else z3.Or(left, right)
            return OPAQUE
        if op in ("==", "!="):
            eq = self.equal(left, right)
            if eq is None:
                return OPAQUE
            return eq if op == "==" else z3.Not(eq)
        if not (is_int(left) and is_int(right)):
            return OPAQUE
        if op == "+":
            return left + right
        if op == "-":
            return left - right
        if op == "*":
            return left * right
        if op == "%":
            # Z3's mod matches Jabr's only for a positive divisor
            if z3.is_int_value(right) and right.as_long() > 0:
                return left % right
            return OPAQUE
        if op == "<":
            return left < right
        if op == "<=":
            return left <= right
        if op == ">":
            return left > right
        if op == ">=":
            return left >= right
        return OPAQUE

    def equal(self, a, b):
        if is_z3(a) and is_z3(b) and a.sort() == b.sort():
            return a == b
        if isinstance(a, Rec) and isinstance(b, Rec) and a.ti is b.ti:
            parts = []
            for k in a.fields:
                p = self.equal(a.fields[k], b.fields[k])
                if p is None:
                    return None
                parts.append(p)
            return z3.And(*parts) if parts else z3.BoolVal(True)
        return None

    def ite(self, cond, t, f):
        if is_z3(t) and is_z3(f) and t.sort() == f.sort():
            return z3.If(cond, t, f)
        if isinstance(t, Rec) and isinstance(f, Rec) and t.ti is f.ti:
            fields = {}
            for k in t.fields:
                a, b = t.fields[k], f.fields[k]
                fields[k] = a if a is b else self.ite(cond, a, b)
            return Rec(t.ti, fields)
        return OPAQUE

    # ---------- calls ----------

    def lookup_fn(self, name, env):
        if name in env:
            return None  # a local value (maybe a lambda): unknown
        return self.m.env.vars.get(name) or self.I.globals.vars.get(name)

    def call(self, e, env, st):
        fn = e.fn
        args = [self.tr(a, env, st) for a in e.args]
        kwargs = [(k, self.tr(a, env, st)) for k, a in e.kwargs]
        if type(fn) is Attr and type(fn.name) is str:
            obj = self.tr(fn.obj, env, st)
            if isinstance(obj, Rec) and fn.name in obj.fields:
                return OPAQUE
            target, args = self.lookup_fn(fn.name, env), [obj] + args
        elif type(fn) is Name:
            target = self.lookup_fn(fn.id, env)
        else:
            self.tr(fn, env, st)
            return OPAQUE
        if kwargs:
            names = None
            if isinstance(target, UserFn):
                names = [p.name for p in target.d.params]
            elif isinstance(target, Ctor):
                names = [n for n, _ in target.fields]
            if names is None:
                return OPAQUE
            slots = list(args) + [None] * (len(names) - len(args))
            for k, v in kwargs:
                if k not in names:
                    return OPAQUE
                slots[names.index(k)] = v
            if any(s is None for s in slots) and not isinstance(target, UserFn):
                return OPAQUE
            args = slots
        return self.apply(target, args, e, st)

    def apply(self, target, args, node, st):
        if isinstance(target, UserFn):
            return self.call_user(target, args, node, st)
        if isinstance(target, Ctor):
            if len(args) != len(target.fields):
                return OPAQUE
            for (fname, ftype), a in zip(target.fields, args):
                self.refinement(ftype, target.ti.module, a, node, st, f"field '{fname}' of {target.name}",
                                {fname: a})
            if target.ti.kind == "record":
                return Rec(target.ti, {n: a for (n, _), a in zip(target.fields, args)})
            return OPAQUE
        if isinstance(target, Builtin):
            if target.name == "abs" and len(args) == 1 and is_int(args[0]):
                return z3.If(args[0] >= 0, args[0], -args[0])
            if target.name in ("min", "max") and len(args) == 2 and is_int(args[0]) and is_int(args[1]):
                a, b = args
                return z3.If(a <= b, a, b) if target.name == "min" else z3.If(a >= b, a, b)
        return OPAQUE

    def call_user(self, f, args, node, st):
        d = f.d
        if st.pure or len(args) > len(d.params):
            return OPAQUE
        penv = {}
        for p, a in zip(d.params, args + [None] * (len(d.params) - len(args))):
            if a is None:
                if p.default is None:
                    return OPAQUE
                a = self.pure(p.default[0], penv, f.module)
            penv[p.name] = a
        args = list(penv.values())
        conds = []
        for p, a in zip(d.params, args):
            phi = self.refinement(p.type, f.module, a, node, st, f"argument '{p.name}' of {d.name}", {p.name: a})
            if phi is not None:
                conds.append(phi)
        for expr, text in d.requires:
            phi = self.formula(expr, penv, f.module)
            if phi is None:
                self.unknown(node, f"call to {d.name}: requires {text}")
                continue
            self.oblige("requires", node, phi, st, f"call to {d.name}: requires {text}",
                        "E0301", dict(penv), d.name, text)
            conds.append(phi)
        if d.ret is None or isinstance(d.ret, TResult):
            return OPAQUE
        res, cons, _ = self.symbol(self.fresh(f"{d.name}(...)"), d.ret, f.module)
        if isinstance(res, Opaque):
            return OPAQUE
        facts = list(cons)
        for expr, _ in d.ensures:
            phi = self.formula(expr, dict(penv, result=res), f.module)
            if phi is not None:
                facts.append(phi)
        if facts:
            guard = list(st.path) + conds
            fact = z3.And(*facts)
            self.assumptions.append(z3.Implies(z3.And(*guard), fact) if guard else fact)
        return res

    def refinement(self, tnode, module, value, node, st, what, values):
        """Obligation that `value` fits a refinement type. Returns the formula, or None."""
        _, refines = self.resolve(tnode, module)
        result = []
        for expr, text, rmod, alias in refines:
            phi = None if isinstance(value, Opaque) else self.formula(expr, {"it": value}, rmod)
            if phi is None:
                if not st.pure:
                    self.unknown(node, f"{what}: {alias} needs {text}")
                continue
            self.oblige("refinement", node, phi, st, f"{what}: {alias} needs {text}",
                        "E0303", values, what, text, alias)
            result.append(phi)
        return z3.And(*result) if result else None

    def unknown(self, node, desc):
        """A contract the prover can't express (strings, lists, unknown values): it stays a runtime check."""
        self.report.append((getattr(node, "line", 0), "runtime", f"{desc} (value not known to the prover)"))

    def oblige(self, kind, node, phi, st, desc, code, values, fname, text, alias=None):
        if not st.pure:
            self.obligations.append(Obligation(kind, node, phi, st, desc, code, values, fname, text, alias))

    # ---------- solving ----------

    def solve(self):
        """Check every pending obligation. Returns how many `ensures` were proven."""
        proven = 0
        for ob in self.obligations:
            s = z3.Solver()
            s.set("timeout", TIMEOUT_MS)
            s.add(*self.assumptions)
            s.add(*ob.path)
            s.add(z3.Not(ob.phi))
            r = s.check()
            line = getattr(ob.node, "line", 0)
            if r == z3.unsat:
                proven += ob.kind == "ensures"
                self.report.append((line, "proven", ob.desc))
            elif r == z3.sat and ob.complete:
                self.report.append((line, "fails", ob.desc))
                self.errors.append(self.error(ob, s.model()))
            else:
                why = "might fail, but only in cases the prover can't fully see" if r == z3.sat else "undecided"
                self.report.append((line, "runtime", f"{ob.desc} ({why})"))
        self.obligations = []
        return proven

    def show_value(self, v, model):
        if isinstance(v, Rec):
            parts = ", ".join(f"{k}: {self.show_value(x, model)}" for k, x in v.fields.items())
            return f"{v.ti.name}({parts})"
        if isinstance(v, Opaque):
            return "?" if v.value is None else show(v.value, True)
        x = model.eval(v, model_completion=True)
        if z3.is_int_value(x):
            return str(x.as_long())
        if z3.is_true(x):
            return "true"
        if z3.is_false(x):
            return "false"
        return str(x)

    def error(self, ob, model):
        values = {k: self.show_value(v, model) for k, v in ob.values.items()}
        if ob.kind == "requires":
            msg = f"requires failed for fn {ob.fname}: {ob.text}"
            fix = f"the caller must make sure `{ob.text}` holds, e.g. check it with an `if` first"
        elif ob.kind == "ensures":
            msg = f"fn {ob.fname} can break its contract: ensures {ob.text}"
            fix = "for the values shown, the body returns a result that breaks the contract; fix the body or the contract"
        else:
            msg = f"{ob.fname}: the value can break {ob.alias} (needs `{ob.text}`)"
            fix = f"make sure `{ob.text}` holds for this value"
        return JabrError(msg, getattr(ob.node, "line", 0), getattr(ob.node, "col", 0), ob.code, fix=fix,
                         extra={"values": values, "found_by": "proof (Z3), before running"})
