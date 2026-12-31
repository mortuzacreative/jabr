//! Static type checker. A line-by-line port of jabr/typecheck.py: local inference with
//! unification, bidirectional checking, exhaustive `match`, and none checks.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::*;
use crate::error::JabrError;
use crate::lexer::py_float;
use crate::parser::parse_type_text;
use crate::program::{CtorInfo, Program, TiKind, TypeInfo, Val};
use crate::suggest::suggest;

// ---------- builtin signatures (same strings as SIGS in typecheck.py) ----------

const SIGS: &[(&str, &[&str])] = &[
    ("read_line", &["() -> str?"]),
    ("now", &["() -> float"]),
    ("random", &["() -> float"]),
    ("read_file", &["(str) -> str ! IoErr"]),
    ("write_file", &["(str, str) -> none ! IoErr"]),
    ("append_file", &["(str, str) -> none ! IoErr"]),
    ("file_exists", &["(str) -> bool"]),
    ("list_dir", &["(str) -> [str] ! IoErr"]),
    ("args", &["() -> [str]"]),
    ("env", &["(str) -> str?"]),
    ("parse_json", &["(str) -> Json ! JsonErr"]),
    ("to_json", &["(Json) -> str"]),
    ("json_get", &["(Json, str) -> Json"]),
    ("http_get", &["(str) -> str ! HttpErr"]),
    ("http_post", &["(str, str) -> str ! HttpErr"]),
    ("str", &["(a) -> str"]),
    ("int", &["(a) -> int"]),
    ("float", &["(a) -> float"]),
    ("type_of", &["(a) -> str"]),
    ("len", &["(a) -> int"]),
    ("range", &["(int) -> [int]", "(int, int) -> [int]", "(int, int, int) -> [int]"]),
    ("map", &["([a], a -> b) -> [b]"]),
    ("where", &["([a], a -> bool) -> [a]"]),
    ("sort", &["([a]) -> [a]"]),
    ("sort_desc", &["([a]) -> [a]"]),
    ("sort_by", &["([a], a -> b) -> [a]"]),
    ("sort_desc_by", &["([a], a -> b) -> [a]"]),
    ("count_by", &["([a]) -> {a: int}", "([a], a -> b) -> {b: int}"]),
    ("group_by", &["([a], a -> b) -> {b: [a]}"]),
    ("take", &["([a], int) -> [a]"]),
    ("skip", &["([a], int) -> [a]"]),
    ("first", &["([a]) -> a?"]),
    ("last", &["([a]) -> a?"]),
    ("sum", &["([n]) -> n"]),
    ("count", &["([a]) -> int", "([a], a -> bool) -> int"]),
    ("any", &["([a], a -> bool) -> bool"]),
    ("all", &["([a], a -> bool) -> bool"]),
    ("find", &["([a], a -> bool) -> a?"]),
    ("reduce", &["([a], b, (b, a) -> b) -> b"]),
    ("zip", &["([a], [b]) -> [(a, b)]"]),
    ("enumerate", &["([a]) -> [(int, a)]"]),
    ("flat", &["([[a]]) -> [a]"]),
    ("reverse", &["(a) -> a"]),
    ("unique", &["([a]) -> [a]"]),
    ("min", &["([a]) -> a", "(n, n) -> n"]),
    ("max", &["([a]) -> a", "(n, n) -> n"]),
    ("join", &["([str]) -> str", "([str], str) -> str"]),
    ("contains", &["(a, b) -> bool"]),
    ("is_empty", &["(a) -> bool"]),
    ("keys", &["({k: v}) -> [k]"]),
    ("values", &["({k: v}) -> [v]"]),
    ("items", &["({k: v}) -> [(k, v)]"]),
    ("to_map", &["([(k, v)]) -> {k: v}"]),
    ("somes", &["([a?]) -> [a]"]),
    ("get", &["({k: v}, k) -> v?", "([a], int) -> a?", "(str, int) -> str?"]),
    ("put", &["({k: v}, k, v) -> {k: v}"]),
    ("remove", &["({k: v}, k) -> {k: v}"]),
    ("lower", &["(str) -> str"]),
    ("upper", &["(str) -> str"]),
    ("trim", &["(str) -> str"]),
    ("split", &["(str) -> [str]", "(str, str) -> [str]"]),
    ("replace", &["(str, str, str) -> str"]),
    ("starts_with", &["(str, str) -> bool"]),
    ("ends_with", &["(str, str) -> bool"]),
    ("chars", &["(str) -> [str]"]),
    ("lines", &["(str) -> [str]"]),
    ("is_digits", &["(str) -> bool"]),
    ("is_letters", &["(str) -> bool"]),
    ("abs", &["(n) -> n"]),
    ("round", &["(n) -> int", "(n, int) -> float"]),
    ("floor", &["(n) -> int"]),
    ("ceil", &["(n) -> int"]),
    ("sqrt", &["(n) -> float"]),
    ("pow", &["(n, n) -> n"]),
    ("div", &["(int, int) -> int"]),
    ("Ok", &["(a) -> a ! b"]),
    ("Err", &["(e) -> b ! e"]),
    ("unwrap_or", &["(a ! e, a) -> a", "(a?, a) -> a"]),
    ("unwrap", &["(a ! e) -> a", "(a?) -> a"]),
    ("assert", &["(bool) -> none", "(bool, str) -> none"]),
    ("panic", &["(a) -> any"]),
];

/// Builtins and their signatures (for the language server's completion).
pub fn builtin_sigs() -> &'static [(&'static str, &'static [&'static str])] {
    SIGS
}

pub fn builtin_names() -> Vec<&'static str> {
    let mut v = vec!["print"];
    v.extend(SIGS.iter().map(|(n, _)| *n));
    v
}

const LAMBDA_LOOP_FIX: &str = "a lambda is a function of its own, so it can't leave the loop around it: use a `for` loop instead of the lambda";

/// What to do instead when an operator can't work on a type letter.
fn letter_fix(types: &[&Ty]) -> Option<String> {
    types.iter().find_map(|t| match t {
        Ty::Param(c) if *c != 'n' => Some(format!(
            "`{}` can be any type: use the letter `n` for numbers, or take a function that does this (`less: (a, a) -> bool`)",
            c
        )),
        _ => None,
    })
}

const OPT_FIX: &str = "this value might be none: handle it with `?`, `match`, or unwrap_or(value, default)";

// ---------- types ----------

pub struct FnTy {
    params: Vec<Ty>,
    ret: Ty,
    names: Option<Vec<String>>,
    label: String,
    /// a generic function's type letters (see use_fn)
    letters: Vec<char>,
    /// how many arguments a call must give, if some parameters have defaults
    required: Option<usize>,
}

/// The type arguments at each use of a generic function, by position: what its letters stand for.
pub type TypeArgs = HashMap<(usize, usize), Vec<TypeExpr>>;

#[derive(Clone)]
pub enum Ty {
    Int,
    Float,
    Bool,
    Str,
    NoneT,
    Bytes,
    Any,
    Var(usize),
    /// a type letter of the generic function being checked: any type (`n`: any number)
    Param(char),
    List(Box<Ty>),
    Map(Box<Ty>, Box<Ty>),
    Tuple(Vec<Ty>),
    Opt(Box<Ty>),
    Res(Box<Ty>, Box<Ty>),
    Fn(Rc<FnTy>),
    Named(Rc<TypeInfo>),
    Builtin(String),
    Ctor(Rc<CtorInfo>),
    Mod(usize),
}

fn prim(name: &str) -> Option<Ty> {
    Some(match name {
        "int" => Ty::Int,
        "float" => Ty::Float,
        "bool" => Ty::Bool,
        "str" => Ty::Str,
        "none" => Ty::NoneT,
        "bytes" => Ty::Bytes,
        _ => return None,
    })
}

fn prim_name(t: &Ty) -> Option<&'static str> {
    Some(match t {
        Ty::Int => "int",
        Ty::Float => "float",
        Ty::Bool => "bool",
        Ty::Str => "str",
        Ty::NoneT => "none",
        Ty::Bytes => "bytes",
        _ => return None,
    })
}

fn is_num_letter(t: &Ty) -> bool {
    matches!(t, Ty::Param('n'))
}

fn is_any(t: &Ty) -> bool {
    matches!(t, Ty::Any)
}

fn lit_type(l: &Lit) -> Ty {
    match l {
        Lit::None => Ty::NoneT,
        Lit::Bool(_) => Ty::Bool,
        Lit::Int(_) => Ty::Int,
        Lit::Float(_) => Ty::Float,
        Lit::Str(_) => Ty::Str,
    }
}

fn quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t")
    )
}

fn show_lit(l: &Lit) -> String {
    match l {
        Lit::None => "none".into(),
        Lit::Bool(b) => if *b { "true" } else { "false" }.into(),
        Lit::Int(i) => i.to_string(),
        Lit::Float(f) => py_float(*f),
        Lit::Str(s) => quote(s),
    }
}

// ---------- scopes ----------

pub struct Scope {
    vars: RefCell<HashMap<String, (Ty, bool)>>,
    /// where each local name was defined (line, col), for the language server
    defs: RefCell<HashMap<String, (usize, usize)>>,
    parent: Option<Rc<Scope>>,
}

impl Scope {
    fn new(parent: Option<&Rc<Scope>>) -> Rc<Scope> {
        Rc::new(Scope { vars: RefCell::new(HashMap::new()), defs: RefCell::new(HashMap::new()), parent: parent.cloned() })
    }
    fn lookup(&self, name: &str) -> Option<(Ty, bool)> {
        if let Some(v) = self.vars.borrow().get(name) {
            return Some(v.clone());
        }
        self.parent.as_ref().and_then(|p| p.lookup(name))
    }
    fn names(&self) -> Vec<String> {
        let mut out: HashSet<String> = self.vars.borrow().keys().cloned().collect();
        if let Some(p) = &self.parent {
            out.extend(p.names());
        }
        out.into_iter().collect()
    }
    fn has_local(&self, name: &str) -> bool {
        self.vars.borrow().contains_key(name)
    }
    fn set(&self, name: &str, t: Ty, mutable: bool) {
        self.vars.borrow_mut().insert(name.to_string(), (t, mutable));
        self.defs.borrow_mut().remove(name);
    }
    fn set_at(&self, name: &str, t: Ty, mutable: bool, line: usize, col: usize) {
        self.set(name, t, mutable);
        self.defs.borrow_mut().insert(name.to_string(), (line, col));
    }
    /// Where the innermost `name` was defined, if it's a local name.
    fn def_of(&self, name: &str) -> Option<Option<(usize, usize)>> {
        if self.vars.borrow().contains_key(name) {
            return Some(self.defs.borrow().get(name).copied());
        }
        self.parent.as_ref().and_then(|p| p.def_of(name))
    }
}

/// What the language server shows for a name in the code: its type, and where it's defined.
#[derive(Clone, Debug)]
pub struct Fact {
    pub line: usize,
    pub col: usize,
    /// length of the name, in characters
    pub len: usize,
    pub name: String,
    pub ty: String,
    /// (module, line, col) of the definition, when known
    pub def: Option<(usize, usize, usize)>,
    /// a name after a dot (a field, or a function called with one), not a name in scope
    pub member: bool,
}

struct RawFact {
    line: usize,
    col: usize,
    name: String,
    ty: Ty,
    def: Option<(usize, usize, usize)>,
    member: bool,
}

enum Arg<'a> {
    E(&'a Expr, Rc<Scope>),
    T(Ty, usize, usize),
}

fn is_lambda_arg(a: &Arg) -> bool {
    matches!(a, Arg::E(e, _) if matches!(e.k, E::Lambda(..)))
}

