//! Loads modules (with `use`), registers types and functions, and runs the static checks.
//! Mirrors Interp.load_module, checker.py and check_type_names in the Python version.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::ast::*;
use crate::error::JabrError;
use crate::parser::parse_source;
use crate::suggest::suggest;

pub const PRELUDE: &str = concat!(
    "pub type IoErr = NotFound(path: str) | Denied(path: str) | IoFailed(msg: str)\n",
    "pub type Json = JNull | JBool(value: bool) | JNum(value: float) | JStr(value: str)",
    " | JList(items: [Json]) | JObj(fields: {str: Json})\n",
    "pub type JsonErr = BadJson(msg: str, pos: int)\n",
    "pub type HttpErr = HttpFailed(msg: str) | HttpStatus(code: int, body: str)\n",
);
pub const PRIMITIVE_TYPES: [&str; 7] = ["int", "float", "bool", "str", "bytes", "none", "any"];
pub const EFFECT_NAMES: [&str; 4] = ["fs", "net", "io", "db"];

/// Effects as bits, in the order of EFFECT_NAMES (the runtimes name them from these).
pub fn effect_bits(effects: impl IntoIterator<Item = impl AsRef<str>>) -> u8 {
    effects.into_iter().filter_map(|e| EFFECT_NAMES.iter().position(|n| *n == e.as_ref())).fold(0, |m, i| m | 1 << i)
}

pub fn builtin_effects(name: &str) -> &'static [&'static str] {
    match name {
        "print" | "read_line" | "now" | "random" => &["io"],
        "read_file" | "write_file" | "append_file" | "file_exists" | "list_dir" => &["fs"],
        "args" | "env" => &["io"],
        "http_get" | "http_post" => &["net"],
        _ => &[],
    }
}

#[derive(Debug)]
pub enum TiKind {
    Record(Vec<(String, TypeExpr)>),
    Sum(Vec<(String, Vec<(String, TypeExpr)>)>),
    Alias(TypeExpr, Option<(Expr, String)>),
}

#[derive(Debug)]
pub struct TypeInfo {
    pub name: String,
    pub kind: TiKind,
    pub module: usize,
}

impl TypeInfo {
    pub fn variant(&self, name: &str) -> Option<&Vec<(String, TypeExpr)>> {
        if let TiKind::Sum(vs) = &self.kind {
            vs.iter().find(|(n, _)| n == name).map(|(_, f)| f)
        } else {
            None
        }
    }
}

#[derive(Debug)]
pub struct CtorInfo {
    pub ti: Rc<TypeInfo>,
    pub name: String,
    pub fields: Vec<(String, TypeExpr)>,
}

#[derive(Clone, Debug)]
pub enum Val {
    UserFn(Rc<FnDef>, usize),
    Builtin(String),
    Ctor(Rc<CtorInfo>),
    Variant(Rc<TypeInfo>),
    Module(usize),
}

pub struct Module {
    pub name: String,
    pub file: String,
    pub items: Vec<Item>,
    pub types: HashMap<String, Rc<TypeInfo>>,
    pub env: HashMap<String, Val>,
    pub pubs: HashSet<String>,
    pub stmts: Vec<Rc<Expr>>,
    pub tests: Vec<Rc<TestDef>>,
}

