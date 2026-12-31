//! What the native and the WebAssembly backends share: finding the code to compile (statements
//! and functions, with names from other modules resolved) and questions about expressions.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::*;
use crate::error::JabrError;
use crate::program::{Program, Val};

/// The top-level statements to run, by module: imported modules' `let`s first, in the order
/// their loading finished (as in the interpreter, which skips their other statements).
pub fn imported_lets(p: &Program, mid: usize) -> Vec<(usize, Vec<Expr>)> {
    p.load_order
        .iter()
        .filter(|&&id| id != 0 && id != mid)
        .map(|&id| (id, p.modules[id].stmts.iter().filter(|s| matches!(s.k, E::Let(..))).map(|s| qualify(p, id, s)).collect()))
        .collect()
}

/// What `name` means in module `mid` (`lib.x` looks in the module imported as lib). A copy of a
/// generic function (`first_or<int>`) means the function itself.
pub fn env_get(p: &Program, mid: usize, name: &str) -> Option<Val> {
    let name = name.split('<').next().unwrap();
    if let Some((m, item)) = name.split_once('.') {
        if let Some(Val::Module(sub)) = p.modules[mid].env.get(m) {
            return p.modules[*sub].env.get(item).cloned();
        }
        return None;
    }
    p.modules[mid].env.get(name).or_else(|| p.globals.get(name)).cloned()
}

// ---------- generic functions ----------
//
// Each use of a generic function names a copy of it for the types its letters stand for there:
// `first_or(xs, 0)` calls "first_or<int>". `qualify` writes these names, from what the type
// checker found (Program::targs), and `reachable` makes the copies. So after that there are only
// plain functions with plain types.

/// What the type letters stand for in a copy of a generic function.
type Letters = HashMap<char, TypeExpr>;

/// More copies than this, or types with more parts, and a function calls itself with ever larger types.
const MAX_COPIES: usize = 2000;
const MAX_PARTS: usize = 100;

fn subst(t: &TypeExpr, letters: &Letters) -> TypeExpr {
    let go = |x: &TypeExpr| Box::new(subst(x, letters));
    let all = |ts: &[TypeExpr]| ts.iter().map(|x| subst(x, letters)).collect();
    let k = match &t.k {
        T::Name(n) => match type_letter(n).and_then(|c| letters.get(&c)) {
            Some(known) => known.k.clone(),
            None => t.k.clone(),
        },
        T::List(x) => T::List(go(x)),
        T::Map(k, v) => T::Map(go(k), go(v)),
        T::Opt(x) => match *go(x) {
            TypeExpr { k: inner @ T::Opt(_), .. } => inner,
            x => T::Opt(Box::new(x)),
        },
        T::Res(a, b) => T::Res(go(a), go(b)),
        T::Tuple(ts) => T::Tuple(all(ts)),
        T::Fn(ps, r) => T::Fn(all(ps), go(r)),
    };
    TypeExpr { k, line: t.line, col: t.col }
}

/// The type as text, with the "@2.Shape" names that `fmt_type` shortens.
fn type_key(t: &TypeExpr) -> String {
    let list = |ts: &[TypeExpr]| ts.iter().map(type_key).collect::<Vec<_>>().join(",");
    match &t.k {
        T::Name(n) => n.clone(),
        T::List(x) => format!("[{}]", type_key(x)),
        T::Map(k, v) => format!("{{{}:{}}}", type_key(k), type_key(v)),
        T::Opt(x) => format!("({})?", type_key(x)),
        T::Res(a, b) => format!("({}!{})", type_key(a), type_key(b)),
        T::Tuple(ts) => format!("({},)", list(ts)),
        T::Fn(ps, r) => format!("(({})->{})", list(ps), type_key(r)),
    }
}

