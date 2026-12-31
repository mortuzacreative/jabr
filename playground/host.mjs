// The host functions a Jabr WebAssembly module (`jabr build FILE --wasm`) imports from `env`:
// printing, strings, maps, showing / comparing / sorting values, errors, and the garbage
// collector. Shared by run.mjs (Node), the browser playground and the JavaScript packages that
// `jabr build FILE --js` writes (loadLibrary). They follow the native
// runtime (jabrc/rt) exactly. How values are laid out in memory: see jabrc/src/wasm.rs.
//
// The module's descs() is a JSON table: `types` are type descriptors
//   ["int"] ["float"] ["bool"] ["str"] ["none"] ["fn"] ["list", d] ["opt", d] ["res", ok, err]
//   ["map", key, value] ["tuple", [d...]] ["rec" | "sum", name, [[variant, [[field, d]...]]...]]
// and `globals`, `heads`, `stack` say where the shared variables, the free lists and the
// shadow stack are.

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
 * The heap: pages of 64 KB after the module's own memory. A page holds blocks of one size and
 * kind (kind 1: no addresses inside), or is part of one big block. The module takes small
 * blocks from the free lists in its memory; `allocSlow` refills them. `collect` marks what the
 * shared variables and the shadow stack lead to, treating anything that looks like the address
 * of a block as one, and puts every other block on a free list.
 */
class Heap {
  static PAGE = 65536;
  // block sizes: every multiple of 16 up to 512 (the module's free lists), then steps
  static SIZES = [...Array.from({ length: 33 }, (_, i) => i * 16), 768, 1024, 1536, 2048, 3072, 4096, 5456, 8192, 10912, 16384, 21840, 32768];

  constructor(memory, table, stress) {
    this.memory = memory;
    this.table = table;
    this.stress = stress;
    this.first = memory.buffer.byteLength / Heap.PAGE; // the module's own pages come before
    this.pages = []; // by page - first: 0 free, {size, kind, bump} or {big: pages, kind}, or -1 inside a big block
    this.big = [new Map(), new Map()]; // per kind: free blocks larger than 512 bytes, by size
    this.maps = new Map(); // address of a map -> its index (key -> position)
    this.refresh();
  }

  refresh() {
    this.i32 = new Int32Array(this.memory.buffer);
    this.u32 = new Uint32Array(this.memory.buffer);
  }

  /** The first of n free pages in a row, growing memory if there are none. */
  span(n) {
    let run = 0;
    for (let i = 0; i < this.pages.length; i++) {
      run = this.pages[i] === 0 ? run + 1 : 0;
      if (run === n) return i - n + 1;
    }
    const at = this.pages.length - run; // the free pages at the end count
    const need = n - run;
    // grow by at least a quarter, so growing stays rare
    const want = Math.max(need, Math.min(1024, (this.first + this.pages.length) >> 2));
    const extra = this.grow(want) ? want : this.grow(need) ? need : 0;
    if (!extra) throw new Error("out of memory");
    for (let i = 0; i < extra; i++) this.pages.push(0);
    this.refresh();
    return at;
  }

  grow(n) {
    try {
      this.memory.grow(n);
      return true;
    } catch {
      return false;
    }
  }

  allocSlow(n, kind) {
    if (n > 32768) {
      const count = Math.ceil(n / Heap.PAGE);
      const p = this.span(count);
      this.pages[p] = { big: count, kind };
      for (let i = 1; i < count; i++) this.pages[p + i] = -1;
      return (this.first + p) * Heap.PAGE;
    }
    const size = n <= 512 ? Math.max(16, (n + 15) & ~15) : Heap.SIZES.find((s) => s >= n);
    if (size > 512) {
      const free = this.big[kind].get(size);
      if (free?.length) return free.pop();
    }
    const p = this.span(1);
    this.pages[p] = { size, kind };
    const start = (this.first + p) * Heap.PAGE;
    const blocks = Math.floor(Heap.PAGE / size);
    if (size > 512) {
      const free = [];
      for (let i = blocks - 1; i > 0; i--) free.push(start + i * size);
      this.big[kind].set(size, free);
    } else {
      // the rest of the page goes on the module's (empty) free list for the size
      const { i32 } = this, step = size >> 2;
      let at = (start >> 2) + step;
      for (let i = 1; i < blocks - 1; i++, at += step) i32[at] = (at + step) << 2;
      if (blocks > 1) i32[at] = 0;
      i32[this.head(size, kind)] = blocks > 1 ? start + size : 0;
    }
    return start;
  }

  head(size, kind) {
    return (this.table.heads >> 2) + kind * 33 + (size >> 4);
  }

