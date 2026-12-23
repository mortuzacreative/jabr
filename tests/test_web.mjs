// Checks the browser front end (jabrc/web, built for wasm32) against the native toolchain:
// the same check errors on every test program, and the same output when compiled and run.
//   node tests/test_web.mjs
import { readFileSync, readdirSync } from "node:fs";
import { execFileSync, spawnSync } from "node:child_process";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { loadJabr } from "../jabrc/web/jabr.mjs";
import { runModule } from "../jabrc/wasm/host.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const exe = join(root, "jabrc", "target", "release", process.platform === "win32" ? "jabr.exe" : "jabr");
const jabr = await loadJabr(readFileSync(join(root, "jabrc", "target", "wasm32-unknown-unknown", "release", "jabr_web.wasm")));

let bad = 0, checked = 0, ran = 0;
const files = [];
for (const dir of ["tests/native", "tests/wasm", "examples", "bench/tokens/jabr"]) {
  for (const f of readdirSync(join(root, dir))) if (f.endsWith(".jabr")) files.push(join(dir, f));
}
for (const rel of files) {
  const src = readFileSync(join(root, rel), "utf8");
  if (/^use /m.test(src)) continue; // modules need files: not in the playground
  checked++;
  // errors: the native checker's JSON (its file name differs, so compare code/line/col/message)
  const native = spawnSync(exe, ["check", "--json", join(root, rel)], { encoding: "utf8" });
  const want = JSON.parse(native.stdout).errors.map((e) => [e.code, e.line, e.col, e.msg].join(" "));
  const got = jabr.check(src).map((e) => [e.code, e.line, e.col, e.msg].join(" "));
  if (JSON.stringify(want) !== JSON.stringify(got)) {
    bad++;
    console.log(`DIFF check ${rel}\n  native: ${want}\n  web:    ${got}`);
    continue;
  }
  const c = jabr.compile(src);
  if (!c.ok) continue; // beyond what the WebAssembly backend supports
  ran++;
  let out = "", err = "";
  await runModule(c.bytes, (t) => (out += t), (t) => (err += t + "\n\n"));
  let n = spawnSync(exe, ["run", join(root, rel)], { encoding: "utf8" });
  if (n.stderr.includes("E0801")) {
    // only WebAssembly and the interpreter can run it
    n = spawnSync("python", ["-m", "jabr", "run", join(root, rel)], { encoding: "utf8", cwd: root, env: { ...process.env, PYTHONIOENCODING: "utf-8" } });
  }
  // the browser has the engine's own stack depth, so deep-recursion programs may stop earlier
  const strip = (s) => s.replace(/^[^\n]*?\.jabr:(?=\d+:\d+: error)/gm, "F:");
  if (strip(out) !== n.stdout.replaceAll("\r\n", "\n") || strip(err) !== strip(n.stderr.replaceAll("\r\n", "\n"))) {
    if (/E0711/.test(n.stderr) && /E0711/.test(err)) continue;
    bad++;
    console.log(`DIFF run ${rel}\n  native: ${JSON.stringify([n.stdout, n.stderr])}\n  web:    ${JSON.stringify([out, err])}`);
  }
}
const f = jabr.format("fn  f(x:int)->int =x*2\nprint( f(2))\n");
if (!f.ok || f.text !== "fn f(x: int) -> int = x * 2\nprint(f(2))\n") {
  bad++;
  console.log("DIFF format", JSON.stringify(f));
}
console.log(`${checked} programs checked, ${ran} also run, ${bad} differ`);
process.exit(bad ? 1 : 0);