/// How many parts a type has (not counting those of the records and sum types it names).
fn parts(t: &TypeExpr) -> usize {
    1 + match &t.k {
        T::Name(_) => 0,
        T::List(x) | T::Opt(x) => parts(x),
        T::Map(a, b) | T::Res(a, b) => parts(a) + parts(b),
        T::Tuple(ts) => ts.iter().map(parts).sum(),
        T::Fn(ps, r) => ps.iter().map(parts).sum::<usize>() + parts(r),
    }
}

/// The end of the name of a generic function's copy for these types: "<int,str>".
pub fn inst_name(p: &Program, types: Vec<TypeExpr>) -> String {
    let text = format!("<{}>", types.iter().map(type_key).collect::<Vec<_>>().join(","));
    p.insts.borrow_mut().entry(text.clone()).or_insert(types);
    text
}

/// The copy of function `d` (in module `mid`) named by `inst` ("" for a function without letters),
/// qualified and with types in place of its letters.
pub fn copy_of(p: &Program, mid: usize, d: &FnDef, inst: &str) -> Option<FnDef> {
    let names = d.letters();
    if names.is_empty() != inst.is_empty() {
        return None; // (some other thing with the name of a function)
    }
    let types = if inst.is_empty() { vec![] } else { p.insts.borrow().get(inst)?.clone() };
    let letters: Letters = names.into_iter().zip(types).collect();
    let mut d = d.clone();
    d.inst = inst.to_string();
    for prm in &mut d.params {
        prm.ty = subst(&prm.ty, &letters);
        if let Some((e, _)) = &mut prm.default {
            *e = copy_code(p, mid, e, &letters);
        }
    }
    d.ret = d.ret.map(|r| subst(&r, &letters));
    d.body = copy_code(p, mid, &d.body, &letters);
    for (e, _) in d.requires.iter_mut().chain(d.ensures.iter_mut()) {
        *e = copy_code(p, mid, e, &letters);
    }
    Some(d)
}

/// The type of a `let` without a written one, in a copy of a generic function: what the type
/// checker found (with letters), if it's needed and every name in it means something in the module.
fn let_type(p: &Program, mid: usize, e: &Expr, letters: &Letters) -> Option<TypeExpr> {
    let t = crate::parser::parse_type_text(p.inferred.get(&(mid, e.line, e.col))?).ok()?;
    let (mut has_letters, mut known) = (false, true);
    t.names(&mut |n| {
        let letter = type_letter(n).is_some_and(|c| letters.contains_key(&c));
        has_letters |= letter;
        known &= letter || crate::program::PRIMITIVE_TYPES.contains(&n) || p.find_type(n, mid).is_some();
    });
    (has_letters && known).then(|| subst(&t, letters))
}

/// An error if following the uses found a function that calls itself with ever larger types.
pub fn endless_copies(p: &Program) -> Option<JabrError> {
    let (mid, d) = p.endless.borrow().clone()?;
    let msg = format!("fn {} calls itself with ever larger types, so compiling it would never end", d.name);
    let mut e = JabrError::new(msg, d.line, d.col, "E0801").with_fix(Some("call it with the types it was given".into()));
    e.file = Some(p.modules[mid].file.clone());
    Some(e)
}

