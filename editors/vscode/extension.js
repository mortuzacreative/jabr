// The Jabr extension: starts `jabr lsp` and connects it to VS Code, and adds commands that run,
// test, prove and build the open file. It has no dependencies: the part of the Language Server
// Protocol that `jabr lsp` speaks is small (see jabrc/src/lsp.rs).
"use strict";

const vscode = require("vscode");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");

const DOCS = "https://mortuzacreative.github.io/jabr/";
const EXE = process.platform === "win32" ? "jabr.exe" : "jabr";

let client; // the running Client
let diagnostics;
let log;
let context;

// ---------- finding jabr ----------

const isFile = (p) => {
  try {
    return fs.statSync(p).isFile();
  } catch {
    return false;
  }
};

/** The jabr to use: the setting, the PATH, or the one in this extension. Always a full path, so
 * that a jabr.exe in the open folder is never started by accident. */
function findJabr() {
  const set = vscode.workspace.getConfiguration("jabr").get("path", "").trim().replace(/^"(.*)"$/, "$1");
  if (set) return path.isAbsolute(set) && isFile(set) ? set : undefined;
  const dirs = (process.env.PATH ?? "").split(path.delimiter).map((d) => d.replace(/^"(.*)"$/, "$1"));
  const found = dirs.filter((d) => path.isAbsolute(d)).map((d) => path.join(d, EXE)).find(isFile);
  const own = context.asAbsolutePath(path.join("server", EXE));
  return found ?? (isFile(own) ? own : undefined);
}

async function noJabr() {
  const set = vscode.workspace.getConfiguration("jabr").get("path", "");
  const msg = set ? `There's no file at the path in the setting jabr.path: ${set}` : "Jabr isn't installed, or isn't on your PATH.";
  const pick = await vscode.window.showErrorMessage(msg, "Install Jabr", "Open Settings");
  if (pick === "Install Jabr") vscode.env.openExternal(vscode.Uri.parse(DOCS + "install.html"));
  if (pick === "Open Settings") vscode.commands.executeCommand("workbench.action.openSettings", "jabr.path");
}

// ---------- the language server ----------

class Client {
  constructor(exe) {
    this.exe = exe;
    this.nextId = 1;
    this.waiting = new Map(); // request id -> { resolve, reject }
    this.input = Buffer.alloc(0);
    this.opened = new Set(); // the documents the server knows
    this.changed = new Map(); // documents with changes it hasn't seen
    this.proc = spawn(exe, ["lsp"], { cwd: path.dirname(exe), windowsHide: true });
    this.exited = new Promise((done) => {
      this.proc.on("error", (e) => (log.appendLine(`can't start ${exe}: ${e.message}`), done()));
      this.proc.on("exit", (code) => (log.appendLine(`jabr lsp ended (${code})`), done()));
    }).then(() => {
      this.dead = true;
      clearTimeout(this.timer);
      for (const w of this.waiting.values()) w.reject(new Error("the Jabr language server stopped"));
      this.waiting.clear();
    });
    this.proc.stdin.on("error", () => {});
    this.proc.stderr.on("data", (d) => log.append(d.toString()));
    this.proc.stdout.on("data", (d) => this.receive(d));
  }

  async start() {
    const folders = (vscode.workspace.workspaceFolders ?? []).filter((f) => f.uri.scheme === "file");
    const result = await this.request("initialize", {
      processId: process.pid,
      clientInfo: { name: "vscode-jabr" },
      rootUri: folders[0]?.uri.toString() ?? null,
      workspaceFolders: folders.map((f) => ({ uri: f.uri.toString(), name: f.name })),
      capabilities: {},
    });
    this.notify("initialized", {});
    log.appendLine(`${this.exe}: jabr ${result.serverInfo?.version ?? ""}`);
    for (const doc of vscode.workspace.textDocuments) this.open(doc);
  }

  send(msg) {
    if (this.dead) return;
    const body = Buffer.from(JSON.stringify({ jsonrpc: "2.0", ...msg }), "utf8");
    this.proc.stdin.write(`Content-Length: ${body.length}\r\n\r\n`);
    this.proc.stdin.write(body);
  }

  notify(method, params) {
    this.send({ method, params });
  }

  request(method, params) {
    if (this.dead) return Promise.reject(new Error("the Jabr language server isn't running"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.waiting.set(id, { resolve, reject });
      this.send({ id, method, params });
    });
  }