  /** Free every block nothing leads to. Returns how much may be allocated before the next time. */
  collect(sp) {
    const { u32, i32, pages, first } = this;
    const PAGE = Heap.PAGE;
    // one mark per 16 bytes of heap
    const marks = this.marks?.length >= pages.length * 4096 ? this.marks.fill(0, 0, pages.length * 4096) : (this.marks = new Uint8Array(pages.length * 4096 * 2));
    const base = first * PAGE;
    const todo = [];
    const mark = (addr) => {
      const at = addr - base;
      if (at < 0) return;
      const page = pages[at >>> 16];
      if (!page || page === -1) return;
      if (page.big ? (at & 0xffff) !== 0 : (at & 0xffff) % page.size !== 0) return;
      if (marks[at >>> 4]) return;
      marks[at >>> 4] = 1;
      if (page.kind === 0) todo.push(addr, page.big ? page.big * PAGE : page.size);
    };
    const scan = (from, bytes) => {
      for (let i = from >>> 2, end = (from + bytes) >>> 2; i < end; i += 2) {
        // an address, or a string: (address << 32) | length
        const hi = u32[i + 1];
        const a = hi === 0 ? u32[i] : hi;
        if (a >= base) mark(a);
      }
    };
    scan(this.table.globals[0], 8 * this.table.globals[1]);
    scan(this.table.stack, sp - this.table.stack);
    while (todo.length) {
      const bytes = todo.pop();
      scan(todo.pop(), bytes);
    }
    if (this.stress) {
      // overwrite what's free, so using it by mistake shows
      for (let p = 0; p < pages.length; p++) {
        const size = pages[p] === 0 ? PAGE : pages[p].size ?? 0;
        for (let at = 0; size && at + size <= PAGE; at += size) {
          if (!marks[p * 4096 + (at >> 4)]) u32.fill(0x5a5a5a5a, (base + p * PAGE + at) >> 2, (base + p * PAGE + at + size) >> 2);
        }
      }
    }
    // rebuild the free lists from the unmarked blocks; pages with nothing in use become free
    let live = 0;
    i32.fill(0, this.table.heads >> 2, (this.table.heads >> 2) + 66);
    this.big = [new Map(), new Map()];
    for (let p = 0; p < pages.length; p++) {
      const page = pages[p];
      if (!page || page === -1) continue;
      const m = p * 4096;
      if (page.big) {
        const n = page.big;
        if (marks[m]) live += n * PAGE;
        else for (let i = 0; i < n; i++) pages[p + i] = 0;
        continue;
      }
      const step = page.size >> 4, blocks = Math.floor(PAGE / page.size);
      let used = 0;
      for (let i = 0, k = m; i < blocks; i++, k += step) used += marks[k];
      if (used === 0) {
        pages[p] = 0;
        continue;
      }
      live += used * page.size;
      if (used === blocks) continue;
      const start = base + p * PAGE;
      if (page.size > 512) {
        const lists = this.big[page.kind];
        if (!lists.has(page.size)) lists.set(page.size, []);
        const free = lists.get(page.size);
        for (let i = 0, k = m; i < blocks; i++, k += step) if (!marks[k]) free.push(start + i * page.size);
      } else {
        const head = this.head(page.size, page.kind);
        let next = i32[head];
        for (let i = blocks - 1, k = m + (blocks - 1) * step; i >= 0; i--, k -= step) {
          if (marks[k]) continue;
          const addr = start + i * page.size;
          i32[addr >> 2] = next;
          next = addr;
        }
        i32[head] = next;
      }
    }
    for (const a of this.maps.keys()) if (!marks[(a - base) >>> 4]) this.maps.delete(a);
    return this.stress ? 0 : Math.min(0x40000000, Math.max(32 << 20, live));
  }
}

