// Checks `jabr build FILE --js`: builds tests/js/rules.jabr as a JavaScript package and calls it.
//   node tests/test_js.mjs
// Every call is made twice: the second time, garbage is collected at every safe point.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const exe = join(root, "jabrc", "target", "release", process.platform === "win32" ? "jabr.exe" : "jabr");
const tmp = mkdtempSync(join(tmpdir(), "jabr-js-"));
const jabr = (...args) => {
  const r = spawnSync(exe, args, { cwd: root, encoding: "utf8" });
  return { code: r.status, out: r.stdout.replaceAll("\r\n", "\n"), err: r.stderr.replaceAll("\r\n", "\n") };
};

const checks = [];
const check = (name, run) => checks.push([name, run]);
let printed = "";

// what a call throws: its code and message, and maybe more
const throws = (run, code, message, more = {}) => {
  let e;
  try {
    run();
  } catch (x) {
    e = x;
  }
  assert.ok(e, `no error, expected ${code}`);
  assert.equal(e.name, "JabrError", e.stack);
  assert.deepEqual([e.code, e.message], [code, message]);
  for (const [k, v] of Object.entries(more)) assert.equal(e[k], v);
  return e;
};

check("numbers, text and defaults", (r) => {
  assert.equal(r.commission(50000), 2500);
  assert.equal(r.commission(50000, 10), 5000);
  assert.equal(r.commission(50000, undefined), 2500);
  assert.equal(r.commission(50000n), 2500);
  assert.equal(r.commission(0, 0), 0);
  assert.equal(r.double(-21), -42);
  assert.equal(r.half(5), 2.5);
  assert.ok(Number.isNaN(r.half(NaN)));
  assert.equal(r.flip(true), false);
  assert.equal(r.flip(false), true);
  assert.equal(r.shout("héllo ✓"), "HÉLLO ✓!");
  assert.equal(r.shout(""), "!");
  assert.equal(r.defaults(1), "1 2 [1, 2, 3] x");
  assert.equal(r.defaults(1, 5, [], "y"), "1 5 [] y");
  assert.equal(r.defaults(1, undefined, undefined, "z"), "1 2 [1, 2, 3] z");
  assert.equal(r.delete(3), 3);
  assert.equal(r.lookup("large"), 10);
});

check("lists, maps, optionals, results", (r) => {
  assert.equal(r.maybe(1), 2);
  assert.equal(r.maybe(null), null);
  assert.equal(r.maybe(undefined), null);
  assert.equal(r.total([]), 0);
  assert.equal(r.total([1, 2, 3n]), 6);
  assert.deepEqual(r.flips([true, false, true]), [false, true, false]);
  assert.deepEqual(r.swap([1, "a"]), ["a", 1]);
  assert.deepEqual(r.count(new Map([["a", 1], ["b", 2]])), new Map([["a", 2], ["b", 3]]));
  assert.deepEqual(r.count({ x: 5, constructor: 6 }), new Map([["x", 6], ["constructor", 7]]));
  assert.deepEqual(r.count({}), new Map());
  assert.equal(r.by_number(new Map([[1, ["a"]], [2, []]])), 2);
  assert.deepEqual(r.parse("42"), { ok: true, value: 42 });
  assert.deepEqual(r.parse("4x"), { ok: false, error: "not a number: 4x" });
  assert.equal(r.value_of({ ok: true, value: 7 }), 7);
  assert.equal(r.value_of(r.parse("??")), 16);
});

const order = { id: 7, items: [{ name: "pen", price: 200, tags: ["a", "b"] }, { name: "ink", price: 800, tags: [] }], note: null, rate: 3 };

check("records and sum types", (r) => {
  assert.equal(r.next("Red"), "Green");
  assert.equal(r.next({ type: "Blue" }), "Red");
  assert.equal(r.area({ type: "Circle", r: 2 }), 12);
  assert.equal(r.area({ type: "Dot" }), 0);
  assert.equal(r.area("Dot"), 0);
  assert.deepEqual(r.grow({ type: "Rect", w: 1.5, h: 2 }), { type: "Rect", w: 3, h: 4 });
  assert.deepEqual(r.grow({ type: "Dot" }), { type: "Dot" });
  assert.equal(r.order_total(order), 900);
  assert.deepEqual(r.same(order), order);
  const { note, ...rest } = order;
  assert.deepEqual(r.same(rest), order);
  assert.deepEqual(r.same({ ...order, note: "hi" }), { ...order, note: "hi" });
  const leaf = { type: "Leaf" };
  const node = (left, value, right) => ({ type: "Node", left, value, right });
  assert.equal(r.tree_sum(node(node(leaf, 1, leaf), 2, node(leaf, 3, leaf))), 6);
});

