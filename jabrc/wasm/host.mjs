// The host functions a Jabr WebAssembly module (`jabr build FILE --wasm`) imports from `env`:
// printing, strings, showing / comparing / sorting values, and errors. Shared by run.mjs (Node)
// and the browser playground. They follow the native runtime (jabrc/rt) exactly.
//
// Memory layout (see jabrc/src/wasm.rs): every slot is 8 bytes. A string is an i64 holding
// (address << 32) | byte length. A list is the address of [len, shared, items...]; a record or
// tuple of [fields...]; a sum type of [tag, fields...]; T? is 0 or the address of [value];
// T ! E the address of [tag, value]. The module's descs() is a JSON table of type descriptors:
//   ["int"] ["float"] ["bool"] ["str"] ["none"] ["list", d] ["opt", d] ["res", ok, err]
//   ["tuple", [d...]] ["rec" | "sum", name, [[variant, [[field, d]...]]...]]

/** Thrown to stop the program after a Jabr error has been reported. */
export class JabrStop extends Error {
  constructor() {
    super("stopped");
  }
}

const enc = new TextEncoder();
const dec = new TextDecoder();

// Python's repr() of a float: shortest digits; exponent form below 1e-4 and from 1e16
export function pyFloat(f) {
  if (Number.isNaN(f)) return "nan";
  if (!Number.isFinite(f)) return f > 0 ? "inf" : "-inf";
  if (f === 0) return Object.is(f, -0) ? "-0.0" : "0.0";
  const [mant, expText] = f.toExponential().split("e");
  const exp = Number(expText);
  const neg = mant.startsWith("-");
  const digits = mant.replace("-", "").replace(".", "");
  let s;
  if (exp >= -4 && exp < 16) {
    if (exp >= 0) {
      const whole = digits.padEnd(exp + 1, "0");
      s = whole.slice(0, exp + 1) + "." + (digits.slice(exp + 1) || "0");
    } else {
      s = "0." + "0".repeat(-exp - 1) + digits;
    }
  } else {
    const m = digits.length > 1 ? digits[0] + "." + digits.slice(1) : digits;
    s = m + "e" + (exp < 0 ? "-" : "+") + String(Math.abs(exp)).padStart(2, "0");
  }
  return (neg ? "-" : "") + s;
}

const quote = (s) =>
  '"' + s.replaceAll("\\", "\\\\").replaceAll('"', '\\"').replaceAll("\n", "\\n").replaceAll("\t", "\\t") + '"';
// as the interpreter's short(): at most 60 characters
const short = (s) => ([...s].length > 60 ? [...s].slice(0, 57).join("") + "..." : s);

// compare strings by code point (as Rust and Python do), not by UTF-16 unit
function strCmp(a, b) {
  if (a === b) return 0;
  const x = [...a], y = [...b];
  const n = Math.min(x.length, y.length);
  for (let i = 0; i < n; i++) {
    const p = x[i].codePointAt(0), q = y[i].codePointAt(0);
    if (p !== q) return p < q ? -1 : 1;
  }
  return x.length === y.length ? 0 : x.length < y.length ? -1 : 1;
}

