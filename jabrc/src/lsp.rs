//! `jabr lsp`: a language server (the Language Server Protocol, over stdin and stdout), so
//! editors show Jabr's errors while you type, format files, and list a file's functions and
//! types. It uses the same checker as `jabr check` and the same formatter as `jabr fmt`.
//!
//! Supported: initialize / shutdown / exit; textDocument/didOpen, didChange (full text),
//! didSave, didClose (each publishes diagnostics); textDocument/formatting;
//! textDocument/documentSymbol.

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};

use crate::ast::{Item, TypeExpr, T};
use crate::check::Fact;
use crate::error::JabrError;
use crate::program::{overlay_key, Program, Val};
use crate::refs::{files_under, Project};

// ---------- a little JSON ----------

#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn get(&self, key: &str) -> &J {
        static NULL: J = J::Null;
        match self {
            J::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
    pub fn num(&self) -> Option<f64> {
        match self {
            J::Num(v) => Some(*v),
            _ => None,
        }
    }
    pub fn str(&self) -> Option<&str> {
        match self {
            J::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn text(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }
    fn write(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Num(n) => {
                if n.fract() == 0.0 && n.abs() < 1e15 {
                    out.push_str(&(*n as i64).to_string())
                } else {
                    out.push_str(&n.to_string())
                }
            }
            J::Str(s) => out.push_str(&crate::error::json_str(s)),
            J::Arr(items) => {
                out.push('[');
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    x.write(out);
                }
                out.push(']');
            }
            J::Obj(fields) => {
                out.push('{');
                for (i, (k, v)) in fields.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&crate::error::json_str(k));
                    out.push(':');
                    v.write(out);
                }
                out.push('}');
            }
        }
    }
}

pub fn parse_json(s: &str) -> Option<J> {
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let v = value(&chars, &mut i)?;
    skip_ws(&chars, &mut i);
    (i == chars.len()).then_some(v)
}

fn skip_ws(c: &[char], i: &mut usize) {
    while *i < c.len() && c[*i].is_whitespace() {
        *i += 1;
    }
}

fn value(c: &[char], i: &mut usize) -> Option<J> {
    skip_ws(c, i);
    match c.get(*i)? {
        '{' => {
            *i += 1;
            let mut fields = vec![];
            skip_ws(c, i);
            if c.get(*i) == Some(&'}') {
                *i += 1;
                return Some(J::Obj(fields));
            }
            loop {
                skip_ws(c, i);
                let J::Str(k) = value(c, i)? else { return None };
                skip_ws(c, i);
                if c.get(*i) != Some(&':') {
                    return None;
                }
                *i += 1;
                fields.push((k, value(c, i)?));
                skip_ws(c, i);
                match c.get(*i)? {
                    ',' => *i += 1,
                    '}' => {
                        *i += 1;
                        return Some(J::Obj(fields));
                    }
                    _ => return None,
                }
            }
        }
        '[' => {
            *i += 1;
            let mut items = vec![];
            skip_ws(c, i);
            if c.get(*i) == Some(&']') {
                *i += 1;
                return Some(J::Arr(items));
            }
            loop {
                items.push(value(c, i)?);
                skip_ws(c, i);
                match c.get(*i)? {
                    ',' => *i += 1,
                    ']' => {
                        *i += 1;
                        return Some(J::Arr(items));
                    }
                    _ => return None,
                }
            }
        }
        '"' => {
            *i += 1;
            let mut s = String::new();
            loop {
                let ch = *c.get(*i)?;
                *i += 1;
                match ch {
                    '"' => return Some(J::Str(s)),
                    '\\' => {
                        let e = *c.get(*i)?;
                        *i += 1;
                        match e {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            'r' => s.push('\r'),
                            'b' => s.push('\u{8}'),
                            'f' => s.push('\u{c}'),
                            'u' => {
                                let hex: String = c.get(*i..*i + 4)?.iter().collect();
                                *i += 4;
                                let mut code = u32::from_str_radix(&hex, 16).ok()?;
                                if (0xD800..0xDC00).contains(&code) && c.get(*i) == Some(&'\\') && c.get(*i + 1) == Some(&'u') {
                                    let low: String = c.get(*i + 2..*i + 6)?.iter().collect();
                                    if let Ok(l) = u32::from_str_radix(&low, 16) {
                                        if (0xDC00..0xE000).contains(&l) {
                                            code = 0x10000 + ((code - 0xD800) << 10) + (l - 0xDC00);
                                            *i += 6;
                                        }
                                    }
                                }
                                s.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                            }
                            other => s.push(other),
                        }
                    }
                    other => s.push(other),
                }
            }
        }
        't' if c[*i..].starts_with(&['t', 'r', 'u', 'e']) => {
            *i += 4;
            Some(J::Bool(true))
        }
        'f' if c[*i..].starts_with(&['f', 'a', 'l', 's', 'e']) => {
            *i += 5;
            Some(J::Bool(false))
        }
        'n' if c[*i..].starts_with(&['n', 'u', 'l', 'l']) => {
            *i += 4;
            Some(J::Null)
        }
        _ => {
            let start = *i;
            while *i < c.len() && (c[*i].is_ascii_digit() || "+-.eE".contains(c[*i])) {
                *i += 1;
            }
            let text: String = c[start..*i].iter().collect();
            text.parse::<f64>().ok().map(J::Num)
        }
    }
}