check("contracts and rules", (r) => {
  const e = throws(() => r.commission(-1), "E0301", "requires failed for fn commission: sales >= 0", {
    fix: "the caller must pass values where `sales >= 0` is true",
    values: "sales = -1, rate = 5",
  });
  assert.match(e.report, /^tests\/js\/rules.jabr:18:\d+: error\[E0301\]: .*\n  18 \| pub fn commission/);
  assert.match(e.report, /\n  in fn commission$/);
  throws(() => r.commission(1, 101), "E0303", "argument 'rate' of commission: 101 is not a valid Percent (needs `it >= 0 and it <= 100`)");
  // a rule on a field, also deep inside the value
  throws(() => r.same({ ...order, rate: -1 }), "E0303", "field 'rate' of Order: -1 is not a valid Percent (needs `it >= 0 and it <= 100`)");
  const bad = throws(() => r.same({ ...order, items: [{ name: "x", price: -5, tags: [] }] }), "E0303", "field 'price' of Item: -5 is not a valid Cents (needs `it >= 0`)");
  assert.match(bad.report, /money\.jabr:3:/);
  // it goes on working after errors
  assert.equal(r.commission(50000), 2500);
});

check("errors while running", (r) => {
  throws(() => r.lookup("medium"), "E0708", `key "medium" is not in the map`);
  throws(() => r.big(9007199254740991), "E0703", "integer overflow (result doesn't fit in 64 bits)");
  throws(() => r.big(9007199255), "E0703", "the result of big is 9007199255000000, which a JavaScript number can't hold exactly");
});
check("stack overflow, and after it", (r) => {
  assert.equal(r.deep(1000), 1000);
  const e = (() => { try { r.deep(1e6); } catch (x) { return x; } })();
  assert.equal(e.code, "E0711");
  assert.equal(r.deep(1000), 1000);
  assert.equal(r.commission(100), 5);
});

check("printing", (r) => {
  printed = "";
  r.hello("Ada");
  assert.equal(printed, "hello Ada\n");
  assert.equal(r.hello("Ada"), undefined);
  printed = "";
  throws(() => r.fails_after_print(1), "E0707", "division by zero");
  assert.equal(printed, "before 1\n");
  r.hello("again");
  assert.equal(printed, "before 1\nhello again\n");
});

check("variables keep their values between calls", (r) => {
  const n = r.call_count();
  throws(() => r.commission(-1), "E0301", "requires failed for fn commission: sales >= 0");
  assert.equal(r.call_count(), n + 1);
});

check("values of the wrong type", (r) => {
  const int = "a whole number (int)";
  throws(() => r.double("1"), "E0401", `argument 'x' of double: expected ${int}, got "1"`);
  throws(() => r.double(1.5), "E0401", `argument 'x' of double: expected ${int}, got 1.5`);
  throws(() => r.double(2 ** 53), "E0401", `argument 'x' of double: expected ${int}, got 9007199254740992`);
  throws(() => r.double(1n << 63n), "E0401", `argument 'x' of double: expected ${int}, got 9223372036854775808n`);
  throws(() => r.double(null), "E0401", `argument 'x' of double: expected ${int}, got null`);
  throws(() => r.commission(1, null), "E0401", `argument 'rate' of commission: expected ${int}, got null`);
  throws(() => r.half("1"), "E0401", `argument 'x' of half: expected a number (float), got "1"`);
  throws(() => r.flip(1), "E0401", "argument 'x' of flip: expected true or false (bool), got 1");
  throws(() => r.shout(1), "E0401", "argument 's' of shout: expected a string (str), got 1");
  throws(() => r.total("12"), "E0401", `argument 'xs' of total: expected an array ([int]), got "12"`);
  throws(() => r.total([1, , 3]), "E0401", `item 1 of argument 'xs' of total: expected ${int}, got undefined`);
  throws(() => r.swap([1]), "E0401", "argument 'p' of swap: expected an array of 2 ((int, str)), got an array");
  throws(() => r.count([]), "E0401", "argument 'm' of count: expected a Map or an object ({str: int}), got an array");
  throws(() => r.count({ a: "1" }), "E0401", `"a" of argument 'm' of count: expected ${int}, got "1"`);
  throws(() => r.by_number({ 1: [] }), "E0401", "argument 'm' of by_number: expected a Map ({int: [str]}), got an object");
  throws(() => r.value_of(7), "E0401", "argument 'r' of value_of: expected {ok: true, value} or {ok: false, error} (int ! str), got 7");
  throws(() => r.next("Pink"), "E0401", `argument 'c' of next: expected "Red" or "Green" or "Blue" (Color), got "Pink"`);
  throws(() => r.area({ type: "Oval" }), "E0401", `argument 's' of area: expected {type: "Circle"} or {type: "Rect"} or {type: "Dot"} (Shape), got "Oval"`);
  throws(() => r.area({ type: "Circle" }), "E0401", "argument 's' of area: field 'r' of Circle is missing");
  throws(() => r.area({ type: "Dot", r: 1 }), "E0602", "argument 's' of area: Dot has no field 'r'");
  throws(() => r.same({ ...order, notes: "typo" }), "E0602", "argument 'o' of same: Order has no field 'notes'", { fix: "the fields are: id, items, note, rate" });
  throws(() => r.same({ ...order, items: [{ name: 1 }] }), "E0401", "field 'name' of item 0 of field 'items' of argument 'o' of same: expected a string (str), got 1");
  throws(() => r.double(), "E0410", "double: argument 'x' is missing");
  throws(() => r.double(1, 2), "E0410", "double takes 1 argument, got 2");
  const loop = { type: "Node", value: 1, right: { type: "Leaf" } };
  loop.left = loop;
  assert.throws(() => r.tree_sum(loop), { code: "E0711" });
  assert.equal(r.double(4), 8);
});

