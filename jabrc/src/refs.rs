//! Every place a name is used, and what it means there: for "find references" and "rename" in
//! the language server.
//!
//! The syntax tree is walked with the scopes of the language; what `x.name` means (a field, or
//! a function called with a dot) comes from the type checker (Program::dots). Renaming proves
//! itself: the edited program must check without errors, and every name in it must mean what
//! it did before.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::ast::*;
use crate::program::{overlay_key, Program, TiKind, TypeInfo, Val};

/// What a name stands for. Files are module files.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sym {
    /// a variable or parameter, by where it's defined
    Local(String, usize, usize),
    /// a function, a constructor, or a record type (which is its own constructor)
    Item(String, String),
    /// a sum type or an alias
    Type(String, String),
    /// a field: of type (file, name)
    Field(String, String, String),
}

/// A name in a file: 1-based line and column, in characters.
#[derive(Clone, Debug)]
pub struct Occ {
    pub line: usize,
    pub col: usize,
    pub name: String,
    pub sym: Sym,
    /// whether this is where it's defined
    pub def: bool,
}

struct Walk<'p> {
    p: &'p Program,
    mid: usize,
    lines: Vec<Vec<char>>,
    scopes: Vec<HashMap<String, (usize, usize)>>,
    out: Vec<Occ>,
    /// `x.name`s the checker couldn't decide (x's type isn't known)
    unknown: Vec<(usize, usize, String)>,
}

