"""Tree-walking interpreter for Jabr, with runtime checks for types, contracts and effects."""

import difflib
import os
import sys
import time

from dataclasses import replace

from .checker import check_module, walk
from .errors import JabrError
from .nodes import (
    Lit,
    Attr, Binary, Block, FnDef, Index, Let, Name, Param, PBind, PCtor, PGuard, PList, PLit, PTuple,
    PWild, TestDef, TFn, TKnown, TList, TMap, TName, TOpt, TResult, TTuple, TypeDef, Use,
    fmt_type, fn_letters, has_float, is_letter, subst_type, type_key, type_letters,
)
from .parser import parse_source
from .prove import prove_module
from .typecheck import typecheck
from .values import (
    MISSING, NUM, Bound, Builtin, Closure, Ctor, Fn, ModuleVal, Struct, UserFn,
    called_by_dot, err, is_result, kind, ok, short, show,
)

INT_MIN, INT_MAX = -(2 ** 63), 2 ** 63 - 1
MAX_DEPTH = 3000
PRIMITIVE_TYPES = {"int", "float", "bool", "str", "bytes", "none", "any"}
PRELUDE = (
    "pub type IoErr = NotFound(path: str) | Denied(path: str) | IoFailed(msg: str)\n"
    "pub type Json = JNull | JBool(value: bool) | JNum(value: float) | JStr(value: str)"
    " | JList(items: [Json]) | JObj(fields: {str: Json})\n"
    "pub type JsonErr = BadJson(msg: str, pos: int)\n"
    "pub type HttpErr = HttpFailed(msg: str) | HttpStatus(code: int, body: str)\n"
)

# Names that AI models (and people) often reach for, with the Jabr way to say them.
HINTS = {
    "filter": "Jabr calls this `where`: xs | where (x -> x > 0)",
    "null": "use `none`", "nil": "use `none`", "None": "use `none`",
    "True": "use `true`", "False": "use `false`",
    "elif": "write `else if`",
    "def": "functions start with `fn`", "function": "functions start with `fn`",
    "lambda": "write a lambda as `x -> x * 2`",
    "self": "Jabr has no methods or `self`; write a fn that takes the record as its first parameter",
    "this": "Jabr has no methods or `this`; write a fn that takes the record as its first parameter",
    "push": "lists are values: write `xs = xs + [x]` (xs must be a `var`)",
    "append": "lists are values: write `xs = xs + [x]` (xs must be a `var`)",
    "length": "use `len(x)` or `x.len`", "size": "use `len(x)` or `x.len`",
    "toString": 'use `str(x)` or interpolation "{x}"', "to_string": 'use `str(x)` or interpolation "{x}"',
    "println": "use `print(...)`", "printf": "use `print(...)` with interpolation",
    "console": "use `print(...)`",
    "Some": "optionals need no wrapper: return the value itself, or `none`",
    "throw": "Jabr has no exceptions: return an error value from a fn whose return type is `T ! E`",
    "raise": "Jabr has no exceptions: return an error value from a fn whose return type is `T ! E`",
    "try": "use `?` after a call to pass its error up",
    "foreach": "use `for x in xs` or `xs | map f`",
    "result": "`result` only exists inside `ensures`",
}


class BreakSig(Exception):
    pass


class ContinueSig(Exception):
    pass


class ReturnSig(Exception):
    def __init__(self, value):
        self.value = value


class TimeoutSig(Exception):
    """Raised when Interp.deadline passes (used by property tests to skip slow inputs)."""


class PropagateSig(Exception):
    def __init__(self, value, node):
        self.value = value
        self.node = node


class Env:
    __slots__ = ("vars", "mut", "parent")

    def __init__(self, parent=None):
        self.vars = {}
        self.mut = set()
        self.parent = parent

    def lookup(self, name):
        e = self
        while e is not None:
            v = e.vars.get(name, MISSING)
            if v is not MISSING:
                return v
            e = e.parent
        return MISSING

    def names(self):
        out, e = set(), self
        while e is not None:
            out.update(e.vars)
            e = e.parent
        return out


class Held:
    """The `vars` of an Env for a lambda: names as they were visible where it was made, although a
    `let` after it in the same block declares them again."""
    __slots__ = ("envs",)

    def __init__(self, envs):
        self.envs = envs

    def __contains__(self, name):
        return name in self.envs

    def __iter__(self):
        return iter(self.envs)

    def __getitem__(self, name):
        return self.envs[name].vars[name]

    def __setitem__(self, name, v):
        self.envs[name].vars[name] = v

    def get(self, name, default):
        e = self.envs.get(name)
        return default if e is None else e.vars[name]


class TypeInfo:
    __slots__ = ("name", "kind", "fields", "variants", "base", "refine", "module")

    def __init__(self, name, kind_, module):
        self.name, self.kind, self.module = name, kind_, module
        self.fields = self.variants = self.base = self.refine = None


class ModuleRt:
    def __init__(self, name, file, src, ast):
        self.name, self.file, self.src, self.ast = name, file, src, ast
        self.env = None
        self.types = {}
        self.tests = []
        self.stmts = []
        self.pubs = set()


def err_at(node, msg, code, fix=None, extra=None):
    return JabrError(msg, getattr(node, "line", 0), getattr(node, "col", 0), code, fix=fix, extra=extra)


def suggest(name, options):
    if name in HINTS:
        return HINTS[name]
    found = difflib.get_close_matches(name, [o for o in options if not o.startswith("__")], n=1, cutoff=0.7)
    return f"did you mean '{found[0]}'?" if found else None


def hashable_key(k, node):
    try:
        hash(k)
    except TypeError:
        raise err_at(node, f"a {kind(k)} can't be a map key", "E0412",
                     fix="use int, float, str, bool, a tuple or a record as the key")
    return k