fn obj(fields: Vec<(&str, J)>) -> J {
    J::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn s(v: &str) -> J {
    J::Str(v.to_string())
}

fn n(v: usize) -> J {
    J::Num(v as f64)
}

// ---------- files and positions ----------

/// file:///D:/a/b.jabr (or file:///d%3A/a/b.jabr) to a path.
fn uri_to_path(uri: &str) -> String {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let mut out = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    let mut path = String::from_utf8_lossy(&out).into_owned();
    // /D:/x on Windows
    if path.len() > 2 && path.starts_with('/') && path.as_bytes()[2] == b':' {
        path.remove(0);
    }
    path
}

fn same_file(a: &str, b: &str) -> bool {
    let norm = |p: &str| -> String {
        let abs = std::path::absolute(p).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string());
        abs.replace('\\', "/").to_lowercase()
    };
    norm(a) == norm(b)
}

/// An LSP position: 0-based line, and the column in UTF-16 units.
fn position(text: &str, line: usize, col: usize) -> J {
    let l = line.max(1) - 1;
    let line_text = text.split('\n').nth(l).unwrap_or("");
    let units: usize = line_text.chars().take(col.max(1) - 1).map(|c| c.len_utf16()).sum();
    obj(vec![("line", n(l)), ("character", n(units))])
}

fn range(text: &str, line: usize, col: usize) -> J {
    let start = position(text, line, col);
    let end = position(text, line, col + 1);
    obj(vec![("start", start), ("end", end)])
}

// ---------- the server ----------

/// What the checker found in a document: for hover, go to definition and completion.
#[derive(Default)]
struct Analysis {
    facts: Vec<Fact>,
    /// file of each module (for definitions in other files)
    files: Vec<String>,
    /// module-level names: (name, LSP completion kind, detail)
    globals: Vec<(String, usize, String)>,
    /// record type name -> its fields (name, type)
    fields: HashMap<String, Vec<(String, String)>>,
}

struct Server {
    docs: HashMap<String, String>,
    analyses: HashMap<String, Analysis>,
    /// the errors last reported for each document (for code actions)
    errors: HashMap<String, Vec<JabrError>>,
    /// the folder the editor has open
    root: Option<String>,
    out: std::io::Stdout,
    shut_down: bool,
}

