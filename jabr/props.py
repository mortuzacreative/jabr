"""Property-based tests for contracts (tier 2 of SPEC.md section 10).

`jabr test` calls every pure function that has a contract the prover couldn't settle with
random inputs built from its parameter types. Inputs that break the function's `requires` (or a
refinement type of a parameter) are skipped. A test fails if, for an input that satisfies
`requires`:

- an `ensures` is false,
- the result doesn't fit the return type (for example a refinement type like `Pos`), or
- the call fails some other way (integer overflow, division by zero, a callee's `requires`...).

A failing input is shrunk (smaller numbers, shorter strings and lists) before it is reported,
so the counterexample is as simple as the search could make it. Inputs are random but the
sequence is fixed per function name, so a run is repeatable.
"""

import random
import time
import zlib
from dataclasses import replace

from .errors import JabrError
from .interp import PRIMITIVE_TYPES, TimeoutSig
from .nodes import FnDef, TFn, TList, TMap, TName, TOpt, TResult, TTuple, fn_letters, subst_type
from .values import Ctor, Struct, UserFn, err, ok, show

CASES = 100           # inputs that satisfy `requires`, per function
MAX_TRIES = 1000      # inputs generated at most, per function
CALL_LIMIT = 0.1      # seconds one call may take before the input is skipped
FN_BUDGET = 5.0       # seconds of testing per function, shrinking included
SHRINK_STEPS = 400    # candidate inputs tried while shrinking


class Unsupported(Exception):
    """A parameter type the generator can't make values of (functions, `any`, `bytes`)."""


class Reject(Exception):
    """This generated value doesn't fit its refinement type; generate another."""


class PropTest:
    """Stands in for a `test` block in the results of `jabr test`."""

    def __init__(self, name, line):
        self.name, self.line = name, line


def has_refinement(interp, T, m, seen=()):
    """Does checking a value of type T run a refinement (`where`) somewhere?"""
    if isinstance(T, TName):
        if T.name in PRIMITIVE_TYPES or T.name in seen:
            return False
        ti = (m.types.get(T.name) if m else None) or interp.prelude_types.get(T.name)
        if ti is None:
            return False
        if ti.kind == "alias":
            return ti.refine is not None or has_refinement(interp, ti.base, ti.module, seen + (T.name,))
        if ti.kind == "record":
            return any(has_refinement(interp, t, ti.module, seen + (T.name,)) for _, t in ti.fields)
        return any(has_refinement(interp, t, ti.module, seen + (T.name,))
                   for fields in ti.variants.values() for _, t in fields)
    if isinstance(T, TList):
        return has_refinement(interp, T.elem, m, seen)
    if isinstance(T, TOpt):
        return has_refinement(interp, T.inner, m, seen)
    if isinstance(T, TMap):
        return has_refinement(interp, T.key, m, seen) or has_refinement(interp, T.value, m, seen)
    if isinstance(T, TTuple):
        return any(has_refinement(interp, t, m, seen) for t in T.items)
    if isinstance(T, TResult):
        return has_refinement(interp, T.ok, m, seen) or has_refinement(interp, T.err, m, seen)
    return False


# ---------- generating values ----------

ALPHABET = "abcxyzABZ019 _-.@"


