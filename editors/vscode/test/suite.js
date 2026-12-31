// Runs inside VS Code, with the packaged extension installed: see tools/vscode.py --test.
"use strict";

const vscode = require("vscode");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const root = process.env.JABR_TEST_ROOT;
const noFolder = !vscode.workspace.workspaceFolders; // the second run: files opened by themselves
const file = (name, text) => {
  const p = path.join(root, name);
  if (text !== undefined) fs.mkdirSync(path.dirname(p), { recursive: true }), fs.writeFileSync(p, text);
  return vscode.Uri.file(p);
};
const run = (cmd, ...args) => vscode.commands.executeCommand(cmd, ...args);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function until(what, f, ms = 10_000) {
  for (const end = Date.now() + ms; Date.now() < end; await sleep(40)) {
    const r = await f();
    if (r) return r;
  }
  throw new Error(`waited too long for: ${what}`);
}
const errors = (uri) => vscode.languages.getDiagnostics(uri);
const show = async (uri) => vscode.window.showTextDocument(await vscode.workspace.openTextDocument(uri));
const place = (doc, text, plus = 0) => {
  const i = doc.getText().indexOf(text);
  assert.ok(i >= 0, `no ${text}`);
  return doc.positionAt(i + plus);
};
async function setText(ed, text) {
  const all = new vscode.Range(0, 0, ed.document.lineCount, 0);
  assert.ok(await ed.edit((b) => b.replace(all, text)));
}
/** Text -> its TextMate scopes, for every token of a file. */
const tokens = async (uri) => (await run("_workbench.captureSyntaxTokens", uri)).map((t) => [t.c, t.t]);

const MAIN = `use shapes

type User = {name: str, email: str}

fn hi(u: User) -> str = "hi {u.name}"

let ada = User("Ada", "a@b.c")
print(hi(ada), shapes.area(3))
`;
const SHAPES = "pub fn area(r: int) -> int = r * r\n";

