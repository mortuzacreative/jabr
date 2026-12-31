// Checks `jabr build FILE --form`: builds pages and uses their forms as a person would, with a
// small stand-in for the browser's page (tests/js/dom.mjs).
//   node tests/test_form.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { Element } from "./js/dom.mjs";

const root = dirname(dirname(fileURLToPath(import.meta.url)));
const exe = join(root, "jabrc", "target", "release", process.platform === "win32" ? "jabr.exe" : "jabr");
const tmp = mkdtempSync(join(tmpdir(), "jabr-form-"));
const jabr = (...args) => {
  const r = spawnSync(exe, args, { cwd: root, encoding: "utf8" });
  return { code: r.status, out: r.stdout, err: r.stderr };
};

/** Build a file's page and run it. */
async function open(file, name) {
  const html = join(tmp, name + ".html");
  const b = jabr("build", file, "--form", "-o", html);
  assert.equal(b.code, 0, b.err);
  const text = readFileSync(html, "utf8");
  assert.ok(!/(src|href)=|url\(|@import|https?:/.test(text.replace(/<!--.*?-->/gs, "")), "the page loads something else");
  const scripts = [...text.matchAll(/<script type="module">\n(.*?)<\/script>/gs)];
  assert.equal(scripts.length, 1);
  const app = new Element("main");
  globalThis.document = { createElement: (tag) => new Element(tag), getElementById: () => app };
  writeFileSync(join(tmp, name + ".mjs"), scripts[0][1]);
  await import(pathToFileURL(join(tmp, name + ".mjs")).href);
  const the = (list, what) => (assert.ok(list.length, `no ${what}`), list);
  const page = {
    text,
    app,
    tab: (label) => the(app.all("nav")[0].all("button").filter((b) => b.textContent === label), label)[0].fire("click"),
    /** The controls with this label. */
    boxes(label) {
      const ids = app.all("label").filter((l) => l.textContent === label).map((l) => l.attrs.for);
      return the(app.all("input", "select").filter((i) => ids.includes(i.id)), `box "${label}"`);
    },
    fill(label, value, i = 0) {
      const box = page.boxes(label)[i];
      if (typeof value === "boolean") box.checked = value;
      else if (box.tag === "select" && value !== "") box.value = the(box.all("option").filter((o) => o.textContent === value), value)[0].value;
      else box.value = value;
      box.fire("change");
      box.fire("input");
    },
    press: (label, i = 0) => the(app.all("form")[0].all("button").filter((b) => b.textContent === label), label)[i].fire("click"),
    /** The lines of the result, without the title and the rules. */
    get result() { return app.all("section").find((s) => s.className === "result").kids[1].seen.join(" | "); },
    get rules() { return app.all("section").find((s) => s.className === "result").all("li").map((l) => l.textContent); },
    get wrong() { return app.all("p").filter((p) => p.className === "wrong" && !p.hidden).map((p) => p.textContent); },
  };
  return page;
}

let count = 0;
const is = (got, want) => (count++, assert.deepEqual(got, want));
try {
  let p = await open("tests/js/shop.jabr", "shop");
  // a simple form: what's missing, the result, broken rules, things that aren't numbers
  is(p.app.all("h1")[0].textContent, "Shop");
  is(p.result, "Fill in sales to see the result");
  is(p.rules, ["Sales must be at least 0", "The result is at least 0 and at most sales"]);
  p.fill("Sales", "50000");
  is(p.result, "2500");
  p.fill("Rate", "10");
  is(p.result, "5000");
  p.fill("Rate", "150");
  is([p.result, p.wrong], ["Change rate to see the result", ["Must be at least 0 and at most 100"]]);
  p.fill("Rate", ""); // the default
  is([p.result, p.wrong], ["2500", []]);
  p.fill("Sales", "-1");
  is([p.result, p.wrong], ["Change sales to see the result", ["Sales must be at least 0"]]);
  for (const [text, wrong] of [["1,500", "Type a whole number, without commas, like 1500"], ["12.5", "Type a whole number, like 1500"], ["abc", "Type a whole number, like 1500"]]) {
    p.fill("Sales", text);
    is([p.result, p.wrong], ["Correct the marked box to see the result", [wrong]]);
  }
  p.fill("Sales", "9999999999999999999");
  is([p.result, p.wrong], ["This can't be calculated: argument 'sales' of commission: expected a whole number (int), got 9999999999999999999n", []]);
  p.fill("Sales", " 100 ");
  is(p.result, "5");

  // lists of records, and a table as the result
  p.tab("Bill");
  is(p.result, "Fill in price and quantity to see the result");
  p.press("Add an item");
  ["Pen", "Ink"].forEach((x, i) => p.fill("Name", x, i));
  ["200", "-800"].forEach((x, i) => p.fill("Price", x, i));
  ["3", "2"].forEach((x, i) => p.fill("Quantity", x, i));
  is([p.result, p.wrong], ["Change price to see the result", ["Must be at least 0"]]);
  p.fill("Price", "800", 1);
  p.fill("Discount", "10");
  p.fill("Paid", true);
  is(p.result, "Lines | Name | Total | Pen | 600 | Ink | 1600 | Total | 1980 | Paid | Yes");
  p.press("Remove", 0);
  is(p.app.all("legend").map((l) => l.textContent), ["Items", "Item 1"]);
  is(p.result, "Lines | Name | Total | Ink | 1600 | Total | 1440 | Paid | Yes");
  p.press("Remove", 0);
  is([p.result, p.wrong], ["Change items to see the result", ["Items must not be empty"]]);

  // choices, what may be left empty, and an error as a value
  p.tab("Monthly price");
  is(p.result, "Fill in plan to see the result");
  p.fill("Plan", "Family plan");
  is(p.result, "2000");
  p.fill("Coupon", "OLD");
  is(p.result, "This coupon has ended");
  p.tab("Commission"); // still filled in
  is(p.result, "5");

  // every kind of value
  p = await open("tests/js/rules.jabr", "rules");
  const each = (label, fills, want) => {
    p.tab(label);
    for (const f of fills) typeof f === "string" ? p.press(f) : p.fill(...f);
    is([label, p.result], [label, want]);
  };
  is(p.app.all("p").find((x) => x.className === "doc").textContent, "The commission on a sale, in whole cents.\n(rate is a percentage)");
  each("Half", [["X", "0.6"]], "0.3");
  each("Flip", [], "Yes");
  each("Flip", [["X", true]], "No");
  each("Shout", [["S", "<b>hé"]], "<B>HÉ!");
  each("Maybe", [], "None");
  each("Maybe", [["X", "4"]], "5");
  each("Total", ["Add an item", ["Item 1", "1"], ["Item 2", "2"]], "3");
  each("Flips", [["Item 1", true], "Add an item"], "No | Yes");
  each("Swap", [["Part 1", "7"], ["Part 2", "x"]], "x | 7");
  each("Count", [["Name", "a"], ["Value", "1"]], "a | 2");
  each("Count", ["Add an item", ["Name", "a", 1], ["Value", "5", 1]], "Correct the marked box to see the result");
  is(p.wrong, ["Two of the names are the same"]);
  each("Parse", [["S", "4x"]], "not a number: 4x");
  each("Value of", [["Value", "3"]], "3");
  each("Value of", [["R", "Failed"], ["Error", "four"]], "4");
  each("Next", [["C", "Blue"]], "Red");
  each("Area", [["R", "2"]], "12");
  each("Grow", [["S", "Rect"], ["W", "1.5"], ["H", "2"]], "Rect | W | 3 | H | 4");
  each("Grow", [["S", "Dot"]], "Dot");
  each("Tree sum", [], "0");
  each("Tree sum", [["T", "Node"], ["Value", "5"]], "5");
  each("Defaults", [["A", "1"]], "1 2 [1, 2, 3] x");
  each("Defaults", [["B", "9"], ["Fill in c", true], ["Item 1", "4"]], "1 9 [4] x");
  each("Call count", [], "1"); // (starts afresh every time)
  each("Hello", [["Name", "Ada"]], "hello Ada");
  each("Fails after print", [["N", "1"]], "before 1 | This can't be calculated: division by zero");
  each("Delete", [["Class", "3"]], "3");

  // files that aren't ours stay
  const mine = join(tmp, "mine.html");
  writeFileSync(mine, "<p>mine");
  is(jabr("build", "tests/js/shop.jabr", "--form", "-o", mine).code, 2);
  is(readFileSync(mine, "utf8"), "<p>mine");
  is(jabr("build", "tests/js/shop.jabr", "--form", "-o", join(tmp, "shop.html")).code, 0);
  console.log(`${count} checks of forms: ok`);
} catch (e) {
  console.log(`FAILED after ${count} checks\n${e.stack}`);
  process.exitCode = 1;
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
