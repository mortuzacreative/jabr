"""Built-in functions. Every builtin is also callable with dot syntax: xs.len, s.split(",")."""

import math
import os
import random as _random
import time
import urllib.error
import urllib.request

from .errors import JabrError
from .values import NUM, Builtin, Fn, Struct, err, freeze, is_result, kind, ok, short, show

BUILTINS = []
EFFECTFUL = {}  # name -> effects, used by the static checker


def builtin(name, lo, hi=None, effects=()):
    """hi=None means the same as lo; hi=-1 means any number of arguments."""
    def deco(f):
        top = lo if hi is None else (None if hi == -1 else hi)
        BUILTINS.append(Builtin(name, f, lo, top, frozenset(effects)))
        if effects:
            EFFECTFUL[name] = frozenset(effects)
        return f
    return deco


def install(interp):
    for b in BUILTINS:
        interp.globals.vars[b.name] = b


def fail(node, msg, code="E0420", fix=None):
    return JabrError(msg, getattr(node, "line", 0), getattr(node, "col", 0), code, fix=fix)


def need(cond, node, msg, fix=None):
    if not cond:
        raise fail(node, msg, fix=fix)


def need_list(v, fname, node):
    if type(v) not in (list, tuple):
        raise fail(node, f"{fname} needs a list, got {kind(v)} {short(v)}")
    return v


def need_fn(v, fname, node):
    if not isinstance(v, Fn):
        raise fail(node, f"{fname} needs a function, got {kind(v)}",
                   fix="pass a function name, a lambda like `x -> x * 2`, or a shorthand like `.name`")
    return v


def need_int(v, fname, node):
    if type(v) is not int:
        raise fail(node, f"{fname} needs an int, got {kind(v)} {short(v)}")
    return v


def need_str(v, fname, node):
    if type(v) is not str:
        raise fail(node, f"{fname} needs a str, got {kind(v)} {short(v)}")
    return v


def need_num(v, fname, node):
    if type(v) not in NUM:
        raise fail(node, f"{fname} needs a number, got {kind(v)} {short(v)}")
    return v


def pred(I, f, x, fname, node):
    r = I.call(f, [x], node)
    if type(r) is not bool:
        raise fail(node, f"the function given to {fname} must return a bool, got {kind(r)}")
    return r


def sortable(keys, fname, node):
    kinds = {("num" if type(k) in NUM else kind(k)) for k in keys}
    if len(kinds) > 1 or (kinds and next(iter(kinds)) not in ("num", "str", "tuple")):
        raise fail(node, f"{fname} can only sort numbers, strings or tuples (all of one kind); got {', '.join(sorted(kinds))}",
                   "E0402")


# ---------- output and input ----------

@builtin("print", 0, -1, effects=("io",))
def _print(I, a, n):
    I.out.write(" ".join(show(x) for x in a) + "\n")
    return None


@builtin("read_line", 0, effects=("io",))
def _read_line(I, a, n):
    line = I.inp.readline()
    return None if line == "" else line.rstrip("\n")


@builtin("now", 0, effects=("io",))
def _now(I, a, n):
    return time.time()


@builtin("random", 0, effects=("io",))
def _random_(I, a, n):
    return _random.random()


def io_err(ctor, field, value):
    from .values import Struct as S
    return err(S("IoErr", ctor, {field: value}))


@builtin("read_file", 1, effects=("fs",))
def _read_file(I, a, n):
    path = need_str(a[0], "read_file", n)
    try:
        with open(path, encoding="utf-8") as fh:
            return ok(fh.read())
    except FileNotFoundError:
        r = io_err("NotFound", "path", path)
    except PermissionError:
        r = io_err("Denied", "path", path)
    except OSError as e:
        r = io_err("IoFailed", "msg", str(e))
    r.fields["error"].ti = I.prelude_types["IoErr"]
    return r