impl Server {
    fn send(&mut self, msg: J) {
        let body = msg.text();
        let mut out = self.out.lock();
        let _ = write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body);
        let _ = out.flush();
    }

    fn reply(&mut self, id: &J, result: J) {
        self.send(obj(vec![("jsonrpc", s("2.0")), ("id", id.clone()), ("result", result)]));
    }

    fn reply_error(&mut self, id: &J, code: i64, msg: &str) {
        let err = obj(vec![("code", J::Num(code as f64)), ("message", s(msg))]);
        self.send(obj(vec![("jsonrpc", s("2.0")), ("id", id.clone()), ("error", err)]));
    }

    fn notify(&mut self, method: &str, params: J) {
        self.send(obj(vec![("jsonrpc", s("2.0")), ("method", s(method)), ("params", params)]));
    }

    /// Check a document and publish its errors.
    fn diagnose(&mut self, uri: &str) {
        let Some(text) = self.docs.get(uri).cloned() else {
            self.notify("textDocument/publishDiagnostics", obj(vec![("uri", s(uri)), ("diagnostics", J::Arr(vec![]))]));
            return;
        };
        let path = uri_to_path(uri);
        let (errors, analysis) = check_open(&text, &path, self.open_texts());
        if let Some(a) = analysis {
            self.analyses.insert(uri.to_string(), a);
        }
        let errors: Vec<JabrError> = errors.into_iter().filter(|e| e.file.as_deref().map_or(true, |f| same_file(f, &path))).collect();
        self.errors.insert(uri.to_string(), errors.clone());
        let diags: Vec<J> = errors
            .iter()
            .map(|e| {
                let mut msg = e.msg.clone();
                if let Some(fix) = &e.fix {
                    msg.push_str(&format!("\nfix: {}", fix));
                }
                obj(vec![
                    ("range", range(&text, e.line, e.col)),
                    ("severity", n(1)),
                    ("code", s(&e.code)),
                    ("source", s("jabr")),
                    ("message", s(&msg)),
                ])
            })
            .collect();
        self.notify("textDocument/publishDiagnostics", obj(vec![("uri", s(uri)), ("diagnostics", J::Arr(diags))]));
    }

    /// The project a file belongs to: the folder the editor has open, or the file's own.
    fn project(&self, path: &std::path::Path) -> Project {
        let mut files = vec![];
        let root = self.root.as_ref().map(std::path::PathBuf::from).filter(|r| overlay_key(path).starts_with(&overlay_key(r)));
        if let Some(dir) = root.or_else(|| path.parent().map(|p| p.to_path_buf())) {
            files_under(&dir, &mut files);
        }
        Project { files, open: self.open_texts() }
    }

    /// A file's address, in the editor's own spelling if it has the file open.
    fn uri_of(&self, p: &std::path::Path) -> String {
        let key = overlay_key(p);
        self.docs.keys().find(|u| overlay_key(std::path::Path::new(&uri_to_path(u))) == key).cloned().unwrap_or_else(|| path_to_uri(&p.to_string_lossy()))
    }

    /// The texts the editor has open, saved or not, by overlay_key.
    fn open_texts(&self) -> HashMap<String, String> {
        self.docs.iter().map(|(u, t)| (overlay_key(std::path::Path::new(&uri_to_path(u))), t.clone())).collect()
    }

    fn handle(&mut self, msg: &J) -> bool {
        let method = msg.get("method").str().unwrap_or("").to_string();
        let id = msg.get("id").clone();
        let params = msg.get("params");
        let uri = params.get("textDocument").get("uri").str().unwrap_or("").to_string();
        match method.as_str() {
            "initialize" => {
                let folder = match params.get("workspaceFolders") {
                    J::Arr(fs) => fs.first().and_then(|f| f.get("uri").str()).map(String::from),
                    _ => None,
                };
                self.root = folder.or_else(|| params.get("rootUri").str().map(String::from)).map(|u| uri_to_path(&u));
                let caps = obj(vec![
                    ("textDocumentSync", obj(vec![("openClose", J::Bool(true)), ("change", n(1)), ("save", J::Bool(true))])),
                    ("documentFormattingProvider", J::Bool(true)),
                    ("documentSymbolProvider", J::Bool(true)),
                    ("hoverProvider", J::Bool(true)),
                    ("definitionProvider", J::Bool(true)),
                    ("referencesProvider", J::Bool(true)),
                    ("documentHighlightProvider", J::Bool(true)),
                    ("renameProvider", obj(vec![("prepareProvider", J::Bool(true))])),
                    ("completionProvider", obj(vec![("triggerCharacters", J::Arr(vec![s("."), s("|")]))])),
                    ("codeActionProvider", obj(vec![("codeActionKinds", J::Arr(vec![s("quickfix")]))])),
                ]);
                let info = obj(vec![("name", s("jabr")), ("version", s(env!("CARGO_PKG_VERSION")))]);
                self.reply(&id, obj(vec![("capabilities", caps), ("serverInfo", info)]));
            }
            "initialized" | "$/cancelRequest" | "$/setTrace" | "workspace/didChangeConfiguration" => {}
            "shutdown" => {
                self.shut_down = true;
                self.reply(&id, J::Null);
            }
            "exit" => return false,
            "textDocument/didOpen" => {
                let text = params.get("textDocument").get("text").str().unwrap_or("").to_string();
                self.docs.insert(uri.clone(), text);
                self.diagnose(&uri);
            }
            "textDocument/didChange" => {
                if let J::Arr(changes) = params.get("contentChanges") {
                    if let Some(text) = changes.last().and_then(|c| c.get("text").str()) {
                        self.docs.insert(uri.clone(), text.to_string());
                    }
                }
                self.diagnose(&uri);
            }
            "textDocument/didSave" => {
                // files that use this one may have new errors, or none
                let mut all: Vec<String> = self.docs.keys().cloned().collect();
                all.sort();
                for u in all {
                    self.diagnose(&u);
                }
            }
            "textDocument/didClose" => {
                self.docs.remove(&uri);
                self.diagnose(&uri);
            }
            "textDocument/formatting" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                let edits = match crate::fmt::format(&text) {
                    Ok(out) if out != text.replace("\r\n", "\n") => {
                        let lines = text.split('\n').count();
                        let whole = obj(vec![
                            ("start", obj(vec![("line", n(0)), ("character", n(0))])),
                            ("end", obj(vec![("line", n(lines)), ("character", n(0))])),
                        ]);
                        vec![obj(vec![("range", whole), ("newText", s(&out))])]
                    }
                    _ => vec![], // already formatted, or it has errors (shown as diagnostics)
                };
                self.reply(&id, J::Arr(edits));
            }
            "textDocument/codeAction" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                let from = params.get("range").get("start").get("line").num().unwrap_or(0.0) as usize + 1;
                let to = params.get("range").get("end").get("line").num().unwrap_or(0.0) as usize + 1;
                let errors: Vec<JabrError> = self.errors.get(&uri).cloned().unwrap_or_default().into_iter().filter(|e| e.line >= from && e.line <= to).collect();
                let actions: Vec<J> = code_actions(&text, &errors)
                    .into_iter()
                    .map(|a| {
                        let edits: Vec<J> = a.edits.iter().map(|(l, c, len, new)| obj(vec![("range", range_len(&text, *l, *c, *len)), ("newText", s(new))])).collect();
                        let mut changes = HashMap::new();
                        changes.insert(uri.clone(), J::Arr(edits));
                        obj(vec![
                            ("title", s(&a.title)),
                            ("kind", s("quickfix")),
                            ("isPreferred", J::Bool(a.preferred)),
                            ("edit", obj(vec![("changes", J::Obj(changes.into_iter().collect()))])),
                        ])
                    })
                    .collect();
                self.reply(&id, J::Arr(actions));
            }
            "textDocument/references" | "textDocument/documentHighlight" | "textDocument/prepareRename" | "textDocument/rename" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                let line = params.get("position").get("line").num().unwrap_or(0.0) as usize + 1;
                let col = char_col(&text, line, params.get("position").get("character").num().unwrap_or(0.0) as usize);
                let path = uri_to_path(&uri);
                let path = std::path::Path::new(&path);
                let project = self.project(path);
                let uri_of = |p: &std::path::Path| self.uri_of(p);
                let result = match method.as_str() {
                    "textDocument/rename" => {
                        let new = params.get("newName").str().unwrap_or("");
                        project.rename(path, line, col, new).map(|files| {
                            let changes = files.iter().map(|(f, text, places, len)| {
                                let edits = places.iter().map(|(l, c)| obj(vec![("range", range_len(text, *l, *c, *len)), ("newText", s(new))])).collect();
                                (uri_of(f), J::Arr(edits))
                            });
                            obj(vec![("changes", J::Obj(changes.collect()))])
                        })
                    }
                    "textDocument/prepareRename" => project.renamable(path, line, col).map(|(at, name)| {
                        obj(vec![("range", range_len(&text, line, at, name.chars().count())), ("placeholder", s(&name))])
                    }),
                    _ => {
                        let all = method.ends_with("references");
                        let def = !all || params.get("context").get("includeDeclaration") == &J::Bool(true);
                        // nothing here is an empty answer, not a failure
                        let found = project.references(path, line, col, def).unwrap_or_default();
                        let here = overlay_key(path);
                        Ok(J::Arr(
                            found
                                .iter()
                                .filter(|(f, ..)| all || overlay_key(f) == here)
                                .map(|(f, text, l, c, len)| {
                                    let r = ("range", range_len(text, *l, *c, *len));
                                    if all { obj(vec![("uri", s(&uri_of(f))), r]) } else { obj(vec![r]) }
                                })
                                .collect(),
                        ))
                    }
                };
                match result {
                    Ok(r) => self.reply(&id, r),
                    Err(why) => self.reply_error(&id, -32803, &why),
                }
            }
            "textDocument/documentSymbol" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                self.reply(&id, J::Arr(symbols(&text)));
            }
            "textDocument/hover" | "textDocument/definition" | "textDocument/completion" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                let line = params.get("position").get("line").num().unwrap_or(0.0) as usize + 1;
                let units = params.get("position").get("character").num().unwrap_or(0.0) as usize;
                let col = char_col(&text, line, units); // 1-based, in characters
                let a = self.analyses.get(&uri);
                let result = match (method.as_str(), a) {
                    (_, None) => J::Null,
                    ("textDocument/hover", Some(a)) => match fact_at(a, line, col) {
                        Some(f) => {
                            let md = format!("```jabr\n{}: {}\n```", f.name, f.ty);
                            obj(vec![("contents", obj(vec![("kind", s("markdown")), ("value", s(&md))])), ("range", range_len(&text, f.line, f.col, f.len))])
                        }
                        None => J::Null,
                    },
                    ("textDocument/definition", Some(a)) => match fact_at(a, line, col).filter(|f| !f.member).and_then(|f| f.def) {
                        Some((m, l, c)) => {
                            let file = a.files.get(m).cloned().unwrap_or_default();
                            let other = std::fs::read_to_string(&file).unwrap_or_default();
                            let src = if same_file(&file, &uri_to_path(&uri)) { &text } else { &other };
                            obj(vec![("uri", s(&path_to_uri(&file))), ("range", range(src, l, c))])
                        }
                        // the name after a dot, in a pattern, an import or a named argument
                        None => {
                            let path = uri_to_path(&uri);
                            let path = std::path::Path::new(&path);
                            match self.project(path).definition(path, line, col) {
                                Some((file, src, l, c, len)) => {
                                    obj(vec![("uri", s(&self.uri_of(&file))), ("range", range_len(&src, l, c, len))])
                                }
                                None => J::Null,
                            }
                        }
                    },
                    (_, Some(a)) => J::Arr(completions(a, &text, line, col)),
                };
                self.reply(&id, result);
            }
            _ if !matches!(id, J::Null) => self.reply_error(&id, -32601, &format!("jabr lsp doesn't support {}", method)),
            _ => {}
        }
        true
    }
}