pub struct Program {
    pub modules: Vec<Module>,
    pub globals: HashMap<String, Val>,
    pub prelude_types: HashMap<String, Rc<TypeInfo>>,
    pub sources: HashMap<String, String>,
    pub static_errors: Vec<JabrError>,
    /// The type checker's inferred type of each `let` / `var`: (module, line, col) -> type text.
    pub inferred: HashMap<(usize, usize, usize), String>,
    /// Module ids in the order their loading finished: a module comes after the modules it
    /// uses. The interpreter runs imported modules' top-level `let`s in this order.
    pub load_order: Vec<usize>,
    /// For the language server: collect what each name in the code is (types, definitions).
    pub collect_facts: bool,
    pub facts: HashMap<usize, Vec<crate::check::Fact>>,
    /// What `x.name` means at (module, line, col) (see check::Dots).
    pub dots: HashMap<(usize, usize, usize), Option<(usize, String)>>,
    /// What the letters of a generic function stand for where it's used, by (module, line, col).
    pub targs: HashMap<(usize, usize, usize), Vec<TypeExpr>>,
    /// The same by text, for the copies of generic functions (see lower::copy_of).
    pub insts: RefCell<HashMap<String, Vec<TypeExpr>>>,
    /// The module and a function that calls itself with ever larger types (lower::endless_copies).
    pub endless: RefCell<Option<(usize, Rc<FnDef>)>>,
    /// Texts to use instead of files (unsaved ones in an editor), by `overlay_key`.
    pub overlay: HashMap<String, String>,
    /// Each `use` so far: (the file it's in, the module's dotted name, the file it loaded).
    pub uses: Vec<(String, String, String)>,
    /// In an executable that holds its program: (file, dotted name) to the module's file and text.
    pub bundled: HashMap<(String, String), (String, String)>,
    loaded: HashMap<PathBuf, usize>,
    loading: HashSet<PathBuf>,
}

type R<T> = Result<T, JabrError>;

fn at(line: usize, col: usize, msg: impl Into<String>, code: &str) -> JabrError {
    JabrError::new(msg, line, col, code)
}