class Gen:
    def __init__(self, interp, d, rng):
        self.interp, self.d, self.rng = interp, d, rng

    def value(self, T, m, size, depth=3):
        """A random value of type T. `size` (1 to 100) grows as testing goes on."""
        r = self.rng
        if isinstance(T, TName):
            n = T.name
            if n == "int":
                return self.int_(size)
            if n == "float":
                pick = r.random()
                if pick < 0.2:
                    return r.choice([0.0, 1.0, -1.0, 0.5, -0.5, 2.0])
                if pick < 0.5:
                    return float(self.int_(size))
                return round(r.uniform(-size * 10, size * 10), 2)
            if n == "bool":
                return r.random() < 0.5
            if n == "str":
                k = r.randint(0, min(2 + size // 10, 12))
                return "".join(r.choice(ALPHABET) for _ in range(k))
            if n == "none":
                return None
            if n in ("any", "bytes"):
                raise Unsupported(n)
            ti = self.interp.find_type(n, m, T)
            if ti.kind == "alias":
                for _ in range(50):
                    v = self.value(ti.base, ti.module, size, depth)
                    try:
                        return self.interp.check(v, T, m, "generated value", self.d)
                    except JabrError:
                        continue
                raise Reject()
            if ti.kind == "record":
                args = [self.value(t, ti.module, size, depth - 1) for _, t in ti.fields]
                return self.construct(Ctor(ti, ti.name, ti.fields), args)
            variants = list(ti.variants.items())
            if depth <= 0:  # recursive types: stop growing
                fewest = min(len(f) for _, f in variants)
                variants = [v for v in variants if len(v[1]) == fewest]
            vname, fields = r.choice(variants)
            if not fields:
                return Struct(ti.name, vname, {}, ti)
            args = [self.value(t, ti.module, size, depth - 1) for _, t in fields]
            return self.construct(Ctor(ti, vname, fields), args)
        if isinstance(T, TList):
            k = 0 if depth <= 0 else r.randint(0, min(1 + size // 8, 8))
            return [self.value(T.elem, m, size, depth - 1) for _ in range(k)]
        if isinstance(T, TOpt):
            if depth <= 0 or r.random() < 0.25:
                return None
            return self.value(T.inner, m, size, depth)
        if isinstance(T, TMap):
            if isinstance(T.key, (TList, TMap)):
                raise Unsupported("map keys of this type")
            out = {}
            for _ in range(0 if depth <= 0 else r.randint(0, min(1 + size // 10, 5))):
                out[self.value(T.key, m, size, depth - 1)] = self.value(T.value, m, size, depth - 1)
            return out
        if isinstance(T, TTuple):
            return tuple(self.value(t, m, size, depth) for t in T.items)
        if isinstance(T, TResult):
            if r.random() < 0.5:
                return ok(self.value(T.ok, m, size, depth))
            return err(self.value(T.err, m, size, depth))
        if isinstance(T, TFn):
            raise Unsupported("function")
        raise Unsupported(type(T).__name__)

    def int_(self, size):
        r = self.rng
        pick = r.random()
        if pick < 0.15:
            return r.choice([0, 1, -1, 2, -2])
        if pick < 0.95 or size < 100:
            limit = max(2, size * size)  # up to 10,000 by the end
            return r.randint(-limit, limit)
        return r.randint(-10 ** 6, 10 ** 6)

    def construct(self, ctor, args):
        try:
            return self.interp.construct(ctor, args, None, self.d)
        except JabrError:  # a field's refinement type said no
            raise Reject()


# ---------- shrinking ----------

def smaller(v):
    """Simpler values to try in place of v, simplest first."""
    t = type(v)
    if t is bool:
        return [False] if v else []
    if t is int:
        out = [0] if v != 0 else []
        if abs(v) > 2:
            out.append(v // 2 if v > 0 else -(-v // 2))
        if v < 0:
            out.append(-v)
        if v != 0:
            out.append(v - 1 if v > 0 else v + 1)
        return [x for x in dict.fromkeys(out) if x != v]
    if t is float:
        # whole numbers are simpler than fractions: shrink toward 0 through them
        out = [0.0, 1.0 if v > 0 else -1.0, float(int(v))]
        if abs(v) > 2:
            out.append(float(round(v / 2)))
        if v < 0:
            out.append(-v)
        return [x for x in dict.fromkeys(out) if x != v and abs(x) <= abs(v)]
    if t is str:
        if not v:
            return []
        return list(dict.fromkeys([""] + [v[:len(v) // 2], v[1:], v[:-1]]))
    if t is list:
        if not v:
            return []
        out = [[], v[:len(v) // 2]]
        out += [v[:i] + v[i + 1:] for i in range(len(v))]
        for i, x in enumerate(v):
            out += [v[:i] + [y] + v[i + 1:] for y in smaller(x)]
        return out
    if t is tuple:
        return [v[:i] + (y,) + v[i + 1:] for i, x in enumerate(v) for y in smaller(x)]
    if t is dict:
        if not v:
            return []
        keys = list(v)
        out = [{}] + [{k: x for k, x in v.items() if k != drop} for drop in keys]
        out += [{**v, k: y} for k in keys for y in smaller(v[k])]
        return out
    if t is Struct:
        out = []
        for name, x in v.fields.items():
            for y in smaller(x):
                out.append(Struct(v.tname, v.ctor, {**v.fields, name: y}, v.ti))
        return out
    return []


# ---------- running ----------

def run_props(interp, m):
    """Property tests for module m: a list of (PropTest, ok, message) like Interp.run_tests."""
    results = []
    for d in m.ast.items:
        if not isinstance(d, FnDef) or d.effects:
            continue
        f = m.env.vars.get(d.name)
        if not isinstance(f, UserFn) or f.d is not d:
            continue
        checks_ensures = bool(d.ensures) and not getattr(d, "proven", False)
        if not checks_ensures and not (d.ret is not None and has_refinement(interp, d.ret, m)):
            continue
        if fn_letters(d):  # a generic function is tested with ints
            letters = {x: TName("int") for x in fn_letters(d)}
            f = interp.copy_of(f, list(letters.values()), m.env)
            f.d.params = [replace(p, type=subst_type(p.type, letters)) for p in d.params]
        r = check_fn(interp, m, f)
        if r is not None:
            results.append(r)
    return results


def check_fn(interp, m, f):
    d = f.d
    rng = random.Random(zlib.crc32(d.name.encode()))
    gen = Gen(interp, d, rng)
    start = time.monotonic()
    passed = skipped = tries = 0
    cap = 100  # largest size; halved whenever an input is too slow, so inputs stay small
    while passed < CASES and tries < MAX_TRIES and time.monotonic() - start < FN_BUDGET:
        tries += 1
        size = min(1 + passed * 99 // CASES, cap)
        try:
            args = [gen.value(p.type, m, size) for p in d.params]
        except Unsupported:
            return None  # parameters of this type can't be generated: no property test
        except Reject:
            continue
        outcome = attempt(interp, m, f, args)
        if outcome == "ok":
            passed += 1
        elif outcome == "skip":
            skipped += 1
            cap = max(1, size // 2)
        elif isinstance(outcome, JabrError):
            args, e = shrink(interp, m, f, args, outcome, start)
            return PropTest(f"contracts of fn {d.name}", d.line), False, report(d, args, e)
    name = f"contracts of fn {d.name} ({passed} random inputs"
    if skipped:
        name += f"; {skipped} skipped as too slow or too deep"
    if passed < CASES // 10:
        name += "; few inputs satisfied `requires`"
    return PropTest(name + ")", d.line), True, None


def attempt(interp, m, f, args):
    """Call f with args: "ok", "invalid" (breaks requires), "skip" (too slow) or the error."""
    d = f.d
    saved = (interp.effects, interp.cur_fn, interp.cur_module, interp.depth)
    interp.effects, interp.cur_fn, interp.cur_module, interp.depth = None, None, m, 0
    interp.deadline = time.monotonic() + CALL_LIMIT
    try:
        interp.call_user(f, list(args), None, d)
        return "ok"
    except TimeoutSig:
        return "skip"
    except JabrError as e:
        own = len(e.trace) <= 1  # raised in f itself, not in a function it called
        if e.code == "E0301" and own and e.msg.startswith(f"requires failed for fn {d.name}:"):
            return "invalid"
        if e.code in ("E0303", "E0401") and not e.trace and e.msg.startswith(f"argument '"):
            return "invalid"  # a parameter's refinement type (only possible for shrunk inputs)
        if e.code == "E0711":
            return "skip"  # deeper recursion than the interpreter allows
        return e
    except Exception:
        return "skip"  # an input the interpreter can't handle (for example a huge number)
    finally:
        interp.deadline = None
        interp.effects, interp.cur_fn, interp.cur_module, interp.depth = saved


def same_failure(a, b):
    return a.code == b.code and a.msg.split(":")[0] == b.msg.split(":")[0]


def shrink(interp, m, f, args, e, start):
    """Make a failing input smaller while it still fails the same way."""
    steps = 0
    improved = True
    while improved and steps < SHRINK_STEPS and time.monotonic() - start < FN_BUDGET * 2:
        improved = False
        for i in range(len(args)):
            for cand in smaller(args[i]):
                steps += 1
                trial = args[:i] + [cand] + args[i + 1:]
                outcome = attempt(interp, m, f, trial)
                if isinstance(outcome, JabrError) and same_failure(outcome, e):
                    args, e, improved = trial, outcome, True
                    break
                if steps >= SHRINK_STEPS:
                    break
            if improved or steps >= SHRINK_STEPS:
                break
    return args, e


def report(d, args, e):
    """The error to show: the failure, with the (shrunk) input that causes it."""
    inputs = {p.name: show(v, True) for p, v in zip(d.params, args)}
    extra = {"input": inputs}
    values = e.extra.get("values") or {}
    if "result" in values:
        extra["result"] = values["result"]
    if e.code == "E0302":
        fix = e.fix
    else:
        fix = (f"fn {d.name} fails for this input, which satisfies its `requires`: "
               "fix the body, or rule the input out with `requires` or a refinement type")
    out = JabrError(e.msg, e.line, e.col, e.code, fix=fix, extra=extra)
    out.file = e.file
    out.trace = [t for t in e.trace if t != f"fn {d.name}"]
    return out