/// The errors `jabr check` would report for this text (as the file at `path`), and what the
/// checker found out about its names (none if it doesn't parse).
/// Modules it uses are taken from `open` (by overlay_key) when the editor has them open.
fn check_open(text: &str, path: &str, open: HashMap<String, String>) -> (Vec<JabrError>, Option<Analysis>) {
    let mut p = Program::new();
    p.collect_facts = true;
    p.overlay = open;
    match p.load_main(text, path) {
        Err(mut e) => {
            if e.file.is_none() {
                e.file = Some(path.to_string());
            }
            (vec![e], None)
        }
        Ok(mid) => (p.static_errors.clone(), Some(analyse(&p, mid))),
    }
}

fn analyse(p: &Program, mid: usize) -> Analysis {
    let mut a = Analysis {
        facts: p.facts.get(&mid).cloned().unwrap_or_default(),
        files: p.modules.iter().map(|m| m.file.clone()).collect(),
        ..Default::default()
    };
    let m = &p.modules[mid];
    for (name, v) in &m.env {
        let (kind, detail) = match v {
            Val::UserFn(d, _) => {
                let ps: Vec<String> = d
                    .params
                    .iter()
                    .map(|p| {
                        let default = p.default.as_ref().map(|(_, text)| format!(" = {}", text)).unwrap_or_default();
                        format!("{}: {}{}", p.name, te_text(&p.ty), default)
                    })
                    .collect();
                let ret = d.ret.as_ref().map(|r| format!(" -> {}", te_text(r))).unwrap_or_default();
                (3, format!("fn {}({}){}", d.name, ps.join(", "), ret))
            }
            Val::Ctor(c) => (4, format!("{}(...) of {}", c.name, c.ti.name)),
            Val::Variant(ti) => (20, format!("a {}", ti.name)),
            Val::Module(_) => (9, "module".into()),
            Val::Builtin(_) => continue,
        };
        a.globals.push((name.clone(), kind, detail));
    }
    for (name, ti) in m.types.iter().chain(p.prelude_types.iter()) {
        a.globals.push((name.clone(), 7, "type".into()));
        if let crate::program::TiKind::Record(fields) = &ti.kind {
            a.fields.insert(name.clone(), fields.iter().map(|(f, t)| (f.clone(), te_text(t))).collect());
        }
    }
    a.globals.sort();
    a.globals.dedup_by(|x, y| x.0 == y.0);
    a
}

