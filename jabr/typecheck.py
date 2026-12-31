"""Static type checker (Phase 2): finds type errors before any code runs.

How it works
- Function signatures are written out, so every function is checked on its own.
- Inside a function, types are inferred: `let x = ...` needs no annotation, and lambda
  parameters get their types from where the lambda is used (`map`, `where`, ...).
  Inference uses unification with type variables, like ML or Rust.
- Checking is bidirectional: an expected type flows down into `if`, `match`, blocks and
  lambdas, so `fn f() -> int ! E` can return an `int` from one branch and an `E` from another.
- `match` must cover every case of a sum type, `Result` or `bool`, or have a `_` arm.
- Where it can't be sure (values of unknown type), it stays quiet; the runtime checks remain.

Error codes match the runtime ones, so the same fix advice applies.
"""

from .errors import JabrError
from .lexer import Lexer
from .nodes import (
    Assign, Attr, Binary, Block, Call, FnDef, For, If, Index, Jump, Lambda, Let, ListLit, Lit,
    MapLit, Match, Name, Pipe, PBind, PCtor, PGuard, PList, PLit, PTuple, PWild, Return, Str, TFn, TList,
    TKnown, TMap, TName, TOpt, TResult, Try, TTuple, TupleLit, TypeDef, Unary, While, With,
    required_params,
    fn_letters, is_letter,
)
from .values import Builtin, Ctor, ModuleVal, Struct, UserFn, show


# ---------- types ----------

class Ty:
    __slots__ = ()


class Prim(Ty):
    __slots__ = ("name",)

    def __init__(self, name):
        self.name = name


INT, FLOAT, BOOL, STR, NONE, BYTES = (Prim(n) for n in ("int", "float", "bool", "str", "none", "bytes"))
PRIMS = {p.name: p for p in (INT, FLOAT, BOOL, STR, NONE, BYTES)}


class AnyT(Ty):
    __slots__ = ()


ANY = AnyT()


class Var(Ty):
    __slots__ = ("id", "numeric")

    def __init__(self, id_, numeric=False):
        self.id, self.numeric = id_, numeric


class ParamT(Ty):
    """A type letter of the generic function being checked: it could be any type (`n`: any number)."""
    __slots__ = ("name", "numeric")

    def __init__(self, name):
        self.name, self.numeric = name, name == "n"


class ListT(Ty):
    __slots__ = ("elem",)

    def __init__(self, elem):
        self.elem = elem


class MapT(Ty):
    __slots__ = ("key", "value")

    def __init__(self, key, value):
        self.key, self.value = key, value


class TupleT(Ty):
    __slots__ = ("items",)

    def __init__(self, items):
        self.items = items


class OptT(Ty):
    __slots__ = ("inner",)

    def __init__(self, inner):
        self.inner = inner


class ResT(Ty):
    __slots__ = ("ok", "err")

    def __init__(self, ok, err):
        self.ok, self.err = ok, err


class FnT(Ty):
    __slots__ = ("params", "ret", "names", "label", "letters", "required")

    def __init__(self, params, ret, names=None, label="this function", letters=(), required=None):
        self.required = len(params) if required is None else required  # (the rest have defaults)
        self.params, self.ret, self.names, self.label = params, ret, names, label
        self.letters = letters  # of a generic function: its ParamTs (see use_fn)


class NamedT(Ty):
    __slots__ = ("ti",)

    def __init__(self, ti):
        self.ti = ti


class BuiltinRef(Ty):
    __slots__ = ("name",)

    def __init__(self, name):
        self.name = name


class CtorT(Ty):
    __slots__ = ("ctor",)

    def __init__(self, ctor):
        self.ctor = ctor


class ModT(Ty):
    __slots__ = ("module",)

    def __init__(self, module):
        self.module = module


# ---------- builtin signatures ----------
# Single lowercase letters are type variables; `n` must be a number. Several strings = overloads.

SIGS = {
    "read_line": ["() -> str?"], "now": ["() -> float"], "random": ["() -> float"],
    "read_file": ["(str) -> str ! IoErr"], "write_file": ["(str, str) -> none ! IoErr"],
    "append_file": ["(str, str) -> none ! IoErr"], "file_exists": ["(str) -> bool"],
    "list_dir": ["(str) -> [str] ! IoErr"], "args": ["() -> [str]"], "env": ["(str) -> str?"],
    "parse_json": ["(str) -> Json ! JsonErr"], "to_json": ["(Json) -> str"],
    "json_get": ["(Json, str) -> Json"],
    "http_get": ["(str) -> str ! HttpErr"], "http_post": ["(str, str) -> str ! HttpErr"],
    "str": ["(a) -> str"], "int": ["(a) -> int"], "float": ["(a) -> float"], "type_of": ["(a) -> str"],
    "len": ["(a) -> int"],
    "range": ["(int) -> [int]", "(int, int) -> [int]", "(int, int, int) -> [int]"],
    "map": ["([a], a -> b) -> [b]"],
    "where": ["([a], a -> bool) -> [a]"],
    "sort": ["([a]) -> [a]"], "sort_desc": ["([a]) -> [a]"],
    "sort_by": ["([a], a -> b) -> [a]"], "sort_desc_by": ["([a], a -> b) -> [a]"],
    "count_by": ["([a]) -> {a: int}", "([a], a -> b) -> {b: int}"],
    "group_by": ["([a], a -> b) -> {b: [a]}"],
    "take": ["([a], int) -> [a]"], "skip": ["([a], int) -> [a]"],
    "first": ["([a]) -> a?"], "last": ["([a]) -> a?"],
    "sum": ["([n]) -> n"],
    "count": ["([a]) -> int", "([a], a -> bool) -> int"],
    "any": ["([a], a -> bool) -> bool"], "all": ["([a], a -> bool) -> bool"],
    "find": ["([a], a -> bool) -> a?"],
    "reduce": ["([a], b, (b, a) -> b) -> b"],
    "zip": ["([a], [b]) -> [(a, b)]"], "enumerate": ["([a]) -> [(int, a)]"],
    "flat": ["([[a]]) -> [a]"], "reverse": ["(a) -> a"], "unique": ["([a]) -> [a]"],
    "min": ["([a]) -> a", "(n, n) -> n"], "max": ["([a]) -> a", "(n, n) -> n"],
    "join": ["([str]) -> str", "([str], str) -> str"],
    "contains": ["(a, b) -> bool"], "is_empty": ["(a) -> bool"],
    "keys": ["({k: v}) -> [k]"], "values": ["({k: v}) -> [v]"], "items": ["({k: v}) -> [(k, v)]"],
    "to_map": ["([(k, v)]) -> {k: v}"], "somes": ["([a?]) -> [a]"],
    "get": ["({k: v}, k) -> v?", "([a], int) -> a?", "(str, int) -> str?"],
    "put": ["({k: v}, k, v) -> {k: v}"], "remove": ["({k: v}, k) -> {k: v}"],
    "lower": ["(str) -> str"], "upper": ["(str) -> str"], "trim": ["(str) -> str"],
    "split": ["(str) -> [str]", "(str, str) -> [str]"],
    "replace": ["(str, str, str) -> str"],
    "starts_with": ["(str, str) -> bool"], "ends_with": ["(str, str) -> bool"],
    "chars": ["(str) -> [str]"], "lines": ["(str) -> [str]"],
    "is_digits": ["(str) -> bool"], "is_letters": ["(str) -> bool"],
    "abs": ["(n) -> n"], "round": ["(n) -> int", "(n, int) -> float"],
    "floor": ["(n) -> int"], "ceil": ["(n) -> int"], "sqrt": ["(n) -> float"],
    "pow": ["(n, n) -> n"], "div": ["(int, int) -> int"],
    "Ok": ["(a) -> a ! b"], "Err": ["(e) -> b ! e"],
    "unwrap_or": ["(a ! e, a) -> a", "(a?, a) -> a"], "unwrap": ["(a ! e) -> a", "(a?) -> a"],
    "assert": ["(bool) -> none", "(bool, str) -> none"], "panic": ["(a) -> any"],
}
_PARSED = {}