/// The names of module `mid`, and the dotted names whose meaning isn't known.
pub fn occurrences(p: &Program, mid: usize) -> (Vec<Occ>, Vec<(usize, usize, String)>) {
    let m = &p.modules[mid];
    let text = p.sources.get(&m.file).cloned().unwrap_or_default();
    let lines = text.split('\n').map(|l| l.chars().collect()).collect();
    let mut w = Walk { p, mid, lines, scopes: vec![HashMap::new()], out: vec![], unknown: vec![] };
    // top-level variables are visible in every function, wherever they are
    for s in &m.stmts {
        if let E::Let(pat, ..) = &s.k {
            w.define_all(pat);
        }
    }
    w.out.clear();
    for item in &m.items {
        w.item(item);
    }
    let mut seen = std::collections::HashSet::new();
    w.out.retain(|o| seen.insert((o.line, o.col, o.sym.clone())));
    w.out.sort_by_key(|o| (o.line, o.col));
    (w.out, w.unknown)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Walk<'_> {
    /// A module's file, written one way whatever path led to it.
    fn file(&self, mid: usize) -> String {
        crate::program::overlay_key(std::path::Path::new(&self.p.modules[mid].file))
    }

    fn word_at(&self, name: &[char], line: usize, i: usize) -> bool {
        let l = &self.lines[line - 1];
        i + name.len() <= l.len()
            && l[i..i + name.len()] == *name
            && (i == 0 || !is_word(l[i - 1]))
            && l.get(i + name.len()).map_or(true, |c| !is_word(*c))
    }

    /// The first `name` at or after a position (a few lines on at most).
    fn find(&self, name: &str, line: usize, col: usize) -> Option<(usize, usize)> {
        let name: Vec<char> = name.chars().collect();
        for l in line.max(1)..=(line + 40).min(self.lines.len()) {
            let from = if l == line { col.max(1) - 1 } else { 0 };
            if let Some(i) = (from..self.lines[l - 1].len()).find(|&i| self.word_at(&name, l, i)) {
                return Some((l, i + 1));
            }
        }
        None
    }

    /// The last `name:` before a position: a named argument, or a field and its type.
    fn find_label(&self, name: &str, line: usize, col: usize) -> Option<(usize, usize)> {
        let chars: Vec<char> = name.chars().collect();
        for l in (line.saturating_sub(5).max(1)..=line.min(self.lines.len())).rev() {
            let row = &self.lines[l - 1];
            let end = if l == line { (col - 1).min(row.len()) } else { row.len() };
            let hit = (0..end).rev().find(|&i| {
                self.word_at(&chars, l, i) && row[i + chars.len()..].iter().find(|c| !c.is_whitespace()) == Some(&':')
            });
            if let Some(i) = hit {
                return Some((l, i + 1));
            }
        }
        None
    }

    fn push(&mut self, name: &str, at: Option<(usize, usize)>, sym: Sym, def: bool) {
        if let Some((line, col)) = at {
            self.out.push(Occ { line, col, name: name.to_string(), sym, def });
        }
    }

    // ----- what names mean -----

    fn type_sym(&self, ti: &TypeInfo) -> Sym {
        match ti.kind {
            TiKind::Record(_) => Sym::Item(self.file(ti.module), ti.name.clone()),
            _ => Sym::Type(self.file(ti.module), ti.name.clone()),
        }
    }

    fn val_sym(&self, v: &Val, name: &str) -> Option<Sym> {
        match v {
            Val::UserFn(d, m) => Some(Sym::Item(self.file(*m), d.name.clone())),
            Val::Ctor(c) => Some(Sym::Item(self.file(c.ti.module), c.name.clone())),
            Val::Variant(ti) => Some(Sym::Item(self.file(ti.module), name.to_string())),
            Val::Module(_) | Val::Builtin(_) => None,
        }
    }

    fn local(&self, name: &str) -> Option<Sym> {
        self.scopes.iter().rev().find_map(|s| s.get(name)).map(|(l, c)| Sym::Local(self.file(self.mid), *l, *c))
    }

    /// A name used as a value.
    fn use_name(&mut self, name: &str, line: usize, col: usize) {
        let sym = self.local(name).or_else(|| {
            let v = self.p.modules[self.mid].env.get(name).or_else(|| self.p.globals.get(name))?;
            self.val_sym(v, name)
        });
        if let Some(sym) = sym {
            self.push(name, self.find(name, line, col), sym, false);
        }
    }

    fn define(&mut self, name: &str, at: Option<(usize, usize)>) {
        let Some((line, col)) = at else { return };
        self.scopes.last_mut().unwrap().insert(name.to_string(), (line, col));
        self.push(name, at, Sym::Local(self.file(self.mid), line, col), true);
    }

    fn define_all(&mut self, pat: &Pat) {
        self.pat(pat);
    }

    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        self.scopes.push(HashMap::new());
        f(self);
        self.scopes.pop();
    }

    // ----- the tree -----

    fn item(&mut self, item: &Item) {
        let file = self.file(self.mid);
        match item {
            Item::Fn(d) => {
                self.push(&d.name, self.find(&d.name, d.line, d.col), Sym::Item(file, d.name.clone()), true);
                self.scoped(|w| {
                    for prm in &d.params {
                        if let Some((e, _)) = &prm.default {
                            w.expr(e); // (it can use the parameters before it)
                        }
                        w.define(&prm.name, w.find(&prm.name, prm.line, prm.col));
                        w.ty(&prm.ty);
                    }
                    if let Some(r) = &d.ret {
                        w.ty(r);
                    }
                    for (e, _) in d.requires.iter() {
                        w.expr(e);
                    }
                    w.scoped(|w| {
                        // `result` isn't defined anywhere in the text
                        w.scopes.last_mut().unwrap().insert("result".into(), (0, 0));
                        for (e, _) in d.ensures.iter() {
                            w.expr(e);
                        }
                    });
                    w.expr(&d.body);
                });
            }
            Item::Type(d) => {
                let record = matches!(d.kind, TypeDefKind::Record(_));
                let sym = if record { Sym::Item(file.clone(), d.name.clone()) } else { Sym::Type(file.clone(), d.name.clone()) };
                let at = self.find(&d.name, d.line, d.col);
                self.push(&d.name, at, sym, true);
                let (mut line, mut col) = at.map(|(l, c)| (l, c + d.name.chars().count())).unwrap_or((d.line, d.col));
                match &d.kind {
                    TypeDefKind::Record(fields) => self.fields(fields, &file, &d.name),
                    TypeDefKind::Sum(vs) => {
                        for (v, fields) in vs {
                            let at = self.find(v, line, col);
                            self.push(v, at, Sym::Item(file.clone(), v.clone()), true);
                            if let Some((l, c)) = at {
                                (line, col) = (l, c + v.chars().count());
                            }
                            self.fields(fields, &file, &d.name);
                            if let Some((_, t)) = fields.last() {
                                (line, col) = (t.line, t.col);
                            }
                        }
                    }
                    TypeDefKind::Alias(t, rule) => {
                        self.ty(t);
                        if let Some((e, _)) = rule {
                            self.scoped(|w| {
                                w.scopes.last_mut().unwrap().insert("it".into(), (0, 0));
                                w.expr(e);
                            });
                        }
                    }
                }
            }
            Item::Test(t) => self.scoped(|w| w.expr(&t.body)),
            Item::Use(u) => {
                for n in u.names.iter().flatten() {
                    let at = self.find(n, u.line, u.col);
                    let m = &self.p.modules[self.mid];
                    let ty = m.types.get(n).map(|ti| self.type_sym(ti));
                    let val = m.env.get(n).and_then(|v| self.val_sym(v, n));
                    for sym in [ty, val].into_iter().flatten() {
                        self.push(n, at, sym, false);
                    }
                }
            }
            Item::Stmt(s) => self.expr(s),
        }
    }

    fn fields(&mut self, fields: &[(String, TypeExpr)], file: &str, owner: &str) {
        for (f, t) in fields {
            let sym = Sym::Field(file.to_string(), owner.to_string(), f.clone());
            self.push(f, self.find_label(f, t.line, t.col), sym, true);
            self.ty(t);
        }
    }

    fn ty(&mut self, t: &TypeExpr) {
        match &t.k {
            T::Name(n) => {
                let sym = self.p.modules[self.mid].types.get(n).map(|ti| self.type_sym(ti));
                if let Some(sym) = sym {
                    self.push(n, self.find(n, t.line, t.col), sym, false);
                }
            }
            T::List(x) | T::Opt(x) => self.ty(x),
            T::Map(a, b) | T::Res(a, b) => {
                self.ty(a);
                self.ty(b);
            }
            T::Tuple(ts) => ts.iter().for_each(|x| self.ty(x)),
            T::Fn(ps, r) => {
                ps.iter().for_each(|x| self.ty(x));
                self.ty(r);
            }
        }
    }

    fn pat(&mut self, pat: &Pat) {
        match &pat.k {
            P::Bind(n) => self.define(n, self.find(n, pat.line, pat.col)),
            P::Ctor(n, ps) => {
                self.use_name(n, pat.line, pat.col);
                ps.iter().for_each(|p| self.pat(p));
            }
            P::Tuple(ps) => ps.iter().for_each(|p| self.pat(p)),
            P::List(ps, rest) => {
                ps.iter().for_each(|p| self.pat(p));
                if let Some(r) = rest.as_ref().filter(|r| *r != "_") {
                    let (l, c) = ps.last().map(|p| (p.line, p.col)).unwrap_or((pat.line, pat.col));
                    // (`..rest`: not a use of the same name in the item before)
                    let at = self.find_rest(r, l, c);
                    self.define(r, at);
                }
            }
            P::Guard(p, _) => self.pat(p),
            P::Wild | P::Lit(_) => {}
        }
    }

    fn find_rest(&self, name: &str, line: usize, col: usize) -> Option<(usize, usize)> {
        let (mut l, mut c) = (line, col);
        loop {
            let at = self.find(name, l, c)?;
            if at.1 > 2 && self.lines[at.0 - 1][at.1 - 3..at.1 - 1] == ['.', '.'] {
                return Some(at);
            }
            (l, c) = (at.0, at.1 + 1);
        }
    }

    /// Named arguments of a call to `f`: they name its parameters or fields.
    fn kwargs(&mut self, f: &Expr, kwargs: &[(String, Expr)]) {
        let name = match &f.k {
            E::Name(n) | E::Attr(_, AttrName::Field(n)) => n.clone(),
            _ => String::new(),
        };
        let m = match &f.k {
            E::Attr(o, _) => match &o.k {
                E::Name(x) => match self.p.modules[self.mid].env.get(x) {
                    Some(Val::Module(m)) if self.local(x).is_none() => *m,
                    _ => self.mid,
                },
                _ => self.mid,
            },
            _ => self.mid,
        };
        let v = if self.local(&name).is_some() { None } else { self.p.modules[m].env.get(&name).cloned() };
        for (k, value) in kwargs {
            let (l, c) = start(value);
            let at = self.find_label(k, l, c);
            let sym = match &v {
                Some(Val::UserFn(d, home)) => {
                    let file = self.file(*home);
                    d.params.iter().find(|p| p.name == *k).map(|p| Sym::Local(file, p.line, p.col))
                }
                Some(Val::Ctor(c)) => Some(Sym::Field(self.file(c.ti.module), c.ti.name.clone(), k.clone())),
                _ => None,
            };
            if let Some(sym) = sym {
                self.push(k, at, sym, false);
            }
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.k {
            E::Name(n) => self.use_name(n, e.line, e.col),
            E::Lambda(params, body) => self.scoped(|w| {
                let (mut l, mut c) = (e.line, e.col);
                for n in params.iter().filter(|n| *n != "__it") {
                    let at = w.find(n, l, c);
                    w.define(n, at);
                    if let Some(at) = at {
                        (l, c) = (at.0, at.1 + 1);
                    }
                }
                if params.iter().any(|n| n == "__it") {
                    w.scopes.last_mut().unwrap().insert("__it".into(), (0, 0));
                }
                w.expr(body);
            }),
            E::Block(items) => self.scoped(|w| items.iter().for_each(|s| w.expr(s))),
            E::Let(pat, _, ann, value) => {
                if let Some(t) = ann {
                    self.ty(t);
                }
                self.expr(value);
                self.pat(pat);
            }
            E::For(pat, iter, body) => {
                self.expr(iter);
                self.scoped(|w| {
                    w.pat(pat);
                    w.expr(body);
                });
            }
            E::Match(subject, arms) => {
                self.expr(subject);
                for (pat, body) in arms {
                    self.scoped(|w| {
                        w.pat(pat);
                        if let P::Guard(_, cond) = &pat.k {
                            w.expr(cond);
                        }
                        w.expr(body);
                    });
                }
            }
            E::Call(f, args, kwargs) => {
                self.expr(f);
                args.iter().for_each(|a| self.expr(a));
                self.kwargs(f, kwargs);
                kwargs.iter().for_each(|(_, a)| self.expr(a));
            }
            E::With(obj, updates) => {
                self.expr(obj);
                let owner = self.p.dots.get(&(self.mid, e.line, e.col)).cloned();
                for (n, value) in updates {
                    let (l, c) = start(value);
                    let at = self.find_label(n, l, c);
                    match &owner {
                        Some(Some((m, t))) => self.push(n, at, Sym::Field(self.file(*m), t.clone(), n.clone()), false),
                        _ => self.unknown.extend(at.map(|(l, c)| (l, c, n.clone()))),
                    }
                    self.expr(value);
                }
            }
            E::Attr(obj, AttrName::Field(n)) => {
                let at = self.find(n, e.line, e.col);
                if let E::Name(x) = &obj.k {
                    if let (Some(Val::Module(m)), true) = (self.p.modules[self.mid].env.get(x), self.local(x).is_none()) {
                        // `lib.name`
                        let sym = self.p.modules[*m].env.get(n).and_then(|v| self.val_sym(v, n));
                        if let Some(sym) = sym {
                            self.push(n, at, sym, false);
                        }
                        return;
                    }
                }
                self.expr(obj);
                match self.p.dots.get(&(self.mid, e.line, e.col)).cloned() {
                    Some(Some((m, t))) => self.push(n, at, Sym::Field(self.file(m), t, n.clone()), false),
                    Some(None) => {
                        if let Some((l, c)) = at {
                            self.use_name(n, l, c);
                        }
                    }
                    None => self.unknown.extend(at.map(|(l, c)| (l, c, n.clone()))),
                }
            }
            _ => e.children().into_iter().for_each(|c| self.expr(c)),
        }
    }
}