@builtin("write_file", 2, effects=("fs",))
def _write_file(I, a, n):
    path = need_str(a[0], "write_file", n)
    text = need_str(a[1], "write_file", n)
    try:
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)
        return ok(None)
    except PermissionError:
        r = io_err("Denied", "path", path)
    except OSError as e:
        r = io_err("IoFailed", "msg", str(e))
    r.fields["error"].ti = I.prelude_types["IoErr"]
    return r


@builtin("append_file", 2, effects=("fs",))
def _append_file(I, a, n):
    path = need_str(a[0], "append_file", n)
    text = need_str(a[1], "append_file", n)
    try:
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(text)
        return ok(None)
    except PermissionError:
        r = io_err("Denied", "path", path)
    except OSError as e:
        r = io_err("IoFailed", "msg", str(e))
    r.fields["error"].ti = I.prelude_types["IoErr"]
    return r


@builtin("file_exists", 1, effects=("fs",))
def _file_exists(I, a, n):
    return os.path.exists(need_str(a[0], "file_exists", n))


@builtin("list_dir", 1, effects=("fs",))
def _list_dir(I, a, n):
    """The names in a folder, sorted."""
    path = need_str(a[0], "list_dir", n)
    try:
        return ok(sorted(os.listdir(path)))
    except FileNotFoundError:
        r = io_err("NotFound", "path", path)
    except PermissionError:
        r = io_err("Denied", "path", path)
    except OSError as e:
        r = io_err("IoFailed", "msg", str(e))
    r.fields["error"].ti = I.prelude_types["IoErr"]
    return r


@builtin("args", 0, effects=("io",))
def _args(I, a, n):
    """The program's command-line arguments: `jabr run app.jabr these words`."""
    return list(I.program_args)


@builtin("env", 1, effects=("io",))
def _env(I, a, n):
    return os.environ.get(need_str(a[0], "env", n))


# ---------- JSON ----------

@builtin("parse_json", 1)
def _parse_json(I, a, n):
    from . import jsonlib
    text = need_str(a[0], "parse_json", n)
    try:
        return ok(jsonlib.parse(text, I.prelude_types["Json"]))
    except jsonlib.BadJson as b:
        return err(Struct("JsonErr", "BadJson", {"msg": b.msg, "pos": b.pos}, I.prelude_types["JsonErr"]))


@builtin("to_json", 1)
def _to_json(I, a, n):
    from . import jsonlib
    v = a[0]
    if not (type(v) is Struct and v.tname == "Json"):
        raise fail(n, f"to_json needs a Json value, got {kind(v)} {short(v)}")
    return jsonlib.dump(v)


@builtin("json_get", 2)
def _json_get(I, a, n):
    """A field of a JSON object, or JNull when it's missing or the value isn't an object."""
    v, key = a[0], need_str(a[1], "json_get", n)
    if type(v) is Struct and v.ctor == "JObj" and key in v.fields["fields"]:
        return v.fields["fields"][key]
    return Struct("Json", "JNull", {}, I.prelude_types["Json"])


# ---------- HTTP ----------

def http(I, method, url, body, n):
    data = body.encode("utf-8") if body is not None else None
    req = urllib.request.Request(url, data=data, method=method)
    if data is not None:
        req.add_header("Content-Type", "application/json")
    req.add_header("User-Agent", "jabr")
    ti = I.prelude_types["HttpErr"]
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            return ok(resp.read().decode("utf-8", errors="replace"))
    except urllib.error.HTTPError as e:
        text = e.read().decode("utf-8", errors="replace")
        return err(Struct("HttpErr", "HttpStatus", {"code": e.code, "body": text}, ti))
    except (urllib.error.URLError, OSError, ValueError) as e:
        reason = getattr(e, "reason", e)
        return err(Struct("HttpErr", "HttpFailed", {"msg": str(reason)}, ti))


@builtin("http_get", 1, effects=("net",))
def _http_get(I, a, n):
    return http(I, "GET", need_str(a[0], "http_get", n), None, n)


@builtin("http_post", 2, effects=("net",))
def _http_post(I, a, n):
    """POST a body (sent as application/json) and give back the response text."""
    return http(I, "POST", need_str(a[0], "http_post", n), need_str(a[1], "http_post", n), n)