check("memory is reused", (r, stress) => {
  const s = "w".repeat(50);
  for (let i = 0; i < 20; i++) {
    const out = r.words(s, stress ? 300 : 20000);
    assert.equal(out.length, stress ? 4 : 201);
    assert.ok(out.every((w) => w.startsWith(s)), out.find((w) => !w.startsWith(s)));
  }
  // functions that allocate nothing themselves: the arguments still have to be freed
  const xs = Array.from({ length: stress ? 100 : 20000 }, (_, i) => i);
  for (let i = 0; i < (stress ? 20 : 1000); i++) assert.equal(r.total(xs), (xs.length * (xs.length - 1)) / 2);
});

let failed = 0;
const ok = (name, run) => {
  try {
    run();
  } catch (e) {
    failed++;
    console.log(`FAILED ${name}\n${e.stack}\n`);
  }
};
try {
  const dir = join(tmp, "rules");
  const b = jabr("build", "tests/js/rules.jabr", "--js", "-o", dir);
  assert.equal(b.code, 0, b.err);
  ok("functions that can't be called are listed", () => {
    assert.match(b.out, /\nleft out apply: it takes or returns a function\nleft out first: it's generic: .*\nleft out load: it uses fs, which WebAssembly can't\n$/);
    assert.ok(!b.out.includes("hidden"));
  });

  // the package as an app gets it, and its module again with garbage collection at every step
  const url = (f) => pathToFileURL(join(dir, f)).href;
  const log = console.log;
  console.log = (text) => (printed += text + "\n");
  const pkg = await import(url("index.js"));
  const { loadLibrary } = await import(url("host.mjs"));
  const code = /\$code = "(.*?)"/.exec(readFileSync(join(dir, "index.js"), "utf8"))[1];
  const stressed = loadLibrary(Buffer.from(code, "base64"), { stress: true, out: (text) => (printed += text) });
  assert.equal(printed, "");
  for (const [name, run] of checks) {
    for (const [lib, stress] of [[pkg, false], [stressed, true]]) {
      try {
        run(lib, stress);
      } catch (e) {
        failed++;
        log(`FAILED ${name}${stress ? " (stress)" : ""}\n${e.stack}\n`);
      }
    }
  }
  console.log = log;

  ok("a function can't be called by what another one prints with", () => {
    const lib = loadLibrary(Buffer.from(code, "base64"), { out: () => lib.double(1) });
    assert.throws(() => lib.hello("x"), /can't be called while another one/);
    assert.equal(lib.double(2), 4);
  });
  ok("building again keeps package.json, and leaves other folders alone", () => {
    const json = join(dir, "package.json");
    writeFileSync(json, readFileSync(json, "utf8").replace('"rules"', '"@shop/rules"'));
    assert.equal(jabr("build", "tests/js/rules.jabr", "--js", "-o", dir).code, 0);
    assert.equal(JSON.parse(readFileSync(json, "utf8")).name, "@shop/rules");
    writeFileSync(join(tmp, "app.jabr"), "print(1)\n");
    const r = jabr("build", "tests/js/rules.jabr", "--js", "-o", tmp);
    assert.equal(r.code, 2);
    assert.match(r.err, /already has something else in it/);
    const none = jabr("build", join(tmp, "app.jabr"), "--js");
    assert.equal(none.code, 1);
    assert.match(none.err, /nothing here is `pub`/);
  });
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
console.log(failed ? `${failed} FAILED` : `${checks.length} groups of calls to a JavaScript package, twice each: ok`);
process.exit(failed ? 1 : 0);