/// Type-check a module. Also returns the inferred type of every `let` / `var` name, as text
/// keyed by the statement's position, for the native code generator (`var m = {}`).
/// What each `x.name` (and `x with name: ...`) means, by position: a field of a type (its module
/// and name), or None for a function called with a dot.
pub type Dots = HashMap<(usize, usize), Option<(usize, String)>>;

pub fn typecheck(p: &Program, mid: usize) -> (Vec<JabrError>, Vec<((usize, usize), String)>, Vec<Fact>, Dots, TypeArgs) {
    Checker::new(p, mid).run()
}

type Snapshot = (Vec<Option<Ty>>, usize, usize);

struct Checker<'p> {
    p: &'p Program,
    mid: usize,
    subst: Vec<Option<Ty>>,
    numeric: Vec<bool>,
    errors: Vec<JabrError>,
    ret: Option<Ty>,
    /// 2 in a loop, 1 in a lambda in a loop, else 0
    in_loop: u8,
    /// the function of the call being checked (only compared by address)
    callee: *const Expr,
    fn_name: Option<String>,
    /// "return value of fn f" while checking a fn without a result type
    no_ret: Option<String>,
    fn_cache: HashMap<*const FnDef, Rc<FnTy>>,
    sig_cache: HashMap<String, Vec<(String, TypeExpr)>>,
    mod_scope: Option<Rc<Scope>>,
    let_types: Vec<((usize, usize), Ty)>,
    facts: Option<Vec<RawFact>>,
    dots: Dots,
    dot_calls: HashSet<(usize, usize)>,
    /// Positions and types of map keys, checked at the end when every type is known.
    keys: Vec<(usize, usize, Ty)>,
    /// The type letters of the current function.
    letters: Vec<char>,
    /// Positions and types of each use of a generic function, in the order found.
    uses: Vec<((usize, usize), Vec<Ty>)>,
}

impl<'p> Checker<'p> {
    fn new(p: &'p Program, mid: usize) -> Self {
        Checker {
            p,
            mid,
            subst: vec![],
            numeric: vec![],
            errors: vec![],
            ret: None,
            in_loop: 0,
            callee: std::ptr::null(),
            fn_name: None,
            no_ret: None,
            fn_cache: HashMap::new(),
            sig_cache: HashMap::new(),
            mod_scope: None,
            let_types: vec![],
            facts: if p.collect_facts { Some(vec![]) } else { None },
            dots: HashMap::new(),
            dot_calls: HashSet::new(),
            keys: vec![],
            letters: vec![],
            uses: vec![],
        }
    }

    // ---------- errors ----------

    fn err(&mut self, line: usize, col: usize, msg: impl Into<String>, code: &str, fix: Option<String>) -> Ty {
        self.errors.push(JabrError::new(msg, line, col, code).with_fix(fix));
        Ty::Any
    }

    fn mismatch(&mut self, line: usize, col: usize, ctx: &str, expected: &Ty, actual: &Ty, code: &str) -> Ty {
        let fix = if matches!(self.prune(expected), Ty::Param(_)) {
            let c = self.fmt(expected);
            Some(format!("`{}` is whatever type the caller uses, so only a value that has type `{}` fits here", c, c))
        } else if matches!(self.prune(actual), Ty::Opt(_)) && !matches!(self.prune(expected), Ty::Opt(_)) {
            Some(OPT_FIX.to_string())
        } else if self.no_ret.as_deref() == Some(ctx) {
            Some(format!("say what it returns: `-> {}` after the parameters", self.fmt(actual)))
        } else {
            None
        };
        let msg = format!("{}: expected {}, got {}", ctx, self.fmt(expected), self.fmt(actual));
        self.err(line, col, msg, code, fix)
    }

    // ---------- substitution ----------

    fn fresh(&mut self, numeric: bool) -> Ty {
        self.subst.push(None);
        self.numeric.push(numeric);
        Ty::Var(self.subst.len() - 1)
    }

    fn prune(&self, t: &Ty) -> Ty {
        let mut t = t.clone();
        while let Ty::Var(id) = t {
            match &self.subst[id] {
                Some(next) => t = next.clone(),
                None => break,
            }
        }
        t
    }

    fn snapshot(&self) -> Snapshot {
        (self.subst.clone(), self.errors.len(), self.keys.len())
    }

    fn restore(&mut self, snap: &Snapshot) {
        // variables made since the snapshot keep their numbers (unbound again), so a later
        // fresh variable never reuses the number of one that something may still refer to
        let n = self.subst.len();
        self.subst = snap.0.clone();
        self.subst.resize(n, None);
        self.errors.truncate(snap.1);
        self.keys.truncate(snap.2);
    }

    fn check_keys(&mut self) {
        for (line, col, t) in std::mem::take(&mut self.keys) {
            if self.holds_container(&t) {
                let msg = format!("a map key can't be or hold a list or a map, got {}", self.fmt(&t));
                self.err(line, col, msg, "E0412", Some("use int, float, str, bool, a tuple of those or a record as the key".into()));
            }
        }
    }

    fn holds_container(&self, t: &Ty) -> bool {
        match self.prune(t) {
            Ty::List(_) | Ty::Map(..) => true,
            Ty::Tuple(items) => items.iter().any(|x| self.holds_container(x)),
            Ty::Opt(x) => self.holds_container(&x),
            _ => false,
        }
    }

    fn fmt(&self, t: &Ty) -> String {
        let t = self.prune(t);
        if let Some(n) = prim_name(&t) {
            return n.into();
        }
        match &t {
            Ty::Any => "any".into(),
            Ty::Var(id) => if self.numeric[*id] { "number" } else { "?" }.into(),
            Ty::Param(c) => c.to_string(),
            Ty::List(e) => format!("[{}]", self.fmt(e)),
            Ty::Map(k, v) => format!("{{{}: {}}}", self.fmt(k), self.fmt(v)),
            Ty::Tuple(items) => format!("({})", items.iter().map(|x| self.fmt(x)).collect::<Vec<_>>().join(", ")),
            Ty::Opt(i) => format!("{}?", self.fmt(i)),
            Ty::Res(o, e) => format!("{} ! {}", self.fmt(o), self.fmt(e)),
            Ty::Fn(f) => format!(
                "({}) -> {}",
                f.params.iter().map(|x| self.fmt(x)).collect::<Vec<_>>().join(", "),
                self.fmt(&f.ret)
            ),
            Ty::Named(ti) => ti.name.clone(),
            Ty::Builtin(n) => format!("fn {}", n),
            Ty::Ctor(c) => format!("fn {}", c.name),
            Ty::Mod(_) => "module".into(),
            _ => "?".into(),
        }
    }

    fn occurs(&self, v: usize, t: &Ty) -> bool {
        let t = self.prune(t);
        match &t {
            Ty::Var(id) => *id == v,
            Ty::List(e) => self.occurs(v, e),
            Ty::Map(k, x) => self.occurs(v, k) || self.occurs(v, x),
            Ty::Tuple(items) => items.iter().any(|x| self.occurs(v, x)),
            Ty::Opt(i) => self.occurs(v, i),
            Ty::Res(o, e) => self.occurs(v, o) || self.occurs(v, e),
            Ty::Fn(f) => f.params.iter().any(|x| self.occurs(v, x)) || self.occurs(v, &f.ret),
            _ => false,
        }
    }

    fn bind(&mut self, v: usize, t: Ty) -> bool {
        if let Ty::Var(w) = t {
            if self.numeric[v] {
                self.numeric[w] = true;
            }
            self.subst[v] = Some(t);
            return true;
        }
        if self.occurs(v, &t) {
            return false;
        }
        if self.numeric[v] && !matches!(t, Ty::Int | Ty::Float | Ty::Any | Ty::Param('n')) {
            return false;
        }
        self.subst[v] = Some(t);
        true
    }