  receive(data) {
    this.input = Buffer.concat([this.input, data]);
    for (;;) {
      const end = this.input.indexOf("\r\n\r\n");
      if (end < 0) return;
      const length = Number(/content-length:\s*(\d+)/i.exec(this.input.toString("ascii", 0, end))?.[1]);
      if (this.input.length < end + 4 + length) return;
      const msg = JSON.parse(this.input.toString("utf8", end + 4, end + 4 + length));
      this.input = this.input.subarray(end + 4 + length);
      if (msg.method === "textDocument/publishDiagnostics") this.show(msg.params);
      const w = this.waiting.get(msg.id);
      if (w) {
        this.waiting.delete(msg.id);
        if (msg.error) w.reject(new Error(msg.error.message));
        else w.resolve(msg.result);
      }
    }
  }

  // ----- documents -----

  open(doc) {
    if (!isJabr(doc)) return;
    this.opened.add(doc.uri.toString());
    this.notify("textDocument/didOpen", { textDocument: { uri: doc.uri.toString(), languageId: "jabr", version: doc.version, text: doc.getText() } });
  }

  change(doc) {
    if (!this.opened.has(doc.uri.toString())) return;
    this.changed.set(doc.uri.toString(), doc);
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.flush(), 120);
  }

  /** Send the changes that are still waiting for a pause in the typing. */
  flush() {
    clearTimeout(this.timer);
    for (const [uri, doc] of this.changed) {
      this.notify("textDocument/didChange", { textDocument: { uri, version: doc.version }, contentChanges: [{ text: doc.getText() }] });
    }
    this.changed.clear();
  }

  save(doc) {
    if (!this.opened.has(doc.uri.toString())) return;
    this.flush();
    this.notify("textDocument/didSave", { textDocument: { uri: doc.uri.toString() } });
  }

  close(doc) {
    const uri = doc.uri.toString();
    if (!this.opened.delete(uri)) return;
    this.changed.delete(uri);
    this.notify("textDocument/didClose", { textDocument: { uri } });
  }

  /** Ask about a document, after telling the server what has changed. */
  ask(method, doc, params = {}) {
    this.flush();
    return this.request(method, { textDocument: { uri: doc.uri.toString() }, ...params });
  }

  show({ uri, diagnostics: found }) {
    const target = vscode.Uri.parse(uri);
    if (!this.opened.has(uri) && found.length) return; // closed in the meantime
    const doc = vscode.workspace.textDocuments.find((d) => d.uri.toString() === uri);
    diagnostics.set(
      target,
      found.map((d) => {
        let where = toRange(d.range);
        // the server gives the first character: underline the whole word
        const word = doc?.getWordRangeAtPosition(where.start);
        if (word?.start.isEqual(where.start)) where = word;
        const out = new vscode.Diagnostic(where, d.message, d.severity - 1);
        out.source = d.source;
        out.code = { value: d.code, target: vscode.Uri.parse(`${DOCS}error-codes.html#${d.code.toLowerCase()}`) };
        return out;
      }),
    );
  }

  async stop() {
    if (this.dead) return;
    this.stopping = true;
    const slow = setTimeout(() => this.proc.kill(), 2000);
    this.request("shutdown", null).then(() => this.notify("exit", null), () => {});
    await this.exited;
    clearTimeout(slow);
  }
}

const isJabr = (doc) => doc.languageId === "jabr" && (doc.uri.scheme === "file" || doc.uri.scheme === "untitled");

let crashes = [];
let starting = Promise.resolve();

/** Start the server, after stopping the one that's running. */
function start() {
  starting = starting.then(async () => {
    const old = client;
    client = undefined;
    await old?.stop();
    diagnostics.clear();
    const exe = findJabr();
    if (!exe) return void noJabr();
    const c = new Client(exe);
    client = c;
    c.exited.then(() => {
      if (c.stopping || client !== c) return;
      client = undefined;
      const now = Date.now();
      crashes = [...crashes.filter((t) => now - t < 60_000), now];
      if (crashes.length < 4) return void start();
      vscode.window.showErrorMessage("The Jabr language server keeps stopping.", "Show Log", "Try Again").then((pick) => {
        if (pick === "Show Log") log.show();
        if (pick === "Try Again") (crashes = []), start();
      });
    });
    await c.start().catch((e) => log.appendLine(e.message));
  });
  return starting;
}

// ---------- between the protocol and VS Code ----------