const tests = {
  async "the packaged extension starts by itself"() {
    file("shapes.jabr", SHAPES);
    const ed = await show(file("main.jabr", MAIN));
    assert.equal(ed.document.languageId, "jabr");
    const ext = vscode.extensions.getExtension(process.env.JABR_TEST_ID);
    assert.ok(ext, "not installed");
    await until("activation", () => ext.isActive);
    const hover = await until("an answer", async () => (await run("vscode.executeHoverProvider", ed.document.uri, place(ed.document, "ada")))[0]);
    assert.match(hover.contents[0].value, /ada: User/);
    assert.deepEqual(errors(ed.document.uri), []);
  },
  async "errors as you type, with quick fixes"() {
    const ed = await show(file("main.jabr"));
    const uri = ed.document.uri;
    await setText(ed, MAIN.replace("{u.name}", "{u.nam}"));
    const [d] = await until("the error", () => errors(uri).length && errors(uri));
    assert.equal(d.source, "jabr");
    assert.match(d.code.value, /^E\d{4}$/);
    assert.match(d.code.target.toString(), /error-codes\.html#e\d{4}$/);
    assert.equal(ed.document.getText(d.range), "nam");
    const [fix] = await run("vscode.executeCodeActionProvider", uri, d.range);
    assert.ok(await vscode.workspace.applyEdit(fix.edit));
    assert.equal(ed.document.getText(), MAIN);
    await until("no errors", () => !errors(uri).length);
  },
  async "completion, also right after typing"() {
    const ed = await show(file("main.jabr"));
    const at = ed.document.lineAt(ed.document.lineCount - 1).range.end;
    await ed.edit((b) => b.insert(at, "ada."));
    const list = await run("vscode.executeCompletionItemProvider", ed.document.uri, at.translate(0, 4), ".");
    const names = list.items.map((i) => i.label);
    assert.ok(names.includes("email") && names.includes("name"), names.join());
    assert.equal(list.items.find((i) => i.label === "email").kind, vscode.CompletionItemKind.Field);
    await setText(ed, MAIN);
  },
  async "definition, references and rename in another file"() {
    const ed = await show(file("main.jabr"));
    const uri = ed.document.uri;
    const pos = place(ed.document, "area", 1);
    const [def] = await run("vscode.executeDefinitionProvider", uri, pos);
    assert.equal(def.uri.fsPath.toLowerCase(), file("shapes.jabr").fsPath.toLowerCase());
    const [field] = await run("vscode.executeDefinitionProvider", uri, place(ed.document, "u.name", 3));
    assert.deepEqual(field.range.start, place(ed.document, "name: str"));
    const refs = await run("vscode.executeReferenceProvider", uri, pos);
    assert.equal(refs.length, 2);
    const edit = await run("vscode.executeDocumentRenameProvider", uri, pos, "surface");
    assert.ok(await vscode.workspace.applyEdit(edit));
    assert.match(ed.document.getText(), /shapes\.surface\(3\)/);
    assert.match((await vscode.workspace.openTextDocument(file("shapes.jabr"))).getText(), /fn surface/);
    await assert.rejects(run("vscode.executeDocumentRenameProvider", uri, place(ed.document, "ada"), "if"));
    await vscode.workspace.saveAll();
    await until("no errors", () => !errors(uri).length);
  },
  async "formatting and outline"() {
    const ed = await show(file("messy.jabr", "fn  f( x:int )->int=x+1\nprint( f(1) )\n"));
    const outline = await until("outline", () => run("vscode.executeDocumentSymbolProvider", ed.document.uri));
    assert.equal(outline[0].name, "f");
    assert.equal(outline[0].kind, vscode.SymbolKind.Function);
    const edits = await run("vscode.executeFormatDocumentProvider", ed.document.uri, { tabSize: 2, insertSpaces: true });
    const we = new vscode.WorkspaceEdit();
    we.set(ed.document.uri, edits);
    await vscode.workspace.applyEdit(we);
    assert.equal(ed.document.getText().replace(/\r/g, ""), "fn f(x: int) -> int = x + 1\nprint(f(1))\n");
    await ed.document.save();
  },
  async "a file that isn't saved yet"() {
    const doc = await vscode.workspace.openTextDocument({ language: "jabr", content: "let n: int = true\n" });
    await vscode.window.showTextDocument(doc);
    await until("the error", () => errors(doc.uri).length);
    await run("workbench.action.revertAndCloseActiveEditor");
    await until("it to go away", () => !errors(doc.uri).length);
  },
  async "run, test and build commands"() {
    const ended = [];
    const sub = vscode.tasks.onDidEndTaskProcess((e) => ended.push([e.execution.task.name, e.exitCode]));
    const wait = async (name, code) => {
      const e = await until(name, () => ended.find((x) => x[0] === name), 30_000);
      assert.equal(e[1], code, name);
    };
    await show(file("ok.jabr", 'print(1)\n\ntest "one"\n  1 == 1\n'));
    await run("jabr.run");
    await wait("run ok.jabr", 0);
    await run("jabr.test");
    await wait("test ok.jabr", 0);
    await run("jabr.build");
    await wait("build ok.jabr", 0);
    assert.ok(fs.existsSync(path.join(root, "ok.exe")));
    await show(file("fails.jabr", 'test "one"\n  1 == 2\n'));
    await run("jabr.test");
    await wait("test fails.jabr", 1);
    sub.dispose();
  },
  async "restart, and a wrong jabr.path"() {
    const ed = await show(file("main.jabr"));
    await run("jabr.restart");
    const hover = () => run("vscode.executeHoverProvider", ed.document.uri, place(ed.document, "ada"));
    assert.equal((await hover()).length, 1);
    const conf = vscode.workspace.getConfiguration("jabr");
    await conf.update("path", "C:\\nowhere\\jabr.exe", vscode.ConfigurationTarget.Global);
    await until("no server", async () => !(await hover()).length);
    await conf.update("path", undefined, vscode.ConfigurationTarget.Global);
    await until("the server again", async () => (await hover()).length);
  },
  async "colours"() {
    const uri = file("colours.jabr", 'pub fn go(xs: [int]) -> str uses io\n  # note "x"\n  let s = "a{len(xs) + 0x1F}\\n"\n  xs | map(it * 2.5) | show\n  if true then Some else r"c:\\d"\n');
    const t = await tokens(uri);
    const has = (text, scope) => assert.ok(t.some(([c, s]) => c.trim() === text && s.includes(scope)), `${text} isn't ${scope}: ${JSON.stringify(t.filter(([c]) => c.includes(text)))}`);
    has("fn", "storage.type.function");
    has("go", "entity.name.function");
    has("xs", "variable.parameter");
    has("int", "support.type");
    has("io", "support.constant.effect");
    has('# note "x"', "comment.line");
    has('"a', "string.quoted");
    has("len", "meta.embedded");
    has("0x1F", "constant.numeric.hex");
    has("\\n", "constant.character.escape");
    has("map", "entity.name.function.call");
    has("show", "entity.name.function.call");
    has("it", "variable.language");
    has("2.5", "constant.numeric.float");
    has("true", "constant.language");
    has("Some", "entity.name.type");
    has('r"c:\\d"', "string.quoted.double.raw");
    const md = await tokens(file("doc.md", "# T\n\n```jabr\nlet x = 1\n```\n\nafter\n"));
    assert.ok(md.some(([c, s]) => c === "let" && s.includes("storage.type.jabr")), JSON.stringify(md));
    assert.ok(md.some(([c, s]) => c === "after" && !s.includes("jabr")));
  },
  async "every example: no errors, and nothing coloured as invalid"() {
    for (const name of fs.readdirSync(path.join(root, "examples")).filter((n) => n.endsWith(".jabr"))) {
      const uri = file(`examples/${name}`);
      const ed = await show(uri);
      // (a hover answer means the errors have arrived)
      await run("vscode.executeHoverProvider", uri, new vscode.Position(0, 0));
      assert.deepEqual(errors(uri).map((d) => d.message), [], name);
      for (const [c, s] of await tokens(uri)) assert.ok(!s.includes("invalid"), `${name}: ${c}`);
      // a string that never ended would reach the last line
      const last = (await tokens(uri)).at(-1);
      assert.ok(!last[1].includes("string") || ed.document.getText().trimEnd().endsWith('"'), name);
    }
  },
};

const testsWithoutFolder = {
  async "run, test and build a file without an open folder"() {
    const ended = [];
    const sub = vscode.tasks.onDidEndTaskProcess((e) => ended.push([e.execution.task.name, e.exitCode]));
    const wait = async (name, code) => {
      const e = await until(name, () => ended.find((x) => x[0] === name), 30_000);
      assert.equal(e[1], code, name);
      // VS Code may refuse to start it, say so, and end the task with another code or twice
      await sleep(500);
      assert.equal(ended.filter((x) => x[0] === name).length, 1, name);
    };
    // characters that mean something to cmd.exe
    const dir = "a b & c %PATH% ^d !x! (e)";
    file(`${dir}/data.txt`, "beside it");
    await show(file(`${dir}/o k!.jabr`, 'print(read_file("data.txt"))\n\ntest "one"\n  1 == 1\n'));
    await run("jabr.run");
    await wait("run o k!.jabr", 0); // (it found data.txt)
    await run("jabr.test");
    await wait("test o k!.jabr", 0);
    await run("jabr.build");
    await wait("build o k!.jabr", 0);
    assert.ok(fs.existsSync(path.join(root, dir, "o k!.exe")));
    await show(file(`${dir}/fails.jabr`, 'test "one"\n  1 == 2\n'));
    await run("jabr.test");
    await wait("test fails.jabr", 1);
    sub.dispose();
  },
};

exports.run = async () => {
  let failed = 0;
  const lines = [];
  for (const [name, f] of Object.entries(noFolder ? testsWithoutFolder : tests)) {
    try {
      await f();
      lines.push(`  ok ${name}`);
    } catch (e) {
      failed++;
      lines.push(`FAILED ${name}\n${e.stack}`);
    }
    fs.writeFileSync(process.env.JABR_TEST_LOG, lines.join("\n") + "\n");
  }
  if (failed) throw new Error(`${failed} failed`);
};