# ---------- conversion ----------

@builtin("str", 1)
def _str(I, a, n):
    return show(a[0])


@builtin("int", 1)
def _int(I, a, n):
    x = a[0]
    if type(x) is int:
        return x
    if type(x) is float:
        need(math.isfinite(x), n, f"can't convert {show(x)} to int")
        return int(x)
    if type(x) is str:
        try:
            return int(x.strip().replace("_", ""))
        except ValueError:
            raise fail(n, f"can't convert {show(x, True)} to int", "E0709",
                       fix="check the text is a whole number first")
    raise fail(n, f"can't convert a {kind(x)} to int", "E0709")


@builtin("float", 1)
def _float(I, a, n):
    x = a[0]
    if type(x) in NUM:
        return float(x)
    if type(x) is str:
        try:
            return float(x.strip())
        except ValueError:
            raise fail(n, f"can't convert {show(x, True)} to float", "E0709")
    raise fail(n, f"can't convert a {kind(x)} to float", "E0709")


@builtin("type_of", 1)
def _type_of(I, a, n):
    return kind(a[0])


# ---------- lists ----------

@builtin("len", 1)
def _len(I, a, n):
    x = a[0]
    need(type(x) in (str, list, tuple, dict), n, f"len needs a str, list, tuple or map, got {kind(x)}")
    return len(x)


@builtin("range", 1, 3)
def _range(I, a, n):
    for x in a:
        need_int(x, "range", n)
    if len(a) == 3:
        need(a[2] != 0, n, "range step can't be 0")
    return list(range(*a)) if len(a) > 1 else list(range(a[0]))


@builtin("map", 2)
def _map(I, a, n):
    xs, f = need_list(a[0], "map", n), need_fn(a[1], "map", n)
    return [I.call(f, [x], n) for x in xs]


@builtin("where", 2)
def _where(I, a, n):
    xs, f = need_list(a[0], "where", n), need_fn(a[1], "where", n)
    return [x for x in xs if pred(I, f, x, "where", n)]


@builtin("sort", 1)
def _sort(I, a, n):
    xs = list(need_list(a[0], "sort", n))
    sortable(xs, "sort", n)
    return sorted(xs)


@builtin("sort_by", 2)
def _sort_by(I, a, n):
    xs, f = need_list(a[0], "sort_by", n), need_fn(a[1], "sort_by", n)
    keyed = [(I.call(f, [x], n), i, x) for i, x in enumerate(xs)]
    sortable([k for k, _, _ in keyed], "sort_by", n)
    return [x for _, _, x in sorted(keyed, key=lambda t: (t[0], t[1]))]


@builtin("sort_desc", 1)
def _sort_desc(I, a, n):
    return list(reversed(_sort(I, a, n)))


@builtin("sort_desc_by", 2)
def _sort_desc_by(I, a, n):
    xs, f = need_list(a[0], "sort_desc_by", n), need_fn(a[1], "sort_desc_by", n)
    keyed = [(I.call(f, [x], n), i, x) for i, x in enumerate(xs)]
    sortable([k for k, _, _ in keyed], "sort_desc_by", n)
    # stable: equal keys keep their original order
    return [x for _, _, x in sorted(keyed, key=lambda t: (t[0], -t[1]), reverse=True)]


@builtin("count_by", 1, 2)
def _count_by(I, a, n):
    """count_by(xs) counts equal items; count_by(xs, f) counts by key. Returns a map in first-seen order."""
    xs = need_list(a[0], "count_by", n)
    f = need_fn(a[1], "count_by", n) if len(a) == 2 else None
    out = {}
    for x in xs:
        k = I.call(f, [x], n) if f else x
        try:
            out[k] = out.get(k, 0) + 1
        except TypeError:
            raise fail(n, f"count_by keys must be usable as map keys, got {kind(k)}", "E0412")
    return out