/// A type as written: `[int]`, `{str: Json}`, `int -> bool`.
fn te_text(t: &TypeExpr) -> String {
    match &t.k {
        T::Name(n) => n.clone(),
        T::List(e) => format!("[{}]", te_text(e)),
        T::Map(k, v) => format!("{{{}: {}}}", te_text(k), te_text(v)),
        T::Opt(i) => format!("{}?", te_text(i)),
        T::Res(o, e) => format!("{} ! {}", te_text(o), te_text(e)),
        T::Tuple(items) => format!("({})", items.iter().map(te_text).collect::<Vec<_>>().join(", ")),
        T::Fn(ps, r) => format!("({}) -> {}", ps.iter().map(te_text).collect::<Vec<_>>().join(", "), te_text(r)),
    }
}

/// The fact for the name at (line, col), if there is one.
fn fact_at(a: &Analysis, line: usize, col: usize) -> Option<&Fact> {
    a.facts.iter().filter(|f| f.line == line && f.col <= col && col <= f.col + f.len).last()
}

const KEYWORDS: [&str; 28] = [
    "fn", "let", "var", "if", "then", "else", "match", "for", "in", "while", "return", "type", "use", "pub",
    "requires", "ensures", "where", "test", "uses", "with", "break", "continue", "true", "false", "none", "and", "or", "not",
];

