// Runs a Jabr program compiled to WebAssembly (`jabr build FILE --wasm`):
//   node jabrc/wasm/run.mjs program.wasm
// It provides the host functions the module imports from `env`: printing, number formatting,
// string helpers and errors. A string is an i64 holding (address << 32) | byte length.
import { readFileSync, writeSync } from "node:fs";
import { Worker, isMainThread, workerData, parentPort } from "node:worker_threads";

// The program runs in a worker with a big stack, so deep recursion (up to the 100000 nested
// calls Jabr allows) fits; the main thread only waits for its exit code.
if (isMainThread) {
  const w = new Worker(new URL(import.meta.url), { workerData: process.argv[2], resourceLimits: { stackSizeMb: 1024 } });
  w.on("message", (code) => process.exit(code));
  w.on("error", (e) => {
    writeSync(2, `error: ${e.message}\n`);
    process.exit(1);
  });
} else {
  await run(workerData);
}

async function run(path) {
const bytes = readFileSync(path);
const enc = new TextEncoder();
const dec = new TextDecoder();
let memory, alloc;
let line = [];
let out = "";

const text = (s) => {
  const ptr = Number(s >> 32n), len = Number(s & 0xffffffffn);
  return len === 0 ? "" : dec.decode(new Uint8Array(memory.buffer, ptr, len));
};
const make = (str) => {
  const b = enc.encode(str);
  if (b.length === 0) return 0n;
  const ptr = alloc(b.length);
  new Uint8Array(memory.buffer, ptr, b.length).set(b);
  return (BigInt(ptr) << 32n) | BigInt(b.length);
};

// Python's repr() of a float: shortest digits; exponent form below 1e-4 and from 1e16
function pyFloat(f) {
  if (Number.isNaN(f)) return "nan";
  if (!Number.isFinite(f)) return f > 0 ? "inf" : "-inf";
  if (f === 0) return Object.is(f, -0) ? "-0.0" : "0.0";
  const [mant, expText] = f.toExponential().split("e");
  const exp = Number(expText);
  const neg = mant.startsWith("-");
  const digits = mant.replace("-", "").replace(".", "");
  let s;
  if (exp >= -5 && exp < 16) {
    if (exp >= 0) {
      const whole = digits.padEnd(exp + 1, "0");
      const intPart = whole.slice(0, exp + 1);
      const frac = digits.slice(exp + 1);
      s = intPart + "." + (frac || "0");
    } else {
      s = "0." + "0".repeat(-exp - 1) + digits;
    }
  } else {
    const m = digits.length > 1 ? digits[0] + "." + digits.slice(1) : digits;
    s = m + "e" + (exp < 0 ? "-" : "+") + String(Math.abs(exp)).padStart(2, "0");
  }
  return (neg ? "-" : "") + s;
}

// An error's "in fn" lines: the Jabr functions on the engine's stack, innermost first (at most 15)
function trace() {
  const saved = Error.stackTraceLimit;
  Error.stackTraceLimit = 40;
  const stack = new Error().stack;
  Error.stackTraceLimit = saved;
  const names = [...stack.matchAll(/at jabr:([^\s(]+)/g)].map((m) => m[1]);
  return names.slice(0, 15).map((n) => `\n  in fn ${n}`).join("");
}

const quote = (s) => '"' + s.replaceAll("\\", "\\\\").replaceAll('"', '\\"').replaceAll("\n", "\\n").replaceAll("\t", "\\t") + '"';
// as the interpreter's short(): at most 60 characters
const short = (s) => ([...s].length > 60 ? [...s].slice(0, 57).join("") + "..." : s);
let values = [];

const flush = () => {
  if (out) writeSync(1, out);
  out = "";
};

const env = {
  print_str: (s) => line.push(text(s)),
  print_int: (v) => line.push(String(v)),
  print_float: (v) => line.push(pyFloat(v)),
  print_bool: (v) => line.push(v ? "true" : "false"),
  print_sep: () => {},
  print_end: () => {
    out += line.join(" ") + "\n";
    line = [];
    if (out.length > 1 << 16) flush();
  },
  fail: (s) => {
    flush();
    let msg = text(s);
    for (const v of values) msg = msg.replace("\u0001", v);
    writeSync(2, msg + trace() + "\n\n");
    parentPort.postMessage(1);
    throw new Error("stopped"); // unwinds the program; the main thread exits with 1
  },
  val_int: (v) => values.push(String(v)),
  val_float: (v) => values.push(pyFloat(v)),
  val_bool: (v) => values.push(v ? "true" : "false"),
  val_str: (v) => values.push(short(quote(text(v)))),
  str_of_int: (v) => make(String(v)),
  str_of_float: (v) => make(pyFloat(v)),
  str_of_bool: (v) => make(v ? "true" : "false"),
  str_concat: (a, b) => (a === 0n ? b : b === 0n ? a : make(text(a) + text(b))),
  str_eq: (a, b) => (text(a) === text(b) ? 1 : 0),
  str_len: (s) => BigInt([...text(s)].length),
};

try {
  const { instance } = await WebAssembly.instantiate(bytes, { env });
  memory = instance.exports.memory;
  alloc = instance.exports.alloc;
  instance.exports.main();
  flush();
  parentPort.postMessage(0);
} catch (e) {
  flush();
  if (e.message !== "stopped") {
    writeSync(2, `error: ${e.message}\n\n`);
    parentPort.postMessage(1);
  }
}
}