    fn unify(&mut self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.prune(a), self.prune(b));
        if let (Ty::Var(x), Ty::Var(y)) = (&a, &b) {
            if x == y {
                return true;
            }
        }
        if let (Some(x), Some(y)) = (prim_name(&a), prim_name(&b)) {
            if x == y {
                return true;
            }
        }
        if is_any(&a) || is_any(&b) {
            return true;
        }
        if let Ty::Var(v) = a {
            return self.bind(v, b);
        }
        if let Ty::Var(v) = b {
            return self.bind(v, a);
        }
        let conv = |t: &Ty| matches!(t, Ty::Builtin(_) | Ty::Ctor(_));
        if conv(&a) || conv(&b) {
            let fa = self.as_fn(&a, Some(&b));
            let fb = self.as_fn(&b, Some(&a));
            return match (fa, fb) {
                (Some(fa), Some(fb)) => self.unify(&Ty::Fn(fa), &Ty::Fn(fb)),
                _ => false,
            };
        }
        match (&a, &b) {
            (x, y) if prim_name(x).is_some() && prim_name(y).is_some() => {
                let mut s = [prim_name(x).unwrap(), prim_name(y).unwrap()];
                s.sort();
                s == ["float", "int"]
            }
            (Ty::List(x), Ty::List(y)) => self.unify(x, y),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) => self.unify(k1, k2) && self.unify(v1, v2),
            (Ty::Tuple(x), Ty::Tuple(y)) => x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| self.unify(p, q)),
            (Ty::Opt(x), Ty::Opt(y)) => self.unify(x, y),
            (Ty::Res(o1, e1), Ty::Res(o2, e2)) => self.unify(o1, o2) && self.unify(e1, e2),
            (Ty::Fn(f), Ty::Fn(g)) => {
                f.params.len() == g.params.len()
                    && f.params.iter().zip(g.params.iter()).all(|(p, q)| self.unify(p, q))
                    && self.unify(&f.ret, &g.ret)
            }
            (Ty::Named(x), Ty::Named(y)) => Rc::ptr_eq(x, y),
            (Ty::Param(x), Ty::Param(y)) => x == y,
            (Ty::Mod(x), Ty::Mod(y)) => x == y,
            _ => false,
        }
    }

    fn accepts(&mut self, expected: &Ty, actual: &Ty, wrap: bool) -> bool {
        let (e, a) = (self.prune(expected), self.prune(actual));
        if is_any(&e) || is_any(&a) {
            return true;
        }
        if let (Some(x), Some(y)) = (prim_name(&e), prim_name(&a)) {
            return x == y || (x == "float" && y == "int");
        }
        if (is_num_letter(&e) && matches!(a, Ty::Int)) || (matches!(e, Ty::Float) && is_num_letter(&a)) {
            return true;
        }
        if let Ty::Opt(inner) = &e {
            if !matches!(a, Ty::Opt(_) | Ty::Var(_)) {
                return matches!(a, Ty::NoneT) || self.accepts(inner, &a, false);
            }
        }
        if wrap {
            if let Ty::Res(ok, er) = &e {
                if !matches!(a, Ty::Res(..) | Ty::Var(_)) {
                    let snap = self.snapshot();
                    if self.accepts(ok, &a, false) {
                        return true;
                    }
                    self.restore(&snap);
                    return self.accepts(er, &a, false);
                }
            }
        }
        self.unify(&e, &a)
    }

    // ---------- written types ----------

    fn module_type(&self, name: &str, module: Option<usize>) -> Option<Rc<TypeInfo>> {
        module
            .and_then(|m| self.p.modules[m].types.get(name).cloned())
            .or_else(|| self.p.prelude_types.get(name).cloned())
    }

    fn to_type(&mut self, te: &TypeExpr, module: Option<usize>, tv: &mut Option<HashMap<String, Ty>>) -> Ty {
        match &te.k {
            T::Name(n) => {
                if tv.is_some() && n.chars().count() == 1 && n.chars().all(|c| c.is_lowercase()) {
                    if let Some(t) = tv.as_ref().unwrap().get(n) {
                        return t.clone();
                    }
                    let v = self.fresh(n == "n");
                    tv.as_mut().unwrap().insert(n.clone(), v.clone());
                    return v;
                }
                if let Some(t) = prim(n) {
                    return t;
                }
                if n == "any" {
                    return Ty::Any;
                }
                if let Some(c) = type_letter(n) {
                    // (one it doesn't have is reported separately)
                    return if self.letters.contains(&c) { Ty::Param(c) } else { Ty::Any };
                }
                match self.module_type(n, module) {
                    None => Ty::Any,
                    Some(ti) => match &ti.kind {
                        TiKind::Alias(base, _) => {
                            let base = base.clone();
                            self.to_type(&base, Some(ti.module), tv)
                        }
                        _ => Ty::Named(ti),
                    },
                }
            }
            T::List(e) => Ty::List(Box::new(self.to_type(e, module, tv))),
            T::Map(k, v) => {
                let (line, col) = (k.line, k.col);
                let k = self.to_type(k, module, tv);
                if module == Some(self.mid) {
                    self.keys.push((line, col, k.clone()));
                }
                Ty::Map(Box::new(k), Box::new(self.to_type(v, module, tv)))
            }
            T::Opt(i) => Ty::Opt(Box::new(self.to_type(i, module, tv))),
            T::Res(o, e) => {
                let o = self.to_type(o, module, tv);
                Ty::Res(Box::new(o), Box::new(self.to_type(e, module, tv)))
            }
            T::Tuple(items) => Ty::Tuple(items.iter().map(|x| self.to_type(x, module, tv)).collect()),
            T::Fn(params, ret) => {
                let ps = params.iter().map(|x| self.to_type(x, module, tv)).collect();
                let r = self.to_type(ret, module, tv);
                Ty::Fn(Rc::new(FnTy { params: ps, ret: r, names: None, label: "this function".into(), letters: vec![], required: None }))
            }
        }
    }

    fn ty(&mut self, te: &TypeExpr, module: Option<usize>) -> Ty {
        self.to_type(te, module, &mut None)
    }

    fn fn_type(&mut self, d: &Rc<FnDef>, module: usize) -> Rc<FnTy> {
        let key = Rc::as_ptr(d);
        if let Some(f) = self.fn_cache.get(&key) {
            return f.clone();
        }
        let saved = std::mem::replace(&mut self.letters, d.letters());
        let params = d.params.iter().map(|p| self.ty(&p.ty, Some(module))).collect();
        let ret = match &d.ret {
            Some(r) => self.ty(r, Some(module)),
            None => Ty::NoneT, // a fn that doesn't say what it returns gives none
        };
        let f = Rc::new(FnTy {
            params,
            ret,
            names: Some(d.params.iter().map(|p| p.name.clone()).collect()),
            label: format!("fn {}", d.name),
            letters: std::mem::replace(&mut self.letters, saved),
            required: Some(d.required()),
        });
        self.fn_cache.insert(key, f.clone());
        f
    }

    /// The type of a function where it's used: a generic one's letters can be anything here.
    fn use_fn(&mut self, t: &Ty, line: usize, col: usize) -> Ty {
        fn go(c: &mut Checker, t: &Ty, new: &HashMap<char, Ty>, at: (usize, usize)) -> Ty {
            match t {
                Ty::Param(x) => new[x].clone(),
                Ty::List(x) => Ty::List(Box::new(go(c, x, new, at))),
                Ty::Map(k, v) => {
                    let key = go(c, k, new, at);
                    if !c.holds_container(k) {
                        c.keys.push((at.0, at.1, key.clone())); // (else the signature has the error)
                    }
                    Ty::Map(Box::new(key), Box::new(go(c, v, new, at)))
                }
                Ty::Tuple(ts) => Ty::Tuple(ts.iter().map(|x| go(c, x, new, at)).collect()),
                Ty::Opt(x) => Ty::Opt(Box::new(go(c, x, new, at))),
                Ty::Res(a, b) => {
                    let a = go(c, a, new, at);
                    Ty::Res(Box::new(a), Box::new(go(c, b, new, at)))
                }
                Ty::Fn(f) => Ty::Fn(Rc::new(FnTy {
                    params: f.params.iter().map(|x| go(c, x, new, at)).collect(),
                    ret: go(c, &f.ret, new, at),
                    names: f.names.clone(),
                    label: f.label.clone(),
                    letters: vec![],
                    required: f.required,
                })),
                _ => t.clone(),
            }
        }
        let letters = match t {
            Ty::Fn(f) if !f.letters.is_empty() => f.letters.clone(),
            _ => return t.clone(),
        };
        let vars: Vec<Ty> = letters.iter().map(|c| self.fresh(*c == 'n')).collect();
        self.uses.push(((line, col), vars.clone()));
        go(self, t, &letters.into_iter().zip(vars).collect(), (line, col))
    }

    /// An inferred type as a written one. A record or sum type gets a name that works in every
    /// module (see Program::find_type).
    fn written(&mut self, t: &Ty) -> TypeExpr {
        let k = match self.prune(t) {
            Ty::Var(_) => T::Name("int".into()), // nothing says what it is, so it makes no difference
            Ty::Param(c) => T::Name(c.to_string()),
            Ty::List(x) => T::List(Box::new(self.written(&x))),
            Ty::Map(k, v) => T::Map(Box::new(self.written(&k)), Box::new(self.written(&v))),
            Ty::Tuple(ts) => T::Tuple(ts.iter().map(|x| self.written(x)).collect()),
            Ty::Opt(x) => T::Opt(Box::new(self.written(&x))),
            Ty::Res(a, b) => T::Res(Box::new(self.written(&a)), Box::new(self.written(&b))),
            Ty::Named(ti) => T::Name(format!("@{}.{}", ti.module, ti.name)),
            t @ (Ty::Fn(_) | Ty::Builtin(_) | Ty::Ctor(_)) => match self.as_fn(&t, None) {
                Some(f) => T::Fn(f.params.iter().map(|x| self.written(x)).collect(), Box::new(self.written(&f.ret))),
                None => T::Name("any".into()),
            },
            t => T::Name(prim_name(&t).unwrap_or("any").into()),
        };
        TypeExpr { k, line: 0, col: 0 }
    }

    fn ctor_fn(&mut self, c: &Rc<CtorInfo>) -> Rc<FnTy> {
        let params = c.fields.iter().map(|(_, t)| self.ty(t, Some(c.ti.module))).collect();
        Rc::new(FnTy {
            params,
            ret: Ty::Named(c.ti.clone()),
            names: Some(c.fields.iter().map(|(n, _)| n.clone()).collect()),
            label: c.name.clone(),
            letters: vec![],
            required: None,
        })
    }

    fn sigs_for(&mut self, name: &str) -> Vec<(String, TypeExpr)> {
        if !self.sig_cache.contains_key(name) {
            let strs = SIGS.iter().find(|(n, _)| *n == name).map(|(_, s)| *s).unwrap_or(&[]);
            let parsed = strs.iter().map(|s| (s.to_string(), parse_type_text(s).expect("builtin signature parses"))).collect();
            self.sig_cache.insert(name.to_string(), parsed);
        }
        self.sig_cache[name].clone()
    }

    fn sig_fn(&mut self, sig: &TypeExpr) -> Rc<FnTy> {
        match self.to_type(sig, None, &mut Some(HashMap::new())) {
            Ty::Fn(f) => f,
            _ => unreachable!("signatures are function types"),
        }
    }

    fn as_fn(&mut self, t: &Ty, other: Option<&Ty>) -> Option<Rc<FnTy>> {
        let t = self.prune(t);
        match &t {
            Ty::Fn(f) => Some(f.clone()),
            Ty::Ctor(c) => Some(self.ctor_fn(c)),
            Ty::Builtin(name) => {
                let sigs = self.sigs_for(name);
                if sigs.is_empty() {
                    return None;
                }
                if let Some(other) = other {
                    if let Ty::Fn(of) = self.prune(other) {
                        // an overloaded builtin passed as a function (`map unwrap`): the first
                        // form whose parameters fit, else the first with the right number
                        let same: Vec<TypeExpr> = sigs
                            .iter()
                            .filter(|(_, s)| matches!(&s.k, T::Fn(ps, _) if ps.len() == of.params.len()))
                            .map(|(_, s)| s.clone())
                            .collect();
                        for s in &same {
                            let snap = self.snapshot();
                            let f = self.sig_fn(s);
                            let fits = f.params.iter().zip(of.params.iter()).all(|(p, q)| self.unify(p, q));
                            self.restore(&snap);
                            if fits {
                                return Some(self.sig_fn(s));
                            }
                        }
                        if let Some(s) = same.first() {
                            return Some(self.sig_fn(s));
                        }
                    }
                }
                Some(self.sig_fn(&sigs[0].1))
            }
            _ => None,
        }
    }

    fn type_of_val(&mut self, v: &Val) -> Ty {
        match v {
            Val::UserFn(d, m) => Ty::Fn(self.fn_type(d, *m)),
            Val::Builtin(n) => Ty::Builtin(n.clone()),
            Val::Ctor(c) => Ty::Ctor(c.clone()),
            Val::Variant(ti) => Ty::Named(ti.clone()),
            Val::Module(m) => Ty::Mod(*m),
        }
    }

    fn sig_arity(s: &TypeExpr) -> usize {
        if let T::Fn(ps, _) = &s.k {
            ps.len()
        } else {
            0
        }
    }

    fn min_arity(&mut self, t: &Ty) -> i64 {
        match self.prune(t) {
            Ty::Fn(f) if f.params.is_empty() => 0,
            Ty::Fn(f) => f.required.unwrap_or(f.params.len()).max(1) as i64,
            Ty::Ctor(c) => c.fields.len() as i64,
            Ty::Builtin(n) => {
                if n == "print" {
                    return 0;
                }
                let sigs = self.sigs_for(&n);
                sigs.iter().map(|(_, s)| Self::sig_arity(s) as i64).min().unwrap_or(1)
            }
            _ => -1,
        }
    }

    fn is_callable(&self, t: &Ty) -> bool {
        matches!(self.prune(t), Ty::Fn(_) | Ty::Ctor(_) | Ty::Builtin(_) | Ty::Var(_) | Ty::Any)
    }

    // ---------- entry point ----------

    fn run(mut self) -> (Vec<JabrError>, Vec<((usize, usize), String)>, Vec<Fact>, Dots, TypeArgs) {
        let builtin_scope = Scope::new(None);
        let globals: Vec<(String, Val)> = self.p.globals.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (name, v) in globals {
            let t = self.type_of_val(&v);
            builtin_scope.set(&name, t, false);
        }
        let module = &self.p.modules[self.mid];
        let mod_scope = Scope::new(Some(&builtin_scope));
        let env: Vec<(String, Val)> = module.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (name, v) in env {
            let t = self.type_of_val(&v);
            mod_scope.set(&name, t, false);
        }
        self.mod_scope = Some(mod_scope.clone());
        let items = module.items.clone();
        let stmts = module.stmts.clone();
        let tests = module.tests.clone();

        for item in &items {
            if let Item::Type(d) = item {
                // (for the map types in it)
                let inside: Vec<&TypeExpr> = match &d.kind {
                    TypeDefKind::Record(fields) => fields.iter().map(|(_, t)| t).collect(),
                    TypeDefKind::Sum(vs) => vs.iter().flat_map(|(_, fields)| fields.iter().map(|(_, t)| t)).collect(),
                    TypeDefKind::Alias(base, _) => vec![base],
                };
                for t in inside {
                    self.ty(t, Some(self.mid));
                }
                if let TypeDefKind::Alias(base, Some((refine, _))) = &d.kind {
                    let sc = Scope::new(Some(&mod_scope));
                    let bt = self.ty(base, Some(self.mid));
                    sc.set("it", bt, false);
                    self.check_bool(refine, &sc, &format!("the `where` rule of type {}", d.name), "E0304");
                }
            }
        }
        for s in &stmts {
            self.infer(s, &mod_scope);
        }
        for item in &items {
            if let Item::Fn(d) = item {
                self.check_fn(d);
            }
        }
        for t in &tests {
            self.ret = None;
            self.fn_name = None;
            let sc = Scope::new(Some(&mod_scope));
            self.check(&t.body, &Ty::Bool, &sc, &format!("the last line of test \"{}\"", t.name), false);
        }

        self.check_keys();

        let mut targs = TypeArgs::new();
        for (at, types) in std::mem::take(&mut self.uses) {
            let types = types.iter().map(|t| self.written(t)).collect();
            targs.insert(at, types); // (one checked twice: the last time counts)
        }

        // fully known types only (no `?` left from inference)
        let mut types = vec![];
        for (pos, t) in &self.let_types {
            let text = self.fmt(t);
            // function types too (`let f = x -> x * 2`), but not names of builtins or constructors
            if !text.contains('?') && !text.contains("number") && !text.contains("any") && !text.starts_with("fn ") {
                types.push((*pos, text));
            }
        }
        let facts = self
            .facts
            .take()
            .unwrap_or_default()
            .into_iter()
            .map(|f| Fact { line: f.line, col: f.col, len: f.name.chars().count(), ty: self.fmt(&f.ty), name: f.name, def: f.def, member: f.member })
            .collect::<Vec<Fact>>();
        let mut seen = HashSet::new();
        let mut out = vec![];
        for e in self.errors {
            let key = (e.line, e.col, e.code.clone(), e.msg.clone());
            if seen.insert(key) {
                out.push(e);
            }
        }
        (out, types, facts, self.dots, targs)
    }

    fn check_fn(&mut self, d: &Rc<FnDef>) {
        let ft = self.fn_type(d, self.mid);
        self.letters = ft.letters.clone();
        let sc = Scope::new(self.mod_scope.as_ref());
        for (p, pt) in d.params.iter().zip(ft.params.iter()) {
            if let Some((e, _)) = &p.default {
                self.check(e, pt, &sc, &format!("default value of '{}'", p.name), false); // (it can use the parameters before it)
            }
            sc.set_at(&p.name, pt.clone(), false, p.line, p.col);
        }
        self.ret = Some(ft.ret.clone());
        self.fn_name = Some(d.name.clone());
        for (e, _) in &d.requires {
            self.check_bool(e, &sc, "requires", "E0304");
        }
        if !d.ensures.is_empty() {
            let rsc = Scope::new(Some(&sc));
            let r = self.prune(&ft.ret);
            let rt = if let Ty::Res(ok, _) = r { *ok } else { r };
            rsc.set("result", rt, false);
            for (e, _) in &d.ensures {
                self.check_bool(e, &rsc, "ensures", "E0304");
            }
        }
        let ctx = format!("return value of fn {}", d.name);
        self.no_ret = d.ret.is_none().then(|| ctx.clone());
        self.check(&d.body, &ft.ret, &sc, &ctx, true);
        self.no_ret = None;
        self.ret = None;
        self.fn_name = None;
        self.letters = vec![];
    }

    fn loop_body(&mut self, body: &Expr, sc: &Rc<Scope>) {
        let saved = std::mem::replace(&mut self.in_loop, 2);
        self.infer(body, sc);
        self.in_loop = saved;
    }

    fn check_bool(&mut self, e: &Expr, sc: &Rc<Scope>, ctx: &str, code: &str) {
        let t = self.infer(e, sc);
        if !self.accepts(&Ty::Bool, &t, false) {
            let fix = if code == "E0407" { Some("compare explicitly, e.g. `len(xs) > 0`".to_string()) } else { None };
            let msg = format!("{} must be a bool, got {}", ctx, self.fmt(&t));
            self.err(e.line, e.col, msg, code, fix);
        }
    }

    fn define(&mut self, sc: &Rc<Scope>, name: &str, t: Ty, mutable: bool, line: usize, col: usize) {
        if sc.has_local(name) {
            self.err(
                line,
                col,
                format!("'{}' is already defined in this block", name),
                "E0603",
                Some(format!("pick a new name, or declare it once with `var` and assign with `{} = ...`", name)),
            );
        }
        if let Some(facts) = &mut self.facts {
            facts.push(RawFact { line, col, name: name.to_string(), ty: t.clone(), def: Some((self.mid, line, col)), member: false });
        }
        sc.set_at(name, t, mutable, line, col);
    }

    /// Note what a name used at (line, col) is, for the language server.
    fn note(&mut self, sc: &Rc<Scope>, name: &str, t: &Ty, line: usize, col: usize) {
        if self.facts.is_none() {
            return;
        }
        let def = match sc.def_of(name) {
            Some(Some((l, c))) => Some((self.mid, l, c)),
            _ => self.item_def(name),
        };
        let fact = RawFact { line, col, name: name.to_string(), ty: t.clone(), def, member: false };
        self.facts.as_mut().unwrap().push(fact);
    }

    /// The type of the name after a dot. (refs.rs finds where it's defined.)
    fn note_member(&mut self, obj: &Expr, name: &str, t: &Ty, line: usize, col: usize) {
        // (after `|`, `mod.f` has the position of its dot)
        let at_dot = matches!(&obj.k, E::Name(o) if obj.line == line && obj.col + o.chars().count() == col);
        let col = col + at_dot as usize;
        if let Some(facts) = &mut self.facts {
            facts.push(RawFact { line, col, name: name.to_string(), ty: t.clone(), def: None, member: true });
        }
    }

    /// Where a module-level name (a function, type or constructor) is defined.
    fn item_def(&self, name: &str) -> Option<(usize, usize, usize)> {
        let v = self.p.modules[self.mid].env.get(name).or_else(|| self.p.globals.get(name))?;
        let type_line = |m: usize, tname: &str| -> Option<(usize, usize, usize)> {
            self.p.modules[m].items.iter().find_map(|it| match it {
                Item::Type(t) if t.name == tname => Some((m, t.line, t.col)),
                _ => None,
            })
        };
        match v {
            Val::UserFn(d, m) => Some((*m, d.line, d.col)),
            Val::Ctor(c) => type_line(c.ti.module, &c.ti.name),
            Val::Variant(ti) => type_line(ti.module, &ti.name),
            Val::Module(m) => Some((*m, 1, 1)),
            Val::Builtin(_) => None,
        }
    }

    // ---------- checking against an expected type ----------

    fn check(&mut self, e: &Expr, expected: &Ty, sc: &Rc<Scope>, ctx: &str, ret: bool) {
        match &e.k {
            E::If(cond, then, else_) => {
                self.check_bool(cond, sc, "an if condition", "E0407");
                self.check(then, expected, sc, ctx, ret);
                if let Some(el) = else_ {
                    self.check(el, expected, sc, ctx, ret);
                } else if !self.accepts(expected, &Ty::NoneT, false) {
                    let msg = format!(
                        "{}: this `if` has no `else`, so it can give none; expected {}",
                        ctx,
                        self.fmt(expected)
                    );
                    self.err(e.line, e.col, msg, "E0401", Some("add an `else` branch".into()));
                }
                return;
            }
            E::Match(subject, arms) => {
                let st = self.infer(subject, sc);
                for (idx, (pat, body)) in arms.iter().enumerate() {
                    let asc = Scope::new(Some(sc));
                    let at = self.arm_type(&st, arms, idx);
                    self.bind_pattern(pat, &at, &asc, false);
                    self.check(body, expected, &asc, ctx, ret);
                }
                self.check_exhaustive(e, arms, &st);
                return;
            }
            E::Block(stmts) => {
                let bsc = Scope::new(Some(sc));
                if stmts.is_empty() {
                    return;
                }
                for s in &stmts[..stmts.len() - 1] {
                    self.infer(s, &bsc);
                }
                let last = &stmts[stmts.len() - 1];
                if last.is_statement() {
                    self.infer(last, &bsc);
                    if !self.accepts(expected, &Ty::NoneT, false) {
                        let msg = format!(
                            "{}: the block ends with a statement, so it gives none; expected {}",
                            ctx,
                            self.fmt(expected)
                        );
                        self.err(last.line, last.col, msg, "E0401", None);
                    }
                } else if matches!(last.k, E::Return(_) | E::Break | E::Continue) {
                    self.infer(last, &bsc);
                } else {
                    self.check(last, expected, &bsc, ctx, ret);
                }
                return;
            }
            E::Lambda(params, body) => {
                let mut exp = self.prune(expected);
                if let Ty::Fn(f) = &exp {
                    if f.params.len() == 1 && params.len() > 1 {
                        // a lambda with n parameters where a one-argument function is expected
                        // takes an n-item tuple apart: `items(m) | map ((k, v) -> ...)`
                        let parts: Vec<Ty> = params.iter().map(|_| self.fresh(false)).collect();
                        if self.unify(&f.params[0], &Ty::Tuple(parts.clone())) {
                            exp = Ty::Fn(Rc::new(FnTy { params: parts, ret: f.ret.clone(), names: None, label: "this function".into(), letters: vec![], required: None }));
                        }
                    }
                }
                if let Ty::Fn(f) = exp {
                    if f.params.len() == params.len() {
                        let lsc = Scope::new(Some(sc));
                        for (name, pt) in params.iter().zip(f.params.iter()) {
                            lsc.set(name, pt.clone(), false);
                        }
                        let saved = (self.ret.take(), self.in_loop);
                        self.in_loop = self.in_loop.min(1);
                        self.ret = Some(f.ret.clone());
                        self.check(body, &f.ret, &lsc, "the lambda's result", true);
                        (self.ret, self.in_loop) = saved;
                        return;
                    }
                }
            }
            E::List(items) => {
                if let Ty::List(elem) = self.prune(expected) {
                    for item in items {
                        self.check(item, &elem, sc, &format!("{} (list item)", ctx), false);
                    }
                    return;
                }
            }
            E::Tuple(items) => {
                if let Ty::Tuple(ts) = self.prune(expected) {
                    if ts.len() == items.len() {
                        for (item, t) in items.iter().zip(ts.iter()) {
                            self.check(item, t, sc, ctx, false);
                        }
                        return;
                    }
                }
            }
            _ => {}
        }
        let t = self.infer(e, sc);
        if !self.accepts(expected, &t, ret) {
            self.mismatch(e.line, e.col, ctx, expected, &t, "E0401");
        }
    }

    // ---------- inference ----------

    fn infer(&mut self, e: &Expr, sc: &Rc<Scope>) -> Ty {
        match &e.k {
            E::Lit(l) => lit_type(l),
            E::Str(parts) => {
                for p in parts {
                    if let StrPart::Code(x) = p {
                        self.infer(x, sc);
                    }
                }
                Ty::Str
            }
            E::Name(n) => match sc.lookup(n) {
                Some((t, _)) => {
                    self.note(sc, n, &t, e.line, e.col);
                    let t = self.use_fn(&t, e.line, e.col);
                    self.as_value(t, e)
                }
                None => {
                    let fix = suggest(n, &sc.names());
                    self.err(e.line, e.col, format!("unknown name '{}'", n), "E0601", fix)
                }
            },
            E::List(items) => self.i_list(items, sc),
            E::Map(pairs) => self.i_map(pairs, sc),
            E::Tuple(items) => Ty::Tuple(items.iter().map(|x| self.infer(x, sc)).collect()),
            E::Lambda(params, body) => {
                let lsc = Scope::new(Some(sc));
                let mut ps = vec![];
                for name in params {
                    let v = self.fresh(false);
                    lsc.set_at(name, v.clone(), false, e.line, e.col);
                    ps.push(v);
                }
                let saved = (self.ret.take(), self.in_loop);
                self.in_loop = self.in_loop.min(1);
                self.ret = Some(self.fresh(false));
                let b = self.infer(body, &lsc);
                (self.ret, self.in_loop) = saved;
                Ty::Fn(Rc::new(FnTy { params: ps, ret: b, names: None, label: "this function".into(), letters: vec![], required: None }))
            }
            E::Call(f, args, kwargs) => self.i_call(e, f, args, kwargs, sc),
            E::Pipe(left, f, args) => {
                let lt = self.infer(left, sc);
                let ft = self.i_callee(f, sc);
                let name = if let E::Name(n) = &f.k { n.clone() } else { "this function".into() };
                let mut items = vec![Arg::T(lt, left.line, left.col)];
                items.extend(args.iter().map(|a| Arg::E(a, sc.clone())));
                self.call(&ft, items, vec![], e, &name)
            }
            E::Attr(obj, name) => self.i_attr(e, obj, name, sc),
            E::Index(obj, idx) => self.i_index(e, obj, idx, sc),
            E::Unary(op, operand) => {
                let t = self.infer(operand, sc);
                if op == "-" {
                    if !self.numeric(&t) {
                        let known = self.prune(&t);
                        let fix = if matches!(known, Ty::Opt(_)) { Some(OPT_FIX.to_string()) } else { letter_fix(&[&known]) };
                        let msg = format!("can't negate {}", self.fmt(&t));
                        return self.err(e.line, e.col, msg, "E0403", fix);
                    }
                    return t;
                }
                if !self.accepts(&Ty::Bool, &t, false) {
                    let msg = format!("`not` needs a bool, got {}", self.fmt(&t));
                    self.err(e.line, e.col, msg, "E0403", None);
                }
                Ty::Bool
            }
            E::Binary(op, l, r) => self.i_binary(e, op, l, r, sc),
            E::With(obj, updates) => self.i_with(e, obj, updates, sc),
            E::If(cond, then, else_) => {
                self.check_bool(cond, sc, "an if condition", "E0407");
                let t = self.infer(then, sc);
                match else_ {
                    None => match self.prune(&t) {
                        t @ (Ty::Opt(_) | Ty::NoneT | Ty::Any) => t,
                        t => Ty::Opt(Box::new(t)),
                    },
                    Some(el) => {
                        let u = self.infer(el, sc);
                        self.join(&[t, u])
                    }
                }
            }
            E::Match(subject, arms) => {
                let st = self.infer(subject, sc);
                let mut results = vec![];
                for (idx, (pat, body)) in arms.iter().enumerate() {
                    let asc = Scope::new(Some(sc));
                    let at = self.arm_type(&st, arms, idx);
                    self.bind_pattern(pat, &at, &asc, false);
                    results.push(self.infer(body, &asc));
                }
                self.check_exhaustive(e, arms, &st);
                if results.is_empty() {
                    Ty::NoneT
                } else {
                    self.join(&results)
                }
            }
            E::Try(inner) => self.i_try(e, inner, sc),
            E::Block(stmts) => {
                let bsc = Scope::new(Some(sc));
                let mut t = Ty::NoneT;
                for s in stmts {
                    t = self.infer(s, &bsc);
                }
                t
            }
            E::Let(pat, mutable, ann, value) => {
                let t = if let Some(ann) = ann {
                    let t = self.ty(ann, Some(self.mid));
                    let name = if let P::Bind(n) = &pat.k { n.clone() } else { "value".into() };
                    self.check(value, &t, sc, &format!("let {}", name), false);
                    t
                } else {
                    self.infer(value, sc)
                };
                if matches!(pat.k, P::Bind(_)) {
                    self.let_types.push(((e.line, e.col), t.clone()));
                }
                self.bind_pattern(pat, &t, sc, *mutable);
                Ty::NoneT
            }
            E::Assign(target, op, value) => self.i_assign(e, target, op, value, sc),
            E::For(pat, iter, body) => {
                let it = self.infer(iter, sc);
                let it = self.prune(&it);
                let elem = match &it {
                    Ty::List(x) => (**x).clone(),
                    Ty::Map(k, v) => Ty::Tuple(vec![(**k).clone(), (**v).clone()]),
                    Ty::Str => Ty::Str,
                    Ty::Any | Ty::Var(_) | Ty::Tuple(_) => Ty::Any,
                    _ => {
                        let msg = format!("can't loop over {}", self.fmt(&it));
                        self.err(iter.line, iter.col, msg, "E0406", Some("loop over a list, map, string, or range(n)".into()));
                        Ty::Any
                    }
                };
                let fsc = Scope::new(Some(sc));
                self.bind_pattern(pat, &elem, &fsc, false);
                self.loop_body(body, &fsc);
                Ty::NoneT
            }
            E::While(cond, body) => {
                self.check_bool(cond, sc, "a while condition", "E0407");
                self.loop_body(body, sc);
                Ty::NoneT
            }
            E::Break | E::Continue => {
                if self.in_loop != 2 {
                    let word = if matches!(e.k, E::Break) { "break" } else { "continue" };
                    let fix = (self.in_loop == 1).then(|| LAMBDA_LOOP_FIX.to_string());
                    self.err(e.line, e.col, format!("`{}` used outside a loop", word), "E0714", fix);
                }
                Ty::Any
            }
            E::Return(value) => {
                let Some(r) = self.ret.clone() else {
                    self.err(e.line, e.col, "`return` used outside a function", "E0713", None);
                    if let Some(v) = value {
                        self.infer(v, sc);
                    }
                    return Ty::Any;
                };
                let ctx = match &self.fn_name {
                    Some(n) => format!("return value of fn {}", n),
                    None => "return value".into(),
                };
                match value {
                    None => {
                        if !self.accepts(&r, &Ty::NoneT, true) {
                            let msg = format!("{}: a bare `return` gives none; expected {}", ctx, self.fmt(&r));
                            self.err(e.line, e.col, msg, "E0401", None);
                        }
                    }
                    Some(v) => self.check(v, &r, sc, &ctx, true),
                }
                Ty::Any
            }
        }
    }

    fn i_list(&mut self, items: &[Expr], sc: &Rc<Scope>) -> Ty {
        if items.is_empty() {
            return Ty::List(Box::new(self.fresh(false)));
        }
        let t = self.infer(&items[0], sc);
        for item in &items[1..] {
            let u = self.infer(item, sc);
            if !self.unify(&t, &u) {
                let msg = format!("list items must all have one type: {} and {}", self.fmt(&t), self.fmt(&u));
                self.err(item.line, item.col, msg, "E0401", Some("use a tuple for mixed values, or a sum type".into()));
            }
        }
        Ty::List(Box::new(t))
    }

    fn i_map(&mut self, pairs: &[(Expr, Expr)], sc: &Rc<Scope>) -> Ty {
        if pairs.is_empty() {
            let (k, v) = (self.fresh(false), self.fresh(false));
            return Ty::Map(Box::new(k), Box::new(v));
        }
        let k = self.infer(&pairs[0].0, sc);
        self.keys.push((pairs[0].0.line, pairs[0].0.col, k.clone()));
        let v = self.infer(&pairs[0].1, sc);
        for (ke, ve) in &pairs[1..] {
            let k2 = self.infer(ke, sc);
            let v2 = self.infer(ve, sc);
            if !self.unify(&k, &k2) {
                let msg = format!("map keys must all have one type: {} and {}", self.fmt(&k), self.fmt(&k2));
                self.err(ke.line, ke.col, msg, "E0401", None);
            }
            if !self.unify(&v, &v2) {
                let msg = format!("map values must all have one type: {} and {}", self.fmt(&v), self.fmt(&v2));
                self.err(ve.line, ve.col, msg, "E0401", None);
            }
        }
        Ty::Map(Box::new(k), Box::new(v))
    }

    // ----- calls -----

    fn i_callee(&mut self, f: &Expr, sc: &Rc<Scope>) -> Ty {
        self.callee = f;
        self.infer(f, sc)
    }

    /// The type of a name: a function that isn't called right there takes all its arguments.
    fn as_value(&self, t: Ty, e: &Expr) -> Ty {
        match t {
            Ty::Fn(f) if f.required.is_some_and(|r| r < f.params.len()) && !std::ptr::eq(self.callee, e) => Ty::Fn(Rc::new(FnTy {
                params: f.params.clone(),
                ret: f.ret.clone(),
                names: f.names.clone(),
                label: f.label.clone(),
                letters: f.letters.clone(),
                required: None,
            })),
            t => t,
        }
    }

    fn i_call(&mut self, e: &Expr, f: &Expr, args: &[Expr], kwargs: &[(String, Expr)], sc: &Rc<Scope>) -> Ty {
        let items: Vec<Arg> = args.iter().map(|a| Arg::E(a, sc.clone())).collect();
        let kws: Vec<(String, &Expr, Rc<Scope>)> = kwargs.iter().map(|(k, a)| (k.clone(), a, sc.clone())).collect();
        if let E::Attr(obj, AttrName::Field(name)) = &f.k {
            let ot = self.infer(obj, sc);
            let o = self.prune(&ot);
            if let Ty::Mod(m) = o {
                let ft = self.module_member(m, name, f.line, f.col);
                self.note_member(obj, name, &ft, f.line, f.col);
                let ft = self.use_fn(&ft, f.line, f.col);
                return self.call(&ft, items, kws, e, name);
            }
            if let Ty::Named(ti) = &o {
                if let Some(ft) = self.field_type(ti, name, f.line, f.col, true) {
                    self.note_member(obj, name, &ft, f.line, f.col);
                    self.dots.insert((f.line, f.col), Some((ti.module, ti.name.clone())));
                    return self.call(&ft, items, kws, e, name);
                }
            }
            let entry = sc.lookup(name);
            match entry {
                Some((t, _)) if self.is_callable(&t) => {
                    self.note_member(obj, name, &t, f.line, f.col);
                    self.dots.insert((f.line, f.col), None);
                    let mut all = vec![Arg::T(ot, obj.line, obj.col)];
                    all.extend(items);
                    let t = self.use_fn(&t, f.line, f.col);
                    return self.call(&t, all, kws, e, name);
                }
                _ => {
                    self.attr_missing(&o, name, f.line, f.col, sc);
                    for it in items {
                        self.item_type(it);
                    }
                    return Ty::Any;
                }
            }
        }
        let ft = self.i_callee(f, sc);
        let name = if let E::Name(n) = &f.k { n.clone() } else { "this function".into() };
        self.call(&ft, items, kws, e, &name)
    }

    fn item_type(&mut self, item: Arg) -> Ty {
        match item {
            Arg::T(t, _, _) => t,
            Arg::E(e, sc) => self.infer(e, &sc),
        }
    }

    fn item_type_ref(&mut self, item: &Arg) -> Ty {
        match item {
            Arg::T(t, _, _) => t.clone(),
            Arg::E(e, sc) => {
                let sc = sc.clone();
                self.infer(e, &sc)
            }
        }
    }

    fn check_item(&mut self, item: &Arg, expected: &Ty, ctx: &str) {
        match item {
            Arg::E(e, sc) => {
                let sc = sc.clone();
                self.check(e, expected, &sc, ctx, false)
            }
            Arg::T(t, line, col) => {
                if !self.accepts(expected, t, false) {
                    self.mismatch(*line, *col, ctx, expected, t, "E0401");
                }
            }
        }
    }

    /// pairs: (argument, expected type, context). Lambdas go last so their parameter types are known.
    fn check_items(&mut self, pairs: Vec<(&Arg, Ty, String)>) {
        let mut order: Vec<usize> = (0..pairs.len()).collect();
        order.sort_by_key(|&i| is_lambda_arg(pairs[i].0));
        for i in order {
            let (item, t, ctx) = &pairs[i];
            self.check_item(item, t, ctx);
        }
    }

    fn call(&mut self, ftype: &Ty, items: Vec<Arg>, kwargs: Vec<(String, &Expr, Rc<Scope>)>, node: &Expr, fname: &str) -> Ty {
        let f = self.prune(ftype);
        let f = match f {
            Ty::Any | Ty::Var(_) => {
                for it in items {
                    self.item_type(it);
                }
                for (_, a, s) in kwargs {
                    self.infer(a, &s);
                }
                return Ty::Any;
            }
            Ty::Builtin(name) => return self.call_builtin(&name, items, kwargs, node),
            Ty::Ctor(c) => self.ctor_fn(&c),
            Ty::Fn(f) => f,
            other => {
                let msg = format!("can't call a {} value", self.fmt(&other));
                return self.err(node.line, node.col, msg, "E0411", None);
            }
        };
        let _ = fname;
        let n = f.params.len();
        let required = f.required.unwrap_or(n);
        let names: Vec<String> = f.names.clone().unwrap_or_else(|| (1..=n).map(|i| i.to_string()).collect());
        let label = f.label.clone();
        if items.len() > n {
            let count = items.len();
            for it in items.into_iter().skip(n) {
                self.item_type(it);
            }
            let takes = if required == n { n.to_string() } else { format!("{} to {}", required, n) };
            return self.err(node.line, node.col, format!("{} takes {} argument(s), got {}", label, takes, count), "E0410", None);
        }
        let mut slots: Vec<Option<Arg>> = items.into_iter().map(Some).collect();
        while slots.len() < n {
            slots.push(None);
        }
        for (k, a, s) in kwargs {
            if f.names.is_none() || !names.contains(&k) {
                self.infer(a, &s);
                let fix = suggest(&k, &names);
                self.err(node.line, node.col, format!("{} has no parameter '{}'", label, k), "E0410", fix);
                continue;
            }
            let i = names.iter().position(|x| *x == k).unwrap();
            if slots[i].is_some() {
                self.err(node.line, node.col, format!("argument '{}' was given twice", k), "E0410", None);
                continue;
            }
            slots[i] = Some(Arg::E(a, s));
        }
        let missing: Vec<String> = (0..required).filter(|&i| slots[i].is_none()).map(|i| names[i].clone()).collect();
        if !missing.is_empty() {
            let msg = format!("{} is missing argument(s): {}", label, missing.join(", "));
            self.err(node.line, node.col, msg, "E0410", None);
        }
        let is_ctor = !label.starts_with("fn ") && label != "this function";
        let mut pairs = vec![];
        for i in 0..n {
            if let Some(item) = &slots[i] {
                let what = if is_ctor {
                    format!("field '{}' of {}", names[i], label)
                } else {
                    format!("argument '{}' of {}", names[i], label.strip_prefix("fn ").unwrap_or(&label))
                };
                pairs.push((item, f.params[i].clone(), what));
            }
        }
        self.check_items(pairs);
        f.ret.clone()
    }

    fn call_builtin(&mut self, name: &str, items: Vec<Arg>, kwargs: Vec<(String, &Expr, Rc<Scope>)>, node: &Expr) -> Ty {
        let t = self.builtin_type(name, items, kwargs, node);
        if let (true, Ty::Map(k, _)) = (matches!(name, "put" | "to_map" | "group_by" | "count_by"), &t) {
            self.keys.push((node.line, node.col, (**k).clone()));
        }
        t
    }

    fn builtin_type(&mut self, name: &str, items: Vec<Arg>, kwargs: Vec<(String, &Expr, Rc<Scope>)>, node: &Expr) -> Ty {
        if !kwargs.is_empty() {
            for (_, a, s) in kwargs {
                self.infer(a, &s);
            }
            return self.err(node.line, node.col, format!("{} doesn't take named arguments", name), "E0410", None);
        }
        if name == "print" {
            for it in items {
                self.item_type(it);
            }
            return Ty::NoneT;
        }
        let sigs = self.sigs_for(name);
        if sigs.is_empty() {
            for it in items {
                self.item_type(it);
            }
            return Ty::Any;
        }
        let matching: Vec<(String, TypeExpr)> =
            sigs.iter().filter(|(_, s)| Self::sig_arity(s) == items.len()).cloned().collect();
        if matching.is_empty() {
            let mut counts: Vec<usize> = sigs.iter().map(|(_, s)| Self::sig_arity(s)).collect();
            counts.sort();
            counts.dedup();
            let n = items.len();
            for it in items {
                self.item_type(it);
            }
            let want = counts.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(" or ");
            return self.err(node.line, node.col, format!("{} takes {} argument(s), got {}", name, want, n), "E0410", None);
        }
        if matching.len() == 1 {
            return self.apply_sig(name, &matching[0].1, &items);
        }
        for (_, s) in &matching {
            let snap = self.snapshot();
            let r = self.apply_sig(name, s, &items);
            if self.errors.len() == snap.1 {
                return r;
            }
            self.restore(&snap);
        }
        let types: Vec<String> = items
            .iter()
            .map(|it| {
                let t = self.item_type_ref(it);
                self.fmt(&t)
            })
            .collect();
        let forms: Vec<String> = matching
            .iter()
            .map(|(text, _)| format!("{}{}", name, &text[text.find('(').unwrap()..]))
            .collect();
        self.err(
            node.line,
            node.col,
            format!("no form of {} accepts ({})", name, types.join(", ")),
            "E0401",
            Some(format!("the forms are: {}", forms.join("; "))),
        )
    }

    fn apply_sig(&mut self, name: &str, sig: &TypeExpr, items: &[Arg]) -> Ty {
        let ft = self.sig_fn(sig);
        let pairs: Vec<(&Arg, Ty, String)> = items
            .iter()
            .zip(ft.params.iter())
            .enumerate()
            .map(|(i, (it, p))| (it, p.clone(), format!("argument {} of {}", i + 1, name)))
            .collect();
        self.check_items(pairs);
        ft.ret.clone()
    }

    // ----- fields and dot calls -----

    fn module_member(&mut self, m: usize, name: &str, line: usize, col: usize) -> Ty {
        let sub = &self.p.modules[m];
        if sub.pubs.contains(name) {
            if let Some(v) = sub.env.get(name).cloned() {
                return self.type_of_val(&v);
            }
        }
        let fix = suggest(name, &sub.pubs.iter().cloned().collect::<Vec<_>>());
        let msg = format!("module '{}' has no pub item '{}'", sub.name, name);
        self.err(line, col, msg, "E0608", fix)
    }

    fn field_type(&mut self, ti: &Rc<TypeInfo>, name: &str, line: usize, col: usize, quiet: bool) -> Option<Ty> {
        match &ti.kind {
            TiKind::Record(fields) => {
                let ft = fields.iter().find(|(f, _)| f == name).map(|(_, t)| t.clone())?;
                Some(self.ty(&ft, Some(ti.module)))
            }
            TiKind::Sum(variants) => {
                let having: Vec<(String, TypeExpr)> = variants
                    .iter()
                    .flat_map(|(v, fields)| {
                        fields.iter().filter(|(f, _)| f == name).map(move |(_, t)| (v.clone(), t.clone()))
                    })
                    .collect();
                if !having.is_empty() && having.len() == variants.len() {
                    return Some(self.ty(&having[0].1, Some(ti.module)));
                }
                if !having.is_empty() && !quiet {
                    let have: HashSet<&String> = having.iter().map(|(v, _)| v).collect();
                    let missing: Vec<String> =
                        variants.iter().map(|(v, _)| v.clone()).filter(|v| !have.contains(v)).collect();
                    let msg = format!("not every {} has field '{}' ({} doesn't)", ti.name, name, missing.join(", "));
                    self.err(line, col, msg, "E0602", Some(format!("use `match` to handle each kind of {}", ti.name)));
                    return Some(Ty::Any);
                }
                None
            }
            TiKind::Alias(..) => None,
        }
    }

    fn attr_missing(&mut self, o: &Ty, name: &str, line: usize, col: usize, sc: &Rc<Scope>) -> Ty {
        let mut options: Vec<String> = vec![];
        if let Ty::Named(ti) = o {
            if let TiKind::Record(fields) = &ti.kind {
                options = fields.iter().map(|(f, _)| f.clone()).collect();
            }
        }
        if matches!(o, Ty::Opt(_)) {
            let msg = format!("can't use .{} on {}", name, self.fmt(o));
            return self.err(line, col, msg, "E0401", Some(OPT_FIX.into()));
        }
        for n in sc.names() {
            if let Some((t, _)) = sc.lookup(&n) {
                if self.is_callable(&t) {
                    options.push(n);
                }
            }
        }
        let fix = suggest(name, &options);
        let msg = format!("{} has no field or function '{}'", self.fmt(o), name);
        self.err(line, col, msg, "E0602", fix)
    }

    fn i_attr(&mut self, e: &Expr, obj: &Expr, name: &AttrName, sc: &Rc<Scope>) -> Ty {
        let ot = self.infer(obj, sc);
        let o = self.prune(&ot);
        if matches!(o, Ty::Any | Ty::Var(_)) {
            return Ty::Any;
        }
        let name = match name {
            AttrName::Index(i) => {
                let i = *i;
                return match &o {
                    Ty::Tuple(items) => {
                        if i >= 0 && (i as usize) < items.len() {
                            items[i as usize].clone()
                        } else {
                            let msg = format!("a tuple of {} has no item .{}", items.len(), i);
                            self.err(e.line, e.col, msg, "E0708", None)
                        }
                    }
                    Ty::List(x) => (**x).clone(),
                    _ => {
                        let msg = format!("can't use .{} on {}", i, self.fmt(&o));
                        self.err(e.line, e.col, msg, "E0602", None)
                    }
                };
            }
            AttrName::Field(n) => n,
        };
        if let Ty::Mod(m) = o {
            let t = self.module_member(m, name, e.line, e.col);
            self.note_member(obj, name, &t, e.line, e.col);
            let t = self.use_fn(&t, e.line, e.col);
            return self.as_value(t, e);
        }
        if let Ty::Named(ti) = &o {
            if let Some(ft) = self.field_type(ti, name, e.line, e.col, false) {
                self.note_member(obj, name, &ft, e.line, e.col);
                // (a call seen here before stays one)
                let known = self.dots.entry((e.line, e.col)).or_insert(None);
                if !matches!(known, None) || !self.dot_calls.contains(&(e.line, e.col)) {
                    *known = Some((ti.module, ti.name.clone()));
                }
                return ft;
            }
        }
        if let Some((t, _)) = sc.lookup(name) {
            if self.is_callable(&t) {
                self.note_member(obj, name, &t, e.line, e.col);
                self.dots.insert((e.line, e.col), None);
                self.dot_calls.insert((e.line, e.col));
                let t = self.use_fn(&t, e.line, e.col);
                if self.min_arity(&t) == 1 {
                    return self.call(&t, vec![Arg::T(ot, obj.line, obj.col)], vec![], e, name);
                }
                return Ty::Any;
            }
        }
        self.attr_missing(&o, name, e.line, e.col, sc)
    }

    fn i_index(&mut self, e: &Expr, obj: &Expr, idx: &Expr, sc: &Rc<Scope>) -> Ty {
        let ot = self.infer(obj, sc);
        let o = self.prune(&ot);
        let i = self.infer(idx, sc);
        match &o {
            Ty::Any | Ty::Var(_) => Ty::Any,
            Ty::List(_) | Ty::Str => {
                if !self.accepts(&Ty::Int, &i, false) {
                    let msg = format!("an index must be an int, got {}", self.fmt(&i));
                    self.err(idx.line, idx.col, msg, "E0401", None);
                }
                if let Ty::List(x) = &o {
                    (**x).clone()
                } else {
                    Ty::Str
                }
            }
            Ty::Map(k, v) => {
                self.keys.push((idx.line, idx.col, i.clone()));
                if !self.accepts(k, &i, false) {
                    self.mismatch(idx.line, idx.col, "map key", k, &i, "E0401");
                }
                (**v).clone()
            }
            Ty::Tuple(items) => {
                if let E::Lit(Lit::Int(n)) = idx.k {
                    if n >= 0 && (n as usize) < items.len() {
                        return items[n as usize].clone();
                    }
                }
                Ty::Any
            }
            _ => {
                let msg = format!("can't index {}", self.fmt(&o));
                self.err(e.line, e.col, msg, "E0401", None)
            }
        }
    }

    // ----- operators -----

    fn numeric(&mut self, t: &Ty) -> bool {
        match self.prune(t) {
            Ty::Int | Ty::Float | Ty::Any => true,
            Ty::Var(id) => {
                self.numeric[id] = true;
                true
            }
            Ty::Param(c) => c == 'n',
            _ => false,
        }
    }

    fn comparable(&mut self, a: &Ty, b: &Ty) -> bool {
        let (mut a, mut b) = (self.prune(a), self.prune(b));
        if matches!(a, Ty::NoneT) || matches!(b, Ty::NoneT) {
            return true;
        }
        if let Ty::Opt(i) = a {
            a = *i;
        }
        if let Ty::Opt(i) = b {
            b = *i;
        }
        let (a, b) = (self.prune(&a), self.prune(&b));
        let num = |t: &Ty| matches!(t, Ty::Int | Ty::Float);
        (is_num_letter(&a) && num(&b)) || (is_num_letter(&b) && num(&a)) || self.unify(&a, &b)
    }

    fn i_binary(&mut self, e: &Expr, op: &str, l: &Expr, r: &Expr, sc: &Rc<Scope>) -> Ty {
        if op == "and" || op == "or" {
            for side in [l, r] {
                let t = self.infer(side, sc);
                if !self.accepts(&Ty::Bool, &t, false) {
                    let msg = format!("`{}` needs bools, got {}", op, self.fmt(&t));
                    self.err(side.line, side.col, msg, "E0403", None);
                }
            }
            return Ty::Bool;
        }
        let lt = self.infer(l, sc);
        let rt = self.infer(r, sc);
        if op == "==" || op == "!=" {
            if !self.comparable(&lt, &rt) {
                let msg = format!("can't compare {} with {}", self.fmt(&lt), self.fmt(&rt));
                self.err(e.line, e.col, msg, "E0402", Some("convert one side first, e.g. str(x) or int(x)".into()));
            }
            return Ty::Bool;
        }
        if ["<", "<=", ">", ">="].contains(&op) {
            let (a, b) = (self.prune(&lt), self.prune(&rt));
            let ok = is_any(&a)
                || is_any(&b)
                || (self.numeric(&a) && self.numeric(&b))
                || (matches!(a, Ty::Str) && matches!(b, Ty::Str))
                || (matches!(a, Ty::Tuple(_)) && matches!(b, Ty::Tuple(_)))
                || (matches!(a, Ty::Var(_)) && matches!(b, Ty::Str))
                || (matches!(a, Ty::Str) && matches!(b, Ty::Var(_)));
            if !ok {
                let fix = if matches!(a, Ty::Opt(_)) || matches!(b, Ty::Opt(_)) { Some(OPT_FIX.to_string()) } else { letter_fix(&[&a, &b]) };
                let msg = format!("can't compare {} {} {}", self.fmt(&a), op, self.fmt(&b));
                self.err(e.line, e.col, msg, "E0402", fix);
            }
            return Ty::Bool;
        }
        if op == "in" {
            let c = self.prune(&rt);
            if matches!(c, Ty::Map(..)) {
                self.keys.push((l.line, l.col, lt.clone()));
            }
            if !matches!(c, Ty::List(_) | Ty::Tuple(_) | Ty::Map(..) | Ty::Any | Ty::Var(_) | Ty::Str) {
                let msg = format!("can't check `in` for {} in {}", self.fmt(&lt), self.fmt(&rt));
                self.err(e.line, e.col, msg, "E0403", None);
            }
            return Ty::Bool;
        }
        self.arith(op, &lt, &rt, e.line, e.col)
    }

    fn arith(&mut self, op: &str, lt: &Ty, rt: &Ty, line: usize, col: usize) -> Ty {
        let (a, b) = (self.prune(lt), self.prune(rt));
        if is_any(&a) || is_any(&b) {
            return Ty::Any;
        }
        let str_or_list = |t: &Ty| matches!(t, Ty::Str | Ty::List(_));
        if op == "+" {
            if matches!(a, Ty::Str) && matches!(b, Ty::Str) {
                return Ty::Str;
            }
            if let (Ty::List(x), Ty::List(y)) = (&a, &b) {
                if !self.unify(x, y) {
                    let msg = format!("can't add {} and {}", self.fmt(&a), self.fmt(&b));
                    return self.err(line, col, msg, "E0403", None);
                }
                return a;
            }
            if matches!(a, Ty::Var(_)) && !matches!(b, Ty::Var(_)) && str_or_list(&b) {
                self.unify(&a, &b);
                return b;
            }
            if matches!(b, Ty::Var(_)) && !matches!(a, Ty::Var(_)) && str_or_list(&a) {
                self.unify(&b, &a);
                return a;
            }
            if matches!(a, Ty::Var(_)) && matches!(b, Ty::Var(_)) {
                return a;
            }
        }
        if self.numeric(&a) && self.numeric(&b) {
            let (a, b) = (self.prune(&a), self.prune(&b));
            if op == "/" || matches!(a, Ty::Float) || matches!(b, Ty::Float) {
                return Ty::Float;
            }
            if matches!(a, Ty::Int) && matches!(b, Ty::Int) {
                return Ty::Int;
            }
            if is_num_letter(&a) || is_num_letter(&b) {
                return Ty::Param('n');
            }
            return if matches!(a, Ty::Var(_)) { a } else { b };
        }
        let fix = if matches!(a, Ty::Opt(_)) || matches!(b, Ty::Opt(_)) {
            Some(OPT_FIX.to_string())
        } else if op == "+" && (matches!(a, Ty::Str) || matches!(b, Ty::Str)) {
            Some("use interpolation instead: \"{a}{b}\"".to_string())
        } else {
            letter_fix(&[&a, &b])
        };
        let msg = if op != "+" {
            format!("can't use `{}` on {} and {}", op, self.fmt(&a), self.fmt(&b))
        } else {
            format!("can't add {} and {}", self.fmt(&a), self.fmt(&b))
        };
        self.err(line, col, msg, "E0403", fix)
    }

    fn i_with(&mut self, e: &Expr, obj: &Expr, updates: &[(String, Expr)], sc: &Rc<Scope>) -> Ty {
        let ot = self.infer(obj, sc);
        let o = self.prune(&ot);
        if matches!(o, Ty::Any | Ty::Var(_)) {
            for (_, v) in updates {
                self.infer(v, sc);
            }
            return ot;
        }
        let Ty::Named(ti) = &o else {
            let msg = format!("`with` needs a record value, got {}", self.fmt(&o));
            return self.err(e.line, e.col, msg, "E0401", None);
        };
        self.dots.insert((e.line, e.col), Some((ti.module, ti.name.clone())));
        for (fname, vexpr) in updates {
            match self.field_type(ti, fname, vexpr.line, vexpr.col, false) {
                None => {
                    let fields: Vec<String> = match &ti.kind {
                        TiKind::Record(f) => f.iter().map(|(n, _)| n.clone()).collect(),
                        _ => vec![],
                    };
                    let fix = suggest(fname, &fields);
                    self.err(vexpr.line, vexpr.col, format!("{} has no field '{}'", ti.name, fname), "E0602", fix);
                    self.infer(vexpr, sc);
                }
                Some(ft) => self.check(vexpr, &ft, sc, &format!("field '{}' of {}", fname, ti.name), false),
            }
        }
        ot
    }

    // ----- control flow -----

    fn join(&mut self, types: &[Ty]) -> Ty {
        let snap = self.snapshot();
        let t = types[0].clone();
        for u in &types[1..] {
            if !self.unify(&t, u) {
                self.restore(&snap);
                return Ty::Any;
            }
        }
        t
    }

    /// After a `none ->` arm, later arms of an optional match see the value itself, not `T?`.
    fn arm_type(&self, st: &Ty, arms: &[(Pat, Expr)], idx: usize) -> Ty {
        let t = self.prune(st);
        let Ty::Opt(inner) = &t else { return st.clone() };
        if matches!(arms[idx].0.k, P::Lit(Lit::None)) {
            return st.clone();
        }
        if arms[..idx].iter().any(|(p, _)| matches!(p.k, P::Lit(Lit::None))) {
            return (**inner).clone();
        }
        st.clone()
    }

    fn i_try(&mut self, e: &Expr, inner: &Expr, sc: &Rc<Scope>) -> Ty {
        let it = self.infer(inner, sc);
        let t = self.prune(&it);
        if matches!(t, Ty::Any | Ty::Var(_)) {
            return Ty::Any;
        }
        if !matches!(t, Ty::Res(..) | Ty::Opt(_)) {
            let msg = format!("`?` needs a result (T ! E) or an optional (T?), got {}", self.fmt(&t));
            return self.err(e.line, e.col, msg, "E0702", None);
        }
        let Some(ret) = self.ret.clone() else {
            return self.err(
                e.line,
                e.col,
                "`?` outside a function's body has nowhere to pass the value up to",
                "E0702",
                Some("handle it with `match`, or use unwrap_or(value, default)".into()),
            );
        };
        let r = self.prune(&ret);
        let where_ = match &self.fn_name {
            Some(n) => format!("fn {}", n),
            None => "this function".into(),
        };
        if let Ty::Res(ok, er) = &t {
            if !matches!(r, Ty::Any | Ty::Var(_)) {
                match &r {
                    Ty::Res(_, rerr) => {
                        if !self.unify(rerr, er) {
                            let msg =
                                format!("`?` passes up a {} error, but {} returns {}", self.fmt(er), where_, self.fmt(&r));
                            self.err(e.line, e.col, msg, "E0702", None);
                        }
                    }
                    _ => {
                        let fix = format!(
                            "change the return type of {} to `{} ! {}`, or handle the error with `match`",
                            where_,
                            self.fmt(&r),
                            self.fmt(er)
                        );
                        let msg = format!("`?` passes an error up, but {} doesn't return `T ! E`", where_);
                        self.err(e.line, e.col, msg, "E0702", Some(fix));
                    }
                }
            }
            return (**ok).clone();
        }
        let Ty::Opt(inner_t) = &t else { unreachable!() };
        if !matches!(r, Ty::Any | Ty::Var(_) | Ty::Opt(_)) {
            let msg = format!("`?` passes none up, but {} doesn't return an optional `T?`", where_);
            self.err(
                e.line,
                e.col,
                msg,
                "E0702",
                Some("change the return type to `T?`, or handle none with `match` or unwrap_or".into()),
            );
        }
        (**inner_t).clone()
    }

    fn root_name(t: &Expr) -> Option<(&str, usize, usize)> {
        let mut t = t;
        loop {
            match &t.k {
                E::Index(o, _) => t = o,
                E::Attr(o, _) => t = o,
                E::Name(n) => return Some((n, t.line, t.col)),
                _ => return None,
            }
        }
    }

    fn i_assign(&mut self, e: &Expr, target: &Expr, op: &str, value: &Expr, sc: &Rc<Scope>) -> Ty {
        let Some((root, rl, rc)) = Self::root_name(target) else {
            self.infer(value, sc);
            return Ty::NoneT;
        };
        let Some((_, mutable)) = sc.lookup(root) else {
            self.infer(value, sc);
            let fix = suggest(root, &sc.names());
            self.err(rl, rc, format!("unknown name '{}'", root), "E0601", fix);
            return Ty::NoneT;
        };
        if !mutable {
            self.err(
                e.line,
                e.col,
                format!("can't assign to '{}': it was declared with `let`", root),
                "E0604",
                Some(format!("declare it with `var {} = ...` if it needs to change", root)),
            );
        }
        let target_t = self.infer(target, sc);
        let mut vt = self.infer(value, sc);
        if op != "=" {
            vt = self.arith(&op[..1], &target_t, &vt, e.line, e.col);
        }
        if !self.accepts(&target_t, &vt, false) {
            if matches!(target.k, E::Name(_)) {
                let msg = format!("'{}' holds a {}, can't assign a {}", root, self.fmt(&target_t), self.fmt(&vt));
                self.err(e.line, e.col, msg, "E0405", None);
            } else {
                self.mismatch(e.line, e.col, "assignment", &target_t, &vt, "E0405");
            }
        }
        Ty::NoneT
    }

    // ---------- patterns ----------

    fn find_ctor(&self, name: &str, sc: &Rc<Scope>) -> Option<(Rc<TypeInfo>, Vec<(String, TypeExpr)>)> {
        let (t, _) = sc.lookup(name)?;
        match self.prune(&t) {
            Ty::Ctor(c) => Some((c.ti.clone(), c.fields.clone())),
            Ty::Named(ti) if ti.variant(name).is_some() => Some((ti.clone(), vec![])),
            _ => None,
        }
    }

    fn bind_pattern(&mut self, p: &Pat, t: &Ty, sc: &Rc<Scope>, mutable: bool) {
        let t = self.prune(t);
        match &p.k {
            P::Wild => {}
            P::Bind(n) => self.define(sc, n, t, mutable, p.line, p.col),
            P::Lit(l) => {
                let lt = lit_type(l);
                if !self.comparable(&t, &lt) {
                    let msg = format!("pattern {} can't match a {}", show_lit(l), self.fmt(&t));
                    self.err(p.line, p.col, msg, "E0704", None);
                }
            }
            P::Guard(inner, cond) => {
                self.bind_pattern(inner, &t, sc, mutable);
                self.check_bool(cond, sc, "a match guard", "E0407");
            }
            P::List(items, rest) => {
                let elem = match &t {
                    Ty::List(e) => (**e).clone(),
                    Ty::Any | Ty::Var(_) => Ty::Any,
                    _ => {
                        let msg = format!("a list pattern can't match {}", self.fmt(&t));
                        self.err(p.line, p.col, msg, "E0704", None);
                        Ty::Any
                    }
                };
                for sp in items {
                    self.bind_pattern(sp, &elem, sc, mutable);
                }
                if let Some(r) = rest {
                    if r != "_" {
                        let rt = if matches!(elem, Ty::Any) { Ty::Any } else { Ty::List(Box::new(elem.clone())) };
                        self.define(sc, r, rt, mutable, p.line, p.col);
                    }
                }
            }
            P::Tuple(items) => match &t {
                Ty::Tuple(ts) if ts.len() == items.len() => {
                    for (sp, st) in items.iter().zip(ts.iter()) {
                        self.bind_pattern(sp, st, sc, mutable);
                    }
                }
                Ty::Any | Ty::Var(_) => {
                    for sp in items {
                        self.bind_pattern(sp, &Ty::Any, sc, mutable);
                    }
                }
                _ => {
                    let msg = format!("a {}-item tuple pattern can't match {}", items.len(), self.fmt(&t));
                    self.err(p.line, p.col, msg, "E0704", None);
                    for sp in items {
                        self.bind_pattern(sp, &Ty::Any, sc, mutable);
                    }
                }
            },
            P::Ctor(name, args) => {
                if name == "Ok" || name == "Err" {
                    let inner = match &t {
                        Ty::Res(ok, er) => {
                            if name == "Ok" {
                                (**ok).clone()
                            } else {
                                (**er).clone()
                            }
                        }
                        Ty::Any | Ty::Var(_) => Ty::Any,
                        _ => {
                            let msg = format!("{}(...) patterns need a result (T ! E), but the value is {}", name, self.fmt(&t));
                            self.err(p.line, p.col, msg, "E0704", None);
                            Ty::Any
                        }
                    };
                    if args.len() > 1 {
                        let msg = format!("{} has 1 field, but the pattern lists {}", name, args.len());
                        self.err(p.line, p.col, msg, "E0704", None);
                    }
                    if let Some(a) = args.first() {
                        self.bind_pattern(a, &inner, sc, mutable);
                    }
                    return;
                }
                let Some((ti, fields)) = self.find_ctor(name, sc) else {
                    let mut options: Vec<String> =
                        sc.names().into_iter().filter(|n| n.chars().next().map_or(false, |c| c.is_uppercase())).collect();
                    options.push("Ok".into());
                    options.push("Err".into());
                    let fix = suggest(name, &options);
                    self.err(p.line, p.col, format!("unknown constructor '{}' in pattern", name), "E0601", fix);
                    for a in args {
                        self.bind_pattern(a, &Ty::Any, sc, mutable);
                    }
                    return;
                };
                match &t {
                    Ty::Named(tti) if !Rc::ptr_eq(tti, &ti) => {
                        let msg = format!("{} belongs to type {}, but the value is a {}", name, ti.name, tti.name);
                        self.err(p.line, p.col, msg, "E0704", None);
                    }
                    Ty::Named(_) | Ty::Any | Ty::Var(_) => {}
                    _ => {
                        let msg = format!("{} belongs to type {}, but the value is {}", name, ti.name, self.fmt(&t));
                        self.err(p.line, p.col, msg, "E0704", None);
                    }
                }
                if !args.is_empty() && args.len() != fields.len() {
                    let msg = format!("{} has {} field(s), but the pattern lists {}", name, fields.len(), args.len());
                    self.err(p.line, p.col, msg, "E0704", None);
                }
                for (a, (_, ft)) in args.iter().zip(fields.iter()) {
                    let at = self.ty(ft, Some(ti.module));
                    self.bind_pattern(a, &at, sc, mutable);
                }
            }
        }
    }

    // ---------- exhaustiveness ----------

    fn irrefutable(p: &Pat) -> bool {
        match &p.k {
            P::Wild | P::Bind(_) => true,
            P::Tuple(items) => items.iter().all(Self::irrefutable),
            _ => false,
        }
    }

    /// List patterns cover lengths: [] and [x] cover 0 and 1; [x, ..rest] covers 1 or more.
    /// Only patterns whose items always match count (`["add", x]` covers nothing for sure).
    fn missing_lengths(pats: &[&Pat]) -> Vec<String> {
        let simple: Vec<(usize, bool)> = pats
            .iter()
            .filter_map(|p| match &p.k {
                P::List(items, rest) if items.iter().all(Self::irrefutable) => Some((items.len(), rest.is_some())),
                _ => None,
            })
            .collect();
        let exact: Vec<usize> = simple.iter().filter(|s| !s.1).map(|s| s.0).collect();
        let open_from = simple.iter().filter(|s| s.1).map(|s| s.0).min();
        let mut n = 0;
        while exact.contains(&n) {
            n += 1;
        }
        if matches!(open_from, Some(m) if n >= m) {
            return vec![];
        }
        if open_from.is_none() && (exact.is_empty() || n > *exact.iter().max().unwrap()) {
            return vec![format!("lists with {} or more items", n)];
        }
        vec![if n == 0 { "an empty list".to_string() } else { format!("a list with {} item{}", n, if n == 1 { "" } else { "s" }) }]
    }

    fn missing_cases(&mut self, pats: &[&Pat], t: &Ty) -> Vec<String> {
        let t = self.prune(t);
        let pats: Vec<&Pat> = pats.iter().copied().filter(|p| !matches!(p.k, P::Guard(..))).collect(); // a guarded arm may not apply
        let pats = &pats[..];
        if pats.iter().any(|p| Self::irrefutable(p)) {
            return vec![];
        }
        let variants: Vec<(String, Vec<Ty>)> = match &t {
            Ty::Any | Ty::Var(_) => return vec![],
            Ty::List(_) => return Self::missing_lengths(pats),
            Ty::Named(ti) => match &ti.kind {
                TiKind::Sum(vs) => {
                    let vs = vs.clone();
                    vs.iter()
                        .map(|(v, fields)| (v.clone(), fields.iter().map(|(_, ft)| self.ty(ft, Some(ti.module))).collect()))
                        .collect()
                }
                TiKind::Record(fields) => {
                    let fields = fields.clone();
                    vec![(ti.name.clone(), fields.iter().map(|(_, ft)| self.ty(ft, Some(ti.module))).collect())]
                }
                TiKind::Alias(..) => return vec!["other values".into()],
            },
            Ty::Res(ok, er) => vec![("Ok".into(), vec![(**ok).clone()]), ("Err".into(), vec![(**er).clone()])],
            Ty::Bool => {
                let seen: Vec<bool> =
                    pats.iter().filter_map(|p| if let P::Lit(Lit::Bool(b)) = p.k { Some(b) } else { None }).collect();
                return [true, false]
                    .iter()
                    .filter(|b| !seen.contains(b))
                    .map(|b| if *b { "true" } else { "false" }.to_string())
                    .collect();
            }
            Ty::Opt(inner) => {
                let has_none = pats.iter().any(|p| matches!(p.k, P::Lit(Lit::None)));
                let rest: Vec<&Pat> = pats.iter().copied().filter(|p| !matches!(p.k, P::Lit(Lit::None))).collect();
                let mut missing = if has_none { vec![] } else { vec!["none".to_string()] };
                if rest.is_empty() {
                    missing.push(format!("other {} values", self.fmt(inner)));
                } else {
                    missing.extend(self.missing_cases(&rest, inner));
                }
                return missing;
            }
            _ => return vec!["other values".into()],
        };
        let mut missing = vec![];
        for (vname, ftypes) in variants {
            let sub: Vec<&Pat> = pats.iter().copied().filter(|p| matches!(&p.k, P::Ctor(n, _) if *n == vname)).collect();
            if sub.is_empty() {
                missing.push(vname);
                continue;
            }
            if sub.iter().any(|p| matches!(&p.k, P::Ctor(_, a) if a.is_empty())) {
                continue;
            }
            if ftypes.len() == 1 {
                let inner: Vec<&Pat> =
                    sub.iter().filter_map(|p| if let P::Ctor(_, a) = &p.k { a.first() } else { None }).collect();
                for x in self.missing_cases(&inner, &ftypes[0]) {
                    missing.push(format!("{}({})", vname, x));
                }
            }
            // several fields with nested patterns: not checked (the runtime still reports a missed case)
        }
        missing
    }

    fn check_exhaustive(&mut self, e: &Expr, arms: &[(Pat, Expr)], st: &Ty) {
        let pats: Vec<&Pat> = arms.iter().map(|(p, _)| p).collect();
        let missing = self.missing_cases(&pats, st);
        if !missing.is_empty() {
            self.err(
                e.line,
                e.col,
                format!("this match doesn't handle {}", missing.join(", ")),
                "E0705",
                Some("add arms for these cases, or `_ -> ...` as the last arm".into()),
            );
        }
    }
}