/// Where an expression's text starts (an operator's own position is the operator).
fn start(e: &Expr) -> (usize, usize) {
    let mut at = (e.line, e.col);
    e.walk(&mut |n: &Expr| at = at.min((n.line, n.col)));
    at
}

// ---------- renaming ----------

/// Can this be a name? (Whether it's the right kind of name, the re-check finds out.)
pub fn is_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_alphabetic() || c == '_') && cs.all(is_word) && s != "_"
}

/// `text` with the name at each place replaced.
pub fn replace(text: &str, places: &[(usize, usize)], old: &str, new: &str) -> String {
    let mut lines: Vec<Vec<char>> = text.split('\n').map(|l| l.chars().collect()).collect();
    let mut places = places.to_vec();
    places.sort();
    places.dedup();
    for (l, c) in places.into_iter().rev() {
        lines[l - 1].splice(c - 1..c - 1 + old.chars().count(), new.chars());
    }
    lines.into_iter().map(|l| l.into_iter().collect::<String>()).collect::<Vec<_>>().join("\n")
}

/// The names of a module by order of appearance, each as the number of the first name that
/// means the same: two texts that differ only in a name have the same shape.
pub fn shape(occs: &[Occ]) -> Vec<usize> {
    let mut first: HashMap<&Sym, usize> = HashMap::new();
    occs.iter().enumerate().map(|(i, o)| *first.entry(&o.sym).or_insert(i)).collect()
}