/// The user functions reachable from these (module, name) uses, qualified and ready to compile,
/// in a stable order. Functions nothing calls aren't compiled.
pub fn reachable(p: &Program, mut queue: Vec<(usize, String)>) -> Vec<((usize, String), Rc<FnDef>)> {
    let mut defs: HashMap<(usize, String), Rc<FnDef>> = HashMap::new();
    while let Some((id, n)) = queue.pop() {
        let Some(Val::UserFn(d, home)) = env_get(p, id, &n) else { continue };
        let inst = n.find('<').map_or("", |i| &n[i..]);
        let key = (home, format!("{}{}", d.name, inst));
        if defs.contains_key(&key) {
            continue;
        }
        let large = p.insts.borrow().get(inst).is_some_and(|ts| ts.iter().any(|t| parts(t) > MAX_PARTS));
        if large || (!inst.is_empty() && defs.keys().filter(|(_, n)| n.ends_with('>')).count() > MAX_COPIES) {
            *p.endless.borrow_mut() = Some((home, d));
            break;
        }
        let Some(d) = copy_of(p, home, &d, inst) else { continue };
        let mut names = vec![];
        called_names(p, home, &d.body, &mut names);
        for (e, _) in d.requires.iter().chain(d.ensures.iter()).chain(d.params.iter().filter_map(|prm| prm.default.as_ref())) {
            called_names(p, home, e, &mut names);
        }
        queue.extend(names.into_iter().map(|n| (home, n)));
        add_parts(p, home, &d, &mut defs);
        defs.insert(key, Rc::new(d));
    }
    let mut out: Vec<_> = defs.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Defaults and `requires` belong to the function called, but are worked out before its body runs.
/// Unless they're trivial, they are compiled as functions of their own, with its name and effects:
/// so errors in them show it in their trace, and a default can use the function itself.
fn add_parts(p: &Program, mid: usize, d: &FnDef, defs: &mut HashMap<(usize, String), Rc<FnDef>>) {
    let mut add = |part: String, params: &[Param], ret: TypeExpr, body: &Expr| {
        let params = params.iter().map(|prm| Param { default: None, ..prm.clone() }).collect();
        let inst = format!("{}{}", d.inst, part);
        let def = FnDef { params, ret: Some(ret), requires: vec![], ensures: vec![], body: body.clone(), inst, ..d.clone() };
        defs.insert((mid, format!("{}{}", d.name, def.inst)), Rc::new(def));
    };
    for (i, prm) in d.params.iter().enumerate() {
        if let Some((e, _)) = prm.default.as_ref().filter(|(e, _)| !constant(e)) {
            add(default_part(i), &d.params[..i], prm.ty.clone(), e);
        }
    }
    for (i, (e, _)) in d.requires.iter().enumerate() {
        if !plain(p, mid, e) {
            add(requires_part(i), &d.params, TypeExpr { k: T::Name("bool".into()), line: e.line, col: e.col }, e);
        }
    }
}

/// The ends of the names of those functions.
pub fn default_part(i: usize) -> String {
    format!("#{}", i)
}

pub fn requires_part(i: usize) -> String {
    format!("#requires{}", i)
}

/// Is this function such a part?
pub fn is_part(d: &FnDef) -> bool {
    d.inst.contains('#')
}

/// A default that can be written out at each call.
pub fn constant(e: &Expr) -> bool {
    match &e.k {
        E::Lit(_) => true,
        E::Unary(op, x) => op == "-" && matches!(x.k, E::Lit(_)),
        E::List(items) => items.is_empty(),
        E::Map(pairs) => pairs.is_empty(),
        _ => false,
    }
}

/// A contract that calls nothing (but `len`) and can't fail, so it can be checked at each call.
pub fn plain(p: &Program, mid: usize, e: &Expr) -> bool {
    let all = |es: &[&Expr]| es.iter().all(|x| plain(p, mid, x));
    let is_len = |n: &str| n == "len" && matches!(env_get(p, mid, n), Some(Val::Builtin(_)));
    match &e.k {
        E::Name(_) => true,
        E::Unary(op, x) if op == "not" => plain(p, mid, x),
        E::Binary(op, a, b) => matches!(op.as_str(), "==" | "!=" | "<" | "<=" | ">" | ">=" | "and" | "or") && all(&[a, b]),
        E::Attr(x, AttrName::Field(n)) => (is_len(n) || matches!(p.dots.get(&(mid, e.line, e.col)), Some(Some(_)))) && plain(p, mid, x),
        E::Call(f, args, kws) => matches!(&f.k, E::Name(n) if is_len(n)) && kws.is_empty() && all(&args.iter().collect::<Vec<_>>()),
        _ => constant(e),
    }
}

/// Top-level variables that functions use, given the statements to run. One is left out if a
/// function that uses it could run before it's set.
pub fn shared_globals(p: &Program, stmts: &[(usize, Vec<Expr>)], defs: &[((usize, String), Rc<FnDef>)]) -> Vec<((usize, String), bool)> {
    let uses = |d: &FnDef, x: &str| {
        let mut found = false;
        let mut look = |e: &Expr| e.walk(&mut |n: &Expr| found |= matches!(&n.k, E::Name(y) if y == x));
        look(&d.body);
        d.requires.iter().chain(&d.ensures).for_each(|(e, _)| look(e));
        found
    };
    let mut out = vec![];
    let mut called: Vec<(usize, String)> = vec![];
    for (id, ss) in stmts {
        for s in ss {
            let mut names = vec![];
            called_names(p, *id, s, &mut names);
            called.extend(names.into_iter().map(|n| (*id, n)));
            let E::Let(pat, mutable, ..) = &s.k else { continue };
            let bound: Vec<String> = pat_binds(pat).into_iter().filter(|x| defs.iter().any(|((m, _), d)| m == id && uses(d, x))).collect();
            if bound.is_empty() {
                continue;
            }
            let before = reachable(p, called.clone());
            out.extend(bound.into_iter().filter(|x| !before.iter().any(|((m, _), d)| m == id && uses(d, x))).map(|x| ((*id, x), *mutable)));
        }
    }
    out
}

/// Which of the shared variables functions or lambdas assign to: after a call, the caller's copy
/// may be out of date. (By name: too many is fine.)
pub fn assigned_globals(globals: &[((usize, String), bool)], stmts: &[(usize, Vec<Expr>)], defs: &[((usize, String), Rc<FnDef>)]) -> std::collections::HashSet<(usize, String)> {
    let mut out = std::collections::HashSet::new();
    let mut look = |id: usize, e: &Expr| {
        e.walk(&mut |n: &Expr| {
            let E::Assign(t, ..) = &n.k else { return };
            let mut t: &Expr = t;
            while let E::Index(o, _) | E::Attr(o, _) = &t.k {
                t = o;
            }
            if let E::Name(x) = &t.k {
                let key = (id, x.clone());
                if globals.iter().any(|(g, _)| *g == key) {
                    out.insert(key);
                }
            }
        })
    };
    for ((id, _), d) in defs {
        look(*id, &d.body);
    }
    for (id, ss) in stmts {
        for s in ss {
            s.walk(&mut |n: &Expr| {
                if let E::Lambda(_, body) = &n.k {
                    look(*id, body);
                }
            });
        }
    }
    out
}

/// The functions that refinement rules call, as uses to follow.
pub fn rule_uses(p: &Program) -> Vec<(usize, String)> {
    let mut out = vec![];
    for (id, m) in p.modules.iter().enumerate() {
        for ti in m.types.values().filter(|t| t.module == id) {
            if let crate::program::TiKind::Alias(_, Some((rule, _))) = &ti.kind {
                let mut names = vec![];
                called_names(p, id, &qualify(p, id, rule), &mut names);
                out.extend(names.into_iter().map(|n| (id, n)));
            }
        }
    }
    out.sort();
    out
}

// ---------- effects ----------

/// The error for a function that needs effects its caller doesn't declare: its text and fix.
/// The runtimes fill in the parts that depend on which function is running, in this order:
/// its name, the missing effects, all it would need, its name.
pub fn effect_error(via: &str) -> (String, Option<String>) {
    (format!("fn \u{1} uses \u{1} (via {}) but doesn't declare it", via), Some("add `uses \u{1}` to fn \u{1}".into()))
}

/// What the parts above are for fn `name` with the effects `has`, when `needed` are used.
pub fn effect_parts(name: &str, has: u8, needed: u8) -> [String; 4] {
    let list = |bits: u8| {
        let mut names: Vec<&str> = crate::program::EFFECT_NAMES.iter().enumerate().filter(|(i, _)| bits & 1 << i != 0).map(|(_, n)| *n).collect();
        names.sort();
        names.join(", ")
    };
    [name.to_string(), list(needed & !has), list(needed | has), name.to_string()]
}

/// Can a function value have effects? Only then the function running has to be known, for the
/// checks in it. (By name: saying yes too often is slower, but never wrong.)
pub fn effects_in_values(p: &Program, code: &[&Expr]) -> bool {
    let effectful = |n: &str| {
        let n = n.split('<').next().unwrap();
        !crate::program::builtin_effects(n).is_empty()
            || p.modules.iter().any(|m| m.items.iter().any(|i| matches!(i, crate::ast::Item::Fn(d) if d.name == n && !d.effects.is_empty())))
    };
    fn look(e: &Expr, in_lambda: bool, effectful: &dyn Fn(&str) -> bool) -> bool {
        match &e.k {
            E::Name(n) | E::Attr(_, AttrName::Field(n)) if effectful(n) => return true,
            E::Lambda(_, body) => return look(body, true, effectful),
            E::Call(f, ..) | E::Pipe(_, f, _) if !in_lambda && matches!(f.k, E::Name(_)) => {
                return e.children().into_iter().any(|c| !std::ptr::eq(c, f.as_ref()) && look(c, in_lambda, effectful));
            }
            _ => {}
        }
        e.children().into_iter().any(|c| look(c, in_lambda, effectful))
    }
    code.iter().any(|e| look(e, false, &effectful))
}

// ---------- errors at a call site known only when the program runs ----------

/// The line of an error to report at the current indirect call: a function used as a value
/// checks its contract in a wrapper, but the error belongs where the value was called.
pub const AT_SITE: usize = usize::MAX;

/// An error message for the runtime. At AT_SITE it has no place yet: "\u{2}CODE\u{3}TEXT\u{3}REST",
/// which `at_site` (in each runtime) completes with the call site's `site_message`.
pub fn message(p: &Program, mid: usize, line: usize, col: usize, code: &str, text: &str, fix: Option<String>) -> String {
    if line == AT_SITE {
        let fix = fix.map(|f| format!("\n  fix: {}", f)).unwrap_or_default();
        return format!("\u{2}{}\u{3}{}\u{3}{}", code, text, fix);
    }
    let mut e = JabrError::new(text, line, col, code).with_fix(fix);
    let file = p.modules[mid].file.clone();
    let src = p.sources.get(&file).map(|s| s.as_str());
    e.file = Some(file);
    e.format(src)
}

/// The place part of an error at a call: \u{5} stands for the code and \u{4} for the text.
pub fn site_message(p: &Program, mid: usize, line: usize, col: usize) -> String {
    message(p, mid, line, col, "\u{5}", "\u{4}", None)
}

// ---------- text for messages ----------

/// A type as it's written (nodes.fmt_type in the interpreter).
pub fn fmt_type(t: &TypeExpr) -> String {
    let list = |ts: &[TypeExpr]| ts.iter().map(fmt_type).collect::<Vec<_>>().join(", ");
    match &t.k {
        T::Name(n) => n.rsplit('.').next().unwrap().to_string(),
        T::List(x) => format!("[{}]", fmt_type(x)),
        T::Map(k, v) => format!("{{{}: {}}}", fmt_type(k), fmt_type(v)),
        T::Opt(x) => format!("{}?", fmt_type(x)),
        T::Res(a, b) => format!("{} ! {}", fmt_type(a), fmt_type(b)),
        T::Tuple(ts) => format!("({})", list(ts)),
        T::Fn(ps, r) => format!("({}) -> {}", list(ps), fmt_type(r)),
    }
}

/// How a `let`'s errors name it: its variable, or "value" for a pattern.
pub fn let_name(pat: &Pat) -> String {
    match &pat.k {
        P::Bind(n) => n.clone(),
        _ => "value".into(),
    }
}

// ---------- questions about expressions ----------

/// Can this code certainly not call a user function (which could change a top-level variable)?
pub fn quiet(e: &Expr) -> bool {
    let mut calls = false;
    e.walk(&mut |n: &Expr| calls |= matches!(n.k, E::Call(..) | E::Pipe(..) | E::Attr(_, AttrName::Field(_))));
    !calls
}

/// The items that say what type a list has: a lambda takes its type from the others, if there
/// are any (`[double, x -> x + 1]`).
pub fn typed(items: &[Expr]) -> impl Iterator<Item = &Expr> {
    let all_lambdas = items.iter().all(|x| matches!(x.k, E::Lambda(..)));
    items.iter().filter(move |x| all_lambdas || !matches!(x.k, E::Lambda(..)))
}

/// The new items, if `name op value` only adds some to the end of a list: `xs = xs + [a]` or
/// `xs += [a, b]`.
pub fn appended<'e>(name: &str, op: &str, value: &'e Expr) -> Option<&'e [Expr]> {
    let new = match (op, &value.k) {
        ("+=", _) => value,
        ("=", E::Binary(o, l, r)) if o == "+" && matches!(&l.k, E::Name(n) if n == name) => r,
        _ => return None,
    };
    match &new.k {
        E::List(items) if !items.is_empty() => Some(items),
        _ => None,
    }
}