@builtin("group_by", 2)
def _group_by(I, a, n):
    xs, f = need_list(a[0], "group_by", n), need_fn(a[1], "group_by", n)
    out = {}
    for x in xs:
        k = I.call(f, [x], n)
        try:
            out.setdefault(k, []).append(x)
        except TypeError:
            raise fail(n, f"group_by keys must be usable as map keys, got {kind(k)}", "E0412")
    return out


@builtin("take", 2)
def _take(I, a, n):
    xs, k = need_list(a[0], "take", n), need_int(a[1], "take", n)
    need(k >= 0, n, "take needs a count of 0 or more")
    return list(xs[:k])


@builtin("skip", 2)
def _skip(I, a, n):
    xs, k = need_list(a[0], "skip", n), need_int(a[1], "skip", n)
    need(k >= 0, n, "skip needs a count of 0 or more")
    return list(xs[k:])


@builtin("first", 1)
def _first(I, a, n):
    xs = need_list(a[0], "first", n)
    return xs[0] if xs else None


@builtin("last", 1)
def _last(I, a, n):
    xs = need_list(a[0], "last", n)
    return xs[-1] if xs else None


@builtin("sum", 1)
def _sum(I, a, n):
    xs = need_list(a[0], "sum", n)
    total = 0
    for x in xs:
        need(type(x) in NUM, n, f"sum needs numbers, found {kind(x)} {short(x)}")
        total = I.ck_int(total + x, n)
    return total


@builtin("count", 1, 2)
def _count(I, a, n):
    xs = need_list(a[0], "count", n)
    if len(a) == 1:
        return len(xs)
    f = need_fn(a[1], "count", n)
    return sum(1 for x in xs if pred(I, f, x, "count", n))


@builtin("any", 2)
def _any(I, a, n):
    xs, f = need_list(a[0], "any", n), need_fn(a[1], "any", n)
    return any(pred(I, f, x, "any", n) for x in xs)


@builtin("all", 2)
def _all(I, a, n):
    xs, f = need_list(a[0], "all", n), need_fn(a[1], "all", n)
    return all(pred(I, f, x, "all", n) for x in xs)


@builtin("find", 2)
def _find(I, a, n):
    xs, f = need_list(a[0], "find", n), need_fn(a[1], "find", n)
    for x in xs:
        if pred(I, f, x, "find", n):
            return x
    return None


@builtin("reduce", 3)
def _reduce(I, a, n):
    xs, acc, f = need_list(a[0], "reduce", n), a[1], need_fn(a[2], "reduce", n)
    for x in xs:
        acc = I.call(f, [acc, x], n)
    return acc


@builtin("zip", 2)
def _zip(I, a, n):
    return list(zip(need_list(a[0], "zip", n), need_list(a[1], "zip", n)))


@builtin("enumerate", 1)
def _enumerate(I, a, n):
    return list(enumerate(need_list(a[0], "enumerate", n)))


@builtin("flat", 1)
def _flat(I, a, n):
    out = []
    for x in need_list(a[0], "flat", n):
        need(type(x) is list, n, f"flat needs a list of lists, found {kind(x)}")
        out.extend(x)
    return out


@builtin("reverse", 1)
def _reverse(I, a, n):
    x = a[0]
    if type(x) is str:
        return x[::-1]
    return list(need_list(x, "reverse", n))[::-1]


@builtin("unique", 1)
def _unique(I, a, n):
    seen, out = set(), []
    for x in need_list(a[0], "unique", n):
        k = freeze(x)
        if k not in seen:
            seen.add(k)
            out.append(x)
    return out


def _extreme(a, n, name, pick):
    if len(a) == 2:
        need_num(a[0], name, n)
        need_num(a[1], name, n)
        return pick(a[0], a[1])
    xs = need_list(a[0], name, n)
    need(len(xs) > 0, n, f"{name} of an empty list", fix=f"check `xs.is_empty` before calling {name}")
    sortable(xs, name, n)
    return pick(xs)


@builtin("min", 1, 2)
def _min(I, a, n):
    return _extreme(a, n, "min", min)


@builtin("max", 1, 2)
def _max(I, a, n):
    return _extreme(a, n, "max", max)