// An error's "in fn" lines: the Jabr functions on the engine's stack, innermost first (at most 15).
// V8 writes frames as "at jabr:name (...)", Firefox and Safari as "jabr:name@...".
function trace() {
  const saved = Error.stackTraceLimit;
  Error.stackTraceLimit = 40;
  const stack = new Error().stack || "";
  Error.stackTraceLimit = saved;
  const names = [...stack.matchAll(/(?:at |^)jabr:([^\s(@]+)/gm)].map((m) => m[1]);
  return names.slice(0, 15).map((n) => `\n  in fn ${n}`).join("");
}

export const STACK_OVERFLOW =
  "error[E0711]: stack overflow: too many nested calls\n  fix: check that the recursion reaches its base case";

/** Whether e is the engine running out of stack. */
export const isStackOverflow = (e) =>
  e instanceof RangeError || (e && e.name === "InternalError" && /recursion/.test(e.message));

const I64_MIN = -(1n << 63n), I64_MAX = (1n << 63n) - 1n;

/**
 * Run a compiled Jabr module. `out(text)` gets standard output (whole lines), `err(text)` an
 * error report. Returns the exit code: 0, or 1 after an error.
 */
export async function runModule(bytes, out, err) {
  let memory, alloc, descs;
  let line = [];
  let values = [];
  const bits = new DataView(new ArrayBuffer(8));
  const f64 = (b) => (bits.setBigInt64(0, b, true), bits.getFloat64(0, true));
  const view = () => new DataView(memory.buffer);
  const load = (addr) => view().getBigInt64(addr, true);

  const text = (s) => {
    const ptr = Number(BigInt.asUintN(64, s) >> 32n), len = Number(s & 0xffffffffn);
    return len === 0 ? "" : dec.decode(new Uint8Array(memory.buffer, ptr, len));
  };
  const make = (str) => {
    const b = enc.encode(str);
    if (b.length === 0) return 0n;
    const ptr = alloc(b.length);
    new Uint8Array(memory.buffer, ptr, b.length).set(b);
    return (BigInt(ptr) << 32n) | BigInt(b.length);
  };
  const items = (list) => {
    const a = Number(list), n = Number(load(a));
    const v = view(), xs = new Array(n);
    for (let i = 0; i < n; i++) xs[i] = v.getBigInt64(a + 16 + 8 * i, true);
    return xs;
  };
  const makeList = (xs) => {
    const a = alloc(16 + 8 * xs.length);
    const v = view();
    v.setBigInt64(a, BigInt(xs.length), true);
    v.setBigInt64(a + 8, 0n, true);
    xs.forEach((x, i) => v.setBigInt64(a + 16 + 8 * i, x, true));
    return BigInt(a);
  };
  const strList = (ss) => makeList(ss.map(make));
  const desc = (d) => (descs ??= JSON.parse(text(instance.exports.descs())))[d];
  const fields = (b, n, from) => Array.from({ length: n }, (_, i) => load(Number(b) + 8 * (from + i)));

  function show(b, d, nested) {
    const t = desc(d);
    switch (t[0]) {
      case "int":
        return String(BigInt.asIntN(64, b));
      case "float":
        return pyFloat(f64(b));
      case "bool":
        return b !== 0n ? "true" : "false";
      case "str":
        return nested ? quote(text(b)) : text(b);
      case "none":
        return "none";
      case "list":
        return "[" + items(b).map((x) => show(x, t[1], true)).join(", ") + "]";
      case "opt":
        return b === 0n ? "none" : show(load(Number(b)), t[1], nested);
      case "res": {
        const tag = load(Number(b));
        return (tag === 0n ? "Ok(" : "Err(") + show(load(Number(b) + 8), t[tag === 0n ? 1 : 2], true) + ")";
      }
      case "tuple": {
        const xs = fields(b, t[1].length, 0).map((x, i) => show(x, t[1][i], true));
        return "(" + xs.join(", ") + (xs.length === 1 ? "," : "") + ")";
      }
      default: {
        const sum = t[0] === "sum";
        const [vname, fds] = t[2][sum ? Number(load(Number(b))) : 0];
        if (fds.length === 0) return vname;
        const xs = fields(b, fds.length, sum ? 1 : 0);
        return vname + "(" + fds.map(([f, fd], i) => `${f}: ${show(xs[i], fd, true)}`).join(", ") + ")";
      }
    }
  }

  function eq(a, b, d) {
    const t = desc(d);
    switch (t[0]) {
      case "float":
        return f64(a) === f64(b);
      case "str":
        return text(a) === text(b);
      case "list": {
        const x = items(a), y = items(b);
        return x.length === y.length && x.every((p, i) => eq(p, y[i], t[1]));
      }
      case "opt":
        return a === 0n || b === 0n ? a === b : eq(load(Number(a)), load(Number(b)), t[1]);
      case "res": {
        const ta = load(Number(a));
        return ta === load(Number(b)) && eq(load(Number(a) + 8), load(Number(b) + 8), t[ta === 0n ? 1 : 2]);
      }
      case "tuple":
        return fields(a, t[1].length, 0).every((p, i) => eq(p, load(Number(b) + 8 * i), t[1][i]));
      case "rec":
      case "sum": {
        const sum = t[0] === "sum";
        const tag = sum ? load(Number(a)) : 0n;
        if (sum && tag !== load(Number(b))) return false;
        const fds = t[2][Number(tag)][1];
        const base = sum ? 1 : 0;
        return fds.every(([, fd], i) => eq(load(Number(a) + 8 * (base + i)), load(Number(b) + 8 * (base + i)), fd));
      }
      default:
        return a === b;
    }
  }

  function cmp(a, b, d) {
    const t = desc(d);
    switch (t[0]) {
      case "int": {
        const x = BigInt.asIntN(64, a), y = BigInt.asIntN(64, b);
        return x < y ? -1 : x > y ? 1 : 0;
      }
      case "float": {
        const x = f64(a), y = f64(b);
        return x < y ? -1 : x > y ? 1 : 0;
      }
      case "bool":
        return a < b ? -1 : a > b ? 1 : 0;
      case "str":
        return strCmp(text(a), text(b));
      case "tuple":
        for (let i = 0; i < t[1].length; i++) {
          const o = cmp(load(Number(a) + 8 * i), load(Number(b) + 8 * i), t[1][i]);
          if (o !== 0) return o;
        }
        return 0;
      default:
        return 0;
    }
  }

  const failWith = (msg, vals) => {
    let m = text(msg);
    for (const v of vals) m = m.replace("\u0001", v);
    err(m + trace());
    throw new JabrStop();
  };

  const env = {
    print_str: (s) => line.push(text(s)),
    print_int: (v) => line.push(String(v)),
    print_float: (v) => line.push(pyFloat(v)),
    print_bool: (v) => line.push(v ? "true" : "false"),
    print_sep: () => {},
    print_end: () => {
      out(line.join(" ") + "\n");
      line = [];
    },
    fail: (s) => failWith(s, values),
    val_int: (v) => values.push(String(v)),
    val_float: (v) => values.push(pyFloat(v)),
    val_bool: (v) => values.push(v ? "true" : "false"),
    val_str: (v) => values.push(short(quote(text(v)))),
    val_any: (b, d) => values.push(short(show(b, d, true))),
    show: (b, d, nested) => make(show(b, d, nested !== 0)),
    eq: (a, b, d) => (eq(a, b, d) ? 1 : 0),
    cmp: (a, b, d) => cmp(a, b, d),
    sort: (list, d, desc_) => {
      const xs = items(list).sort((a, b) => cmp(a, b, d));
      if (desc_) xs.reverse();
      return makeList(xs);
    },
    sort_by: (list, keys, d, desc_) => {
      const xs = items(list), ks = items(keys);
      const idx = xs.map((_, i) => i).sort((a, b) => (desc_ ? -1 : 1) * cmp(ks[a], ks[b], d));
      return makeList(idx.map((i) => xs[i]));
    },
    unique: (list, d) => {
      const outs = [];
      for (const x of items(list)) if (!outs.some((y) => eq(x, y, d))) outs.push(x);
      return makeList(outs);
    },
    str_of_int: (v) => make(String(v)),
    str_of_float: (v) => make(pyFloat(v)),
    str_of_bool: (v) => make(v ? "true" : "false"),
    str_concat: (a, b) => (a === 0n ? b : b === 0n ? a : make(text(a) + text(b))),
    str_eq: (a, b) => (text(a) === text(b) ? 1 : 0),
    str_len: (s) => BigInt([...text(s)].length),
    str_cmp: (a, b) => strCmp(text(a), text(b)),
    str_at: (s, i, msg) => {
      const cs = [...text(s)], n = BigInt(cs.length);
      const j = i < 0n ? i + n : i; // -1 is the last character
      if (j < 0n || j >= n) failWith(msg, [String(i), String(n)]);
      return make(cs[Number(j)]);
    },
    str_get: (s, i) => {
      const cs = [...text(s)], n = BigInt(cs.length);
      const j = i < 0n ? i + n : i;
      if (j < 0n || j >= n) return 0n;
      const p = alloc(8);
      view().setBigInt64(p, make(cs[Number(j)]), true);
      return BigInt(p);
    },
    lower: (s) => make(text(s).toLowerCase()),
    upper: (s) => make(text(s).toUpperCase()),
    trim: (s) => make(text(s).trim()),
    split: (s, sep, msg) => {
      const x = text(sep);
      if (x === "") failWith(msg, []);
      return strList(text(s).split(x));
    },
    split_ws: (s) => strList(text(s).split(/\s+/).filter((p) => p !== "")),
    replace: (s, a, b) => make(text(s).replaceAll(text(a), text(b))),
    starts_with: (a, b) => (text(a).startsWith(text(b)) ? 1 : 0),
    ends_with: (a, b) => (text(a).endsWith(text(b)) ? 1 : 0),
    str_contains: (a, b) => (text(a).includes(text(b)) ? 1 : 0),
    chars: (s) => strList([...text(s)]),
    // as Rust's str::lines(): split on \n, drop a \r before it, no empty last line
    lines: (s) => {
      const t = text(s);
      if (t === "") return strList([]);
      const ls = t.split("\n").map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
      if (t.endsWith("\n")) ls.pop();
      return strList(ls);
    },
    is_digits: (s) => (/^[0-9]+$/.test(text(s)) ? 1 : 0),
    is_letters: (s) => (/^\p{Alphabetic}+$/u.test(text(s)) ? 1 : 0),
    str_reverse: (s) => make([...text(s)].reverse().join("")),
    join: (list, sep) => make(items(list).map(text).join(sep === 0n ? "" : text(sep))),
    str_to_int: (s, msg) => {
      const t = text(s).trim().replaceAll("_", "");
      if (/^[+-]?[0-9]+$/.test(t)) {
        const v = BigInt(t);
        if (v >= I64_MIN && v <= I64_MAX) return v;
      }
      return failWith(msg, [quote(text(s))]);
    },
    str_to_float: (s, msg) => {
      const t = text(s).trim();
      if (/^[+-]?(([0-9]+\.?[0-9]*|\.[0-9]+)([eE][+-]?[0-9]+)?|inf|infinity|nan)$/i.test(t)) {
        const u = t.toLowerCase().replace(/^([+-]?)inf(inity)?$/, "$1Infinity");
        return /nan/.test(u) ? NaN : Number(u);
      }
      return failWith(msg, [quote(text(s))]);
    },
    round_to: (x, n) => {
      const k = Number(n);
      const r = Number(x.toFixed(Math.max(0, Math.min(100, k))));
      // Python rounds an exact half to even
      const scaled = x * 10 ** k;
      if (Math.abs(scaled % 1) === 0.5) return (2 * Math.round(scaled / 2)) / 10 ** k;
      return r;
    },
    pow_int: (b, e, msg) => {
      if (e < 0n) {
        if (b === 1n || b === 0n) return b;
        if (b === -1n) return e % 2n === 0n ? 1n : -1n;
        return failWith(msg, []);
      }
      if (e > 64n && b !== 0n && b !== 1n && b !== -1n) return failWith(msg, []);
      const r = b ** e;
      if (r < I64_MIN || r > I64_MAX) return failWith(msg, []);
      return r;
    },
    pow_float: (a, b) => Math.pow(a, b),
    // seconds since 1970, as a float (as the native runtime)
    now: () => (performance.timeOrigin + performance.now()) / 1000,
  };
  let instance;
  try {
    ({ instance } = await WebAssembly.instantiate(bytes, { env }));
    memory = instance.exports.memory;
    alloc = instance.exports.alloc;
    instance.exports.main();
    return 0;
  } catch (e) {
    if (e instanceof JabrStop) return 1;
    err(isStackOverflow(e) ? STACK_OVERFLOW : `error: ${e.message}`);
    return 1;
  }
}