thread_local! {
    /// var_copy_ok: the loops around each change of the variable found before the lambda.
    static PENDING_CHANGE_LOOPS: std::cell::RefCell<Vec<Vec<*const Expr>>> = std::cell::RefCell::new(vec![]);
}

/// Can the lambda at `lam` (with body `body`) keep a copy of `var x`? Only when the copy
/// can't differ from the variable: every change to x comes before the lambda in the code,
/// no loop holds both a change and the lambda, and the lambda doesn't change x.
pub fn var_copy_ok(root: &[Expr], x: &str, lam: &Expr, body: &Expr) -> bool {
    fn changes(e: &Expr, x: &str) -> bool {
        let target_is = |t: &Expr| -> bool {
            let mut t = t;
            loop {
                match &t.k {
                    E::Name(n) => return n == x,
                    E::Index(o, _) | E::Attr(o, _) => t = o,
                    _ => return false,
                }
            }
        };
        matches!(&e.k, E::Assign(t, _, _) if target_is(t))
    }
    let mut inside = false;
    body.walk(&mut |n: &Expr| inside |= changes(n, x));
    if inside {
        return false;
    }
    // walk the enclosing code, keeping the loops we're in
    fn visit<'a>(e: &'a Expr, x: &str, lam: &Expr, loops: &mut Vec<*const Expr>, lam_loops: &mut Option<Vec<*const Expr>>, bad: &mut bool) {
        if std::ptr::eq(e, lam) || (matches!(e.k, E::Lambda(..)) && e.line == lam.line && e.col == lam.col) {
            *lam_loops = Some(loops.clone());
            return;
        }
        if changes(e, x) {
            let after = (e.line, e.col) > (lam.line, lam.col);
            let shared_loop = lam_loops.as_ref().map_or(false, |ll| ll.iter().any(|l| loops.contains(l)));
            if after || shared_loop {
                *bad = true;
            }
            // a change before the lambda inside a loop that also holds the lambda: checked
            // when the lambda is found (below), from the loops it shares
            if lam_loops.is_none() {
                PENDING_CHANGE_LOOPS.with(|p| p.borrow_mut().push(loops.clone()));
            }
        }
        let is_loop = matches!(e.k, E::For(..) | E::While(..));
        if is_loop {
            loops.push(e as *const Expr);
        }
        for c in e.children() {
            visit(c, x, lam, loops, lam_loops, bad);
        }
        if is_loop {
            loops.pop();
        }
    }
    PENDING_CHANGE_LOOPS.with(|p| p.borrow_mut().clear());
    let (mut loops, mut lam_loops, mut bad) = (vec![], None, false);
    for e in root.iter() {
        visit(e, x, lam, &mut loops, &mut lam_loops, &mut bad);
    }
    let Some(ll) = lam_loops else { return false };
    let earlier_in_shared_loop = PENDING_CHANGE_LOOPS.with(|p| p.borrow().iter().any(|cl| cl.iter().any(|l| ll.contains(l))));
    !bad && !earlier_in_shared_loop
}

