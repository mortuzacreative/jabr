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

/// What `name` means in module `mid` (`lib.x` looks in the module imported as lib).
pub fn env_get(p: &Program, mid: usize, name: &str) -> Option<Val> {
    if let Some((m, item)) = name.split_once('.') {
        if let Some(Val::Module(sub)) = p.modules[mid].env.get(m) {
            return p.modules[*sub].env.get(item).cloned();
        }
        return None;
    }
    p.modules[mid].env.get(name).or_else(|| p.globals.get(name)).cloned()
}

/// The user functions reachable from these (module, name) uses, qualified and ready to compile,
/// in a stable order. Functions nothing calls aren't compiled.
pub fn reachable(p: &Program, mut queue: Vec<(usize, String)>) -> Vec<((usize, String), Rc<FnDef>)> {
    let mut defs: HashMap<(usize, String), Rc<FnDef>> = HashMap::new();
    while let Some((id, n)) = queue.pop() {
        let Some(Val::UserFn(d, home)) = env_get(p, id, &n) else { continue };
        let key = (home, d.name.clone());
        if defs.contains_key(&key) {
            continue;
        }
        let mut d = (*d).clone();
        d.body = qualify(p, home, &d.body);
        for (e, _) in d.requires.iter_mut().chain(d.ensures.iter_mut()) {
            *e = qualify(p, home, e);
        }
        let mut names = vec![];
        called_names(p, home, &d.body, &mut names);
        for (e, _) in d.requires.iter().chain(d.ensures.iter()) {
            called_names(p, home, e, &mut names);
        }
        queue.extend(names.into_iter().map(|n| (home, n)));
        defs.insert(key, Rc::new(d));
    }
    let mut out: Vec<_> = defs.into_iter().collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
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
                called_names(p, id, rule, &mut names);
                out.extend(names.into_iter().map(|n| (id, n)));
            }
        }
    }
    out.sort();
    out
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
        T::Name(n) => n.clone(),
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
/// becomes the single name "lib.x"; Cx::env_get looks such names up in that module.
pub fn qualify(p: &Program, mid: usize, e: &Expr) -> Expr {
    fn go(p: &Program, mid: usize, e: &mut Expr) {
        if let E::Attr(obj, AttrName::Field(x)) = &e.k {
            if let E::Name(m) = &obj.k {
                if matches!(p.modules[mid].env.get(m), Some(Val::Module(_))) {
                    e.k = E::Name(format!("{}.{}", m, x));
                    return;
                }
            }
        }
        for c in e.children_mut() {
            go(p, mid, c);
        }
    }
    let mut e = e.clone();
    go(p, mid, &mut e);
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