@builtin("join", 1, 2)
def _join(I, a, n):
    xs = need_list(a[0], "join", n)
    sep = need_str(a[1], "join", n) if len(a) == 2 else ""
    for x in xs:
        need(type(x) is str, n, f"join needs a list of str, found {kind(x)}",
             fix='convert first: xs | map str | join ", "')
    return sep.join(xs)


@builtin("contains", 2)
def _contains(I, a, n):
    c, x = a
    if type(c) is str:
        return need_str(x, "contains", n) in c
    if type(c) is dict:
        try:
            return x in c
        except TypeError:
            return False
    return any(I.equal_quiet(x, y) for y in need_list(c, "contains", n))


@builtin("is_empty", 1)
def _is_empty(I, a, n):
    x = a[0]
    need(type(x) in (str, list, tuple, dict), n, f"is_empty needs a str, list or map, got {kind(x)}")
    return len(x) == 0


# ---------- maps ----------

def need_map(v, fname, node):
    if type(v) is not dict:
        raise fail(node, f"{fname} needs a map, got {kind(v)}")
    return v


@builtin("keys", 1)
def _keys(I, a, n):
    return list(need_map(a[0], "keys", n).keys())


@builtin("values", 1)
def _values(I, a, n):
    return list(need_map(a[0], "values", n).values())


@builtin("items", 1)
def _items(I, a, n):
    return list(need_map(a[0], "items", n).items())


@builtin("somes", 1)
def _somes(I, a, n):
    """The values that are there, in order: [1, none, 3] | somes is [1, 3]."""
    return [x for x in need_list(a[0], "somes", n) if x is not None]


@builtin("to_map", 1)
def _to_map(I, a, n):
    """A map from (key, value) pairs; a repeated key keeps its first place and its last value."""
    out = {}
    for pair in need_list(a[0], "to_map", n):
        if type(pair) is not tuple or len(pair) != 2:
            raise fail(n, f"to_map needs (key, value) pairs, got {kind(pair)} {short(pair)}")
        try:
            out[pair[0]] = pair[1]
        except TypeError:
            raise fail(n, f"a {kind(pair[0])} can't be a map key", "E0412")
    return out


@builtin("get", 2)
def _get(I, a, n):
    c, k = a
    if type(c) is dict:
        try:
            return c.get(k)
        except TypeError:
            return None
    if type(c) in (list, tuple, str):
        need_int(k, "get", n)
        return c[k] if -len(c) <= k < len(c) else None
    raise fail(n, f"get needs a map or list, got {kind(c)}")


@builtin("put", 3)
def _put(I, a, n):
    m = dict(need_map(a[0], "put", n))
    try:
        m[a[1]] = a[2]
    except TypeError:
        raise fail(n, f"a {kind(a[1])} can't be a map key", "E0412")
    return m


@builtin("remove", 2)
def _remove(I, a, n):
    m = dict(need_map(a[0], "remove", n))
    m.pop(a[1], None)
    return m


# ---------- strings ----------

@builtin("lower", 1)
def _lower(I, a, n):
    return need_str(a[0], "lower", n).lower()


@builtin("upper", 1)
def _upper(I, a, n):
    return need_str(a[0], "upper", n).upper()


@builtin("trim", 1)
def _trim(I, a, n):
    return need_str(a[0], "trim", n).strip()


@builtin("split", 1, 2)
def _split(I, a, n):
    s = need_str(a[0], "split", n)
    if len(a) == 1:
        return s.split()
    sep = need_str(a[1], "split", n)
    need(sep != "", n, "split separator can't be empty", fix="use `s.chars` to get single characters")
    return s.split(sep)


@builtin("replace", 3)
def _replace(I, a, n):
    return need_str(a[0], "replace", n).replace(need_str(a[1], "replace", n), need_str(a[2], "replace", n))


@builtin("starts_with", 2)
def _starts_with(I, a, n):
    return need_str(a[0], "starts_with", n).startswith(need_str(a[1], "starts_with", n))