/** The host functions for one module (`env`), and `attach` for its instance. */
function createHost(out, err, stress) {
  let paused = false; // while a library's arguments are made: nothing leads to them yet
  let memory, alloc, heap, types;
  let line = [];
  let values = [];
  const bits = new DataView(new ArrayBuffer(8));
  const f64 = (b) => (bits.setBigInt64(0, b, true), bits.getFloat64(0, true));
  // views of the module's memory, made again when it grows
  let u8 = new Uint8Array(0), dv;
  const bytesOf = () => {
    if (u8.length === 0) {
      u8 = new Uint8Array(memory.buffer);
      dv = new DataView(memory.buffer);
    }
    return u8;
  };
  const view = () => (bytesOf(), dv);
  const load = (addr) => view().getBigInt64(addr, true);

  const addrOf = (s) => Number(BigInt.asUintN(64, s) >> 32n);
  const lenOf = (s) => Number(s & 0xffffffffn);
  const text = (s) => {
    const len = lenOf(s);
    if (len === 0) return "";
    const ptr = addrOf(s), m = bytesOf();
    if (len < 32) {
      // short and ASCII: quicker by hand
      let t = "";
      for (let i = ptr; i < ptr + len; i++) {
        if (m[i] > 127) return dec.decode(m.subarray(ptr, ptr + len));
        t += String.fromCharCode(m[i]);
      }
      return t;
    }
    return dec.decode(m.subarray(ptr, ptr + len));
  };
  const strBlock = (n) => alloc(n, 1); // a block with no addresses inside
  const make = (str) => {
    if (str.length === 0) return 0n;
    if (str.length < 32) {
      let ascii = true;
      for (let i = 0; i < str.length; i++) if (str.charCodeAt(i) > 127) ascii = false;
      if (ascii) {
        const ptr = strBlock(str.length), m = bytesOf();
        for (let i = 0; i < str.length; i++) m[ptr + i] = str.charCodeAt(i);
        return (BigInt(ptr) << 32n) | BigInt(str.length);
      }
    }
    const b = enc.encode(str);
    const ptr = strBlock(b.length);
    bytesOf().set(b, ptr);
    return (BigInt(ptr) << 32n) | BigInt(b.length);
  };
  const sameBytes = (a, b) => {
    if (a === b) return true;
    const n = lenOf(a);
    if (n !== lenOf(b)) return false;
    const m = bytesOf(), p = addrOf(a), q = addrOf(b);
    for (let i = 0; i < n; i++) if (m[p + i] !== m[q + i]) return false;
    return true;
  };
  // lists: [len i64, shared i32, 2 * capacity + (1 if an item takes one byte, not 8) i32, items...]
  const width = (list) => (view().getInt32(Number(list) + 12, true) & 1 ? 1 : 8);
  const items = (list) => {
    const a = Number(list), n = Number(load(a)), v = view(), xs = new Array(n);
    if (width(list) === 1) for (let i = 0; i < n; i++) xs[i] = BigInt(u8[a + 16 + i]);
    else for (let i = 0; i < n; i++) xs[i] = v.getBigInt64(a + 16 + 8 * i, true);
    return xs;
  };
  const makeList = (xs, w = 8) => {
    const a = alloc(16 + w * xs.length, 0);
    const v = view();
    v.setBigInt64(a, BigInt(xs.length), true);
    v.setInt32(a + 8, 0, true);
    v.setInt32(a + 12, 2 * xs.length + (w === 1 ? 1 : 0), true);
    if (w === 1) for (let i = 0; i < xs.length; i++) u8[a + 16 + i] = Number(xs[i]);
    else for (let i = 0; i < xs.length; i++) v.setBigInt64(a + 16 + 8 * i, xs[i], true);
    return BigInt(a);
  };
  const makeSlots = (xs) => {
    const a = alloc(8 * xs.length, 0), v = view();
    for (let i = 0; i < xs.length; i++) v.setBigInt64(a + 8 * i, xs[i], true);
    return BigInt(a);
  };
  const strList = (ss) => makeList(ss.map(make));
  const desc = (d) => types[d];
  const fields = (b, n, from) => Array.from({ length: n }, (_, i) => load(Number(b) + 8 * (from + i)));

  // ---------- maps ----------
  // [len i64, shared i32, _, keys, values, capacity]: arrays of slots in insertion order. The
  // index (key -> position) is a JavaScript Map kept beside the heap.

  // a key as something a JavaScript Map compares the way Jabr does (1 and 1.0 are the same)
  const number = (b) => {
    const n = Number(b);
    return Number.isSafeInteger(n) ? n : b;
  };
  function keyOf(b, d) {
    const t = desc(d);
    switch (t[0]) {
      case "int":
        return number(BigInt.asIntN(64, b));
      case "bool":
        return b !== 0n ? 1 : 0;
      case "float": {
        const f = f64(b);
        return Number.isInteger(f) && Math.abs(f) < 9.2e18 ? number(BigInt(f)) : f;
      }
      case "str":
        return text(b);
      case "fn":
        return Number(b);
      case "opt":
        return b === 0n ? null : keyOf(load(Number(b)), t[1]);
      case "none":
        return null;
      default:
        return partKey(b, d);
    }
  }
  // the key of a value with parts, as a text only equal values share
  function partKey(b, d) {
    const t = desc(d);
    const part = (x, xd) => {
      const k = keyOf(x, xd);
      return typeof k === "string" ? k.length + ":" + k : String(k);
    };
    switch (t[0]) {
      case "list":
        return "[" + items(b).map((x) => part(x, t[1])).join() + "]";
      case "map":
        return "{}";
      case "tuple":
        return "(" + fields(b, t[1].length, 0).map((x, i) => part(x, t[1][i])).join() + ")";
      case "res": {
        const tag = load(Number(b));
        return tag + "(" + part(load(Number(b) + 8), t[tag === 0n ? 1 : 2]) + ")";
      }
      default: {
        const sum = t[0] === "sum";
        const tag = sum ? Number(load(Number(b))) : 0;
        const fds = t[2][tag][1];
        return tag + "(" + fields(b, fds.length, sum ? 1 : 0).map((x, i) => part(x, fds[i][1])).join() + ")";
      }
    }
  }
  const mapLen = (m) => Number(load(Number(m)));
  const mapKeys = (m) => slots(load(Number(m) + 16), mapLen(m));
  const mapVals = (m) => slots(load(Number(m) + 24), mapLen(m));
  const slots = (at, n) => {
    const v = view(), a = Number(at), xs = new Array(n);
    for (let i = 0; i < n; i++) xs[i] = v.getBigInt64(a + 8 * i, true);
    return xs;
  };
  const makeMap = (keys, vals, index) => {
    const n = keys.length;
    const m = alloc(40, 0);
    const [k, w] = n ? [makeSlots(keys), makeSlots(vals)] : [0n, 0n];
    const v = view();
    v.setBigInt64(m, BigInt(n), true);
    v.setBigInt64(m + 8, 0n, true);
    v.setBigInt64(m + 16, k, true);
    v.setBigInt64(m + 24, w, true);
    v.setBigInt64(m + 32, BigInt(n), true);
    heap.maps.set(m, index);
    return BigInt(m);
  };
  const mapPut = (m, k, x, kd) => {
    const a = Number(m), index = heap.maps.get(a), key = keyOf(k, kd);
    const i = index.get(key);
    if (i !== undefined) {
      view().setBigInt64(Number(load(a + 24)) + 8 * i, x, true);
      return;
    }
    const n = index.size;
    if (n === Number(load(a + 32))) {
      // full: arrays twice as long
      const cap = Math.max(4, 2 * n);
      for (const at of [16, 24]) {
        const bigger = alloc(8 * cap, 0);
        const old = Number(load(a + at));
        if (n) bytesOf().copyWithin(bigger, old, old + 8 * n);
        view().setBigInt64(a + at, BigInt(bigger), true);
      }
      view().setBigInt64(a + 32, BigInt(cap), true);
    }
    index.set(key, n);
    const v = view();
    v.setBigInt64(Number(load(a + 16)) + 8 * n, k, true);
    v.setBigInt64(Number(load(a + 24)) + 8 * n, x, true);
    v.setBigInt64(a, BigInt(n + 1), true);
  };
  const mapFind = (m, k, kd) => heap.maps.get(Number(m)).get(keyOf(k, kd)) ?? -1;
  const mapOf = (pairs, kd) => {
    // (built here, then written once)
    const keys = [], vals = [], index = new Map();
    for (const [k, x] of pairs) {
      const key = keyOf(k, kd), i = index.get(key);
      if (i !== undefined) vals[i] = x;
      else {
        index.set(key, keys.length);
        keys.push(k);
        vals.push(x);
      }
    }
    return makeMap(keys, vals, index);
  };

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
      case "fn":
        return "<fn " + text(load(Number(b) + 8)) + ">";
      case "map": {
        const vals = mapVals(b);
        return "{" + mapKeys(b).map((k, i) => show(k, t[1], true) + ": " + show(vals[i], t[2], true)).join(", ") + "}";
      }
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
        return sameBytes(a, b);
      case "map": {
        const vals = mapVals(a), others = mapVals(b);
        return mapLen(a) === mapLen(b) && mapKeys(a).every((k, i) => {
          const j = mapFind(b, k, t[1]);
          return j >= 0 && eq(vals[i], others[j], t[2]);
        });
      }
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
    if (m[0] === "\u0002") {
      // in the contract of a function called through a value: \u0002CODE\u0003TEXT\u0003REST, and
      // the place of the call has \u0005 for the code and \u0004 for the text
      const [code, what, rest] = m.slice(1).split("\u0003");
      m = text(instance.exports.site.value).replace("\u0005", () => code).replace("\u0004", () => what) + rest;
    }
    for (const v of vals) m = m.replace("\u0001", () => v);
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
    // a function value used effects the function running doesn't declare; `running` is its name,
    // with the effects it has in bits 28 to 31 (in the order fs, net, io, db)
    fail_effects: (msg, running, needed) => {
      const has = Number((running >> 28n) & 15n);
      const name = text(running & ~(15n << 28n));
      const list = (bits) => [["db", 8], ["fs", 1], ["io", 4], ["net", 2]].filter(([, b]) => bits & b).map(([n]) => n).join(", ");
      failWith(msg, [name, list(needed & ~has), list(needed | has), name]);
    },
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
      return makeList(xs, width(list));
    },
    sort_by: (list, keys, d, desc_) => {
      const xs = items(list), ks = items(keys);
      const idx = xs.map((_, i) => i).sort((a, b) => (desc_ ? -1 : 1) * cmp(ks[a], ks[b], d));
      return makeList(idx.map((i) => xs[i]), width(list));
    },
    unique: (list, d) => {
      const outs = [];
      for (const x of items(list)) if (!outs.some((y) => eq(x, y, d))) outs.push(x);
      return makeList(outs, width(list));
    },
    str_of_int: (v) => make(String(v)),
    str_of_float: (v) => make(pyFloat(v)),
    str_of_bool: (v) => make(v ? "true" : "false"),
    str_concat: (a, b) => {
      const n = lenOf(a), m = lenOf(b);
      if (n === 0) return b;
      if (m === 0) return a;
      const at = strBlock(n + m), p = addrOf(a), q = addrOf(b);
      bytesOf().copyWithin(at, p, p + n);
      u8.copyWithin(at + n, q, q + m);
      return (BigInt(at) << 32n) | BigInt(n + m);
    },
    str_eq: (a, b) => (sameBytes(a, b) ? 1 : 0),
    str_len: (s) => {
      // characters: the bytes that don't continue one
      const m = bytesOf(), p = addrOf(s), end = p + lenOf(s);
      let n = 0;
      for (let i = p; i < end; i++) if ((m[i] & 0xc0) !== 0x80) n++;
      return BigInt(n);
    },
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
      return makeSlots([make(cs[Number(j)])]);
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
    // as Python: the exact value of x to n decimal places, an exact half to the even digit
    round_to: (x, n) => {
      if (!Number.isFinite(x) || n > 323n) return x;
      if (n < -330n) return x < 0 ? -0 : 0;
      // |x| = mantissa * 2^exponent, exactly
      bits.setFloat64(0, Math.abs(x), true);
      const b = bits.getBigInt64(0, true), e = Number(b >> 52n);
      const mantissa = (b & 0xfffffffffffffn) | (e ? 1n << 52n : 0n), exponent = (e || 1) - 1075;
      let num = mantissa * (n > 0n ? 10n ** n : 1n), den = n < 0n ? 10n ** -n : 1n;
      if (exponent > 0) num <<= BigInt(exponent);
      else den <<= BigInt(-exponent);
      let q = num / den;
      const twice = 2n * (num % den);
      if (twice > den || (twice === den && q % 2n === 1n)) q += 1n;
      const r = Number(`${q}e${-n}`);
      return x < 0 || Object.is(x, -0) ? -r : r;
    },
    pow_int: (b, e, msg) => {
      if (e > 64n && b !== 0n && b !== 1n && b !== -1n) return failWith(msg, []);
      const r = b ** e;
      if (r < I64_MIN || r > I64_MAX) return failWith(msg, []);
      return r;
    },
    fmod: (a, b) => {
      const r = a % b;
      if (r === 0) return b < 0 ? -0 : 0;
      return r < 0 !== b < 0 ? r + b : r;
    },
    // (1 to any power is 1, as everywhere but in JavaScript)
    pow_float: (a, b) => (a === 1 || (a === -1 && Math.abs(b) === Infinity) ? 1 : Math.pow(a, b)),
    random: () => Math.random(),
    // seconds since 1970, as a float (as the native runtime)
    now: () => (performance.timeOrigin + performance.now()) / 1000,
    alloc_slow: (n, kind) => {
      const p = heap.allocSlow(n >>> 0, kind);
      u8 = new Uint8Array(0); // memory may have grown
      return p;
    },
    gc: (sp) => (paused ? 32 << 20 : heap.collect(sp)),
    list_grow: (list, kind) => {
      const a = Number(list), n = Number(load(a)), w = width(list), cap = Math.max(4, 2 * n);
      const b = alloc(16 + w * cap, kind);
      bytesOf().copyWithin(b, a, a + 16 + w * n);
      dv.setInt32(b + 8, 0, true);
      dv.setInt32(b + 12, 2 * cap + (w === 1 ? 1 : 0), true);
      return BigInt(b);
    },
    map_new: () => makeMap([], [], new Map()),
    map_copy: (m) => makeMap(mapKeys(m), mapVals(m), new Map(heap.maps.get(Number(m)))),
    map_put: mapPut,
    map_find: mapFind,
    map_val: (m, i) => load(Number(load(Number(m) + 24)) + 8 * i),
    map_get: (m, k, kd, msg) => {
      const i = mapFind(m, k, kd);
      if (i < 0) return failWith(msg, [short(show(k, kd, true))]);
      return load(Number(load(Number(m) + 24)) + 8 * i);
    },
    map_remove: (m, k, kd) => {
      const a = Number(m), index = heap.maps.get(a), key = keyOf(k, kd), i = index.get(key);
      if (i === undefined) return;
      const n = index.size;
      for (const at of [16, 24]) {
        const s = Number(load(a + at));
        bytesOf().copyWithin(s + 8 * i, s + 8 * (i + 1), s + 8 * n);
      }
      index.delete(key);
      for (const [k2, j] of index) if (j > i) index.set(k2, j - 1);
      view().setBigInt64(a, BigInt(n - 1), true);
    },
    map_keys: (m, w) => makeList(mapKeys(m), w),
    map_values: (m, w) => makeList(mapVals(m), w),
    map_items: (m) => {
      const vals = mapVals(m);
      return makeList(mapKeys(m).map((k, i) => makeSlots([k, vals[i]])));
    },
    to_map: (list, kd) => mapOf(items(list).map((t) => [load(Number(t)), load(Number(t) + 8)]), kd),
    count_by: (keys, kd) => {
      const counts = new Map(), first = [];
      for (const k of items(keys)) {
        const key = keyOf(k, kd), n = counts.get(key);
        if (n === undefined) first.push(k);
        counts.set(key, (n ?? 0) + 1);
      }
      const ns = [...counts.values()].map(BigInt);
      return makeMap(first, ns, new Map([...counts.keys()].map((k, i) => [k, i])));
    },
    group_by: (list, keys, kd) => {
      const groups = new Map(), first = [], xs = items(list), w = width(list);
      items(keys).forEach((k, i) => {
        const key = keyOf(k, kd);
        if (!groups.has(key)) {
          groups.set(key, []);
          first.push(k);
        }
        groups.get(key).push(xs[i]);
      });
      return makeMap(first, [...groups.values()].map((g) => makeList(g, w)), new Map([...groups.keys()].map((k, i) => [k, i])));
    },
  };

  // ---------- values between JavaScript and Jabr (for libraries) ----------

  const typeName = (d) => {
    const t = desc(d);
    switch (t[0]) {
      case "list":
        return `[${typeName(t[1])}]`;
      case "opt":
        return desc(t[1])[0] === "none" ? "none" : typeName(t[1]) + "?";
      case "res":
        return `${typeName(t[1])} ! ${typeName(t[2])}`;
      case "map":
        return `{${typeName(t[1])}: ${typeName(t[2])}}`;
      case "tuple":
        return `(${t[1].map(typeName).join(", ")})`;
      case "rec":
      case "sum":
        return t[1];
      default:
        return t[0];
    }
  };
  // a JavaScript value, for a message
  const describe = (x) => {
    if (typeof x === "string") return short(quote(x));
    if (typeof x === "bigint") return `${x}n`;
    if (Array.isArray(x)) return "an array";
    if (x instanceof Map) return "a Map";
    if (typeof x === "object" && x !== null) return "an object";
    return typeof x === "function" ? "a function" : String(x);
  };
  const wrong = (where, want, x) => {
    throw new JabrError("E0401", `${where}: expected ${want}, got ${describe(x)}`);
  };
  // (an object's own or inherited value, but not what every object has, like `constructor`)
  const prop = (x, f) => (x[f] === Object.prototype[f] ? undefined : x[f]);
  const isObject = (x) => typeof x === "object" && x !== null && !Array.isArray(x) && !(x instanceof Map);
  const known = (x, names, where, what) => {
    for (const k of Object.keys(x)) {
      if (!names.includes(k)) throw new JabrError("E0602", `${where}: ${what} has no field '${k}'`, `the fields are: ${names.join(", ")}`);
    }
  };
  const isEnum = (t) => t[2].every(([, fds]) => fds.length === 0);

  /** The slot for a JavaScript value of the type d. `where` says what it is, for errors. */
  function fromJs(x, d, where) {
    const t = desc(d);
    switch (t[0]) {
      case "int":
        if (typeof x === "bigint" && x >= I64_MIN && x <= I64_MAX) return x;
        if (Number.isSafeInteger(x)) return BigInt(x);
        return wrong(where, "a whole number (int)", x);
      case "float":
        if (typeof x !== "number") return wrong(where, "a number (float)", x);
        bits.setFloat64(0, x, true);
        return bits.getBigInt64(0, true);
      case "bool":
        if (typeof x !== "boolean") return wrong(where, "true or false (bool)", x);
        return x ? 1n : 0n;
      case "str":
        if (typeof x !== "string") return wrong(where, "a string (str)", x);
        return make(x);
      case "none":
        if (x !== null && x !== undefined) return wrong(where, "null (none)", x);
        return 0n;
      case "opt":
        if (x === null || x === undefined) return 0n;
        if (desc(t[1])[0] === "none") return wrong(where, "null (none)", x);
        return makeSlots([fromJs(x, t[1], where)]);
      case "list": {
        if (!Array.isArray(x)) return wrong(where, `an array (${typeName(d)})`, x);
        // (Array.from: a hole is undefined, not skipped)
        const xs = Array.from(x, (y, i) => fromJs(y, t[1], `item ${i} of ${where}`));
        return makeList(xs, desc(t[1])[0] === "bool" ? 1 : 8);
      }
      case "tuple": {
        const n = t[1].length;
        if (!Array.isArray(x) || x.length !== n) return wrong(where, `an array of ${n} (${typeName(d)})`, x);
        return makeSlots(t[1].map((id, i) => fromJs(x[i], id, `part ${i} of ${where}`)));
      }
      case "map": {
        const named = desc(t[1])[0] === "str";
        if (!(x instanceof Map) && !(named && isObject(x))) return wrong(where, `a Map${named ? " or an object" : ""} (${typeName(d)})`, x);
        const pairs = x instanceof Map ? [...x] : Object.entries(x);
        return mapOf(
          pairs.map(([k, v]) => [fromJs(k, t[1], `a key of ${where}`), fromJs(v, t[2], `${describe(k)} of ${where}`)]),
          t[1],
        );
      }
      case "res": {
        if (!isObject(x) || typeof x.ok !== "boolean") return wrong(where, `{ok: true, value} or {ok: false, error} (${typeName(d)})`, x);
        const [f, id] = x.ok ? ["value", t[1]] : ["error", t[2]];
        known(x, ["ok", f], where, `an ${x.ok ? "Ok" : "Err"} result`);
        return makeSlots([x.ok ? 0n : 1n, fromJs(prop(x, f), id, `the ${f} of ${where}`)]);
      }
      case "rec":
        if (!isObject(x)) return wrong(where, `an object (${t[1]})`, x);
        return makeSlots(fieldsFrom(x, d, 0, where, []));
      case "sum": {
        const names = t[2].map(([v]) => (isEnum(t) ? `"${v}"` : `{type: "${v}"}`)).join(" or ");
        const tag = typeof x === "string" ? x : isObject(x) ? prop(x, "type") : undefined;
        const k = t[2].findIndex(([v]) => v === tag);
        if (k < 0) return wrong(where, `${names} (${t[1]})`, isObject(x) && tag !== undefined ? tag : x);
        return makeSlots([BigInt(k), ...fieldsFrom(typeof x === "string" ? {} : x, d, k, where, ["type"])]);
      }
      default:
        return wrong(where, typeName(d), x);
    }
  }
  // the slots of a record's or variant's fields, with their types' rules checked
  function fieldsFrom(x, d, k, where, also) {
    const [vname, fds] = desc(d)[2][k];
    known(x, [...also, ...fds.map(([f]) => f)], where, vname);
    const slots = fds.map(([f, fd]) => {
      const v = prop(x, f);
      if (v === undefined && !["opt", "none"].includes(desc(fd)[0])) throw new JabrError("E0401", `${where}: field '${f}' of ${vname} is missing`);
      return fromJs(v, fd, `field '${f}' of ${where}`);
    });
    instance.exports[`check:${d}:${k}`]?.(...slots.map((b, i) => param(b, fds[i][1])));
    return slots;
  }
  // a slot as a parameter of a WebAssembly function
  const param = (b, d) => {
    const k = desc(d)[0];
    return k === "float" ? f64(b) : k === "bool" || k === "none" ? Number(b) : b;
  };

  /** A slot of the type d as a JavaScript value. */
  function toJs(b, d, where) {
    const t = desc(d);
    switch (t[0]) {
      case "int": {
        const v = BigInt.asIntN(64, b), n = Number(v);
        if (!Number.isSafeInteger(n))
          throw new JabrError("E0703", `${where} is ${v}, which a JavaScript number can't hold exactly`, "return it as text, with str(...)");
        return n;
      }
      case "float":
        return f64(b);
      case "bool":
        return b !== 0n;
      case "str":
        return text(b);
      case "opt":
        return b === 0n || desc(t[1])[0] === "none" ? null : toJs(load(Number(b)), t[1], where);
      case "list":
        return items(b).map((x) => toJs(x, t[1], where));
      case "tuple":
        return fields(b, t[1].length, 0).map((x, i) => toJs(x, t[1][i], where));
      case "map": {
        const vals = mapVals(b);
        return new Map(mapKeys(b).map((k, i) => [toJs(k, t[1], where), toJs(vals[i], t[2], where)]));
      }
      case "res": {
        const ok = load(Number(b)) === 0n, x = toJs(load(Number(b) + 8), t[ok ? 1 : 2], where);
        return ok ? { ok, value: x } : { ok, error: x };
      }
      case "rec":
      case "sum": {
        const sum = t[0] === "sum";
        const [vname, fds] = t[2][sum ? Number(load(Number(b))) : 0];
        if (sum && isEnum(t)) return vname;
        const xs = fields(b, fds.length, sum ? 1 : 0).map((x, i) => [fds[i][0], toJs(x, fds[i][1], where)]);
        return Object.fromEntries(sum ? [["type", vname], ...xs] : xs);
      }
      default:
        return null;
    }
  }

  /** Call "fn:NAME" of a library with JavaScript values (`fn` is its line in the table). */
  function callFn([name, params, ret], args) {
    const x = instance.exports;
    if (args.length > params.length) throw new JabrError("E0410", `${name} takes ${params.length} argument${params.length === 1 ? "" : "s"}, got ${args.length}`);
    let given = 0;
    const xs = [];
    paused = true;
    try {
      params.forEach(([pname, d, required], i) => {
        const kind = desc(d)[0];
        if (args[i] !== undefined || (required && kind === "opt")) {
          given |= 1 << i;
          xs.push(param(fromJs(args[i], d, `argument '${pname}' of ${name}`), d));
        } else if (required) {
          throw new JabrError("E0410", `${name}: argument '${pname}' is missing`);
        } else {
          xs.push(["float", "bool", "none"].includes(kind) ? 0 : 0n);
        }
      });
    } finally {
      paused = false;
    }
    const r = x[`fn:${name}`](given, ...xs);
    const kind = desc(ret)[0];
    if (kind === "none" || typeName(ret) === "none") return undefined;
    if (kind === "float") return r;
    return toJs(BigInt(r), ret, `the result of ${name}`);
  }

  let instance, start;
  return {
    env,
    callFn,
    attach(inst) {
      instance = inst;
      memory = instance.exports.memory;
      u8 = new Uint8Array(0);
      alloc = instance.exports.alloc;
      const table = JSON.parse(text(instance.exports.descs()));
      types = table.types;
      heap = new Heap(memory, table, stress);
      start = table.stack;
      return table;
    },
    /** Ready for another call after an error stopped one. */
    reset() {
      line = [];
      values = [];
      const { sp, depth, running } = instance.exports;
      sp.value = start;
      depth.value = 0;
      running.value = 0n;
    },
  };
}