/// Builtins whose lambda is compiled in place: it uses the variables around it directly.
pub const TAKES_FN: [&str; 11] = ["map", "where", "sort_by", "sort_desc_by", "count", "any", "all", "find", "reduce", "count_by", "group_by"];

/// The `var`s of a function (or lambda, or the top level) that can't be copied into a closure
/// that uses them, because they change later: they live in a cell on the heap, which both use.
#[derive(Default)]
pub struct Cells {
    pub names: std::collections::HashSet<String>,
    /// those a closure assigns to: after a call, a copy may be out of date
    pub changed: std::collections::HashSet<String>,
}

/// Find them by name: too many is slower, but never wrong.
pub fn cells(root: &[Expr]) -> Cells {
    let (mut vars, mut in_place, mut lambdas): (Vec<String>, Vec<*const Expr>, Vec<&Expr>) = (vec![], vec![], vec![]);
    for e in root {
        e.walk(&mut |n: &Expr| {
            let (f, args) = match &n.k {
                E::Let(p, true, ..) => return vars.extend(pat_binds(p)),
                E::Pipe(_, f, args) => (f, args),
                E::Call(f, args, _) => (f, args),
                _ => return,
            };
            if matches!(&f.k, E::Name(x) if TAKES_FN.contains(&x.as_str())) {
                in_place.extend(args.iter().filter(|a| matches!(a.k, E::Lambda(..))).map(|a| a as *const Expr));
            }
        });
    }
    let mut out = Cells::default();
    if vars.is_empty() {
        return out;
    }
    fn find<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
        if matches!(e.k, E::Lambda(..)) {
            out.push(e);
        }
        e.children().into_iter().for_each(|c| find(c, out));
    }
    root.iter().for_each(|e| find(e, &mut lambdas));
    for lam in lambdas {
        let E::Lambda(params, body) = &lam.k else { continue };
        if in_place.contains(&(lam as *const Expr)) {
            continue;
        }
        let (mut used, mut set): (Vec<&String>, Vec<String>) = (vec![], vec![]);
        for x in &vars {
            let mut found = false;
            body.walk(&mut |n: &Expr| found |= matches!(&n.k, E::Name(y) if y == x));
            if found && !params.contains(x) {
                used.push(x);
            }
        }
        body.walk(&mut |n: &Expr| {
            if let E::Assign(t, ..) = &n.k {
                let mut t: &Expr = t;
                while let E::Index(o, _) | E::Attr(o, _) = &t.k {
                    t = o;
                }
                if let E::Name(x) = &t.k {
                    set.push(x.clone());
                }
            }
        });
        for x in used {
            if set.contains(x) {
                out.changed.insert(x.clone());
            }
            if !out.names.contains(x) && !var_copy_ok(root, x, lam, body) {
                out.names.insert(x.clone());
            }
        }
    }
    out
}