/// A file's absolute path, written one way.
pub fn overlay_key(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

impl Program {
    /// The type a name means in module `m`. "@2.Shape" (from the type checker) is module 2's Shape.
    pub fn find_type(&self, name: &str, m: usize) -> Option<Rc<TypeInfo>> {
        let (m, name) = match name.strip_prefix('@').and_then(|x| x.split_once('.')) {
            Some((id, n)) => (id.parse().ok()?, n),
            None => (m, name),
        };
        self.modules[m].types.get(name).or_else(|| self.prelude_types.get(name)).cloned()
    }

    pub fn new() -> Self {
        let mut p = Program {
            modules: vec![],
            globals: HashMap::new(),
            prelude_types: HashMap::new(),
            sources: HashMap::new(),
            static_errors: vec![],
            inferred: HashMap::new(),
            load_order: vec![],
            collect_facts: false,
            facts: HashMap::new(),
            dots: HashMap::new(),
            targs: HashMap::new(),
            insts: Default::default(),
            endless: Default::default(),
            overlay: HashMap::new(),
            uses: vec![],
            bundled: HashMap::new(),
            loaded: HashMap::new(),
            loading: HashSet::new(),
        };
        for name in crate::check::builtin_names() {
            p.globals.insert(name.to_string(), Val::Builtin(name.to_string()));
        }
        let id = p.load_module(PRELUDE, "<prelude>", "prelude").expect("prelude parses");
        let env = p.modules[id].env.clone();
        p.globals.extend(env);
        p.prelude_types = p.modules[id].types.clone();
        p
    }

    pub fn load_main(&mut self, src: &str, file: &str) -> R<usize> {
        let id = self.load_module(src, file, "main")?;
        if let Ok(abs) = std::path::absolute(file) {
            self.loaded.insert(abs, id);
        }
        Ok(id)
    }

    pub fn load_module(&mut self, src: &str, file: &str, name: &str) -> R<usize> {
        self.sources.insert(file.to_string(), src.to_string());
        let items = parse_source(src).map_err(|mut e| {
            e.file = Some(file.to_string());
            e
        })?;
        let id = self.modules.len();
        self.modules.push(Module {
            name: name.to_string(),
            file: file.to_string(),
            items: items.clone(),
            types: HashMap::new(),
            env: HashMap::new(),
            pubs: HashSet::new(),
            stmts: vec![],
            tests: vec![],
        });
        if let Err(mut e) = self.register(id, &items) {
            if e.file.is_none() {
                e.file = Some(file.to_string());
            }
            return Err(e);
        }
        if id > 0 {
            let mut errors = check_effects(self, id);
            errors.extend(check_type_names(self, id));
            let (type_errors, types, facts, dots, targs) = crate::check::typecheck(self, id);
            self.targs.extend(targs.into_iter().map(|((l, c), ts)| ((id, l, c), ts)));
            self.dots.extend(dots.into_iter().map(|((l, c), d)| ((id, l, c), d)));
            if self.collect_facts {
                self.facts.insert(id, facts);
            }
            errors.extend(type_errors);
            for ((line, col), text) in types {
                self.inferred.insert((id, line, col), text);
            }
            for mut e in errors {
                e.file = Some(file.to_string());
                self.static_errors.push(e);
            }
        }
        self.load_order.push(id);
        Ok(id)
    }

    fn register(&mut self, id: usize, items: &[Item]) -> R<()> {
        for item in items {
            if let Item::Type(d) = item {
                self.register_type(id, d)?;
            }
        }
        for item in items {
            if let Item::Fn(d) = item {
                self.define_unique(id, &d.name, Val::UserFn(d.clone(), id), d.line, d.col)?;
                if d.is_pub {
                    self.modules[id].pubs.insert(d.name.clone());
                }
            }
        }
        for item in items {
            match item {
                Item::Use(u) => self.do_use(id, u)?,
                Item::Test(t) => self.modules[id].tests.push(t.clone()),
                Item::Stmt(s) => self.modules[id].stmts.push(s.clone()),
                _ => {}
            }
        }
        Ok(())
    }

    fn define_unique(&mut self, id: usize, name: &str, v: Val, line: usize, col: usize) -> R<()> {
        let m = &mut self.modules[id];
        if m.env.contains_key(name) {
            return Err(at(line, col, format!("'{}' is defined twice in this module", name), "E0605"));
        }
        m.env.insert(name.to_string(), v);
        Ok(())
    }

    fn register_type(&mut self, id: usize, d: &Rc<TypeDef>) -> R<()> {
        if self.modules[id].types.contains_key(&d.name) {
            return Err(at(d.line, d.col, format!("type {} is defined twice", d.name), "E0605"));
        }
        let kind = match &d.kind {
            TypeDefKind::Record(f) => TiKind::Record(f.clone()),
            TypeDefKind::Sum(v) => TiKind::Sum(v.clone()),
            TypeDefKind::Alias(b, r) => TiKind::Alias(b.clone(), r.clone()),
        };
        let ti = Rc::new(TypeInfo { name: d.name.clone(), kind, module: id });
        match &d.kind {
            TypeDefKind::Record(fields) => {
                let c = Rc::new(CtorInfo { ti: ti.clone(), name: d.name.clone(), fields: fields.clone() });
                self.define_unique(id, &d.name, Val::Ctor(c), d.line, d.col)?;
            }
            TypeDefKind::Sum(variants) => {
                for (vname, fields) in variants {
                    let v = if fields.is_empty() {
                        Val::Variant(ti.clone())
                    } else {
                        Val::Ctor(Rc::new(CtorInfo { ti: ti.clone(), name: vname.clone(), fields: fields.clone() }))
                    };
                    self.define_unique(id, vname, v, d.line, d.col)?;
                    if d.is_pub {
                        self.modules[id].pubs.insert(vname.clone());
                    }
                }
            }
            TypeDefKind::Alias(..) => {}
        }
        self.modules[id].types.insert(d.name.clone(), ti);
        if d.is_pub {
            self.modules[id].pubs.insert(d.name.clone());
        }
        Ok(())
    }

    fn do_use(&mut self, id: usize, u: &Rc<Use>) -> R<()> {
        let dotted = u.path.join(".");
        if u.path[0] == "std" {
            return Err(at(u.line, u.col, format!("module '{}' isn't available in this prototype yet", dotted), "E0606"));
        }
        let file = self.modules[id].file.clone();
        let base: PathBuf = if file.starts_with('<') {
            std::env::current_dir().unwrap_or_default()
        } else {
            std::path::absolute(&file)
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_default()
        };
        // `use pkg` / `use pkg.mod`: a dependency in the nearest jabr.toml; otherwise a file
        // next to this one
        let inside = self.bundled.get(&(file.clone(), dotted.clone())).cloned();
        let found = match &inside {
            Some((f, _)) => Some(Ok(PathBuf::from(f))),
            None => crate::pkg::resolve(&base, &u.path),
        };
        let path = match found {
            Some(Ok(p)) => p,
            Some(Err(msg)) => return Err(at(u.line, u.col, msg, "E0607")),
            None => {
                let mut path = base;
                for part in &u.path {
                    path.push(part);
                }
                path.set_extension("jabr");
                path
            }
        };
        self.uses.push((file, dotted.clone(), path.to_string_lossy().into_owned()));
        let key = std::path::absolute(&path).unwrap_or(path.clone());
        if self.loading.contains(&key) {
            return Err(at(u.line, u.col, format!("circular import of module '{}'", dotted), "E0609"));
        }
        let sub = match self.loaded.get(&key) {
            Some(s) => *s,
            None => {
                let open = inside.map(|f| f.1).or_else(|| self.overlay.get(&overlay_key(&path)).cloned());
                let src = open.map_or_else(|| std::fs::read_to_string(&path), Ok).map_err(|_| {
                    at(u.line, u.col, format!("can't find module '{}' (looked for {})", dotted, path.display()), "E0607")
                })?;
                self.loading.insert(key.clone());
                let res = self.load_module(&src, &path.to_string_lossy(), u.path.last().unwrap());
                self.loading.remove(&key);
                let sub = res?;
                self.loaded.insert(key, sub);
                sub
            }
        };
        match &u.names {
            None => {
                self.modules[id].env.insert(u.path.last().unwrap().clone(), Val::Module(sub));
            }
            Some(names) => {
                for n in names {
                    if !self.modules[sub].pubs.contains(n) {
                        return Err(at(u.line, u.col, format!("'{}' is not a pub item of module '{}'", n, dotted), "E0608")
                            .with_fix(Some(format!("mark it `pub` in {}.jabr, or check the spelling", dotted))));
                    }
                    if let Some(ti) = self.modules[sub].types.get(n).cloned() {
                        self.modules[id].types.insert(n.clone(), ti.clone());
                        if let TiKind::Sum(vs) = &ti.kind {
                            for (vname, _) in vs {
                                let v = self.modules[sub].env[vname].clone();
                                self.modules[id].env.insert(vname.clone(), v);
                            }
                        }
                    }
                    if let Some(v) = self.modules[sub].env.get(n).cloned() {
                        self.modules[id].env.insert(n.clone(), v);
                    }
                }
            }
        }
        Ok(())
    }
}

/// A fn that calls something with `uses io` must declare `uses io` itself.
pub fn check_effects(p: &Program, id: usize) -> Vec<JabrError> {
    let m = &p.modules[id];
    let mut errors = vec![];
    for item in &m.items {
        let Item::Fn(d) = item else { continue };
        for e in &d.effects {
            if !EFFECT_NAMES.contains(&e.as_str()) {
                errors.push(
                    at(d.line, d.col, format!("unknown effect '{}' on fn {}", e, d.name), "E0502")
                        .with_fix(Some(format!("the effects are: {}", EFFECT_NAMES.join(", ")))),
                );
            }
        }
        let declared: HashSet<String> = d.effects.iter().cloned().collect();
        let params: HashSet<&str> = d.params.iter().map(|p| p.name.as_str()).collect();
        let mut reported: HashSet<String> = HashSet::new();
        let mut visit = |node: &Expr| {
            let callee = match &node.k {
                E::Call(f, _, _) | E::Pipe(_, f, _) => match &f.k {
                    E::Name(n) => n.clone(),
                    _ => return,
                },
                _ => return,
            };
            if params.contains(callee.as_str()) || reported.contains(&callee) {
                return;
            }
            let needed: HashSet<String> = match m.env.get(&callee) {
                Some(Val::UserFn(f, _)) => f.effects.iter().cloned().collect(),
                _ => builtin_effects(&callee).iter().map(|s| s.to_string()).collect(),
            };
            let mut missing: Vec<String> = needed.difference(&declared).cloned().collect();
            if missing.is_empty() {
                return;
            }
            missing.sort();
            reported.insert(callee.clone());
            let mut all: Vec<String> = declared.iter().cloned().chain(missing.iter().cloned()).collect();
            all.sort();
            errors.push(
                at(
                    node.line,
                    node.col,
                    format!("fn {} uses {} (via {}) but doesn't declare it", d.name, missing.join(", "), callee),
                    "E0501",
                )
                .with_fix(Some(format!("add `uses {}` to fn {}", all.join(", "), d.name))),
            );
        };
        for (e, _) in d.params.iter().filter_map(|p| p.default.as_ref()) {
            e.walk(&mut visit);
        }
        d.body.walk(&mut visit);
        for (e, _) in d.requires.iter().chain(d.ensures.iter()) {
            e.walk(&mut visit);
        }
    }
    errors
}

/// Every type name written in a signature or type definition must exist.
pub fn check_type_names(p: &Program, id: usize) -> Vec<JabrError> {
    let m = &p.modules[id];
    let mut errors = vec![];
    let known: Vec<String> = PRIMITIVE_TYPES
        .iter()
        .map(|s| s.to_string())
        .chain(m.types.keys().cloned())
        .chain(p.prelude_types.keys().cloned())
        .collect();
    fn visit(t: &TypeExpr, letters: &[char], m: &Module, p: &Program, known: &[String], errors: &mut Vec<JabrError>) {
        match &t.k {
            T::Name(n) if type_letter(n).is_some() => {
                if !type_letter(n).is_some_and(|c| letters.contains(&c)) {
                    let fix = "a type letter must be in the function's parameters: `fn same(x: a) -> a`";
                    errors.push(at(t.line, t.col, format!("unknown type '{}'", n), "E0404").with_fix(Some(fix.into())));
                }
            }
            T::Name(n) => {
                if !PRIMITIVE_TYPES.contains(&n.as_str()) && !m.types.contains_key(n) && !p.prelude_types.contains_key(n) {
                    errors.push(at(t.line, t.col, format!("unknown type '{}'", n), "E0404").with_fix(suggest(n, known)));
                }
            }
            T::List(e) | T::Opt(e) => visit(e, letters, m, p, known, errors),
            T::Map(k, v) | T::Res(k, v) => {
                visit(k, letters, m, p, known, errors);
                visit(v, letters, m, p, known, errors);
            }
            T::Tuple(items) => items.iter().for_each(|x| visit(x, letters, m, p, known, errors)),
            T::Fn(params, ret) => {
                params.iter().for_each(|x| visit(x, letters, m, p, known, errors));
                visit(ret, letters, m, p, known, errors);
            }
        }
    }
    // the types of the `let`s in some code
    let lets = |e: &Expr, letters: &[char], errors: &mut Vec<JabrError>| {
        e.walk(&mut |n: &Expr| {
            if let E::Let(_, _, Some(t), _) = &n.k {
                visit(t, letters, m, p, &known, errors);
            }
        })
    };
    for item in &m.items {
        match item {
            Item::Fn(d) => {
                let letters = &d.letters()[..];
                for prm in &d.params {
                    visit(&prm.ty, letters, m, p, &known, &mut errors);
                }
                if let Some(r) = &d.ret {
                    visit(r, letters, m, p, &known, &mut errors);
                }
                for (e, _) in d.params.iter().filter_map(|p| p.default.as_ref()) {
                    lets(e, letters, &mut errors);
                }
                lets(&d.body, letters, &mut errors);
            }
            Item::Type(d) => match &d.kind {
                TypeDefKind::Record(fields) => fields.iter().for_each(|(_, t)| visit(t, &[], m, p, &known, &mut errors)),
                TypeDefKind::Sum(vs) => {
                    for (_, fields) in vs {
                        fields.iter().for_each(|(_, t)| visit(t, &[], m, p, &known, &mut errors));
                    }
                }
                TypeDefKind::Alias(b, _) => visit(b, &[], m, p, &known, &mut errors),
            },
            Item::Stmt(s) => {
                lets(s, &[], &mut errors);
            }
            Item::Test(t) => lets(&t.body, &[], &mut errors),
            _ => {}
        }
    }
    errors
}