@builtin("ends_with", 2)
def _ends_with(I, a, n):
    return need_str(a[0], "ends_with", n).endswith(need_str(a[1], "ends_with", n))


@builtin("is_digits", 1)
def _is_digits(I, a, n):
    s = need_str(a[0], "is_digits", n)
    return s != "" and all("0" <= c <= "9" for c in s)


@builtin("is_letters", 1)
def _is_letters(I, a, n):
    s = need_str(a[0], "is_letters", n)
    return s != "" and s.isalpha()


@builtin("chars", 1)
def _chars(I, a, n):
    return list(need_str(a[0], "chars", n))


@builtin("lines", 1)
def _lines(I, a, n):
    return need_str(a[0], "lines", n).splitlines()


# ---------- math ----------

@builtin("abs", 1)
def _abs(I, a, n):
    return abs(need_num(a[0], "abs", n))


@builtin("round", 1, 2)
def _round(I, a, n):
    x = need_num(a[0], "round", n)
    if len(a) == 1:
        return int(round(x))
    return float(round(x, need_int(a[1], "round", n)))


@builtin("floor", 1)
def _floor(I, a, n):
    return math.floor(need_num(a[0], "floor", n))


@builtin("ceil", 1)
def _ceil(I, a, n):
    return math.ceil(need_num(a[0], "ceil", n))


@builtin("sqrt", 1)
def _sqrt(I, a, n):
    x = need_num(a[0], "sqrt", n)
    need(x >= 0, n, "sqrt of a negative number")
    return math.sqrt(x)


@builtin("pow", 2)
def _pow(I, a, n):
    b, e = need_num(a[0], "pow", n), need_num(a[1], "pow", n)
    if type(b) is int and type(e) is int:
        if e < 0:
            raise fail(n, "pow of whole numbers needs an exponent of 0 or more", "E0420",
                       fix="use a float for a fraction: pow(float(b), e)")
        if abs(b) > 1 and e > 64:
            raise fail(n, "integer overflow (result doesn't fit in 64 bits)", "E0703")
        return I.ck_int(b ** e, n)
    b, e = float(b), float(e)
    try:
        return math.pow(b, e)
    except OverflowError:
        return -math.inf if b < 0 and e % 2 == 1 else math.inf
    except ValueError:  # as every other language: 0 to a negative power is infinite, a root of a negative isn't a number
        if b != 0:
            return math.nan
        return -math.inf if math.copysign(1, b) < 0 and e % 2 == 1 else math.inf


@builtin("div", 2)
def _div(I, a, n):
    x, y = need_int(a[0], "div", n), need_int(a[1], "div", n)
    if y == 0:
        raise fail(n, "division by zero", "E0707")
    return x // y


# ---------- results, optionals, checks ----------

@builtin("Ok", 1)
def _ok(I, a, n):
    return ok(a[0])


@builtin("Err", 1)
def _err(I, a, n):
    return err(a[0])


@builtin("unwrap_or", 2)
def _unwrap_or(I, a, n):
    x, d = a
    if is_result(x):
        return x.fields["value"] if x.ctor == "Ok" else d
    return d if x is None else x


@builtin("unwrap", 1)
def _unwrap(I, a, n):
    x = a[0]
    if is_result(x):
        if x.ctor == "Ok":
            return x.fields["value"]
        raise fail(n, f"unwrap on {show(x, True)}", "E0710", fix="handle the error with `match`, or use unwrap_or")
    if x is None:
        raise fail(n, "unwrap on none", "E0710", fix="handle none with `match`, or use unwrap_or")
    return x


@builtin("assert", 1, 2)
def _assert(I, a, n):
    if type(a[0]) is not bool:
        raise fail(n, f"assert needs a bool, got {kind(a[0])}")
    if not a[0]:
        msg = need_str(a[1], "assert", n) if len(a) == 2 else "assertion failed"
        raise fail(n, msg, "E0706")
    return None


@builtin("panic", 1)
def _panic(I, a, n):
    raise fail(n, show(a[0]), "E0710")