/** The server names a file that isn't open as file:///D:/a b#c.jabr, without escapes. */
const toUri = (uri) => (/^file:\/\/\/[a-z]:/i.test(uri) ? vscode.Uri.file(uri.slice(8)) : vscode.Uri.parse(uri));
const toRange = (r) => new vscode.Range(r.start.line, r.start.character, r.end.line, r.end.character);
const at = (pos) => ({ position: { line: pos.line, character: pos.character } });
const toEdits = (edits) => edits.map((e) => new vscode.TextEdit(toRange(e.range), e.newText));

function toWorkspaceEdit(edit) {
  const out = new vscode.WorkspaceEdit();
  for (const [uri, edits] of Object.entries(edit.changes)) out.set(toUri(uri), toEdits(edits));
  return out;
}

function providers() {
  const jabr = [{ language: "jabr", scheme: "file" }, { language: "jabr", scheme: "untitled" }];
  const L = vscode.languages;
  // Without a server there are no answers. A request that fails is only written to the log,
  // except for rename, whose reason the user needs to see.
  const ask = async (method, doc, params) => {
    try {
      return await client?.ask(method, doc, params);
    } catch (e) {
      log.appendLine(`${method}: ${e.message}`);
    }
  };
  // jabr 0.1.0 has no definition for the name after a dot (`area` in `shapes.area`, or a field),
  // but it knows all its references: the definition is the one that's only there when asked for.
  const declaration = async (doc, pos) => {
    const list = (includeDeclaration) => ask("textDocument/references", doc, { ...at(pos), context: { includeDeclaration } });
    const [all, uses] = await Promise.all([list(true), list(false)]);
    const known = new Set(uses?.map((x) => JSON.stringify(x)));
    return all?.find((x) => !known.has(JSON.stringify(x)));
  };
  return [
    L.registerHoverProvider(jabr, {
      async provideHover(doc, pos) {
        const r = await ask("textDocument/hover", doc, at(pos));
        return r && new vscode.Hover(new vscode.MarkdownString(r.contents.value), toRange(r.range));
      },
    }),
    L.registerDefinitionProvider(jabr, {
      async provideDefinition(doc, pos) {
        const r = (await ask("textDocument/definition", doc, at(pos))) ?? (await declaration(doc, pos));
        if (!r) return;
        const uri = toUri(r.uri);
        // (built-in types are defined inside jabr, not in a file)
        const here = vscode.workspace.textDocuments.some((d) => d.uri.toString() === uri.toString());
        if (here || isFile(uri.fsPath)) return new vscode.Location(uri, toRange(r.range));
      },
    }),
    L.registerReferenceProvider(jabr, {
      async provideReferences(doc, pos, { includeDeclaration }) {
        const r = await ask("textDocument/references", doc, { ...at(pos), context: { includeDeclaration } });
        return r?.map((x) => new vscode.Location(toUri(x.uri), toRange(x.range)));
      },
    }),
    L.registerDocumentHighlightProvider(jabr, {
      async provideDocumentHighlights(doc, pos) {
        const r = await ask("textDocument/documentHighlight", doc, at(pos));
        return r?.map((x) => new vscode.DocumentHighlight(toRange(x.range)));
      },
    }),
    L.registerRenameProvider(jabr, {
      async prepareRename(doc, pos) {
        if (!client) throw new Error("the Jabr language server isn't running");
        const r = await client.ask("textDocument/prepareRename", doc, at(pos));
        return { range: toRange(r.range), placeholder: r.placeholder };
      },
      async provideRenameEdits(doc, pos, newName) {
        if (!client) throw new Error("the Jabr language server isn't running");
        return toWorkspaceEdit(await client.ask("textDocument/rename", doc, { ...at(pos), newName }));
      },
    }),
    L.registerCompletionItemProvider(
      jabr,
      {
        async provideCompletionItems(doc, pos) {
          const r = await ask("textDocument/completion", doc, at(pos));
          return r?.map((x) => {
            const item = new vscode.CompletionItem(x.label, x.kind - 1); // (VS Code counts kinds from 0)
            item.detail = x.detail;
            return item;
          });
        },
      },
      ".",
      "|",
    ),
    L.registerDocumentFormattingEditProvider(jabr, {
      async provideDocumentFormattingEdits(doc) {
        return toEdits((await ask("textDocument/formatting", doc)) ?? []);
      },
    }),
    L.registerDocumentSymbolProvider(jabr, {
      async provideDocumentSymbols(doc) {
        const r = await ask("textDocument/documentSymbol", doc);
        return r?.map((x) => new vscode.DocumentSymbol(x.name, "", x.kind - 1, toRange(x.range), toRange(x.selectionRange)));
      },
    }),
    L.registerCodeActionsProvider(
      jabr,
      {
        async provideCodeActions(doc, range, ctx) {
          if (!ctx.diagnostics.length) return;
          const r = await ask("textDocument/codeAction", doc, {
            range: { start: at(range.start).position, end: at(range.end).position },
            context: { diagnostics: [] },
          });
          return r?.map((x) => {
            const action = new vscode.CodeAction(x.title, vscode.CodeActionKind.QuickFix);
            action.edit = toWorkspaceEdit(x.edit);
            action.isPreferred = x.isPreferred;
            action.diagnostics = [...ctx.diagnostics];
            return action;
          });
        },
      },
      { providedCodeActionKinds: [vscode.CodeActionKind.QuickFix] },
    ),
  ];
}