/**
 * Run a compiled Jabr module. `out(text)` gets standard output (whole lines), `err(text)` an
 * error report. Returns the exit code: 0, or 1 after an error. `stress` collects garbage at
 * every safe point (for tests).
 */
export async function runModule(bytes, out, err, { stress = false } = {}) {
  const host = createHost(out, err, stress);
  try {
    const { instance } = await WebAssembly.instantiate(bytes, { env: host.env });
    host.attach(instance);
    instance.exports.main();
    return 0;
  } catch (e) {
    if (e instanceof JabrStop) return 1;
    err(isStackOverflow(e) ? STACK_OVERFLOW : `error: ${e.message}`);
    return 1;
  }
}

/**
 * An error in a call of a Jabr function: a contract or rule that was broken, a value of the
 * wrong type, or anything else that stops a Jabr program.
 */
export class JabrError extends Error {
  /**
   * `code` is Jabr's code for the kind of error, like "E0301"; `fix` says what to do about it.
   * `values` has the values involved, as text. `report` is all of it, as `jabr run` prints it.
   */
  constructor(code, message, fix, values, report) {
    super(message);
    this.name = "JabrError";
    this.code = code;
    if (fix !== undefined) this.fix = fix;
    if (values !== undefined) this.values = values;
    Object.defineProperty(this, "report", { value: report ?? `error[${code}]: ${message}${fix === undefined ? "" : `\n  fix: ${fix}`}` });
  }