// ---------- over a project ----------

/// The Jabr files under a folder (not installed packages or build output).
pub fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if path.is_dir() {
            if !name.starts_with('.') && name != "target" && name != "node_modules" {
                files_under(&path, out);
            }
        } else if name.ends_with(".jabr") {
            out.push(path);
        }
    }
}

/// A project as the editor sees it: its files, with unsaved texts in place of what's on disk.
pub struct Project {
    pub files: Vec<PathBuf>,
    /// by overlay_key
    pub open: HashMap<String, String>,
}

/// One file's names.
struct Names {
    path: PathBuf,
    text: String,
    occs: Vec<Occ>,
    unknown: Vec<(usize, usize, String)>,
    errors: usize,
}

impl Project {
    fn text(&self, path: &Path) -> Option<String> {
        self.open.get(&overlay_key(path)).cloned().or_else(|| std::fs::read_to_string(path).ok())
    }

    /// The path with this overlay_key, in the spelling it has on disk.
    fn spelled(&self, key: &str) -> PathBuf {
        if let Some(f) = self.files.iter().find(|f| overlay_key(f) == key) {
            return f.clone();
        }
        let real = std::fs::canonicalize(key).map(|p| PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\")));
        // (another path when a link led here: then keep the one we know)
        real.ok().filter(|p| overlay_key(p) == key).unwrap_or_else(|| PathBuf::from(key))
    }

    /// Err when the file doesn't parse (or a module it uses can't be loaded).
    fn names(&self, path: &Path) -> Result<Names, String> {
        let text = self.text(path).ok_or_else(|| format!("can't read {}", path.display()))?;
        let mut p = Program::new();
        p.collect_facts = true;
        p.overlay = self.open.clone();
        let mid = p.load_main(&text, &path.to_string_lossy()).map_err(|e| format!("{}:{}: {}", path.display(), e.line, e.msg))?;
        let (occs, unknown) = occurrences(&p, mid);
        Ok(Names { path: path.to_path_buf(), text, occs, unknown, errors: p.static_errors.len() })
    }

    /// What the name at a position means (an import can mean a type and a function at once).
    fn at(&self, path: &Path, line: usize, col: usize) -> Result<(String, Vec<Sym>), String> {
        let names = self.names(path)?;
        let here: Vec<&Occ> = names.occs.iter().filter(|o| o.line == line && o.col <= col && col <= o.col + o.name.chars().count()).collect();
        let Some(first) = here.first() else { return Err("there's no name of yours here".into()) };
        // two names can touch only at an edge: keep to one
        let syms = here.iter().filter(|o| o.col == first.col).map(|o| o.sym.clone()).collect();
        Ok((first.name.clone(), syms))
    }

    /// Every file whose names could include these (it has the word), with its names.
    fn mentioning(&self, path: &Path, word: &str, syms: &[Sym]) -> (Vec<Names>, Vec<String>) {
        let mut files = vec![path.to_path_buf()];
        if !syms.iter().all(|s| matches!(s, Sym::Local(f, ..) if *f == overlay_key(path))) || self.open.is_empty() {
            files.extend(self.files.iter().cloned());
        } else {
            // a local variable; a parameter can be named by callers in other files
            files.extend(self.files.iter().filter(|f| self.text(f).is_some_and(|t| t.contains(&format!("{}:", word)))).cloned());
        }
        // where it's defined, even if that's outside the open folder
        for s in syms {
            let (Sym::Local(f, ..) | Sym::Item(f, _) | Sym::Type(f, _) | Sym::Field(f, ..)) = s;
            files.push(self.spelled(f));
        }
        let mut seen = std::collections::HashSet::new();
        let (mut out, mut broken) = (vec![], vec![]);
        for f in files {
            if !seen.insert(overlay_key(&f)) || !self.text(&f).is_some_and(|t| t.contains(word)) {
                continue;
            }
            match self.names(&f) {
                Ok(n) => out.push(n),
                Err(e) => broken.push(e),
            }
        }
        (out, broken)
    }

    /// Where the name at a position is defined: (file, its text, line, column, length).
    pub fn definition(&self, path: &Path, line: usize, col: usize) -> Option<(PathBuf, String, usize, usize, usize)> {
        let (_, syms) = self.at(path, line, col).ok()?;
        syms.iter().find_map(|s| {
            let (Sym::Local(f, ..) | Sym::Item(f, _) | Sym::Type(f, _) | Sym::Field(f, ..)) = s;
            let names = self.names(&self.spelled(f)).ok()?;
            let o = names.occs.iter().find(|o| o.def && o.sym == *s)?;
            Some((names.path.clone(), names.text.clone(), o.line, o.col, o.name.chars().count()))
        })
    }

    /// Everywhere the name at a position is used: (file, its text, line, column, length).
    pub fn references(&self, path: &Path, line: usize, col: usize, with_definition: bool) -> Result<Vec<(PathBuf, String, usize, usize, usize)>, String> {
        let (name, syms) = self.at(path, line, col)?;
        let (files, _) = self.mentioning(path, &name, &syms);
        let mut out = vec![];
        for f in files {
            let mut last = (0, 0);
            for o in f.occs.iter().filter(|o| syms.contains(&o.sym) && (with_definition || !o.def)) {
                if (o.line, o.col) != last {
                    out.push((f.path.clone(), f.text.clone(), o.line, o.col, o.name.chars().count()));
                }
                last = (o.line, o.col);
            }
        }
        Ok(out)
    }

    /// The name at a position, if it can be renamed: (line, column, name).
    pub fn renamable(&self, path: &Path, line: usize, col: usize) -> Result<(usize, String), String> {
        let (name, syms) = self.at(path, line, col)?;
        for s in &syms {
            let (Sym::Local(f, ..) | Sym::Item(f, _) | Sym::Type(f, _) | Sym::Field(f, ..)) = s;
            if f.contains("<prelude>") || matches!(s, Sym::Local(_, 0, _)) {
                return Err(format!("'{}' is part of the language", name));
            }
            if f.contains("/.jabr/deps/") {
                return Err(format!("'{}' belongs to an installed package", name));
            }
        }
        let names = self.names(path)?;
        let at = names.occs.iter().find(|o| o.line == line && o.col <= col && col <= o.col + o.name.chars().count()).map(|o| o.col).unwrap_or(col);
        Ok((at, name))
    }

    /// Rename the name at a position everywhere: the places to change in each file. Err when it
    /// can't be done without changing what the program means.
    pub fn rename(&self, path: &Path, line: usize, col: usize, new: &str) -> Result<Vec<(PathBuf, String, Vec<(usize, usize)>, usize)>, String> {
        if !is_name(new) {
            return Err(format!("`{}` can't be a name", new));
        }
        let (_, old) = self.renamable(path, line, col)?;
        if old == new {
            return Ok(vec![]);
        }
        let (_, syms) = self.at(path, line, col)?;
        let (files, broken) = self.mentioning(path, &old, &syms);
        if let Some(e) = broken.first() {
            return Err(format!("fix this first, then rename: {}", e));
        }
        let mut changed = vec![];
        let mut after = Project { files: vec![], open: self.open.clone() };
        for f in &files {
            let mut places: Vec<(usize, usize)> = f.occs.iter().filter(|o| syms.contains(&o.sym)).map(|o| (o.line, o.col)).collect();
            places.dedup();
            if f.errors > 0 && !places.is_empty() {
                return Err(format!("fix the errors in {} first, then rename", f.path.display()));
            }
            if let Some((l, c, _)) = f.unknown.iter().find(|(_, _, n)| *n == old).filter(|_| !matches!(syms[0], Sym::Local(..))) {
                return Err(format!("can't tell whether the `.{}` at {}:{}:{} is this one: give the value before it a type", old, f.path.display(), l, c));
            }
            if !places.is_empty() {
                after.open.insert(overlay_key(&f.path), replace(&f.text, &places, &old, new));
                changed.push((f, places));
            }
        }
        // the proof: with the new name, the same files check, and every name means what it did
        for f in &files {
            let now = after.names(&f.path).map_err(|e| format!("'{}' can't be called `{}`: {}", old, new, e))?;
            if now.errors > f.errors || shape(&now.occs) != shape(&f.occs) {
                return Err(format!("calling '{}' `{}` would clash with another name in {}", old, new, f.path.display()));
            }
        }
        let len = old.chars().count();
        Ok(changed.into_iter().map(|(f, places)| (f.path.clone(), f.text.clone(), places, len)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> Project {
        let open = files.iter().map(|(f, t)| (overlay_key(Path::new(f)), t.to_string())).collect();
        Project { files: files.iter().map(|(f, _)| PathBuf::from(f)).collect(), open }
    }

    /// Rename at a place in the first file; the files' new texts, or the reason it can't be done.
    fn renamed(files: &[(&str, &str)], line: usize, col: usize, new: &str) -> Result<Vec<String>, String> {
        let p = project(files);
        let (_, old) = p.renamable(Path::new(files[0].0), line, col)?;
        let changes = p.rename(Path::new(files[0].0), line, col, new)?;
        Ok(files
            .iter()
            .map(|(f, t)| {
                let c = changes.iter().find(|c| overlay_key(&c.0) == overlay_key(Path::new(f)));
                c.map_or(t.to_string(), |c| replace(t, &c.2, &old, new))
            })
            .collect())
    }

    #[test]
    fn every_name_in_every_program_can_be_renamed() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut files = vec![];
        for d in ["tests/native", "tests/wasm", "tests/props", "examples", "bench/tokens/jabr"] {
            files_under(&root.join(d), &mut files);
        }
        let mut names = 0;
        for f in &files {
            // (the modules in mods/ use each other)
            let mut mods = vec![];
            files_under(&root.join("tests/native/mods"), &mut mods);
            let p = Project { files: mods, open: HashMap::new() };
            let Ok(n) = p.names(f) else { continue };
            if n.errors > 0 {
                continue;
            }
            let mut seen = std::collections::HashSet::new();
            for o in &n.occs {
                if !seen.insert(o.sym.clone()) || p.renamable(f, o.line, o.col).is_err() {
                    continue;
                }
                let new = if o.name.chars().next().unwrap().is_uppercase() { "Zebra9" } else { "zebra9" };
                match p.rename(f, o.line, o.col, new) {
                    Ok(_) => names += 1,
                    Err(e) => panic!("{}:{}:{} {}: {}", f.display(), o.line, o.col, o.name, e),
                }
            }
        }
        assert!(names > 400, "only {} names", names);
        println!("{} names renamed", names);
    }

    #[test]
    fn a_rename_reaches_every_kind_of_use() {
        let lib = "type User = {name: str, age: int}\n\nfn age(u: User) -> int = u.age\n\nfn older(u: User, by: int) -> User = u with age: u.age + by\n\nlet a = older(by: 2, u: User(name: \"Al\", age: 3))\nprint(\"{a.name} {a.age} {a.older(1).age}\", [a] | map .age)\n";
        // the field, not the function with the same name
        let r = renamed(&[("/p/a.jabr", lib)], 1, 25, "years").unwrap();
        assert!(r[0].contains("years: int}") && r[0].contains("fn age(u: User) -> int = u.years") && r[0].contains("with years: u.years + by"));
        assert!(r[0].contains("years: 3") && r[0].contains("{a.years} {a.older(1).years}") && r[0].contains("map .years"), "{}", r[0]);
        // the parameter, also where a call names it
        let r = renamed(&[("/p/a.jabr", lib)], 5, 19, "years").unwrap();
        assert!(r[0].contains("fn older(u: User, years: int)") && r[0].contains("u.age + years") && r[0].contains("older(years: 2,"));
        // a function called with a dot
        let r = renamed(&[("/p/a.jabr", lib)], 5, 4, "aged").unwrap();
        assert!(r[0].contains("let a = aged(by") && r[0].contains("a.aged(1)"));
    }

    #[test]
    fn a_rename_crosses_files() {
        let main = "use shapes\nuse shapes (Shape, area)\n\nfn twice(s: Shape) -> float = area(s) * 2.0\n\nprint(twice(Dot), shapes.area(shapes.Box(1.0)))\n";
        let lib = "pub type Shape = Dot | Box(side: float)\n\npub fn area(s: Shape) -> float =\n  match s\n    Dot -> 0.0\n    Box(side) -> side * side\n";
        let files = [("/p/main.jabr", main), ("/p/shapes.jabr", lib)];
        let r = renamed(&files, 4, 32, "size").unwrap();
        assert!(r[0].contains("(Shape, size)") && r[0].contains("= size(s)") && r[0].contains("shapes.size(") && r[1].contains("pub fn size("));
        let r = renamed(&files, 4, 13, "Figure").unwrap();
        assert!(r[0].contains("(Figure, area)") && r[0].contains("s: Figure") && r[1].contains("type Figure = Dot") && r[1].contains("s: Figure"));
        let r = renamed(&files, 6, 13, "Point").unwrap();
        assert!(r[0].contains("twice(Point)") && r[1].contains("Shape = Point |") && r[1].contains("    Point -> 0.0"));
    }

    #[test]
    fn a_rename_that_would_change_the_meaning_is_refused() {
        let src = "fn f(x: int) -> int\n  let y = 1\n  x + y\n\nlet total = f(2)\nprint(total, len([1]))\n";
        let why = |l, c, new: &str| renamed(&[("/p/a.jabr", src)], l, c, new).unwrap_err();
        assert!(why(1, 6, "y").contains("clash"), "{}", why(1, 6, "y")); // the inner y would hide it
        assert!(why(1, 4, "len").contains("clash")); // and len([1]) would call it
        assert!(why(1, 6, "if").contains("if") && why(1, 6, "a b").contains("can't be a name"));
        assert!(why(6, 14, "size").contains("no name of yours"));
        assert!(renamed(&[("/p/a.jabr", "let x = 1\nprint(x + yy)\n")], 1, 5, "z").unwrap_err().contains("fix the errors"));
    }
}