/// Completion at (line, col): after `.` the fields and functions that fit the value before
/// it; after `|` pipeline steps; otherwise names in scope, keywords and builtins.
fn completions(a: &Analysis, text: &str, line: usize, col: usize) -> Vec<J> {
    let chars: Vec<char> = text.split('\n').nth(line - 1).unwrap_or("").chars().collect();
    let mut start = (col - 1).min(chars.len());
    while start > 0 && (chars[start - 1].is_alphanumeric() || chars[start - 1] == '_') {
        start -= 1;
    }
    let before = chars[..start].iter().collect::<String>();
    let trimmed = before.trim_end();
    let item = |label: &str, kind: usize, detail: &str| -> J {
        obj(vec![("label", s(label)), ("kind", n(kind)), ("detail", s(detail))])
    };
    let builtin = |pred: &dyn Fn(&str) -> bool| -> Vec<J> {
        crate::check::builtin_sigs()
            .iter()
            .filter(|(_, sigs)| sigs.iter().any(|sg| pred(sg)))
            .map(|(name, sigs)| item(name, 3, &format!("{}{}", name, &sigs[0][sigs[0].find('(').unwrap_or(0)..])))
            .collect()
    };
    if before.ends_with('.') {
        // the type of what's before the dot: `ada.` or `ada.name.` (a name, then record fields).
        // By name, not position: while typing, the text usually doesn't parse, so the analysis
        // is from an earlier version of the file.
        let mut chain = vec![];
        let mut j = start - 1; // the dot
        loop {
            let end = j;
            while j > 0 && (chars[j - 1].is_alphanumeric() || chars[j - 1] == '_') {
                j -= 1;
            }
            chain.push(chars[j..end].iter().collect::<String>());
            if j > 0 && chars[j - 1] == '.' {
                j -= 1;
            } else {
                break;
            }
        }
        chain.reverse();
        let mut t = a.facts.iter().rev().find(|f| !f.member && f.name == chain[0]).map(|f| f.ty.clone()).unwrap_or_default();
        for field in &chain[1..] {
            t = a.fields.get(&t).and_then(|fs| fs.iter().find(|(f, _)| f == field)).map(|(_, ft)| ft.clone()).unwrap_or_default();
        }
        let mut out: Vec<J> = a.fields.get(&t).map(|fs| fs.iter().map(|(f, ft)| item(f, 5, ft)).collect()).unwrap_or_default();
        let first = if t == "str" {
            "(str"
        } else if t.starts_with('[') {
            "(["
        } else if t.starts_with('{') {
            "({"
        } else {
            "(a"
        };
        out.extend(builtin(&|sg: &str| sg.starts_with(first) || sg.starts_with("(a")));
        return out;
    }
    if trimmed.ends_with('|') {
        let mut out = builtin(&|sg: &str| sg.starts_with("(["));
        out.extend(a.globals.iter().filter(|g| g.1 == 3).map(|g| item(&g.0, g.1, &g.2)));
        return out;
    }
    let mut out = vec![];
    let mut seen: Vec<String> = vec![];
    // names defined in this file before here (variables, parameters)
    for f in a.facts.iter().rev() {
        if let Some((_, l, c)) = f.def {
            if (l, c) == (f.line, f.col) && l <= line && !seen.contains(&f.name) {
                seen.push(f.name.clone());
                out.push(item(&f.name, 6, &f.ty));
            }
        }
    }
    for g in &a.globals {
        if !seen.contains(&g.0) {
            out.push(item(&g.0, g.1, &g.2));
        }
    }
    out.extend(builtin(&|_| true));
    out.extend(KEYWORDS.iter().map(|k| item(k, 14, "keyword")));
    out
}

fn path_to_uri(path: &str) -> String {
    let p = std::path::absolute(path).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| path.to_string());
    let p = p.replace('\\', "/");
    if p.starts_with('/') {
        format!("file://{}", p)
    } else {
        format!("file:///{}", p)
    }
}

/// The 1-based character column of an LSP position (counted in UTF-16 units).
fn char_col(text: &str, line: usize, units: usize) -> usize {
    let line_text = text.split('\n').nth(line.max(1) - 1).unwrap_or("");
    let mut used = 0;
    let mut col = 1;
    for ch in line_text.chars() {
        if used >= units {
            break;
        }
        used += ch.len_utf16();
        col += 1;
    }
    col
}

fn range_len(text: &str, line: usize, col: usize, len: usize) -> J {
    obj(vec![("start", position(text, line, col)), ("end", position(text, line, col + len))])
}

/// The functions, types and tests of a file, for the editor's outline.
fn symbols(text: &str) -> Vec<J> {
    let Ok(items) = crate::parser::parse_source(text) else { return vec![] };
    let mut out = vec![];
    for item in &items {
        let (name, kind, line, col) = match item {
            Item::Fn(d) => (d.name.clone(), 12, d.line, d.col),
            Item::Type(t) => (t.name.clone(), 23, t.line, t.col),
            Item::Test(t) => (format!("test \"{}\"", t.name), 6, t.line, t.col),
            _ => continue,
        };
        let r = range(text, line, col);
        out.push(obj(vec![("name", s(&name)), ("kind", n(kind)), ("range", r.clone()), ("selectionRange", r)]));
    }
    out
}