class Interp:
    def __init__(self, out=None, inp=None):
        self.out = out or sys.stdout
        self.inp = inp or sys.stdin
        self.effects = None  # None = everything allowed (top level and tests)
        self.cur_fn = None
        self.cur_module = None
        self.depth = 0
        self.modules = {}
        self.loading = set()
        self.sources = {}
        self.static_errors = []
        self.ctor_names = {"Ok", "Err"}
        self.globals = Env()
        self.prelude_types = {}
        self.deadline = None  # time.monotonic() value after which calls and loops stop
        self.program_args = []  # what args() gives: `jabr run FILE these words`
        self._disp = {}
        self.copies = {}  # of generic functions: see copy_of
        from . import stdlib
        stdlib.install(self)
        prelude = self.load_module(PRELUDE, "<prelude>", "prelude")
        self.globals.vars.update(prelude.env.vars)
        self.prelude_types = prelude.types

    # ---------- loading modules ----------

    def load_main(self, src, file):
        m = self.load_module(src, file, "main")
        self.modules[os.path.abspath(file)] = m
        return m

    def load_module(self, src, file, name):
        self.sources[file] = src
        try:
            ast = parse_source(src)
        except JabrError as e:
            e.file = file
            raise
        m = ModuleRt(name, file, src, ast)
        m.env = Env(self.globals)
        try:
            for item in ast.items:
                if isinstance(item, TypeDef):
                    self.register_type(m, item)
            for item in ast.items:
                if isinstance(item, FnDef):
                    self.define_unique(m, item.name, UserFn(item, m), item)
                    if item.pub:
                        m.pubs.add(item.name)
            for item in ast.items:
                if isinstance(item, Use):
                    self.do_use(m, item)
                elif isinstance(item, TestDef):
                    m.tests.append(item)
                elif not isinstance(item, (FnDef, TypeDef)):
                    m.stmts.append(item)
        except JabrError as e:
            if e.file is None:
                e.file = file
            raise
        errors = check_module(ast, self.globals, m) + self.check_type_names(m) + typecheck(self, m)
        m.proofs = []
        if not errors:  # proofs need well-typed code
            proof_errors, m.proofs = prove_module(self, m)
            errors += proof_errors
        for e in errors:
            e.file = file
            self.static_errors.append(e)
        return m

    def define_unique(self, m, name, value, node):
        if name in m.env.vars:
            raise err_at(node, f"'{name}' is defined twice in this module", "E0605")
        m.env.vars[name] = value

    def register_type(self, m, d):
        if d.name in m.types:
            raise err_at(d, f"type {d.name} is defined twice", "E0605")
        ti = TypeInfo(d.name, d.kind, m)
        if d.kind == "record":
            ti.fields = d.fields
            self.define_unique(m, d.name, Ctor(ti, d.name, d.fields), d)
            self.ctor_names.add(d.name)
        elif d.kind == "sum":
            ti.variants = {}
            for vname, fields in d.variants:
                ti.variants[vname] = fields
                value = Ctor(ti, vname, fields) if fields else Struct(d.name, vname, {}, ti)
                self.define_unique(m, vname, value, d)
                self.ctor_names.add(vname)
                if d.pub:
                    m.pubs.add(vname)
        else:
            ti.base, ti.refine = d.base, d.refine
        m.types[d.name] = ti
        if d.pub:
            m.pubs.add(d.name)

    def check_type_names(self, m):
        errors = []

        letters = []  # of the current function

        def visit(t):
            if t is None:
                return
            if isinstance(t, TName) and is_letter(t.name):
                if t.name not in letters:
                    errors.append(err_at(t, f"unknown type '{t.name}'", "E0404",
                                         fix="a type letter must be in the function's parameters: `fn same(x: a) -> a`"))
            elif isinstance(t, TName):
                if t.name not in PRIMITIVE_TYPES and t.name not in m.types and t.name not in self.prelude_types:
                    known = list(PRIMITIVE_TYPES) + list(m.types) + list(self.prelude_types)
                    errors.append(err_at(t, f"unknown type '{t.name}'", "E0404", fix=suggest(t.name, known)))
            elif isinstance(t, TList):
                visit(t.elem)
            elif isinstance(t, TMap):
                visit(t.key)
                visit(t.value)
            elif isinstance(t, TOpt):
                visit(t.inner)
            elif isinstance(t, TResult):
                visit(t.ok)
                visit(t.err)
            elif isinstance(t, TTuple):
                for x in t.items:
                    visit(x)
            elif isinstance(t, TFn):
                for x in t.params:
                    visit(x)
                visit(t.ret)

        def lets(e):
            for n in walk(e):
                if isinstance(n, Let) and n.type is not None:
                    n.generic = bool(type_letters([n.type]))
                    visit(n.type)

        for item in m.ast.items:
            if isinstance(item, FnDef):
                letters = fn_letters(item)
                for p in item.params:
                    visit(p.type)
                visit(item.ret)
                lets([p.default for p in item.params])
                lets(item.body)
                letters = []
            elif isinstance(item, TypeDef):
                for _, t in item.fields or []:
                    visit(t)
                for _, fields in item.variants or []:
                    for _, t in fields:
                        visit(t)
                visit(item.base)
            elif isinstance(item, TestDef):
                lets(item.body)
            elif not isinstance(item, Use):
                lets(item)
        return errors

    def do_use(self, m, u):
        dotted = ".".join(u.path)
        if u.path[0] == "std":
            raise err_at(u, f"module '{dotted}' isn't available in this prototype yet", "E0606")
        base = os.path.dirname(os.path.abspath(m.file)) if m.file and not m.file.startswith("<") else os.getcwd()
        from .pkg import resolve
        found = resolve(base, u.path)  # `use pkg` / `use pkg.mod`: a dependency in jabr.toml
        if found is not None and found[1] is not None:
            raise err_at(u, found[1], "E0607")
        path = found[0] if found is not None else os.path.join(base, *u.path) + ".jabr"
        key = os.path.abspath(path)
        if key in self.loading:
            raise err_at(u, f"circular import of module '{dotted}'", "E0609")
        if key not in self.modules:
            if not os.path.exists(path):
                raise err_at(u, f"can't find module '{dotted}' (looked for {path})", "E0607")
            with open(path, encoding="utf-8") as fh:
                src = fh.read()
            self.loading.add(key)
            try:
                sub = self.load_module(src, path, u.path[-1])
            finally:
                self.loading.discard(key)
            self.modules[key] = sub
            self.run_toplevel(sub, defs_only=True)
        sub = self.modules[key]
        if u.names is None:
            m.env.vars[u.path[-1]] = ModuleVal(u.path[-1], sub)
            return
        for n in u.names:
            if n not in sub.pubs:
                raise err_at(u, f"'{n}' is not a pub item of module '{dotted}'", "E0608",
                             fix=f"mark it `pub` in {dotted}.jabr, or check the spelling")
            if n in sub.types:
                ti = sub.types[n]
                m.types[n] = ti
                for vname in (ti.variants or {}):
                    m.env.vars[vname] = sub.env.vars[vname]
            if n in sub.env.vars:
                m.env.vars[n] = sub.env.vars[n]

    # ---------- running ----------

    def run_toplevel(self, m, defs_only=False):
        saved = self.cur_module
        self.cur_module = m
        try:
            for s in m.stmts:
                if defs_only and not isinstance(s, Let):
                    continue
                self.eval(s, m.env)
        except JabrError as e:
            if e.file is None:
                e.file = m.file  # an error in a module's top-level code, while it's imported
            raise
        finally:
            self.cur_module = saved

    def run_main(self, m):
        self.effects, self.cur_fn, self.cur_module = None, None, m
        try:
            self.run_toplevel(m)
            main = m.env.vars.get("main")
            if isinstance(main, UserFn):
                self.call(main, [], main.d)
        except PropagateSig as p:
            e = err_at(p.node, f"unhandled {show(p.value, True)} reached the top level", "E0702",
                       fix="handle it with `match`, or use `unwrap_or(value, default)`")
            e.file = m.file
            raise e
        except ReturnSig:
            e = JabrError("`return` used outside a function", 0, 0, "E0713")
            e.file = m.file
            raise e
        except JabrError as e:
            if e.file is None:
                e.file = m.file
            raise

    def run_tests(self, m):
        self.run_toplevel(m, defs_only=True)
        results = []
        for t in m.tests:
            self.effects, self.cur_fn, self.cur_module, self.depth = None, None, m, 0
            try:
                ok_, msg = self.run_test_body(t)
            except JabrError as e:
                if e.file is None:
                    e.file = m.file
                ok_, msg = False, e
            except PropagateSig as p:
                ok_, msg = False, f"unhandled {show(p.value, True)} from `?`"
            except ReturnSig:
                ok_, msg = False, "`return` used inside a test"
            results.append((t, ok_, msg))
        return results

    def run_test_body(self, t):
        env = Env(self.cur_module.env)
        stmts = t.body.stmts
        if not stmts:
            return False, "the test is empty"
        for s in stmts[:-1]:
            self.eval(s, env)
        last = stmts[-1]
        if isinstance(last, Binary) and last.op == "==":
            left = self.eval(last.left, env)
            right = self.eval(last.right, env)
            if self.equal(left, right, last):
                return True, None
            return False, f"expected {show(right, True)}, got {show(left, True)}"
        v = self.eval(last, env)
        if v is True:
            return True, None
        return False, f"the last expression was {show(v, True)}, expected true"

    # ---------- evaluation ----------

    def eval(self, n, env):
        f = self._disp.get(type(n))
        if f is None:
            f = getattr(self, "ev_" + type(n).__name__)
            self._disp[type(n)] = f
        return f(n, env)

    def ev_Lit(self, n, env):
        return n.value

    def ev_Str(self, n, env):
        return "".join(p if type(p) is str else show(self.eval(p, env)) for p in n.parts)

    def ev_Name(self, n, env):
        v = env.lookup(n.id)
        if v is MISSING:
            raise err_at(n, f"unknown name '{n.id}'", "E0601", fix=suggest(n.id, env.names()))
        return v if n.targs is None else self.copy_of(v, n.targs, env)

    def copy_of(self, f, targs, env):
        """The generic function f with the types its letters stand for at one use, so that values are
        converted as in compiled code: an int given where a letter is float becomes one."""
        if type(f) is not UserFn or f.letters is not None:
            return f
        outer = env.lookup("__letters")
        if outer is not MISSING:  # used in a generic function: its letters stand for something too
            targs = [subst_type(t, outer) for t in targs]
        key = (id(f.d), tuple(type_key(t) for t in targs))
        copy = self.copies.get(key)
        if copy is None:
            d = replace(f.d)
            d.letters = []
            if getattr(f.d, "proven", False):
                d.proven = True
            letters = dict(zip(fn_letters(f.d), targs))
            # (the type checker has checked the rest: only an int for a float needs converting)
            checked = {x: t if has_float(t) else TName("any") for x, t in letters.items()}
            d.params = [replace(p, type=subst_type(p.type, checked)) for p in f.d.params]
            d.ret = subst_type(f.d.ret, checked)
            copy = UserFn(d, f.module)
            copy.letters = letters
            self.copies[key] = copy
        return copy

    def ev_ListLit(self, n, env):
        return [self.eval(x, env) for x in n.items]

    def ev_TupleLit(self, n, env):
        return tuple(self.eval(x, env) for x in n.items)

    def ev_MapLit(self, n, env):
        out = {}
        for k, v in n.pairs:
            key = hashable_key(self.eval(k, env), k)  # (before the value, as written)
            out[key] = self.eval(v, env)
        return out

    def ev_Lambda(self, n, env):
        if n.later:
            env = self.hold(n.later, env)
        return Closure(n.params, n.body, env, self.cur_module)

    def hold(self, names, env):
        envs = {}
        for name in names:
            e = env
            while e is not None and name not in e.vars:
                e = e.parent
            if e is not None:
                envs[name] = e
        if not envs:
            return env
        held = Env(env)
        held.vars = Held(envs)
        held.mut = {name for name, e in envs.items() if name in e.mut}
        return held

    def ev_Call(self, n, env):
        fn = n.fn
        if type(fn) is Attr and type(fn.name) is str:
            # `s.split(",")` means split(s, ","): don't auto-call `s.split` first
            obj = self.eval(fn.obj, env)
            if type(obj) is not ModuleVal and not (type(obj) is Struct and fn.name in obj.fields and not fn.as_fn):
                f = env.lookup(fn.name)
                if fn.targs is not None:
                    f = self.copy_of(f, fn.targs, env)
                if not isinstance(f, Fn):
                    return self.call(self.attr_of(obj, fn, env), [], n)
                args = [obj] + [self.eval(a, env) for a in n.args]
                kwargs = [(k, self.eval(v, env)) for k, v in n.kwargs]
                return self.call(f, args, n, kwargs)
            f = self.attr_of(obj, fn, env)
        else:
            f = self.eval(fn, env)
        args = [self.eval(a, env) for a in n.args]
        kwargs = [(k, self.eval(v, env)) for k, v in n.kwargs]
        return self.call(f, args, n, kwargs)

    def ev_Pipe(self, n, env):
        left = self.eval(n.left, env)
        f = self.eval(n.fn, env)
        return self.call(f, [left] + [self.eval(a, env) for a in n.args], n)

    def ev_Attr(self, n, env):
        return self.attr_of(self.eval(n.obj, env), n, env)

    def attr_of(self, obj, n, env):
        name = n.name
        if type(name) is int:
            if type(obj) in (tuple, list):
                if not 0 <= name < len(obj):
                    raise err_at(n, f"index .{name} is out of range for a {kind(obj)} of length {len(obj)}", "E0708")
                return obj[name]
            raise err_at(n, f"can't use .{name} on a {kind(obj)}", "E0602")
        if type(obj) is ModuleVal:
            sub = obj.module
            if name in sub.pubs and name in sub.env.vars:
                v = sub.env.vars[name]
                return v if n.targs is None else self.copy_of(v, n.targs, env)
            raise err_at(n, f"module '{obj.name}' has no pub item '{name}'", "E0608",
                         fix=suggest(name, list(sub.pubs)))
        if type(obj) is Struct and name in obj.fields and not n.as_fn:
            return obj.fields[name]
        f = env.lookup(name)
        if n.targs is not None:
            f = self.copy_of(f, n.targs, env)
        if isinstance(f, Fn):
            if called_by_dot(f):
                return self.call(f, [obj], n)
            return Bound(f, obj)
        options = list(obj.fields) if type(obj) is Struct else []
        options += [k for k, v in self.globals.vars.items() if isinstance(v, Fn)]
        raise err_at(n, f"{kind(obj)} has no field or function '{name}'", "E0602", fix=suggest(name, options))

    def ev_Index(self, n, env):
        obj = self.eval(n.obj, env)
        idx = self.eval(n.index, env)
        t = type(obj)
        if t in (list, tuple, str):
            if type(idx) is not int:
                raise err_at(n, f"a {kind(obj)} index must be an int, got {kind(idx)}", "E0401")
            if not -len(obj) <= idx < len(obj):  # -1 is the last item
                raise err_at(n, f"index {idx} is out of range (length {len(obj)})", "E0708",
                             fix="use get(xs, i), which returns none when the index is out of range")
            return obj[idx]
        if t is dict:
            hashable_key(idx, n)
            if idx not in obj:
                raise err_at(n, f"key {short(idx)} is not in the map", "E0708",
                             fix="use get(m, key), which returns none for a missing key")
            return obj[idx]
        raise err_at(n, f"can't index a {kind(obj)}", "E0401")

    def ev_Unary(self, n, env):
        v = self.eval(n.operand, env)
        if n.op == "-":
            if type(v) in NUM:
                return self.ck_int(-v, n)
            raise err_at(n, f"can't negate a {kind(v)}", "E0403")
        if type(v) is not bool:
            raise err_at(n, f"`not` needs a bool, got {kind(v)}", "E0403")
        return not v

    def ev_Binary(self, n, env):
        op = n.op
        if op == "and" or op == "or":
            left = self.eval(n.left, env)
            if type(left) is not bool:
                raise err_at(n, f"`{op}` needs bools, got {kind(left)} on the left", "E0403")
            if (op == "and" and not left) or (op == "or" and left):
                return left
            right = self.eval(n.right, env)
            if type(right) is not bool:
                raise err_at(n, f"`{op}` needs bools, got {kind(right)} on the right", "E0403")
            return right
        return self.binop(op, self.eval(n.left, env), self.eval(n.right, env), n)

    def ck_int(self, v, n):
        if type(v) is int and not INT_MIN <= v <= INT_MAX:
            raise err_at(n, "integer overflow (result doesn't fit in 64 bits)", "E0703")
        return v

    def binop(self, op, a, b, n):
        ta, tb = type(a), type(b)
        if op == "==":
            return self.equal(a, b, n)
        if op == "!=":
            return not self.equal(a, b, n)
        if op in ("<", "<=", ">", ">="):
            if not ((ta in NUM and tb in NUM) or (ta is tb and ta in (str, tuple))):
                raise err_at(n, f"can't compare {kind(a)} {op} {kind(b)}", "E0402")
            if op == "<":
                return a < b
            if op == "<=":
                return a <= b
            if op == ">":
                return a > b
            return a >= b
        if op == "in":
            if tb in (list, tuple):
                return any(self.equal_quiet(a, x) for x in b)
            if tb is dict:
                return hashable_key(a, n) in b
            if tb is str and ta is str:
                return a in b
            raise err_at(n, f"can't check `in` for {kind(a)} in {kind(b)}", "E0403")
        if ta in NUM and tb in NUM:
            if op == "+":
                return self.ck_int(a + b, n)
            if op == "-":
                return self.ck_int(a - b, n)
            if op == "*":
                return self.ck_int(a * b, n)
            if op == "/":
                if b == 0:
                    raise err_at(n, "division by zero", "E0707")
                return a / b
            if op == "%":
                if b == 0:
                    raise err_at(n, "modulo by zero", "E0707")
                return a % b
        if op == "+":
            if ta is tb and ta in (str, list):
                return a + b
            fix = None
            if str in (ta, tb):
                fix = 'use interpolation instead: "{a}{b}"'
            raise err_at(n, f"can't add {kind(a)} and {kind(b)}", "E0403", fix=fix)
        fix = "`/` always gives a float; use div(a, b) for whole-number division" if op == "/" else None
        raise err_at(n, f"can't use `{op}` on {kind(a)} and {kind(b)}", "E0403", fix=fix)

    def equal(self, a, b, n):
        if a is None or b is None:
            return a is b
        ta, tb = type(a), type(b)
        if ta in NUM and tb in NUM:
            return a == b
        if ta is not tb or (ta is Struct and a.tname != b.tname):
            raise err_at(n, f"can't compare {kind(a)} with {kind(b)}", "E0402",
                         fix="convert one side first, e.g. str(x) or int(x)")
        return a == b

    def equal_quiet(self, a, b):
        try:
            return self.equal(a, b, None)
        except JabrError:
            return False

    def ev_With(self, n, env):
        obj = self.eval(n.obj, env)
        if type(obj) is not Struct or obj.ti is None:
            raise err_at(n, f"`with` needs a record value, got {kind(obj)}", "E0401")
        decl = dict(obj.ti.fields if obj.ti.kind == "record" else obj.ti.variants[obj.ctor])
        fields = dict(obj.fields)
        for fname, vexpr in n.updates:
            if fname not in fields:
                raise err_at(vexpr, f"{obj.ctor} has no field '{fname}'", "E0602", fix=suggest(fname, list(fields)))
            fields[fname] = self.check(self.eval(vexpr, env), decl[fname], obj.ti.module,
                                       f"field '{fname}' of {obj.ctor}", vexpr)
        return Struct(obj.tname, obj.ctor, fields, obj.ti)

    def ev_If(self, n, env):
        c = self.eval(n.cond, env)
        if c is True:
            return self.eval(n.then, env)
        if c is False:
            return None if n.else_ is None else self.eval(n.else_, env)
        raise err_at(n.cond, f"an if condition must be a bool, got {kind(c)}", "E0407",
                     fix="compare explicitly, e.g. `if len(xs) > 0`")

    def ev_Match(self, n, env):
        v = self.eval(n.subject, env)
        for pat, body in n.arms:
            binds = {}
            guard = None
            if type(pat) is PGuard:
                pat, guard = pat.pattern, pat.cond
            if self.match_pat(pat, v, binds):
                e2 = Env(env)
                e2.vars.update(binds)
                if guard is not None:
                    ok = self.eval(guard, e2)
                    if type(ok) is not bool:
                        raise err_at(guard, f"a match guard must be a bool, got {kind(ok)}", "E0407")
                    if not ok:
                        continue
                return self.eval(body, e2)
        raise err_at(n, f"no match arm handles {short(v)}", "E0705",
                     fix="add an arm for this case, or `_ -> ...` as the last arm")

    def match_pat(self, p, v, binds):
        t = type(p)
        if t is PWild:
            return True
        if t is PBind:
            binds[p.name] = v
            return True
        if t is PLit:
            return self.equal_quiet(v, p.value)
        if t is PCtor:
            if p.name not in self.ctor_names:
                raise err_at(p, f"unknown constructor '{p.name}' in pattern", "E0601",
                             fix=suggest(p.name, list(self.ctor_names)))
            if type(v) is not Struct or v.ctor != p.name:
                return False
            if not p.args:
                return True
            values = list(v.fields.values())
            if len(p.args) != len(values):
                raise err_at(p, f"{p.name} has {len(values)} field(s), but the pattern lists {len(p.args)}", "E0704")
            return all(self.match_pat(sp, sv, binds) for sp, sv in zip(p.args, values))
        if t is PTuple:
            if type(v) is not tuple or len(v) != len(p.items):
                return False
            return all(self.match_pat(sp, sv, binds) for sp, sv in zip(p.items, v))
        if t is PList:
            n = len(p.items)
            if type(v) is not list or (len(v) != n if p.rest is None else len(v) < n):
                return False
            if not all(self.match_pat(sp, sv, binds) for sp, sv in zip(p.items, v)):
                return False
            if p.rest is not None and p.rest != "_":
                binds[p.rest] = v[n:]
            return True
        raise err_at(p, "bad pattern", "E0704")

    def ev_Try(self, n, env):
        v = self.eval(n.expr, env)
        if is_result(v):
            if v.ctor == "Ok":
                return v.fields["value"]
            raise PropagateSig(v, n)
        if v is None:
            raise PropagateSig(None, n)
        return v

    def ev_Block(self, n, env):
        e2 = Env(env)
        result = None
        for s in n.stmts:
            result = self.eval(s, e2)
        return result

    def ev_Let(self, n, env):
        v = self.eval(n.value, env)
        if n.type is not None:
            what = n.pattern.name if isinstance(n.pattern, PBind) else "value"
            T = subst_type(n.type, env.lookup("__letters")) if n.generic else n.type
            v = self.check(v, T, self.cur_module, f"let {what}", n)
        self.bind_pattern(n.pattern, v, env, n.mutable, n)
        return None

    def bind_pattern(self, p, v, env, mutable, node):
        if isinstance(p, PBind):
            if p.name in env.vars:
                raise err_at(node, f"'{p.name}' is already defined in this block", "E0603",
                             fix=f"pick a new name, or declare it once with `var` and assign with `{p.name} = ...`")
            env.vars[p.name] = v
            if mutable:
                env.mut.add(p.name)
        elif isinstance(p, PTuple):
            if type(v) is not tuple or len(v) != len(p.items):
                raise err_at(node, f"can't unpack {short(v)} into {len(p.items)} names", "E0704")
            for sp, sv in zip(p.items, v):
                self.bind_pattern(sp, sv, env, mutable, node)
        elif not isinstance(p, PWild):
            raise err_at(node, "this pattern can't be used here", "E0704")

    def ev_Assign(self, n, env):
        v = self.eval(n.value, env)
        target = n.target if type(n.target) is Name else self.place(n.target, env)
        if n.op != "=":
            v = self.binop(n.op[0], self.eval(target, env), v, n)
        self.assign_to(target, v, env, n)
        return None

    def place(self, t, env):
        """An assignment's target with its indexes evaluated: once, and before what's there is read
        (they may change it)."""
        if type(t) is Index:
            obj = self.place(t.obj, env)
            if type(t.index) is Lit:
                return t if obj is t.obj else Index(obj, t.index, t.line, t.col)
            return Index(obj, Lit(self.eval(t.index, env), t.index.line, t.index.col), t.line, t.col)
        if type(t) is Attr:
            obj = self.place(t.obj, env)
            return t if obj is t.obj else Attr(obj, t.name, t.line, t.col, t.as_fn)
        return t

    def assign_to(self, t, v, env, node):
        if isinstance(t, Name):
            e = env
            while e is not None and t.id not in e.vars:
                e = e.parent
            if e is None:
                raise err_at(t, f"unknown name '{t.id}'", "E0601", fix=suggest(t.id, env.names()))
            if t.id not in e.mut:
                raise err_at(node, f"can't assign to '{t.id}': it was declared with `let`", "E0604",
                             fix=f"declare it with `var {t.id} = ...` if it needs to change")
            old = e.vars[t.id]
            if old is not None and v is not None and kind(old) != kind(v):
                if type(old) is float and type(v) is int:
                    v = float(v)
                else:
                    raise err_at(node, f"'{t.id}' holds a {kind(old)}, can't assign a {kind(v)}", "E0405")
            e.vars[t.id] = v
        elif isinstance(t, Index):
            container = self.eval(t.obj, env)
            idx = self.eval(t.index, env)
            if type(container) is list:
                if type(idx) is not int or not -len(container) <= idx < len(container):
                    raise err_at(t, f"index {short(idx)} is out of range (length {len(container)})", "E0708")
                new = list(container)
                new[idx] = v
            elif type(container) is dict:
                new = dict(container)
                new[hashable_key(idx, t)] = v
            else:
                raise err_at(t, f"can't assign into a {kind(container)}", "E0401")
            self.assign_to(t.obj, new, env, node)
        elif isinstance(t, Attr):
            obj = self.eval(t.obj, env)
            if type(obj) is not Struct or t.name not in obj.fields or obj.ti is None:
                raise err_at(t, f"{kind(obj)} has no field '{t.name}'", "E0602")
            decl = dict(obj.ti.fields if obj.ti.kind == "record" else obj.ti.variants[obj.ctor])
            fields = dict(obj.fields)
            fields[t.name] = self.check(v, decl[t.name], obj.ti.module, f"field '{t.name}'", node)
            self.assign_to(t.obj, Struct(obj.tname, obj.ctor, fields, obj.ti), env, node)

    def ev_For(self, n, env):
        it = self.eval(n.iter, env)
        t = type(it)
        if t in (list, tuple):
            seq = it
        elif t is str:
            seq = list(it)
        elif t is dict:
            seq = list(it.items())
        else:
            raise err_at(n.iter, f"can't loop over a {kind(it)}", "E0406",
                         fix="loop over a list, map, string, or range(n)")
        for x in seq:
            e2 = Env(env)
            self.bind_pattern(n.pattern, x, e2, False, n)
            try:
                self.eval(n.body, e2)
            except ContinueSig:
                pass
            except BreakSig:
                break
        return None

    def ev_While(self, n, env):
        while True:
            c = self.eval(n.cond, env)
            if type(c) is not bool:
                raise err_at(n.cond, f"a while condition must be a bool, got {kind(c)}", "E0407")
            if not c:
                return None
            if self.deadline is not None and time.monotonic() > self.deadline:
                raise TimeoutSig()
            try:
                self.eval(n.body, env)
            except ContinueSig:
                pass
            except BreakSig:
                return None

    def ev_Jump(self, n, env):
        raise BreakSig() if n.word == "break" else ContinueSig()

    def ev_Return(self, n, env):
        raise ReturnSig(None if n.value is None else self.eval(n.value, env))

    # ---------- calls ----------

    def call(self, f, args, node, kwargs=None):
        t = type(f)
        if t is UserFn:
            return self.call_user(f, args, kwargs, node)
        if t is Builtin:
            if kwargs:
                raise err_at(node, f"{f.name} doesn't take named arguments", "E0410")
            n = len(args)
            if n < f.min or (f.max is not None and n > f.max):
                if f.max is None:
                    want = f"at least {f.min}"
                elif f.min == f.max:
                    want = str(f.min)
                else:
                    want = f"{f.min} to {f.max}"
                raise err_at(node, f"{f.name} takes {want} argument(s), got {n}", "E0410")
            if f.effects and self.effects is not None and not f.effects <= self.effects:
                raise self.effect_error(f.effects, f.name, node)
            return f.f(self, args, node)
        if t is Closure:
            if kwargs:
                raise err_at(node, "lambdas don't take named arguments", "E0410")
            if len(args) == 1 and len(f.params) > 1 and type(args[0]) is tuple and len(args[0]) == len(f.params):
                args = list(args[0])  # a lambda with n parameters takes an n-item tuple apart
            if len(args) != len(f.params):
                raise err_at(node, f"this lambda takes {len(f.params)} argument(s), got {len(args)}", "E0410")
            env = Env(f.env)
            for p, v in zip(f.params, args):
                env.vars[p] = v
            if self.depth >= MAX_DEPTH:
                raise err_at(node, f"stack overflow: more than {MAX_DEPTH} nested calls", "E0711")
            self.depth += 1
            saved, self.cur_module = self.cur_module, f.module  # (its effects are its caller's)
            try:
                return self.eval(f.body, env)
            except ReturnSig as r:
                return r.value
            except JabrError as e:
                if e.file is None and f.module:
                    e.file = f.module.file
                raise
            finally:
                self.cur_module = saved
                self.depth -= 1
        if t is Ctor:
            return self.construct(f, args, kwargs, node)
        if t is Bound:
            return self.call(f.fn, [f.first] + list(args), node, kwargs)
        raise err_at(node, f"can't call a {kind(f)} value ({short(f)})", "E0411")

    def effect_error(self, needed, via, node):
        missing = sorted(needed - self.effects)
        all_ = ", ".join(sorted(self.effects | needed))
        return err_at(node, f"fn {self.cur_fn} uses {', '.join(missing)} (via {via}) but doesn't declare it",
                      "E0501", fix=f"add `uses {all_}` to fn {self.cur_fn}")

    def bind_args(self, params, args, kwargs, what, node):
        names = [p.name if isinstance(p, Param) else p[0] for p in params]
        need = sum(not isinstance(p, Param) or p.default is None for p in params)
        if len(args) > len(names):
            count = len(names) if need == len(names) else f"{need} to {len(names)}"
            raise err_at(node, f"{what} takes {count} argument(s), got {len(args)}", "E0410")
        vals = list(args) + [MISSING] * (len(names) - len(args))
        for k, v in kwargs or []:
            if k not in names:
                raise err_at(node, f"{what} has no parameter '{k}'", "E0410", fix=suggest(k, names))
            i = names.index(k)
            if vals[i] is not MISSING:
                raise err_at(node, f"argument '{k}' was given twice", "E0410")
            vals[i] = v
        missing = [names[i] for i, v in enumerate(vals[:need]) if v is MISSING]
        if missing:
            raise err_at(node, f"{what} is missing argument(s): {', '.join(missing)}", "E0410")
        return vals

    def construct(self, c, args, kwargs, node):
        vals = self.bind_args(c.fields, args, kwargs, c.name, node)
        fields = {}
        for (fname, ftype), v in zip(c.fields, vals):
            fields[fname] = self.check(v, ftype, c.ti.module, f"field '{fname}' of {c.name}", node)
        return Struct(c.ti.name, c.name, fields, c.ti)

    def call_user(self, f, args, kwargs, node):
        d, m = f.d, f.module
        vals = self.bind_args(d.params, args, kwargs, f"fn {d.name}", node)
        if self.effects is not None and not f.effset <= self.effects:
            raise self.effect_error(f.effset, d.name, node)
        env = Env(m.env)
        if f.letters is not None:
            env.vars["__letters"] = f.letters
        for p, v in zip(d.params, vals):
            if v is MISSING:
                v = self.default_value(f, p, env, node)
            env.vars[p.name] = self.check(v, p.type, m, f"argument '{p.name}' of {d.name}", node)
        if self.deadline is not None and time.monotonic() > self.deadline:
            raise TimeoutSig()
        if self.depth >= MAX_DEPTH:
            raise err_at(node, f"stack overflow: more than {MAX_DEPTH} nested calls (in fn {d.name})", "E0711",
                         fix="check that the recursion reaches its base case")
        caller_file = self.cur_module.file if self.cur_module else None
        saved = (self.effects, self.cur_fn, self.cur_module)
        self.effects, self.cur_fn, self.cur_module = f.effset, d.name, m
        self.depth += 1
        try:
            for expr, text in d.requires:
                r = self.eval(expr, env)
                if r is not True:
                    self.contract_fail("requires", text, r, d, env, node, "E0301", caller_file)
            try:
                result = self.eval(d.body, env)
            except ReturnSig as r:
                result = r.value
            except PropagateSig as p:
                if isinstance(d.ret, TResult) and is_result(p.value):
                    result = p.value
                elif isinstance(d.ret, TOpt) and p.value is None:
                    result = None
                else:
                    what, needs = ("an error", "`T ! E`") if is_result(p.value) else ("none", "an optional `T?`")
                    raise err_at(p.node, f"`?` passed {what} up, but fn {d.name} doesn't return {needs}", "E0702",
                                 fix="change the return type, or handle the value with `match`")
            result = self.check_return(result, d, m)
            if d.ensures and not getattr(d, "proven", False):  # proven contracts need no runtime check
                rv = result
                if is_result(result):
                    rv = result.fields["value"] if result.ctor == "Ok" else MISSING
                if rv is not MISSING:
                    env2 = Env(env)
                    env2.vars["result"] = rv
                    for expr, text in d.ensures:
                        r = self.eval(expr, env2)
                        if r is not True:
                            self.contract_fail("ensures", text, r, d, env2, expr, "E0302", None)
            return result
        except JabrError as e:
            if e.file is None:
                e.file = m.file
            if len(e.trace) < 15:
                e.trace.append(f"fn {d.name}")
            raise
        finally:
            self.effects, self.cur_fn, self.cur_module = saved
            self.depth -= 1

    def default_value(self, f, p, env, node):
        """What parameter p is when a call leaves it out. It counts as part of f, and can use the
        parameters before p (in env)."""
        d, m = f.d, f.module
        if self.depth >= MAX_DEPTH:
            raise err_at(node, f"stack overflow: more than {MAX_DEPTH} nested calls (in fn {d.name})", "E0711",
                         fix="check that the recursion reaches its base case")
        here = Env(m.env)
        here.vars.update(env.vars)  # (a lambda in it doesn't see the parameters after p)
        saved = (self.effects, self.cur_fn, self.cur_module)
        self.effects, self.cur_fn, self.cur_module = f.effset, d.name, m
        self.depth += 1
        try:
            return self.eval(p.default[0], here)
        except JabrError as e:
            if e.file is None:
                e.file = m.file
            if len(e.trace) < 15:
                e.trace.append(f"fn {d.name}")
            raise
        finally:
            self.effects, self.cur_fn, self.cur_module = saved
            self.depth -= 1

    def contract_fail(self, which, text, r, d, env, node, code, caller_file):
        if type(r) is not bool:
            raise err_at(node, f"`{which}` in fn {d.name} must be a bool expression, got {kind(r)}", "E0304")
        values = {p.name: short(env.lookup(p.name)) for p in d.params}
        if which == "ensures":
            values["result"] = short(env.lookup("result"))
            fix = f"fn {d.name} returned a value that breaks `{text}`; fix the body or the contract"
        else:
            fix = f"the caller must pass values where `{text}` is true"
        e = err_at(node, f"{which} failed for fn {d.name}: {text}", code, fix=fix, extra={"values": values} if values else None)
        if caller_file:
            e.file = caller_file
        raise e

    def check_return(self, result, d, m):
        T, ctx = d.ret or TName("none"), f"return value of fn {d.name}"
        if isinstance(T, TResult):
            if is_result(result):
                return self.check(result, T, m, ctx, d)
            if type(result) is Struct and isinstance(T.err, TName) and result.tname == T.err.name:
                return err(result)
            return ok(self.check(result, T.ok, m, ctx, d))
        return self.check(result, T, m, ctx, d)

    # ---------- runtime type checks ----------

    def find_type(self, name, m, node):
        ti = (m.types.get(name) if m else None) or self.prelude_types.get(name)
        if ti is None:
            known = list(PRIMITIVE_TYPES) + list(m.types if m else []) + list(self.prelude_types)
            raise err_at(node, f"unknown type '{name}'", "E0404", fix=suggest(name, known))
        return ti

    def type_error(self, v, T, ctx, node):
        return err_at(node, f"{ctx}: expected {fmt_type(T)}, got {kind(v)} {short(v)}", "E0401")

    def check(self, v, T, m, ctx, node):
        cls = type(T)
        tv = type(v)
        if cls is TName:
            n = T.name
            if n == "int":
                if tv is int:
                    return v
            elif n == "float":
                if tv is float:
                    return v
                if tv is int:
                    return float(v)
            elif n == "bool":
                if tv is bool:
                    return v
            elif n == "str":
                if tv is str:
                    return v
            elif n == "none":
                if v is None:
                    return v
            elif n == "any":
                return v
            elif n == "bytes":
                if tv is bytes:
                    return v
            elif is_letter(n):
                return v
            else:
                ti = self.find_type(n, m, T)
                if ti.kind == "alias":
                    v2 = self.check(v, ti.base, ti.module, ctx, node)
                    if ti.refine is not None:
                        expr, text = ti.refine
                        e = Env(ti.module.env)
                        e.vars["it"] = v2
                        r = self.eval(expr, e)
                        if r is not True:
                            raise err_at(node, f"{ctx}: {short(v2)} is not a valid {n} (needs `{text}`)", "E0303",
                                         fix=f"{n} is defined as `{fmt_type(ti.base)} where {text}`")
                    return v2
                if tv is Struct and v.tname == n:
                    return v
            raise self.type_error(v, T, ctx, node)
        if cls is TList:
            if tv is list:
                return [self.check(x, T.elem, m, ctx, node) for x in v]
        elif cls is TOpt:
            if v is None:
                return None
            return self.check(v, T.inner, m, ctx, node)
        elif cls is TMap:
            if tv is dict:
                return {self.check(k, T.key, m, ctx, node): self.check(x, T.value, m, ctx, node)
                        for k, x in v.items()}
        elif cls is TTuple:
            if tv is tuple and len(v) == len(T.items):
                return tuple(self.check(x, t, m, ctx, node) for x, t in zip(v, T.items))
        elif cls is TResult:
            if is_result(v):
                if v.ctor == "Ok":
                    return ok(self.check(v.fields["value"], T.ok, m, ctx, node))
                return err(self.check(v.fields["error"], T.err, m, ctx, node))
        elif cls is TFn:
            if isinstance(v, Fn):
                return v
        elif cls is TKnown:
            if tv is Struct and v.tname == T.ti.name:
                return v
        raise self.type_error(v, T, ctx, node)