/// Does `e` use the list `name` only as `name[i]` (reads, and changes of single items), never
/// as a whole value and never rebinding the name? `writes` is set if it changes an item.
pub fn index_only(e: &Expr, name: &str, writes: &mut bool) -> bool {
    let is_name = |x: &Expr| matches!(&x.k, E::Name(n) if n == name);
    match &e.k {
        E::Name(n) => n != name,
        E::Index(o, i) if is_name(o) => index_only(i, name, writes),
        E::Assign(t, _, v) if matches!(&t.k, E::Index(o, _) if is_name(o)) => {
            *writes = true;
            let E::Index(_, i) = &t.k else { unreachable!() };
            index_only(i, name, writes) && index_only(v, name, writes)
        }
        E::Let(p, ..) | E::For(p, ..) if pat_binds(p).iter().any(|n| n == name) => false,
        E::Lambda(ps, _) if ps.iter().any(|p| p == name) => false,
        E::Match(_, arms) if arms.iter().any(|(p, _)| pat_binds(p).iter().any(|n| n == name)) => false,
        _ => e.children().iter().all(|c| index_only(c, name, writes)),
    }
}

/// The names a pattern binds.
pub fn pat_binds(p: &Pat) -> Vec<String> {
    match &p.k {
        P::Bind(n) => vec![n.clone()],
        P::Ctor(_, ps) | P::Tuple(ps) => ps.iter().flat_map(pat_binds).collect(),
        P::List(ps, rest) => {
            let mut v: Vec<String> = ps.iter().flat_map(pat_binds).collect();
            v.extend(rest.iter().filter(|r| *r != "_").cloned());
            v
        }
        P::Guard(p, _) => pat_binds(p),
        _ => vec![],
    }
}