def sigs_for(name):
    if name not in _PARSED:
        from .parser import Parser
        out = []
        for s in SIGS.get(name, []):
            t = Parser(Lexer(s).tokenize(), s).parse_type()
            out.append((s, t))
        _PARSED[name] = out
    return _PARSED[name]


LETTER_FIX = ("`{0}` can be any type: use the letter `n` for numbers, "
              "or take a function that does this (`less: (a, a) -> bool`)")
PARAM_FIX = "`{0}` is whatever type the caller uses, so only a value that has type `{0}` fits here"
OPT_FIX = "this value might be none: handle it with `?`, `match`, or unwrap_or(value, default)"


class Scope:
    __slots__ = ("vars", "parent")

    def __init__(self, parent=None):
        self.vars = {}
        self.parent = parent

    def lookup(self, name):
        s = self
        while s is not None:
            if name in s.vars:
                return s.vars[name]
            s = s.parent
        return None

    def names(self):
        out, s = set(), self
        while s is not None:
            out.update(s.vars)
            s = s.parent
        return out


LAMBDA_LOOP_FIX = ("a lambda is a function of its own, so it can't leave the loop around it: "
                   "use a `for` loop instead of the lambda")
STATEMENTS = (Let, Assign, For, While)


def typecheck(interp, m):
    return Checker(interp, m).run()


KEY_FIX = "use int, float, str, bool, a tuple of those or a record as the key"