// ---------- commands ----------

/** How to start `jabr VERB FILE` in the file's folder, so that a program finds the files beside it. */
function command(exe, verb, file) {
  const cwd = path.dirname(file);
  // The arguments go to jabr as they are, without a shell, so any file name works.
  if (vscode.workspace.workspaceFolders?.length || process.platform !== "win32") return new vscode.ProcessExecution(exe, [verb, file], { cwd });
  // Without an open folder, VS Code complains about a terminal that starts anywhere but in the home
  // folder. So cmd starts there and changes the folder. It gets the names as variables, put in with
  // !X! after it has read the command, so that & or % in a name mean nothing to it.
  const env = { JABR_DIR: `"${cwd}"`, JABR_EXE: `"${exe}"`, JABR_FILE: `"${file}"` };
  const args = ["/d", "/v:on", "/c", "cd", "/d", "!JABR_DIR!", "&&", "!JABR_EXE!", verb, "!JABR_FILE!"];
  return new vscode.ProcessExecution(process.env.ComSpec || "cmd.exe", args, { cwd: os.homedir(), env });
}

/** `jabr VERB FILE` for the open file, in a terminal panel. */
async function runFile(verb, uri) {
  if (!vscode.workspace.isTrusted) return;
  const doc = uri instanceof vscode.Uri ? await vscode.workspace.openTextDocument(uri) : vscode.window.activeTextEditor?.document;
  if (!doc || doc.languageId !== "jabr") return void vscode.window.showInformationMessage("Open a Jabr file first.");
  if (doc.isUntitled) {
    if (!(await doc.save())) return;
    return runFile(verb); // the saved file is open now
  }
  if (doc.isDirty && !(await doc.save())) return;
  const exe = findJabr();
  if (!exe) return void noJabr();
  const file = doc.uri.fsPath;
  const task = new vscode.Task(
    { type: "process" },
    vscode.workspace.getWorkspaceFolder(doc.uri) ?? vscode.TaskScope.Workspace,
    `${verb} ${path.basename(file)}`,
    "Jabr",
    command(exe, verb, file),
  );
  task.presentationOptions = { reveal: vscode.TaskRevealKind.Always, panel: vscode.TaskPanelKind.Dedicated, clear: true, focus: verb === "run" };
  if (task.execution.process !== exe) task.presentationOptions.echo = false; // (the command for cmd says nothing to people)
  return vscode.tasks.executeTask(task);
}

// ---------- start and stop ----------

async function activate(ctx) {
  context = ctx;
  log = vscode.window.createOutputChannel("Jabr");
  diagnostics = vscode.languages.createDiagnosticCollection("jabr");
  const W = vscode.workspace;
  ctx.subscriptions.push(
    log,
    diagnostics,
    ...providers(),
    ...["run", "test", "prove", "build"].map((verb) => vscode.commands.registerCommand(`jabr.${verb}`, (uri) => runFile(verb, uri))),
    vscode.commands.registerCommand("jabr.restart", () => ((crashes = []), start())),
    W.onDidOpenTextDocument((d) => client?.open(d)),
    W.onDidChangeTextDocument((e) => client?.change(e.document)),
    W.onDidSaveTextDocument((d) => client?.save(d)),
    W.onDidCloseTextDocument((d) => client?.close(d)),
    W.onDidChangeConfiguration((e) => e.affectsConfiguration("jabr.path") && start()),
  );
  await start();
}

async function deactivate() {
  await starting;
  await client?.stop();
}

module.exports = { activate, deactivate };
