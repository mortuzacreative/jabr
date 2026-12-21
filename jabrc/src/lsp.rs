//! `jabr lsp`: a language server (the Language Server Protocol, over stdin and stdout), so
//! editors show Jabr's errors while you type, format files, and list a file's functions and
//! types. It uses the same checker as `jabr check` and the same formatter as `jabr fmt`.
//!
//! Supported: initialize / shutdown / exit; textDocument/didOpen, didChange (full text),
//! didSave, didClose (each publishes diagnostics); textDocument/formatting;
//! textDocument/documentSymbol.

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};

use crate::ast::Item;
use crate::error::JabrError;
use crate::program::Program;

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

struct Server {
    docs: HashMap<String, String>,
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
        let errors = check_text(&text, &path);
        let diags: Vec<J> = errors
            .iter()
            .filter(|e| e.file.as_deref().map_or(true, |f| same_file(f, &path)))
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

    fn handle(&mut self, msg: &J) -> bool {
        let method = msg.get("method").str().unwrap_or("").to_string();
        let id = msg.get("id").clone();
        let params = msg.get("params");
        let uri = params.get("textDocument").get("uri").str().unwrap_or("").to_string();
        match method.as_str() {
            "initialize" => {
                let caps = obj(vec![
                    ("textDocumentSync", obj(vec![("openClose", J::Bool(true)), ("change", n(1)), ("save", J::Bool(true))])),
                    ("documentFormattingProvider", J::Bool(true)),
                    ("documentSymbolProvider", J::Bool(true)),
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
            "textDocument/didSave" => self.diagnose(&uri),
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
            "textDocument/documentSymbol" => {
                let text = self.docs.get(&uri).cloned().unwrap_or_default();
                self.reply(&id, J::Arr(symbols(&text)));
            }
            _ if !matches!(id, J::Null) => self.reply_error(&id, -32601, &format!("jabr lsp doesn't support {}", method)),
            _ => {}
        }
        true
    }
}

/// The errors `jabr check` would report for this text (as the file at `path`).
fn check_text(text: &str, path: &str) -> Vec<JabrError> {
    let mut p = Program::new();
    match p.load_main(text, path) {
        Err(mut e) => {
            if e.file.is_none() {
                e.file = Some(path.to_string());
            }
            vec![e]
        }
        Ok(_) => p.static_errors.clone(),
    }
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
    let mut server = Server { docs: HashMap::new(), out: std::io::stdout(), shut_down: false };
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

#[cfg(test)]
mod tests {
    use super::*;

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