  /** From the text of an error report. */
  static of(report) {
    const [, code, message] = /error\[(E\d+)\]: (.*)/.exec(report) ?? [, "E0000", report];
    const line = (name) => new RegExp(`^  ${name}: (.*)`, "m").exec(report)?.[1];
    return new JabrError(code, message, line("fix"), line("values"), report);
  }
}

/**
 * The functions of a module compiled as a library (`jabr build FILE --js`), by name. They take
 * and return JavaScript values, and throw a JabrError. `out(text)` gets what they print.
 */
export function loadLibrary(bytes, { out = (text) => console.log(text.replace(/\n$/, "")), stress = false } = {}) {
  const module = new WebAssembly.Module(bytes);
  let report = "";
  let host, busy = false;
  const guard = (run) => {
    // (a print callback could get here; the module's memory is in the middle of something)
    if (busy) throw new Error("a Jabr function can't be called while another one of its package is running");
    busy = true;
    try {
      if (!host) {
        const h = createHost(out, (text) => (report = text), stress);
        const instance = new WebAssembly.Instance(module, { env: h.env });
        h.table = h.attach(instance);
        instance.exports.main();
        host = h;
      }
      return run();
    } catch (e) {
      if (e instanceof JabrError) throw e; // (before the call, or after it)
      if (e instanceof JabrStop) {
        host?.reset();
        throw JabrError.of(report);
      }
      // it may have stopped anywhere: the next call starts with fresh memory
      host = undefined;
      if (isStackOverflow(e)) throw JabrError.of(STACK_OVERFLOW);
      throw e;
    } finally {
      busy = false;
    }
  };
  const table = guard(() => host.table);
  const fns = table.fns.map((fn) => [fn[0], { [fn[0]]: (...args) => guard(() => host.callFn(fn, args)) }[fn[0]]]);
  return Object.fromEntries(fns);
}