/// Run the server until the editor says `exit`. Returns the process exit code.
pub fn run() -> i32 {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let mut server = Server { docs: HashMap::new(), analyses: HashMap::new(), errors: HashMap::new(), root: None, out: std::io::stdout(), shut_down: false };
    loop {
        let mut length = None;
        loop {
            let mut line = String::new();
            if input.read_line(&mut line).unwrap_or(0) == 0 {
                return if server.shut_down { 0 } else { 1 };
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some(v) = line.strip_prefix("Content-Length:") {
                length = v.trim().parse::<usize>().ok();
            }
        }
        let Some(len) = length else { continue };
        let mut body = vec![0u8; len];
        if input.read_exact(&mut body).is_err() {
            return 1;
        }
        let Some(msg) = parse_json(&String::from_utf8_lossy(&body)) else { continue };
        if !server.handle(&msg) {
            return if server.shut_down { 0 } else { 1 };
        }
    }
}

// ---------- code actions ----------

/// A quick fix: edits as (line, column, characters replaced, new text), 1-based columns.
#[derive(Debug, PartialEq)]
struct Action {
    title: String,
    edits: Vec<(usize, usize, usize, String)>,
    preferred: bool,
}

/// The fixes that can be made mechanically from these errors' `fix:` lines: a suggested
/// name, missing `match` arms, `let` that should be `var`, and missing `uses` effects.
fn code_actions(text: &str, errors: &[JabrError]) -> Vec<Action> {
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut out = vec![];
    for e in errors {
        let fix = e.fix.clone().unwrap_or_default();
        // "did you mean 'email'?": replace the misspelled name (the one quoted in the message)
        if let Some(want) = between(&fix, "did you mean '", "'?") {
            if let Some(wrong) = quoted_names(&e.msg).into_iter().rev().find(|w| *w != want) {
                if let Some(col) = find_word(lines.get(e.line - 1).copied().unwrap_or(""), &wrong, e.col) {
                    out.push(Action { title: format!("Change '{}' to '{}'", wrong, want), edits: vec![(e.line, col, wrong.chars().count(), want)], preferred: true });
                }
            }
        }
        // "this match doesn't handle A, B": add an arm for each, after the last arm
        if e.code == "E0705" {
            if let Some(cases) = e.msg.strip_prefix("this match doesn't handle ") {
                let pats: Vec<String> = split_top(cases).iter().map(|c| case_pattern(c)).collect();
                if let Some((at, indent)) = match_end(&lines, e.line) {
                    let arms: String = pats.iter().map(|p| format!("{}{} -> panic(\"not handled yet\")\n", indent, p)).collect();
                    out.push(Action { title: format!("Add arms for {}", cases), edits: vec![(at, 1, 0, arms)], preferred: true });
                    out.push(Action { title: "Add a `_ ->` arm".into(), edits: vec![(at, 1, 0, format!("{}_ -> panic(\"not handled yet\")\n", indent))], preferred: false });
                }
            }
        }
        // "can't assign to 'x': it was declared with `let`": declare it with `var`
        if e.code == "E0604" {
            if let Some(name) = quoted_names(&e.msg).into_iter().next() {
                for l in (1..=e.line.min(lines.len())).rev() {
                    let line = lines[l - 1];
                    if let Some(col) = find_word(line, "let", 1) {
                        if find_word(&line[byte_at(line, col + 3)..], &name, 1).is_some() {
                            out.push(Action { title: format!("Declare '{}' with `var`", name), edits: vec![(l, col, 3, "var".into())], preferred: true });
                            break;
                        }
                    }
                }
            }
        }
        // "add `uses fs, io` to fn report": change the function's header
        if let (Some(uses), Some(fname)) = (between(&fix, "add `uses ", "` to fn"), fix.split("` to fn ").nth(1)) {
            let fname = fname.trim();
            for (i, line) in lines.iter().enumerate() {
                let trimmed = line.trim_start();
                let Some(rest) = trimmed.strip_prefix("fn ").or_else(|| trimmed.strip_prefix("pub fn ")) else { continue };
                if !rest.starts_with(&format!("{}(", fname)) {
                    continue;
                }
                let chars: Vec<char> = line.chars().collect();
                let text: String = chars.iter().collect();
                // the header ends before ` =` (an expression body) or at the end of the line
                let end = text.find(" =").map(|b| text[..b].chars().count()).unwrap_or(text.trim_end().chars().count());
                let edit = match text.find(" uses ") {
                    Some(b) if text[..b].chars().count() < end => {
                        let from = text[..b].chars().count() + 1;
                        (i + 1, from + 1, end - from, format!("uses {}", uses))
                    }
                    _ => (i + 1, end + 1, 0, format!(" uses {}", uses)),
                };
                out.push(Action { title: format!("Add `uses {}` to fn {}", uses, fname), edits: vec![edit], preferred: true });
                break;
            }
        }
    }
    out
}

fn between(s: &str, a: &str, b: &str) -> Option<String> {
    let start = s.find(a)? + a.len();
    let end = s[start..].find(b)? + start;
    Some(s[start..end].to_string())
}

/// Names written in quotes in a message: 'emial'.
fn quoted_names(msg: &str) -> Vec<String> {
    // a quote that opens a name doesn't follow a letter (as the one in "can't" does)
    let chars: Vec<char> = msg.chars().collect();
    let mut out = vec![];
    for i in 0..chars.len() {
        if chars[i] != '\'' || (i > 0 && chars[i - 1].is_alphanumeric()) {
            continue;
        }
        let name: String = chars[i + 1..].iter().take_while(|c| c.is_alphanumeric() || **c == '_').collect();
        if !name.is_empty() && chars.get(i + 1 + name.chars().count()) == Some(&'\'') {
            out.push(name);
        }
    }
    out
}

/// The column (1-based, in characters) of `word` as a whole word on the line, at or after
/// column `from` (or anywhere, if not there).
fn find_word(line: &str, word: &str, from: usize) -> Option<usize> {
    let chars: Vec<char> = line.chars().collect();
    let w: Vec<char> = word.chars().collect();
    let is_id = |c: char| c.is_alphanumeric() || c == '_';
    let hit = |i: usize| {
        i + w.len() <= chars.len()
            && chars[i..i + w.len()] == w[..]
            && (i == 0 || !is_id(chars[i - 1]))
            && (i + w.len() == chars.len() || !is_id(chars[i + w.len()]))
    };
    let start = from.saturating_sub(1);
    (start..chars.len()).find(|&i| hit(i)).or_else(|| (0..chars.len()).find(|&i| hit(i))).map(|i| i + 1)
}

/// The byte offset of a 1-based character column.
fn byte_at(line: &str, col: usize) -> usize {
    line.char_indices().nth(col.saturating_sub(1)).map(|(b, _)| b).unwrap_or(line.len())
}

/// Split "A, B(x, y), C" at the commas outside brackets.
fn split_top(s: &str) -> Vec<String> {
    let (mut parts, mut cur, mut depth) = (vec![], String::new(), 0);
    for c in s.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_string());
    }
    parts
}