class Checker:
    def __init__(self, interp, m):
        self.I = interp
        self.m = m
        self.subst = {}
        self.errors = []
        self.next_id = 0
        self.no_ret = None  # "return value of fn f" while checking a fn without a result type
        self.loop = None  # "loop" in a loop, "lambda" in a lambda in a loop
        self.ret = None  # expected return type of the current fn; None at top level
        self.fn_name = None
        self._fn_cache = {}
        self.letters = {}  # the type letters of the current fn: name -> ParamT
        self.uses = []  # (node, types) of each use of a generic function, in the order found
        self.keys = []  # (node, type) of map keys, checked at the end when every type is known

    # ---------- errors ----------

    def err(self, node, msg, code, fix=None):
        self.errors.append(JabrError(msg, getattr(node, "line", 0), getattr(node, "col", 0), code, fix=fix))
        return ANY

    def mismatch(self, node, ctx, expected, actual, code="E0401"):
        fix = OPT_FIX if type(self.prune(actual)) is OptT and type(self.prune(expected)) is not OptT else None
        if type(self.prune(expected)) is ParamT:
            fix = PARAM_FIX.format(self.fmt(expected))
        if ctx == self.no_ret:
            fix = f"say what it returns: `-> {self.fmt(actual)}` after the parameters"
        return self.err(node, f"{ctx}: expected {self.fmt(expected)}, got {self.fmt(actual)}", code, fix)

    def suggest(self, name, options):
        from .interp import suggest
        return suggest(name, options)

    # ---------- substitution ----------

    def fresh(self, numeric=False):
        self.next_id += 1
        return Var(self.next_id, numeric)

    def prune(self, t):
        while type(t) is Var and t.id in self.subst:
            t = self.subst[t.id]
        return t

    def snapshot(self):
        return dict(self.subst), len(self.errors), len(self.keys)

    def restore(self, snap):
        self.subst = dict(snap[0])
        del self.errors[snap[1]:]
        del self.keys[snap[2]:]

    def check_keys(self):
        for node, t in self.keys:
            if self.holds_container(t):
                self.err(node, f"a map key can't be or hold a list or a map, got {self.fmt(t)}", "E0412", fix=KEY_FIX)

    def holds_container(self, t):
        t = self.prune(t)
        if type(t) is TupleT:
            return any(self.holds_container(x) for x in t.items)
        if type(t) is OptT:
            return self.holds_container(t.inner)
        return type(t) in (ListT, MapT)

    def fmt(self, t):
        t = self.prune(t)
        c = type(t)
        if c is Prim:
            return t.name
        if c is AnyT:
            return "any"
        if c is Var:
            return "number" if t.numeric else "?"
        if c is ParamT:
            return t.name
        if c is ListT:
            return f"[{self.fmt(t.elem)}]"
        if c is MapT:
            return f"{{{self.fmt(t.key)}: {self.fmt(t.value)}}}"
        if c is TupleT:
            return "(" + ", ".join(self.fmt(x) for x in t.items) + ")"
        if c is OptT:
            return f"{self.fmt(t.inner)}?"
        if c is ResT:
            return f"{self.fmt(t.ok)} ! {self.fmt(t.err)}"
        if c is FnT:
            return "(" + ", ".join(self.fmt(x) for x in t.params) + ") -> " + self.fmt(t.ret)
        if c is NamedT:
            return t.ti.name
        if c is BuiltinRef:
            return f"fn {t.name}"
        if c is CtorT:
            return f"fn {t.ctor.name}"
        if c is ModT:
            return "module"
        return "?"

    def occurs(self, v, t):
        t = self.prune(t)
        if t is v:
            return True
        c = type(t)
        if c is ListT:
            return self.occurs(v, t.elem)
        if c is MapT:
            return self.occurs(v, t.key) or self.occurs(v, t.value)
        if c is TupleT:
            return any(self.occurs(v, x) for x in t.items)
        if c is OptT:
            return self.occurs(v, t.inner)
        if c is ResT:
            return self.occurs(v, t.ok) or self.occurs(v, t.err)
        if c is FnT:
            return any(self.occurs(v, x) for x in t.params) or self.occurs(v, t.ret)
        return False

    def bind(self, v, t):
        if type(t) is Var:
            if v.numeric:
                t.numeric = True
            self.subst[v.id] = t
            return True
        if self.occurs(v, t):
            return False
        if v.numeric and t is not INT and t is not FLOAT and t is not ANY and not (type(t) is ParamT and t.numeric):
            return False
        self.subst[v.id] = t
        return True

    def unify(self, a, b):
        a, b = self.prune(a), self.prune(b)
        if a is b or a is ANY or b is ANY:
            return True
        if type(a) is Var:
            return self.bind(a, b)
        if type(b) is Var:
            return self.bind(b, a)
        ta, tb = type(a), type(b)
        if ta in (BuiltinRef, CtorT) or tb in (BuiltinRef, CtorT):
            fa, fb = self.as_fn(a, b), self.as_fn(b, a)
            return fa is not None and fb is not None and self.unify(fa, fb)
        if ta is not tb:
            return False
        if ta is Prim:
            return {a.name, b.name} == {"int", "float"}
        if ta is ListT:
            return self.unify(a.elem, b.elem)
        if ta is MapT:
            return self.unify(a.key, b.key) and self.unify(a.value, b.value)
        if ta is TupleT:
            return len(a.items) == len(b.items) and all(self.unify(x, y) for x, y in zip(a.items, b.items))
        if ta is OptT:
            return self.unify(a.inner, b.inner)
        if ta is ResT:
            return self.unify(a.ok, b.ok) and self.unify(a.err, b.err)
        if ta is FnT:
            return (len(a.params) == len(b.params)
                    and all(self.unify(x, y) for x, y in zip(a.params, b.params))
                    and self.unify(a.ret, b.ret))
        if ta is NamedT:
            return a.ti is b.ti
        if ta is ParamT:
            return a.name == b.name
        if ta is ModT:
            return a.module is b.module
        return False

    def accepts(self, expected, actual, wrap=False):
        """Can a value of type `actual` be used where `expected` is wanted?"""
        e, a = self.prune(expected), self.prune(actual)
        if e is ANY or a is ANY:
            return True
        if type(e) is Prim and type(a) is Prim:
            return e is a or (e is FLOAT and a is INT)
        if (a is INT and type(e) is ParamT and e.numeric) or (e is FLOAT and type(a) is ParamT and a.numeric):
            return True
        if type(e) is OptT and type(a) not in (OptT, Var):
            return a is NONE or self.accepts(e.inner, a)
        if wrap and type(e) is ResT and type(a) not in (ResT, Var):
            snap = self.snapshot()
            if self.accepts(e.ok, a):
                return True
            self.restore(snap)
            return self.accepts(e.err, a)
        return self.unify(e, a)

    # ---------- converting written types ----------

    def to_type(self, node, module, tvars=None):
        if node is None:
            return ANY
        c = type(node)
        if c is TName:
            n = node.name
            if tvars is not None and len(n) == 1 and n.islower():
                if n not in tvars:
                    tvars[n] = self.fresh(numeric=(n == "n"))
                return tvars[n]
            if n in PRIMS:
                return PRIMS[n]
            if n == "any":
                return ANY
            if is_letter(n):
                return self.letters.get(n, ANY)  # one it doesn't have is reported separately
            ti = (module.types.get(n) if module is not None else None) or self.I.prelude_types.get(n)
            if ti is None and module is self.m:
                ti = self.m.types.get(n)
            if ti is None:
                return ANY  # unknown types are reported separately
            if ti.kind == "alias":
                return self.to_type(ti.base, ti.module)
            return NamedT(ti)
        if c is TList:
            return ListT(self.to_type(node.elem, module, tvars))
        if c is TMap:
            key = self.to_type(node.key, module, tvars)
            if module is self.m:
                self.keys.append((node.key, key))
            return MapT(key, self.to_type(node.value, module, tvars))
        if c is TOpt:
            return OptT(self.to_type(node.inner, module, tvars))
        if c is TResult:
            return ResT(self.to_type(node.ok, module, tvars), self.to_type(node.err, module, tvars))
        if c is TTuple:
            return TupleT([self.to_type(x, module, tvars) for x in node.items])
        if c is TFn:
            return FnT([self.to_type(x, module, tvars) for x in node.params], self.to_type(node.ret, module, tvars))
        return ANY

    def fn_type(self, d, module):
        key = id(d)
        if key not in self._fn_cache:
            saved = self.letters
            self.letters = {x: ParamT(x) for x in fn_letters(d)}
            self._fn_cache[key] = FnT([self.to_type(p.type, module) for p in d.params],
                                      self.to_type(d.ret, module) if d.ret is not None else NONE,
                                      [p.name for p in d.params], f"fn {d.name}", tuple(self.letters.values()),
                                      required_params(d))
            self.letters = saved
        return self._fn_cache[key]

    def use_fn(self, t, node):
        """The type of a function where it's used: a generic one's letters can be anything here."""
        if type(t) is not FnT or not t.letters:
            return t
        new = {p.name: self.fresh(p.numeric) for p in t.letters}
        self.uses.append((node, list(new.values())))

        def go(t):
            c = type(t)
            if c is ParamT:
                return new[t.name]
            if c is ListT:
                return ListT(go(t.elem))
            if c is MapT:
                m = MapT(go(t.key), go(t.value))
                if not self.holds_container(t.key):  # (else the signature has the error)
                    self.keys.append((node, m.key))
                return m
            if c is TupleT:
                return TupleT([go(x) for x in t.items])
            if c is OptT:
                return OptT(go(t.inner))
            if c is ResT:
                return ResT(go(t.ok), go(t.err))
            if c is FnT:
                return FnT([go(x) for x in t.params], go(t.ret), t.names, t.label, (), t.required)
            return t

        return go(t)

    def written(self, t):
        """An inferred type as a written one, for the interpreter (see Interp.copy_of)."""
        t = self.prune(t)
        c = type(t)
        if c in (BuiltinRef, CtorT):
            t = self.as_fn(t)
            c = type(t)
        if c in (Prim, ParamT):
            return TName(t.name)
        if c is Var:
            return TName("int")  # nothing says what it is, so it makes no difference
        if c is ListT:
            return TList(self.written(t.elem))
        if c is MapT:
            return TMap(self.written(t.key), self.written(t.value))
        if c is TupleT:
            return TTuple([self.written(x) for x in t.items])
        if c is OptT:
            return TOpt(self.written(t.inner))
        if c is ResT:
            return TResult(self.written(t.ok), self.written(t.err))
        if c is FnT:
            return TFn([self.written(x) for x in t.params], self.written(t.ret))
        if c is NamedT:
            return TKnown(t.ti)
        return TName("any")

    def ctor_fn(self, ctor):
        ti = ctor.ti
        return FnT([self.to_type(t, ti.module) for _, t in ctor.fields], NamedT(ti),
                   [n for n, _ in ctor.fields], ctor.name)

    def sig_fn(self, sig_node):
        return self.to_type(sig_node, None, {})

    def as_fn(self, t, other=None):
        t = self.prune(t)
        if type(t) is FnT:
            return t
        if type(t) is CtorT:
            return self.ctor_fn(t.ctor)
        if type(t) is BuiltinRef:
            sigs = sigs_for(t.name)
            if not sigs:
                return None
            other = self.prune(other) if other is not None else None
            if type(other) is FnT:
                # an overloaded builtin passed as a function (`map unwrap`): the first form
                # whose parameters fit, else the first with the right number of parameters
                same = [s for _, s in sigs if len(s.params) == len(other.params)]
                for s in same:
                    snap = self.snapshot()
                    f = self.sig_fn(s)
                    if all(self.unify(p, q) for p, q in zip(f.params, other.params)):
                        self.restore(snap)
                        return self.sig_fn(s)
                    self.restore(snap)
                if same:
                    return self.sig_fn(same[0])
            return self.sig_fn(sigs[0][1])
        return None

    def type_of_value(self, v):
        if isinstance(v, UserFn):
            return self.fn_type(v.d, v.module)
        if isinstance(v, Builtin):
            return BuiltinRef(v.name)
        if isinstance(v, Ctor):
            return CtorT(v)
        if isinstance(v, Struct):
            return NamedT(v.ti) if v.ti is not None else ANY
        if isinstance(v, ModuleVal):
            return ModT(v.module)
        return ANY

    def min_arity(self, t):
        t = self.prune(t)
        if type(t) is FnT:
            return max(t.required, 1) if t.params else 0
        if type(t) is CtorT:
            return len(t.ctor.fields)
        if type(t) is BuiltinRef:
            if t.name == "print":
                return 0
            sigs = sigs_for(t.name)
            return min(len(s.params) for _, s in sigs) if sigs else 1
        return -1

    def is_callable(self, t):
        return type(self.prune(t)) in (FnT, CtorT, BuiltinRef, Var, AnyT)

    # ---------- entry point ----------

    def run(self):
        self.callee = None
        builtin_scope = Scope()
        for name, v in self.I.globals.vars.items():
            builtin_scope.vars[name] = (self.type_of_value(v), False)
        mod = Scope(builtin_scope)
        for name, v in self.m.env.vars.items():
            mod.vars[name] = (self.type_of_value(v), False)
        self.mod_scope = mod

        for item in self.m.ast.items:
            if isinstance(item, TypeDef):  # (for the map types in it)
                for _, fields in [(None, item.fields or [])] + list(item.variants or []):
                    for _, t in fields:
                        self.to_type(t, self.m)
                self.to_type(item.base, self.m)
            if isinstance(item, TypeDef) and item.refine is not None:
                sc = Scope(mod)
                sc.vars["it"] = (self.to_type(item.base, self.m), False)
                self.check_bool(item.refine[0], sc, f"the `where` rule of type {item.name}", "E0304")

        for s in self.m.stmts:
            self.infer(s, mod)
        for item in self.m.ast.items:
            if isinstance(item, FnDef):
                self.check_fn(item)
        for t in self.m.tests:
            self.ret, self.fn_name = None, None
            self.check(t.body, BOOL, Scope(mod), f'the last line of test "{t.name}"')

        self.check_keys()
        for node, types in self.uses:  # (one checked twice: the last time counts)
            node.targs = [self.written(t) for t in types]
        seen, out = set(), []
        for e in self.errors:
            key = (e.line, e.col, e.code, e.msg)
            if key not in seen:
                seen.add(key)
                out.append(e)
        return out

    def check_fn(self, d):
        ft = self.fn_type(d, self.m)
        self.letters = {p.name: p for p in ft.letters}
        sc = Scope(self.mod_scope)
        for p, pt in zip(d.params, ft.params):
            if p.default is not None:  # (it can use the parameters before it)
                self.check(p.default[0], pt, sc, f"default value of '{p.name}'")
            sc.vars[p.name] = (pt, False)
        self.ret, self.fn_name = ft.ret, d.name
        for expr, _ in d.requires:
            self.check_bool(expr, sc, "requires", "E0304")
        if d.ensures:
            rsc = Scope(sc)
            r = self.prune(ft.ret)
            rsc.vars["result"] = (r.ok if type(r) is ResT else r, False)
            for expr, _ in d.ensures:
                self.check_bool(expr, rsc, "ensures", "E0304")
        # (a fn that doesn't say what it returns gives none)
        self.no_ret = f"return value of fn {d.name}" if d.ret is None else None
        self.check(d.body, ft.ret, sc, f"return value of fn {d.name}", ret=True)
        self.ret, self.fn_name, self.no_ret = None, None, None
        self.letters = {}

    def check_bool(self, expr, sc, ctx, code):
        t = self.infer(expr, sc)
        if not self.accepts(BOOL, t):
            self.err(expr, f"{ctx} must be a bool, got {self.fmt(t)}", code,
                     fix="compare explicitly, e.g. `len(xs) > 0`" if code == "E0407" else None)

    def define(self, sc, name, t, mutable, node):
        if name in sc.vars:
            self.err(node, f"'{name}' is already defined in this block", "E0603",
                     fix=f"pick a new name, or declare it once with `var` and assign with `{name} = ...`")
        sc.vars[name] = (t, mutable)

    # ---------- checking against an expected type ----------

    def check(self, e, expected, sc, ctx, ret=False):
        c = type(e)
        if c is If:
            self.check_bool(e.cond, sc, "an if condition", "E0407")
            self.check(e.then, expected, sc, ctx, ret)
            if e.else_ is not None:
                self.check(e.else_, expected, sc, ctx, ret)
            elif not self.accepts(expected, NONE):
                self.err(e, f"{ctx}: this `if` has no `else`, so it can give none; expected {self.fmt(expected)}",
                         "E0401", fix="add an `else` branch")
            return
        if c is Match:
            st = self.infer(e.subject, sc)
            for pat, body in e.arms:
                asc = Scope(sc)
                self.bind_pattern(pat, self.arm_type(st, e, pat), asc)
                self.check(body, expected, asc, ctx, ret)
            self.check_exhaustive(e, st)
            return
        if c is Block:
            bsc = Scope(sc)
            if not e.stmts:
                return
            for s in e.stmts[:-1]:
                self.infer(s, bsc)
            last = e.stmts[-1]
            if isinstance(last, STATEMENTS):
                self.infer(last, bsc)
                if not self.accepts(expected, NONE):
                    self.err(last, f"{ctx}: the block ends with a statement, so it gives none; "
                                   f"expected {self.fmt(expected)}", "E0401")
            elif isinstance(last, (Return, Jump)):
                self.infer(last, bsc)
            else:
                self.check(last, expected, bsc, ctx, ret)
            return
        if c is Lambda:
            exp = self.prune(expected)
            if type(exp) is FnT and len(exp.params) == 1 and len(e.params) > 1:
                # a lambda with n parameters where a one-argument function is expected takes an
                # n-item tuple apart: `items(m) | map ((k, v) -> ...)`
                parts = [self.fresh() for _ in e.params]
                if self.unify(exp.params[0], TupleT(parts)):
                    exp = FnT(parts, exp.ret)
            if type(exp) is FnT and len(exp.params) == len(e.params):
                lsc = Scope(sc)
                for name, pt in zip(e.params, exp.params):
                    lsc.vars[name] = (pt, False)
                saved = self.ret, self.loop
                self.ret, self.loop = exp.ret, self.loop and "lambda"
                self.check(e.body, exp.ret, lsc, "the lambda's result", ret=True)
                self.ret, self.loop = saved
                return
        if c is ListLit and type(self.prune(expected)) is ListT:
            elem = self.prune(expected).elem
            for item in e.items:
                self.check(item, elem, sc, f"{ctx} (list item)")
            return
        if c is TupleLit and type(self.prune(expected)) is TupleT and len(self.prune(expected).items) == len(e.items):
            for item, t in zip(e.items, self.prune(expected).items):
                self.check(item, t, sc, ctx)
            return
        t = self.infer(e, sc)
        if not self.accepts(expected, t, wrap=ret):
            self.mismatch(e, ctx, expected, t)

    # ---------- inference ----------

    def infer(self, e, sc):
        return getattr(self, "i_" + type(e).__name__)(e, sc)

    def i_Lit(self, e, sc):
        v = e.value
        if v is None:
            return NONE
        if type(v) is bool:
            return BOOL
        if type(v) is int:
            return INT
        if type(v) is float:
            return FLOAT
        return STR

    def i_Str(self, e, sc):
        for p in e.parts:
            if type(p) is not str:
                self.infer(p, sc)
        return STR

    def i_Name(self, e, sc):
        entry = sc.lookup(e.id)
        if entry is None:
            return self.err(e, f"unknown name '{e.id}'", "E0601", fix=self.suggest(e.id, sc.names()))
        return self.as_value(self.use_fn(entry[0], e), e)

    def i_callee(self, e, sc):
        self.callee = e
        return self.infer(e, sc)

    def as_value(self, t, node):
        """The type of a name: a function that isn't called right there takes all its arguments."""
        if type(t) is FnT and t.required < len(t.params) and node is not self.callee:
            return FnT(t.params, t.ret, t.names, t.label, t.letters)
        return t

    def i_ListLit(self, e, sc):
        if not e.items:
            return ListT(self.fresh())
        t = self.infer(e.items[0], sc)
        for item in e.items[1:]:
            u = self.infer(item, sc)
            if not self.unify(t, u):
                self.err(item, f"list items must all have one type: {self.fmt(t)} and {self.fmt(u)}", "E0401",
                         fix="use a tuple for mixed values, or a sum type")
        return ListT(t)

    def i_MapLit(self, e, sc):
        if not e.pairs:
            return MapT(self.fresh(), self.fresh())
        k = self.infer(e.pairs[0][0], sc)
        self.keys.append((e.pairs[0][0], k))
        v = self.infer(e.pairs[0][1], sc)
        for ke, ve in e.pairs[1:]:
            k2, v2 = self.infer(ke, sc), self.infer(ve, sc)
            if not self.unify(k, k2):
                self.err(ke, f"map keys must all have one type: {self.fmt(k)} and {self.fmt(k2)}", "E0401")
            if not self.unify(v, v2):
                self.err(ve, f"map values must all have one type: {self.fmt(v)} and {self.fmt(v2)}", "E0401")
        return MapT(k, v)

    def i_TupleLit(self, e, sc):
        return TupleT([self.infer(x, sc) for x in e.items])

    def i_Lambda(self, e, sc):
        lsc = Scope(sc)
        params = []
        for name in e.params:
            v = self.fresh()
            lsc.vars[name] = (v, False)
            params.append(v)
        saved = self.ret, self.loop
        self.ret, self.loop = self.fresh(), self.loop and "lambda"
        body = self.infer(e.body, lsc)
        self.ret, self.loop = saved
        return FnT(params, body)

    # ----- calls -----

    def i_Call(self, e, sc):
        items = [("e", a, sc) for a in e.args]
        kwargs = [(k, a, sc) for k, a in e.kwargs]
        fn = e.fn
        if type(fn) is Attr and type(fn.name) is str:
            ot = self.infer(fn.obj, sc)
            o = self.prune(ot)
            if type(o) is ModT:
                return self.call(self.module_member(o, fn), items, kwargs, e, fn.name)
            if type(o) is NamedT:
                ft = self.field_type(o, fn.name, fn, quiet=True)
                if ft is not None:
                    return self.call(ft, items, kwargs, e, fn.name)
            fn.as_fn = type(o) not in (AnyT, Var)
            entry = sc.lookup(fn.name)
            if entry is None or not self.is_callable(entry[0]):
                self.attr_missing(o, fn, sc)
                for it in items:
                    self.item_type(it)
                return ANY
            return self.call(self.use_fn(entry[0], fn), [("t", ot, fn.obj)] + items, kwargs, e, fn.name)
        ft = self.i_callee(fn, sc)
        name = fn.id if type(fn) is Name else "this function"
        return self.call(ft, items, kwargs, e, name)

    def i_Pipe(self, e, sc):
        lt = self.infer(e.left, sc)
        ft = self.i_callee(e.fn, sc)
        name = e.fn.id if type(e.fn) is Name else "this function"
        items = [("t", lt, e.left)] + [("e", a, sc) for a in e.args]
        return self.call(ft, items, [], e, name)

    def item_type(self, item):
        if item[0] == "t":
            return item[1]
        return self.infer(item[1], item[2])

    def check_item(self, item, expected, ctx):
        if item[0] == "e":
            self.check(item[1], expected, item[2], ctx)
        elif not self.accepts(expected, item[1]):
            self.mismatch(item[2], ctx, expected, item[1])

    def check_items(self, pairs):
        """pairs: [(item, expected type, ctx)]; lambdas go last so their parameter types are known."""
        order = sorted(range(len(pairs)), key=lambda i: pairs[i][0][0] == "e" and type(pairs[i][0][1]) is Lambda)
        for i in order:
            item, t, ctx = pairs[i]
            self.check_item(item, t, ctx)

    def call(self, ftype, items, kwargs, node, fname):
        f = self.prune(ftype)
        c = type(f)
        if c in (AnyT, Var):
            for it in items:
                self.item_type(it)
            for _, a, s in kwargs:
                self.infer(a, s)
            return ANY
        if c is BuiltinRef:
            return self.call_builtin(f.name, items, kwargs, node)
        if c is CtorT:
            f = self.ctor_fn(f.ctor)
        elif c is not FnT:
            return self.err(node, f"can't call a {self.fmt(f)} value", "E0411")
        n = len(f.params)
        names = f.names or [str(i + 1) for i in range(n)]
        label = f.label
        if len(items) > n:
            for it in items[n:]:
                self.item_type(it)
            count = n if f.required == n else f"{f.required} to {n}"
            return self.err(node, f"{label} takes {count} argument(s), got {len(items)}", "E0410")
        slots = list(items) + [None] * (n - len(items))
        for k, a, s in kwargs:
            if f.names is None or k not in names:
                self.infer(a, s)
                self.err(node, f"{label} has no parameter '{k}'", "E0410", fix=self.suggest(k, names))
                continue
            i = names.index(k)
            if slots[i] is not None:
                self.err(node, f"argument '{k}' was given twice", "E0410")
                continue
            slots[i] = ("e", a, s)
        missing = [names[i] for i in range(f.required) if slots[i] is None]
        if missing:
            self.err(node, f"{label} is missing argument(s): {', '.join(missing)}", "E0410")
        is_ctor = not label.startswith("fn ") and label != "this function"
        pairs = []
        for i in range(n):
            if slots[i] is not None:
                what = f"field '{names[i]}' of {label}" if is_ctor else f"argument '{names[i]}' of {label.removeprefix('fn ')}"
                pairs.append((slots[i], f.params[i], what))
        self.check_items(pairs)
        return f.ret

    def call_builtin(self, name, items, kwargs, node):
        t = self.builtin_type(name, items, kwargs, node)
        if name in ("put", "to_map", "group_by", "count_by") and type(t) is MapT:
            self.keys.append((node, t.key))
        return t

    def builtin_type(self, name, items, kwargs, node):
        if kwargs:
            for _, a, s in kwargs:
                self.infer(a, s)
            return self.err(node, f"{name} doesn't take named arguments", "E0410")
        if name == "print":
            for it in items:
                self.item_type(it)
            return NONE
        sigs = sigs_for(name)
        if not sigs:
            for it in items:
                self.item_type(it)
            return ANY
        matching = [(text, s) for text, s in sigs if len(s.params) == len(items)]
        if not matching:
            counts = sorted({len(s.params) for _, s in sigs})
            for it in items:
                self.item_type(it)
            want = " or ".join(str(c) for c in counts)
            return self.err(node, f"{name} takes {want} argument(s), got {len(items)}", "E0410")
        if len(matching) == 1:
            return self.apply_sig(name, matching[0][1], items)
        for _, s in matching:
            snap = self.snapshot()
            r = self.apply_sig(name, s, items)
            if len(self.errors) == snap[1]:
                return r
            self.restore(snap)
        types = ", ".join(self.fmt(self.item_type(it)) for it in items)
        forms = "; ".join(f"{name}{text[text.index('('):]}" for text, _ in matching)
        return self.err(node, f"no form of {name} accepts ({types})", "E0401", fix=f"the forms are: {forms}")

    def apply_sig(self, name, sig, items):
        ft = self.sig_fn(sig)
        self.check_items([(it, p, f"argument {i + 1} of {name}") for i, (it, p) in enumerate(zip(items, ft.params))])
        return ft.ret

    # ----- fields and dot calls -----

    def module_member(self, o, node):
        sub = o.module
        if node.name in sub.pubs and node.name in sub.env.vars:
            return self.use_fn(self.type_of_value(sub.env.vars[node.name]), node)
        return self.err(node, f"module '{sub.name}' has no pub item '{node.name}'", "E0608",
                        fix=self.suggest(node.name, list(sub.pubs)))

    def field_type(self, o, name, node, quiet=False):
        ti = o.ti
        if ti.kind == "record":
            for fname, ft in ti.fields:
                if fname == name:
                    return self.to_type(ft, ti.module)
            return None
        if ti.kind == "sum":
            having = [(v, ft) for v, fields in ti.variants.items() for fname, ft in fields if fname == name]
            if having and len(having) == len(ti.variants):
                return self.to_type(having[0][1], ti.module)
            if having and not quiet:
                missing = [v for v in ti.variants if v not in {h[0] for h in having}]
                self.err(node, f"not every {ti.name} has field '{name}' ({', '.join(missing)} doesn't)", "E0602",
                         fix=f"use `match` to handle each kind of {ti.name}")
                return ANY
        return None

    def attr_missing(self, o, node, sc):
        options = []
        if type(o) is NamedT and o.ti.kind == "record":
            options = [f for f, _ in o.ti.fields]
        if type(o) is OptT:
            return self.err(node, f"can't use .{node.name} on {self.fmt(o)}", "E0401", fix=OPT_FIX)
        options += [n for n in sc.names() if self.is_callable(sc.lookup(n)[0])]
        return self.err(node, f"{self.fmt(o)} has no field or function '{node.name}'", "E0602",
                        fix=self.suggest(node.name, options))

    def i_Attr(self, e, sc):
        ot = self.infer(e.obj, sc)
        o = self.prune(ot)
        name = e.name
        if o is ANY or type(o) is Var:
            return ANY
        if type(name) is int:
            if type(o) is TupleT:
                if 0 <= name < len(o.items):
                    return o.items[name]
                return self.err(e, f"a tuple of {len(o.items)} has no item .{name}", "E0708")
            if type(o) is ListT:
                return o.elem
            return self.err(e, f"can't use .{name} on {self.fmt(o)}", "E0602")
        if type(o) is ModT:
            return self.as_value(self.module_member(o, e), e)
        if type(o) is NamedT:
            ft = self.field_type(o, name, e)
            if ft is not None:
                return ft
        e.as_fn = True
        entry = sc.lookup(name)
        if entry is not None and self.is_callable(entry[0]):
            ft = self.use_fn(entry[0], e)
            if self.min_arity(ft) == 1:
                return self.call(ft, [("t", ot, e.obj)], [], e, name)
            return ANY
        return self.attr_missing(o, e, sc)

    def i_Index(self, e, sc):
        o = self.prune(self.infer(e.obj, sc))
        i = self.infer(e.index, sc)
        c = type(o)
        if c in (AnyT, Var):
            return ANY
        if c is ListT or o is STR:
            if not self.accepts(INT, i):
                self.err(e.index, f"an index must be an int, got {self.fmt(i)}", "E0401")
            return o.elem if c is ListT else STR
        if c is MapT:
            self.keys.append((e.index, i))
            if not self.accepts(o.key, i):
                self.mismatch(e.index, "map key", o.key, i)
            return o.value
        if c is TupleT:
            if type(e.index) is Lit and type(e.index.value) is int and 0 <= e.index.value < len(o.items):
                return o.items[e.index.value]
            return ANY
        return self.err(e, f"can't index {self.fmt(o)}", "E0401")

    # ----- operators -----

    def numeric(self, t):
        t = self.prune(t)
        if t is INT or t is FLOAT or t is ANY:
            return True
        if type(t) is Var:
            t.numeric = True
            return True
        return type(t) is ParamT and t.numeric

    def letter_fix(self, *types):
        """What to do instead when an operator can't work on a type letter."""
        for t in types:
            if type(t) is ParamT and not t.numeric:
                return LETTER_FIX.format(t.name)
        return None

    def i_Unary(self, e, sc):
        t = self.infer(e.operand, sc)
        if e.op == "-":
            if not self.numeric(t):
                fix = OPT_FIX if type(self.prune(t)) is OptT else self.letter_fix(self.prune(t))
                return self.err(e, f"can't negate {self.fmt(t)}", "E0403", fix=fix)
            return t
        if not self.accepts(BOOL, t):
            self.err(e, f"`not` needs a bool, got {self.fmt(t)}", "E0403")
        return BOOL

    def comparable(self, a, b):
        a, b = self.prune(a), self.prune(b)
        if a is NONE or b is NONE:
            return True
        if type(a) is OptT:
            a = a.inner
        if type(b) is OptT:
            b = b.inner
        a, b = self.prune(a), self.prune(b)
        for x, y in ((a, b), (b, a)):
            if type(x) is ParamT and x.numeric and y in (INT, FLOAT):
                return True
        return self.unify(a, b)

    def i_Binary(self, e, sc):
        op = e.op
        if op in ("and", "or"):
            for side in (e.left, e.right):
                t = self.infer(side, sc)
                if not self.accepts(BOOL, t):
                    self.err(side, f"`{op}` needs bools, got {self.fmt(t)}", "E0403")
            return BOOL
        lt, rt = self.infer(e.left, sc), self.infer(e.right, sc)
        if op in ("==", "!="):
            if not self.comparable(lt, rt):
                self.err(e, f"can't compare {self.fmt(lt)} with {self.fmt(rt)}", "E0402",
                         fix="convert one side first, e.g. str(x) or int(x)")
            return BOOL
        if op in ("<", "<=", ">", ">="):
            a, b = self.prune(lt), self.prune(rt)
            ok = (ANY in (a, b) or (self.numeric(a) and self.numeric(b))
                  or (a is STR and b is STR) or (type(a) is TupleT and type(b) is TupleT)
                  or (type(a) is Var and b is STR) or (a is STR and type(b) is Var))
            if not ok:
                fix = OPT_FIX if OptT in (type(a), type(b)) else self.letter_fix(a, b)
                self.err(e, f"can't compare {self.fmt(a)} {op} {self.fmt(b)}", "E0402", fix=fix)
            return BOOL
        if op == "in":
            c = self.prune(rt)
            if type(c) is MapT:
                self.keys.append((e.left, lt))
            if type(c) not in (ListT, TupleT, MapT, AnyT, Var) and c is not STR:
                self.err(e, f"can't check `in` for {self.fmt(lt)} in {self.fmt(rt)}", "E0403")
            return BOOL
        return self.arith(op, lt, rt, e)

    def arith(self, op, lt, rt, node):
        a, b = self.prune(lt), self.prune(rt)
        if a is ANY or b is ANY:
            return ANY
        if op == "+":
            if a is STR and b is STR:
                return STR
            if type(a) is ListT and type(b) is ListT:
                if not self.unify(a.elem, b.elem):
                    return self.err(node, f"can't add {self.fmt(a)} and {self.fmt(b)}", "E0403")
                return a
            if type(a) is Var and type(b) is not Var and (b is STR or type(b) is ListT):
                self.unify(a, b)
                return b
            if type(b) is Var and type(a) is not Var and (a is STR or type(a) is ListT):
                self.unify(b, a)
                return a
            if type(a) is Var and type(b) is Var:
                return a
        if self.numeric(a) and self.numeric(b):
            a, b = self.prune(a), self.prune(b)
            if op == "/" or a is FLOAT or b is FLOAT:
                return FLOAT
            if a is INT and b is INT:
                return INT
            if ParamT in (type(a), type(b)):
                return a if type(a) is ParamT else b
            return a if type(a) is Var else b
        fix = self.letter_fix(a, b)
        if OptT in (type(a), type(b)):
            fix = OPT_FIX
        elif op == "+" and STR in (a, b):
            fix = 'use interpolation instead: "{a}{b}"'
        return self.err(node, f"can't use `{op}` on {self.fmt(a)} and {self.fmt(b)}" if op != "+"
                        else f"can't add {self.fmt(a)} and {self.fmt(b)}", "E0403", fix=fix)

    def i_With(self, e, sc):
        ot = self.infer(e.obj, sc)
        o = self.prune(ot)
        if o is ANY or type(o) is Var:
            for _, v in e.updates:
                self.infer(v, sc)
            return ot
        if type(o) is not NamedT:
            return self.err(e, f"`with` needs a record value, got {self.fmt(o)}", "E0401")
        for fname, vexpr in e.updates:
            ft = self.field_type(o, fname, vexpr)
            if ft is None:
                fields = [f for f, _ in (o.ti.fields or [])]
                self.err(vexpr, f"{o.ti.name} has no field '{fname}'", "E0602", fix=self.suggest(fname, fields))
                self.infer(vexpr, sc)
                continue
            self.check(vexpr, ft, sc, f"field '{fname}' of {o.ti.name}")
        return ot

    # ----- control flow -----

    def join(self, types):
        snap = self.snapshot()
        t = types[0]
        for u in types[1:]:
            if not self.unify(t, u):
                self.restore(snap)
                return ANY
        return t

    def i_If(self, e, sc):
        self.check_bool(e.cond, sc, "an if condition", "E0407")
        t = self.infer(e.then, sc)
        if e.else_ is None:
            t = self.prune(t)
            return t if type(t) is OptT or t in (NONE, ANY) else OptT(t)
        return self.join([t, self.infer(e.else_, sc)])

    def i_Match(self, e, sc):
        st = self.infer(e.subject, sc)
        results = []
        for pat, body in e.arms:
            asc = Scope(sc)
            self.bind_pattern(pat, self.arm_type(st, e, pat), asc)
            results.append(self.infer(body, asc))
        self.check_exhaustive(e, st)
        return self.join(results) if results else NONE

    def arm_type(self, st, match, pat):
        """After a `none ->` arm, later arms of an optional match see the value itself, not `T?`."""
        t = self.prune(st)
        if type(t) is not OptT or (type(pat) is PLit and pat.value is None):
            return st
        arms = [p for p, _ in match.arms]
        before = arms[:next(i for i, p in enumerate(arms) if p is pat)]
        if any(type(p) is PLit and p.value is None for p in before):
            return t.inner
        return st

    def i_Try(self, e, sc):
        t = self.prune(self.infer(e.expr, sc))
        c = type(t)
        if c in (AnyT, Var):
            return ANY
        if c not in (ResT, OptT):
            return self.err(e, f"`?` needs a result (T ! E) or an optional (T?), got {self.fmt(t)}", "E0702")
        if self.ret is None:
            return self.err(e, "`?` outside a function's body has nowhere to pass the value up to", "E0702",
                            fix="handle it with `match`, or use unwrap_or(value, default)")
        r = self.prune(self.ret)
        where = f"fn {self.fn_name}" if self.fn_name else "this function"
        if c is ResT:
            if r is not ANY and type(r) is not Var:
                if type(r) is not ResT:
                    self.err(e, f"`?` passes an error up, but {where} doesn't return `T ! E`", "E0702",
                             fix=f"change the return type of {where} to `{self.fmt(r)} ! {self.fmt(t.err)}`, or handle the error with `match`")
                elif not self.unify(r.err, t.err):
                    self.err(e, f"`?` passes up a {self.fmt(t.err)} error, but {where} returns {self.fmt(r)}", "E0702")
            return t.ok
        if r is not ANY and type(r) is not Var and type(r) is not OptT:
            self.err(e, f"`?` passes none up, but {where} doesn't return an optional `T?`", "E0702",
                     fix="change the return type to `T?`, or handle none with `match` or unwrap_or")
        return t.inner

    def i_Block(self, e, sc):
        bsc = Scope(sc)
        t = NONE
        for s in e.stmts:
            t = self.infer(s, bsc)
        return t

    def i_Let(self, e, sc):
        if e.type is not None:
            t = self.to_type(e.type, self.m)
            name = e.pattern.name if isinstance(e.pattern, PBind) else "value"
            self.check(e.value, t, sc, f"let {name}")
        else:
            t = self.infer(e.value, sc)
        self.bind_pattern(e.pattern, t, sc, e.mutable)
        return NONE

    def root_name(self, t):
        while type(t) in (Index, Attr):
            t = t.obj
        return t if type(t) is Name else None

    def i_Assign(self, e, sc):
        root = self.root_name(e.target)
        if root is None:
            self.infer(e.value, sc)
            return NONE
        entry = sc.lookup(root.id)
        if entry is None:
            self.infer(e.value, sc)
            self.err(root, f"unknown name '{root.id}'", "E0601", fix=self.suggest(root.id, sc.names()))
            return NONE
        if not entry[1]:
            self.err(e, f"can't assign to '{root.id}': it was declared with `let`", "E0604",
                     fix=f"declare it with `var {root.id} = ...` if it needs to change")
        target_t = self.infer(e.target, sc)
        vt = self.infer(e.value, sc)
        if e.op != "=":
            vt = self.arith(e.op[0], target_t, vt, e)
        if not self.accepts(target_t, vt):
            if type(e.target) is Name:
                self.err(e, f"'{root.id}' holds a {self.fmt(target_t)}, can't assign a {self.fmt(vt)}", "E0405")
            else:
                self.mismatch(e, "assignment", target_t, vt, "E0405")
        return NONE

    def i_For(self, e, sc):
        it = self.prune(self.infer(e.iter, sc))
        c = type(it)
        if c is ListT:
            elem = it.elem
        elif c is MapT:
            elem = TupleT([it.key, it.value])
        elif it is STR:
            elem = STR
        elif c in (AnyT, Var, TupleT):
            elem = ANY
        else:
            self.err(e.iter, f"can't loop over {self.fmt(it)}", "E0406",
                     fix="loop over a list, map, string, or range(n)")
            elem = ANY
        fsc = Scope(sc)
        self.bind_pattern(e.pattern, elem, fsc)
        self.loop_body(e.body, fsc)
        return NONE

    def loop_body(self, body, sc):
        saved, self.loop = self.loop, "loop"
        self.infer(body, sc)
        self.loop = saved

    def i_While(self, e, sc):
        self.check_bool(e.cond, sc, "a while condition", "E0407")
        self.loop_body(e.body, sc)
        return NONE

    def i_Jump(self, e, sc):
        if self.loop != "loop":
            self.err(e, f"`{e.word}` used outside a loop", "E0714", fix=LAMBDA_LOOP_FIX if self.loop else None)
        return ANY

    def i_Return(self, e, sc):
        if self.ret is None:
            self.err(e, "`return` used outside a function", "E0713")
            if e.value is not None:
                self.infer(e.value, sc)
            return ANY
        ctx = f"return value of fn {self.fn_name}" if self.fn_name else "return value"
        if e.value is None:
            if not self.accepts(self.ret, NONE, wrap=True):
                self.err(e, f"{ctx}: a bare `return` gives none; expected {self.fmt(self.ret)}", "E0401")
        else:
            self.check(e.value, self.ret, sc, ctx, ret=True)
        return ANY

    # ---------- patterns ----------

    def find_ctor(self, name, sc):
        entry = sc.lookup(name)
        if entry is None:
            return None
        t = self.prune(entry[0])
        if type(t) is CtorT:
            return t.ctor.ti, t.ctor.fields
        if type(t) is NamedT and t.ti.variants and name in t.ti.variants:
            return t.ti, []
        return None

    def bind_pattern(self, p, t, sc, mutable=False):
        t = self.prune(t)
        c = type(p)
        if c is PWild:
            return
        if c is PBind:
            self.define(sc, p.name, t, mutable, p)
            return
        if c is PLit:
            lt = self.i_Lit(Lit(p.value), sc)
            if not self.comparable(t, lt):
                self.err(p, f"pattern {show(p.value, True)} can't match a {self.fmt(t)}", "E0704")
            return
        if c is PGuard:
            self.bind_pattern(p.pattern, t, sc, mutable)
            self.check_bool(p.cond, sc, "a match guard", "E0407")
            return
        if c is PList:
            if type(t) is ListT:
                elem = t.elem
            elif t is ANY or type(t) is Var:
                elem = ANY
            else:
                self.err(p, f"a list pattern can't match {self.fmt(t)}", "E0704")
                elem = ANY
            for sp in p.items:
                self.bind_pattern(sp, elem, sc, mutable)
            if p.rest is not None and p.rest != "_":
                self.define(sc, p.rest, ListT(elem) if elem is not ANY else ANY, mutable, p)
            return
        if c is PTuple:
            if type(t) is TupleT and len(t.items) == len(p.items):
                for sp, st in zip(p.items, t.items):
                    self.bind_pattern(sp, st, sc, mutable)
            elif t is ANY or type(t) is Var:
                for sp in p.items:
                    self.bind_pattern(sp, ANY, sc, mutable)
            else:
                self.err(p, f"a {len(p.items)}-item tuple pattern can't match {self.fmt(t)}", "E0704")
                for sp in p.items:
                    self.bind_pattern(sp, ANY, sc, mutable)
            return
        # constructor pattern
        if p.name in ("Ok", "Err"):
            if type(t) is ResT:
                inner = t.ok if p.name == "Ok" else t.err
            elif t is ANY or type(t) is Var:
                inner = ANY
            else:
                self.err(p, f"{p.name}(...) patterns need a result (T ! E), but the value is {self.fmt(t)}", "E0704")
                inner = ANY
            if len(p.args) > 1:
                self.err(p, f"{p.name} has 1 field, but the pattern lists {len(p.args)}", "E0704")
            for a in p.args[:1]:
                self.bind_pattern(a, inner, sc, mutable)
            return
        found = self.find_ctor(p.name, sc)
        if found is None:
            options = [n for n in sc.names() if n[:1].isupper()] + ["Ok", "Err"]
            self.err(p, f"unknown constructor '{p.name}' in pattern", "E0601", fix=self.suggest(p.name, options))
            for a in p.args:
                self.bind_pattern(a, ANY, sc, mutable)
            return
        ti, fields = found
        if type(t) is NamedT and t.ti is not ti:
            self.err(p, f"{p.name} belongs to type {ti.name}, but the value is a {t.ti.name}", "E0704")
        elif type(t) not in (NamedT, AnyT, Var):
            self.err(p, f"{p.name} belongs to type {ti.name}, but the value is {self.fmt(t)}", "E0704")
        if p.args and len(p.args) != len(fields):
            self.err(p, f"{p.name} has {len(fields)} field(s), but the pattern lists {len(p.args)}", "E0704")
        for a, (_, ft) in zip(p.args, fields):
            self.bind_pattern(a, self.to_type(ft, ti.module), sc, mutable)

    # ---------- exhaustiveness ----------

    def irrefutable(self, p):
        if type(p) in (PWild, PBind):
            return True
        if type(p) is PTuple:
            return all(self.irrefutable(x) for x in p.items)
        return False

    def missing_cases(self, pats, t):
        """What values of type t do these patterns fail to match? [] means all covered."""
        t = self.prune(t)
        pats = [p for p in pats if type(p) is not PGuard]  # a guarded arm may not apply
        if any(self.irrefutable(p) for p in pats):
            return []
        c = type(t)
        if c in (AnyT, Var):
            return []
        if c is ListT:
            return self.missing_lengths(pats)
        if c is NamedT and t.ti.kind == "sum":
            variants = [(v, [self.to_type(ft, t.ti.module) for _, ft in fields]) for v, fields in t.ti.variants.items()]
        elif c is ResT:
            variants = [("Ok", [t.ok]), ("Err", [t.err])]
        elif c is NamedT:  # record: one constructor
            variants = [(t.ti.name, [self.to_type(ft, t.ti.module) for _, ft in t.ti.fields])]
        elif t is BOOL:
            seen = {p.value for p in pats if type(p) is PLit}
            return [show(b) for b in (True, False) if b not in seen]
        elif c is OptT:
            has_none = any(type(p) is PLit and p.value is None for p in pats)
            rest = [p for p in pats if not (type(p) is PLit and p.value is None)]
            missing = [] if has_none else ["none"]
            return missing + (self.missing_cases(rest, t.inner) if rest else [f"other {self.fmt(t.inner)} values"])
        else:
            return ["other values"]
        missing = []
        for vname, ftypes in variants:
            sub = [p for p in pats if type(p) is PCtor and p.name == vname]
            if not sub:
                missing.append(vname)
                continue
            if any(not p.args for p in sub):
                continue
            if len(ftypes) == 1:
                inner = self.missing_cases([p.args[0] for p in sub if p.args], ftypes[0])
                missing += [f"{vname}({x})" for x in inner]
            # several fields with nested patterns: not checked (the runtime still reports a missed case)
        return missing

    def missing_lengths(self, pats):
        """List patterns cover lengths: [] and [x] cover 0 and 1; [x, ..rest] covers 1 or more.
        Only patterns whose items always match count (`["add", x]` covers nothing for sure)."""
        simple = [p for p in pats if type(p) is PList and all(self.irrefutable(x) for x in p.items)]
        exact = {len(p.items) for p in simple if p.rest is None}
        open_from = min((len(p.items) for p in simple if p.rest is not None), default=None)
        n = 0
        while n in exact:
            n += 1
        if open_from is not None and n >= open_from:
            return []
        if open_from is None and (not exact or n > max(exact)):
            return [f"lists with {n} or more items"]
        return ["an empty list" if n == 0 else f"a list with {n} item{'' if n == 1 else 's'}"]

    def check_exhaustive(self, e, st):
        missing = self.missing_cases([pat for pat, _ in e.arms], st)
        if missing:
            self.err(e, f"this match doesn't handle {', '.join(missing)}", "E0705",
                     fix="add arms for these cases, or `_ -> ...` as the last arm")