/// A copy of `e` (code in module `mid`) where `lib.x`, for a module imported as `use lib`,
/// becomes the single name "lib.x"; Cx::env_get looks such names up in that module. A use of a
/// generic function gets the name of its copy.
pub fn qualify(p: &Program, mid: usize, e: &Expr) -> Expr {
    copy_code(p, mid, e, &Letters::new())
}

fn copy_code(p: &Program, mid: usize, e: &Expr, letters: &Letters) -> Expr {
    fn go(p: &Program, mid: usize, e: &mut Expr, letters: &Letters) {
        if let E::Let(pat, _, ann, _) = &e.k {
            let new = match ann {
                Some(t) => Some(subst(t, letters)),
                None if !letters.is_empty() && matches!(pat.k, P::Bind(_)) => let_type(p, mid, e, letters),
                None => None,
            };
            let E::Let(_, _, ann, _) = &mut e.k else { unreachable!() };
            *ann = new;
        }
        if let E::Name(x) | E::Attr(_, AttrName::Field(x)) = &mut e.k {
            if let Some(types) = p.targs.get(&(mid, e.line, e.col)) {
                x.push_str(&inst_name(p, types.iter().map(|t| subst(t, letters)).collect()));
            }
        }
        if let E::Attr(obj, AttrName::Field(x)) = &e.k {
            if let E::Name(m) = &obj.k {
                if matches!(p.modules[mid].env.get(m), Some(Val::Module(_))) {
                    e.k = E::Name(format!("{}.{}", m, x));
                    return;
                }
            }
        }
        for c in e.children_mut() {
            go(p, mid, c, letters);
        }
    }
    let mut e = e.clone();
    go(p, mid, &mut e, letters);
    e
}

/// The names e calls or passes as functions. `x.name` counts unless the type checker saw that
/// it reads a field.
pub fn called_names(p: &Program, mid: usize, e: &Expr, out: &mut Vec<String>) {
    e.walk(&mut |n: &Expr| match &n.k {
        E::Call(f, ..) | E::Pipe(_, f, _) => {
            if let E::Name(x) | E::Attr(_, AttrName::Field(x)) = &f.k {
                out.push(x.clone());
            }
        }
        E::Name(x) => out.push(x.clone()), // a function kept in a variable may be called later
        E::Attr(_, AttrName::Field(x)) if !matches!(p.dots.get(&(mid, n.line, n.col)), Some(Some(_))) => out.push(x.clone()),
        _ => {}
    });
}