/// A missing case as the checker words it, as a pattern.
fn case_pattern(case: &str) -> String {
    if case == "an empty list" {
        return "[]".into();
    }
    let words: Vec<&str> = case.split(' ').collect();
    if let ["a", "list", "with", n, _] = words[..] {
        let n: usize = n.parse().unwrap_or(1);
        return format!("[{}]", vec!["_"; n].join(", "));
    }
    if let ["lists", "with", n, "or", "more", "items"] = words[..] {
        let n: usize = n.parse().unwrap_or(0);
        return if n == 0 { "_".into() } else { format!("[{}, ..]", vec!["_"; n].join(", ")) };
    }
    // "other values", "other int values", nested: Circle(other values)
    let mut out = String::new();
    let mut rest = case;
    while let Some(i) = rest.find("other ") {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let end = tail.find("values").map(|j| j + "values".len()).unwrap_or(tail.len());
        out.push('_');
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Where to add arms to the `match` on line `line`: the line after its last arm, and the
/// arms' indentation.
fn match_end(lines: &[&str], line: usize) -> Option<(usize, String)> {
    let indent = |s: &str| s.len() - s.trim_start().len();
    let base = indent(lines.get(line - 1)?);
    let first = (line..lines.len()).find(|&i| !lines[i].trim().is_empty())?;
    let arm_indent = indent(lines[first]);
    if arm_indent <= base {
        return None;
    }
    let mut last = first;
    for (i, l) in lines.iter().enumerate().skip(first + 1) {
        if l.trim().is_empty() {
            continue;
        }
        if indent(l) < arm_indent {
            break;
        }
        last = i;
    }
    Some((last + 2, lines[first][..arm_indent].to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_text(text: &str, path: &str) -> (Vec<JabrError>, Option<Analysis>) {
        check_open(text, path, HashMap::new())
    }

    fn actions(src: &str) -> Vec<Action> {
        let (errors, _) = check_text(src, "t.jabr");
        code_actions(src, &errors)
    }

    fn apply(src: &str, a: &Action) -> String {
        let mut lines: Vec<String> = src.split('\n').map(String::from).collect();
        let mut edits = a.edits.clone();
        edits.sort_by(|x, y| (y.0, y.1).cmp(&(x.0, x.1)));
        for (l, c, len, new) in edits {
            if l > lines.len() {
                lines.push(String::new());
            }
            let line = &lines[l - 1];
            let (b0, b1) = (byte_at(line, c), byte_at(line, c + len));
            let joined = format!("{}{}{}", &line[..b0], new, &line[b1..]);
            lines.splice(l - 1..l, joined.split('\n').map(String::from).collect::<Vec<_>>());
        }
        lines.join("\n")
    }

    #[test]
    fn code_action_fixes_check_clean() {
        let cases = [
            "type User = { name: str, email: str }\nlet u = User(name: \"a\", email: \"b\")\nprint(u.emial)\n",
            "let total = 1\nprint(totl)\n",
            "type Shape = Dot | Line(n: int) | Box(w: int)\nfn f(s: Shape) -> int =\n  match s\n    Dot -> 0\nprint(f(Dot))\n",
            "fn g(xs: [int]) -> int =\n  match xs\n    [] -> 0\nprint(g([1]))\n",
            "let x = 1\nx = 2\nprint(x)\n",
            "fn say(s: str) -> none = print(s)\nsay(\"hi\")\n",
        ];
        for src in cases {
            let acts = actions(src);
            let a = acts.iter().find(|a| a.preferred).unwrap_or_else(|| panic!("no action for {:?}", src));
            let fixed = apply(src, a);
            let (errors, _) = check_text(&fixed, "t.jabr");
            assert!(errors.is_empty(), "{:?} -> {:?}: {:?}", a.title, fixed, errors.iter().map(|e| &e.msg).collect::<Vec<_>>());
        }
    }

    #[test]
    fn json_round_trip() {
        let text = r#"{"a":[1,2.5,"x\n\u00e9"],"b":{"c":true,"d":null}}"#;
        let v = parse_json(text).unwrap();
        assert_eq!(v.get("b").get("c"), &J::Bool(true));
        assert_eq!(parse_json(&v.text()).unwrap(), v);
    }

    #[test]
    fn positions_count_utf16() {
        let text = "let a = 1\nlet é😀x = 2\n";
        assert_eq!(position(text, 2, 7).text(), r#"{"line":1,"character":7}"#);
        assert_eq!(uri_to_path("file:///d%3A/x/y.jabr"), "d:/x/y.jabr");
    }
}
