//! `jabr prove FILE`: contract proofs with the Z3 theorem prover, natively. The same rules as
//! the interpreter's jabr/prove.py (read its notes there): `ensures`, `requires` at call sites and
//! refinement types are proven for every input when the prover understands the code (ints, bools,
//! records of them, arithmetic, comparisons, if, with, let, calls through contracts), shown as
//! failing with a counterexample, or left to runtime checks.
//!
//! Formulas are written as SMT-LIB text and solved by the Z3 library (libz3), loaded when
//! `jabr prove` runs: from $JABR_Z3, from the Python z3-solver package, or from PATH. So the
//! toolchain needs no Z3 to build, and only `jabr prove` needs it to run.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::*;
use crate::error::{Extra, JabrError};
use crate::program::{CtorInfo, Program, TiKind, TypeInfo, Val};

const INT_MIN: &str = "(- 9223372036854775808)";
const INT_MAX: &str = "9223372036854775807";
const TIMEOUT_MS: u32 = 2000;

// ---------- Z3 ----------

#[cfg(windows)]
mod z3lib {
    use std::ffi::{c_char, c_void, CStr, CString};

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    type MkConfig = unsafe extern "C" fn() -> *mut c_void;
    type MkContext = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type EvalSmt = unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char;

    pub struct Z3 {
        ctx: *mut c_void,
        eval: EvalSmt,
    }

    fn candidates() -> Vec<String> {
        let mut out = vec![];
        if let Ok(p) = std::env::var("JABR_Z3") {
            out.push(p);
        }
        // the Python z3-solver package ships the library
        let py = std::process::Command::new("python")
            .args(["-c", "import z3, os; print(os.path.join(os.path.dirname(z3.__file__), 'lib', 'libz3.dll'))"])
            .output();
        if let Ok(o) = py {
            let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if !p.is_empty() {
                out.push(p);
            }
        }
        out.push("libz3.dll".into());
        out
    }

    impl Z3 {
        pub fn load() -> Result<Z3, String> {
            for path in candidates() {
                let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
                // 0x8: look for the library's own DLLs next to it
                let lib = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0x8) };
                if lib.is_null() {
                    continue;
                }
                let sym = |n: &str| unsafe { GetProcAddress(lib, CString::new(n).unwrap().as_ptr()) };
                let (cfg, ctx, eval) = (sym("Z3_mk_config"), sym("Z3_mk_context"), sym("Z3_eval_smtlib2_string"));
                if cfg.is_null() || ctx.is_null() || eval.is_null() {
                    continue;
                }
                unsafe {
                    let mk_config: MkConfig = std::mem::transmute(cfg);
                    let mk_context: MkContext = std::mem::transmute(ctx);
                    let c = mk_context(mk_config());
                    return Ok(Z3 { ctx: c, eval: std::mem::transmute(eval) });
                }
            }
            Err("jabr prove needs the Z3 library: python -m pip install z3-solver, or set JABR_Z3 to libz3.dll".into())
        }

        /// Run an SMT-LIB script; Z3's answers, one per line.
        pub fn run(&self, script: &str) -> String {
            let text = CString::new(script).unwrap_or_default();
            unsafe { CStr::from_ptr((self.eval)(self.ctx, text.as_ptr())) }.to_string_lossy().into_owned()
        }
    }
}

#[cfg(not(windows))]
mod z3lib {
    pub struct Z3;
    impl Z3 {
        pub fn load() -> Result<Z3, String> {
            Err("native `jabr prove` loads Z3 on Windows only so far; use `python -m jabr prove FILE`".into())
        }
        pub fn run(&self, _script: &str) -> String {
            String::new()
        }
    }
}

pub use z3lib::Z3;

// ---------- symbolic values ----------

#[derive(Clone, Debug)]
enum SV {
    Int(String),
    Bool(String),
    Rec(Rc<TypeInfo>, Vec<(String, SV)>),
    /// a value the prover can't reason about; the text shows a literal (strings) in messages
    Opaque(Option<String>),
}

const OPAQUE: SV = SV::Opaque(None);

fn and(parts: &[String]) -> String {
    match parts.len() {
        0 => "true".into(),
        1 => parts[0].clone(),
        _ => format!("(and {})", parts.join(" ")),
    }
}

fn int_lit(v: i128) -> String {
    if v < 0 {
        format!("(- {})", -v)
    } else {
        v.to_string()
    }
}

fn int_const(t: &str) -> Option<i128> {
    t.parse::<i128>().ok()
}

#[derive(Clone)]
struct State {
    path: Vec<String>,
    complete: bool,
    pure: bool,
}

impl State {
    fn new(complete: bool) -> State {
        State { path: vec![], complete, pure: false }
    }
    fn with_path(&self, c: String) -> State {
        let mut s = self.clone();
        s.path.push(c);
        s
    }
    fn incomplete(&self) -> State {
        let mut s = self.clone();
        s.complete = false;
        s
    }
}

struct Obligation {
    kind: &'static str,
    line: usize,
    col: usize,
    phi: String,
    path: Vec<String>,
    complete: bool,
    desc: String,
    code: &'static str,
    values: Vec<(String, SV)>,
    fname: String,
    text: String,
    alias: String,
}

/// One line of the report: (line, status, what).
pub type Report = Vec<(usize, &'static str, String)>;

struct Prover<'p> {
    p: &'p Program,
    mid: usize,
    /// the module whose names are being resolved (a callee's contract is in its own module)
    cur: usize,
    z3: &'p Z3,
    counter: usize,
    decls: Vec<(String, &'static str)>,
    assumptions: Vec<String>,
    obligations: Vec<Obligation>,
    saw_return: bool,
    report: Report,
    errors: Vec<JabrError>,
    /// functions whose every `ensures` is proven (property tests skip them, as in the interpreter)
    proven_fns: Vec<String>,
}

type Env = HashMap<String, SV>;

/// The functions of the main module whose every `ensures` is proven.
pub fn proven_functions(p: &Program, mid: usize, z3: &Z3) -> Vec<String> {
    prove_all(p, mid, z3).2
}

/// Prove the contracts of the main module. Returns (errors, report).
pub fn prove(p: &Program, mid: usize, z3: &Z3) -> (Vec<JabrError>, Report) {
    let (e, r, _) = prove_all(p, mid, z3);
    (e, r)
}

fn prove_all(p: &Program, mid: usize, z3: &Z3) -> (Vec<JabrError>, Report, Vec<String>) {
    let mut pr = Prover {
        p,
        mid,
        cur: mid,
        z3,
        counter: 0,
        decls: vec![],
        assumptions: vec![],
        obligations: vec![],
        saw_return: false,
        report: vec![],
        errors: vec![],
        proven_fns: vec![],
    };
    for item in &p.modules[mid].items.clone() {
        if let Item::Fn(d) = item {
            pr.prove_fn(d);
        }
    }
    pr.prove_toplevel();
    pr.report.sort_by_key(|r| r.0);
    let file = p.modules[mid].file.clone();
    for e in &mut pr.errors {
        e.file = Some(file.clone());
    }
    (pr.errors, pr.report, pr.proven_fns)
}

impl<'p> Prover<'p> {
    fn new_unit(&mut self) {
        self.decls.clear();
        self.assumptions.clear();
        self.obligations.clear();
        self.saw_return = false;
    }

    fn prove_fn(&mut self, d: &Rc<FnDef>) {
        self.new_unit();
        let mut env = Env::new();
        let mut complete = true;
        for prm in &d.params {
            let (v, cons, ok) = self.symbol(&prm.name, &prm.ty, self.mid);
            env.insert(prm.name.clone(), v);
            self.assumptions.extend(cons);
            complete &= ok;
        }
        for (expr, _) in &d.requires {
            match self.formula(expr, &env, self.mid) {
                Some(phi) => self.assumptions.push(phi),
                None => complete = false,
            }
        }
        let st = State::new(complete);
        let body = self.tr(&d.body, &mut env.clone(), &st);
        let whole = State::new(complete);
        let is_res = matches!(d.ret.as_ref().map(|r| &r.k), Some(T::Res(..)));
        let known = !matches!(body, SV::Opaque(_)) && !self.saw_return && !is_res;
        let mut renv = env.clone();
        renv.insert("result".into(), body.clone());
        // shown in this order in errors: the parameters, then the result
        let mut shown: Vec<(String, SV)> = d.params.iter().map(|p| (p.name.clone(), env[&p.name].clone())).collect();
        shown.push(("result".into(), body.clone()));
        if known {
            if let Some(r) = &d.ret {
                let what = format!("return value of fn {}", d.name);
                self.refinement(r, self.mid, &body, d.line, d.col, &whole, &what, shown.clone());
            }
        }
        for (expr, text) in &d.ensures {
            let desc = format!("fn {}: ensures {}", d.name, text);
            let phi = if known { self.formula(expr, &renv, self.mid) } else { None };
            match phi {
                None => self.report.push((expr.line, "runtime", desc)),
                Some(phi) => {
                    self.oblige("ensures", expr.line, expr.col, phi, &whole, desc, "E0302", shown.clone(), &d.name, text, "");
                }
            }
        }
        let proven = self.solve();
        if !d.ensures.is_empty() && proven == d.ensures.len() {
            self.proven_fns.push(d.name.clone());
        }
    }

    fn prove_toplevel(&mut self) {
        self.new_unit();
        let mut env = Env::new();
        let mut st = State::new(true);
        let m = &self.p.modules[self.mid];
        let (stmts, tests) = (m.stmts.clone(), m.tests.clone());
        for s in &stmts {
            st = self.statement(s, &mut env, st);
        }
        for t in &tests {
            self.tr(&t.body, &mut env.clone(), &st);
        }
        self.solve();
    }

    // ---------- symbols ----------

    fn fresh(&mut self, base: &str) -> String {
        self.counter += 1;
        format!("{}#{}", base, self.counter)
    }

    fn declare(&mut self, name: &str, sort: &'static str) -> String {
        let q = format!("|{}|", name.replace('|', "_"));
        self.decls.push((q.clone(), sort));
        q
    }

    /// Follow aliases: (record type or primitive name, refinements [(expr, text, module, alias)]).
    fn resolve(&self, te: &TypeExpr, module: usize) -> (Option<Result<Rc<TypeInfo>, String>>, Vec<(Expr, String, usize, String)>) {
        let mut refines = vec![];
        let (mut te, mut module) = (te.clone(), module);
        loop {
            let T::Name(n) = &te.k else { return (None, refines) };
            if ["int", "bool", "float", "str", "none", "bytes", "any"].contains(&n.as_str()) {
                return (Some(Err(n.clone())), refines);
            }
            let Some(ti) = self.p.modules[module].types.get(n).or_else(|| self.p.prelude_types.get(n)).cloned() else {
                return (None, refines);
            };
            match &ti.kind {
                TiKind::Alias(base, refine) => {
                    if let Some((e, text)) = refine {
                        refines.push((e.clone(), text.clone(), ti.module, ti.name.clone()));
                    }
                    te = base.clone();
                    module = ti.module;
                }
                _ => return (Some(Ok(ti)), refines),
            }
        }
    }

    /// A symbolic value of a written type: (value, constraints, complete).
    fn symbol(&mut self, name: &str, te: &TypeExpr, module: usize) -> (SV, Vec<String>, bool) {
        let (base, refines) = self.resolve(te, module);
        let mut cons = vec![];
        let mut complete = true;
        let v = match base {
            Some(Err(n)) if n == "int" => {
                let q = self.declare(name, "Int");
                cons.push(format!("(>= {} {})", q, INT_MIN));
                cons.push(format!("(<= {} {})", q, INT_MAX));
                SV::Int(q)
            }
            Some(Err(n)) if n == "bool" => SV::Bool(self.declare(name, "Bool")),
            Some(Ok(ti)) if matches!(ti.kind, TiKind::Record(_)) => {
                let TiKind::Record(fields) = &ti.kind else { unreachable!() };
                let mut fs = vec![];
                for (fname, ftype) in fields.clone() {
                    let (fv, fc, fok) = self.symbol(&format!("{}.{}", name, fname), &ftype, ti.module);
                    fs.push((fname, fv));
                    cons.extend(fc);
                    complete &= fok;
                }
                SV::Rec(ti.clone(), fs)
            }
            _ => return (OPAQUE, cons, complete),
        };
        for (expr, _, rmod, _) in refines {
            let env: Env = [("it".to_string(), v.clone())].into_iter().collect();
            match self.formula(&expr, &env, rmod) {
                Some(phi) => cons.push(phi),
                None => complete = false,
            }
        }
        (v, cons, complete)
    }

    // ---------- translation ----------

    fn formula(&mut self, expr: &Expr, env: &Env, module: usize) -> Option<String> {
        match self.pure(expr, env, module) {
            SV::Bool(b) => Some(b),
            _ => None,
        }
    }

    fn pure(&mut self, expr: &Expr, env: &Env, module: usize) -> SV {
        let saved = self.cur;
        self.cur = module;
        let st = State { path: vec![], complete: true, pure: true };
        let v = self.tr(expr, &mut env.clone(), &st);
        self.cur = saved;
        v
    }

    fn statement(&mut self, s: &Expr, env: &mut Env, st: State) -> State {
        match &s.k {
            E::Let(pat, mutable, _, value) => {
                let v = self.tr(value, env, &st);
                let v = if *mutable { OPAQUE } else { v };
                match &pat.k {
                    P::Bind(n) => {
                        env.insert(n.clone(), v);
                    }
                    _ => {
                        for n in pat.names() {
                            env.insert(n, OPAQUE);
                        }
                    }
                }
                st
            }
            E::If(cond, then, None) if matches!(&then.k, E::Block(items) if matches!(items.last().map(|x| &x.k), Some(E::Return(_)))) => {
                // a guard: `if bad` + `return` means `not bad` afterwards
                let c = self.tr(cond, env, &st);
                if let SV::Bool(c) = c {
                    self.tr(then, &mut env.clone(), &st.with_path(c.clone()));
                    return st.with_path(format!("(not {})", c));
                }
                self.tr(then, &mut env.clone(), &st.incomplete());
                st.incomplete()
            }
            _ => {
                self.tr(s, env, &st);
                let mut has_return = false;
                s.walk(&mut |n: &Expr| has_return |= matches!(n.k, E::Return(_)));
                if !matches!(s.k, E::Return(_)) && has_return {
                    st.incomplete()
                } else {
                    st
                }
            }
        }
    }

    fn tr(&mut self, e: &Expr, env: &mut Env, st: &State) -> SV {
        match &e.k {
            E::Lit(Lit::Bool(b)) => SV::Bool(b.to_string()),
            E::Lit(Lit::Int(v)) => SV::Int(int_lit(*v)),
            E::Lit(Lit::Str(s)) => SV::Opaque(Some(format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"")))),
            E::Lit(_) => OPAQUE,
            E::Name(n) => env.get(n).cloned().unwrap_or(OPAQUE),
            E::Attr(obj, AttrName::Field(name)) => {
                let o = self.tr(obj, env, st);
                if let SV::Rec(_, fs) = &o {
                    if let Some((_, v)) = fs.iter().find(|(f, _)| f == name) {
                        return v.clone();
                    }
                }
                if let Some(Val::UserFn(d, m)) = self.lookup_fn(name, env) {
                    if d.called_by_dot() {
                        return self.call_user(&d, m, vec![Some(o)], e, st); // `x.f` calls f(x)
                    }
                }
                OPAQUE
            }
            E::Unary(op, x) => {
                let v = self.tr(x, env, st);
                match (op.as_str(), v) {
                    ("-", SV::Int(t)) => SV::Int(format!("(- {})", t)),
                    ("not", SV::Bool(t)) => SV::Bool(format!("(not {})", t)),
                    _ => OPAQUE,
                }
            }
            E::Binary(op, l, r) => self.binary(op, l, r, env, st),
            E::If(cond, then, els) => {
                let c = self.tr(cond, env, st);
                let SV::Bool(c) = c else {
                    self.tr(then, &mut env.clone(), &st.incomplete());
                    if let Some(x) = els {
                        self.tr(x, &mut env.clone(), &st.incomplete());
                    }
                    return OPAQUE;
                };
                let t = self.tr(then, &mut env.clone(), &st.with_path(c.clone()));
                let Some(x) = els else { return OPAQUE };
                let f = self.tr(x, &mut env.clone(), &st.with_path(format!("(not {})", c)));
                ite(&c, &t, &f)
            }
            E::With(obj, ups) => {
                let o = self.tr(obj, env, st);
                let vals: Vec<(String, SV)> = ups.iter().map(|(n, v)| (n.clone(), self.tr(v, env, st))).collect();
                let SV::Rec(ti, mut fs) = o else { return OPAQUE };
                let decl = match &ti.kind {
                    TiKind::Record(f) => f.clone(),
                    _ => vec![],
                };
                for ((n, v), (_, vexpr)) in vals.iter().zip(ups) {
                    if let Some((_, ft)) = decl.iter().find(|(f, _)| f == n) {
                        let what = format!("field '{}' of {}", n, ti.name);
                        self.refinement(ft, ti.module, v, vexpr.line, vexpr.col, st, &what, vec![(n.clone(), v.clone())]);
                    }
                    if let Some(slot) = fs.iter_mut().find(|(f, _)| f == n) {
                        slot.1 = v.clone();
                    }
                }
                SV::Rec(ti, fs)
            }
            E::Call(f, args, kwargs) => self.call(e, f, args, kwargs, env, st),
            E::Pipe(left, f, args) => {
                let mut vals = vec![self.tr(left, env, st)];
                vals.extend(args.iter().map(|a| self.tr(a, env, st)).collect::<Vec<_>>());
                if let E::Name(n) = &f.k {
                    let target = self.lookup_fn(n, env);
                    return self.apply(target, vals, e, st);
                }
                self.tr(f, env, st);
                OPAQUE
            }
            E::Block(items) => {
                let mut env2 = env.clone();
                let mut last = OPAQUE;
                let mut st = st.clone();
                for (i, s) in items.iter().enumerate() {
                    let is_last = i + 1 == items.len();
                    let stmt = matches!(s.k, E::Let(..) | E::For(..) | E::While(..) | E::Assign(..) | E::Return(..))
                        || (matches!(s.k, E::If(..)) && !is_last);
                    if stmt {
                        st = self.statement(s, &mut env2, st);
                        last = OPAQUE;
                    } else {
                        last = self.tr(s, &mut env2, &st);
                    }
                }
                last
            }
            E::Return(v) => {
                self.saw_return = true;
                if let Some(x) = v {
                    self.tr(x, env, st);
                }
                OPAQUE
            }
            E::For(pat, iter, body) => {
                self.tr(iter, env, st);
                let mut env2 = env.clone();
                for n in pat.names() {
                    env2.insert(n, OPAQUE);
                }
                self.tr(body, &mut env2, &st.incomplete());
                OPAQUE
            }
            E::While(c, b) => {
                self.tr(c, &mut env.clone(), &st.incomplete());
                self.tr(b, &mut env.clone(), &st.incomplete());
                OPAQUE
            }
            E::Match(subject, arms) => {
                self.tr(subject, env, st);
                for (pat, body) in arms {
                    let mut env2 = env.clone();
                    for n in pat.names() {
                        env2.insert(n, OPAQUE);
                    }
                    self.tr(body, &mut env2, &st.incomplete());
                }
                OPAQUE
            }
            E::Assign(_, _, v) => {
                self.tr(v, env, st);
                OPAQUE
            }
            E::Let(..) => {
                self.statement(e, env, st.clone());
                OPAQUE
            }
            E::Lambda(params, body) => {
                let mut env2 = env.clone();
                for p in params {
                    env2.insert(p.clone(), OPAQUE);
                }
                self.tr(body, &mut env2, &st.incomplete());
                OPAQUE
            }
            _ => {
                // strings, lists, maps, tuples, indexing, `?`: look inside for calls; the value is opaque
                for c in e.children() {
                    self.tr(c, env, st);
                }
                OPAQUE
            }
        }
    }

    fn binary(&mut self, op: &str, l: &Expr, r: &Expr, env: &mut Env, st: &State) -> SV {
        let a = self.tr(l, env, st);
        let b = self.tr(r, env, st);
        if op == "and" || op == "or" {
            return match (&a, &b) {
                (SV::Bool(x), SV::Bool(y)) => SV::Bool(format!("({} {} {})", op, x, y)),
                _ => OPAQUE,
            };
        }
        if op == "==" || op == "!=" {
            return match equal(&a, &b) {
                Some(eq) if op == "==" => SV::Bool(eq),
                Some(eq) => SV::Bool(format!("(not {})", eq)),
                None => OPAQUE,
            };
        }
        let (SV::Int(x), SV::Int(y)) = (&a, &b) else { return OPAQUE };
        match op {
            "+" | "-" | "*" => SV::Int(format!("({} {} {})", op, x, y)),
            // Z3's mod matches Jabr's only for a positive divisor
            "%" => match int_const(y) {
                Some(k) if k > 0 => SV::Int(format!("(mod {} {})", x, y)),
                _ => OPAQUE,
            },
            "<" | "<=" | ">" | ">=" => SV::Bool(format!("({} {} {})", op, x, y)),
            _ => OPAQUE,
        }
    }

    // ---------- calls ----------

    fn lookup_fn(&self, name: &str, env: &Env) -> Option<Val> {
        if env.contains_key(name) {
            return None; // a local value (maybe a lambda): unknown
        }
        self.p.modules[self.cur].env.get(name).or_else(|| self.p.globals.get(name)).cloned()
    }

    fn call(&mut self, e: &Expr, f: &Expr, args: &[Expr], kwargs: &[(String, Expr)], env: &mut Env, st: &State) -> SV {
        let mut vals: Vec<SV> = args.iter().map(|a| self.tr(a, env, st)).collect();
        let kws: Vec<(String, SV)> = kwargs.iter().map(|(k, a)| (k.clone(), self.tr(a, env, st))).collect();
        let target = match &f.k {
            E::Attr(obj, AttrName::Field(name)) => {
                let o = self.tr(obj, env, st);
                if let SV::Rec(_, fs) = &o {
                    if fs.iter().any(|(n, _)| n == name) {
                        return OPAQUE;
                    }
                }
                vals.insert(0, o);
                self.lookup_fn(name, env)
            }
            E::Name(n) => self.lookup_fn(n, env),
            _ => {
                self.tr(f, env, st);
                return OPAQUE;
            }
        };
        if !kws.is_empty() {
            let user = matches!(target, Some(Val::UserFn(..)));
            let names: Vec<String> = match &target {
                Some(Val::UserFn(d, _)) => d.params.iter().map(|p| p.name.clone()).collect(),
                Some(Val::Ctor(c)) => c.fields.iter().map(|(n, _)| n.clone()).collect(),
                _ => return OPAQUE,
            };
            let mut slots: Vec<Option<SV>> = vals.into_iter().map(Some).collect();
            slots.resize(names.len().max(slots.len()), None);
            for (k, v) in kws {
                let Some(i) = names.iter().position(|n| *n == k) else { return OPAQUE };
                slots[i] = Some(v);
            }
            if user {
                let Some(Val::UserFn(d, m)) = target else { unreachable!() };
                return self.call_user(&d, m, slots, e, st);
            }
            if slots.iter().any(|s| s.is_none()) {
                return OPAQUE;
            }
            vals = slots.into_iter().map(|s| s.unwrap()).collect();
        }
        self.apply(target, vals, e, st)
    }

    fn apply(&mut self, target: Option<Val>, args: Vec<SV>, node: &Expr, st: &State) -> SV {
        match target {
            Some(Val::UserFn(d, m)) => self.call_user(&d, m, args.into_iter().map(Some).collect(), node, st),
            Some(Val::Ctor(c)) => self.construct(&c, args, node, st),
            Some(Val::Builtin(name)) => match (name.as_str(), args.as_slice()) {
                ("abs", [SV::Int(x)]) => SV::Int(format!("(ite (>= {0} 0) {0} (- {0}))", x)),
                ("min", [SV::Int(a), SV::Int(b)]) => SV::Int(format!("(ite (<= {0} {1}) {0} {1})", a, b)),
                ("max", [SV::Int(a), SV::Int(b)]) => SV::Int(format!("(ite (>= {0} {1}) {0} {1})", a, b)),
                _ => OPAQUE,
            },
            _ => OPAQUE,
        }
    }

    fn construct(&mut self, c: &Rc<CtorInfo>, args: Vec<SV>, node: &Expr, st: &State) -> SV {
        if args.len() != c.fields.len() {
            return OPAQUE;
        }
        for ((fname, ftype), a) in c.fields.iter().zip(&args) {
            let what = format!("field '{}' of {}", fname, c.name);
            self.refinement(ftype, c.ti.module, a, node.line, node.col, st, &what, vec![(fname.clone(), a.clone())]);
        }
        if matches!(c.ti.kind, TiKind::Record(_)) {
            return SV::Rec(c.ti.clone(), c.fields.iter().map(|(n, _)| n.clone()).zip(args).collect());
        }
        OPAQUE
    }

    fn call_user(&mut self, d: &Rc<FnDef>, module: usize, mut given: Vec<Option<SV>>, node: &Expr, st: &State) -> SV {
        if st.pure || given.len() > d.params.len() {
            return OPAQUE;
        }
        given.resize(d.params.len(), None);
        let mut penv = Env::new();
        let mut args = vec![];
        for (prm, a) in d.params.iter().zip(given) {
            let a = match (a, &prm.default) {
                (Some(a), _) => a,
                (None, Some((e, _))) => self.pure(e, &penv, module),
                (None, None) => return OPAQUE,
            };
            penv.insert(prm.name.clone(), a.clone());
            args.push(a);
        }
        let mut conds = vec![];
        for (prm, a) in d.params.iter().zip(&args) {
            let what = format!("argument '{}' of {}", prm.name, d.name);
            if let Some(phi) = self.refinement(&prm.ty, module, a, node.line, node.col, st, &what, vec![(prm.name.clone(), a.clone())]) {
                conds.push(phi);
            }
        }
        for (expr, text) in &d.requires {
            let desc = format!("call to {}: requires {}", d.name, text);
            match self.formula(expr, &penv, module) {
                None => self.unknown(node.line, &desc),
                Some(phi) => {
                    let vals = d.params.iter().map(|p| (p.name.clone(), penv[&p.name].clone())).collect();
                    self.oblige("requires", node.line, node.col, phi.clone(), st, desc, "E0301", vals, &d.name, text, "");
                    conds.push(phi);
                }
            }
        }
        let Some(ret) = &d.ret else { return OPAQUE };
        if matches!(ret.k, T::Res(..)) {
            return OPAQUE;
        }
        let name = self.fresh(&format!("{}(...)", d.name));
        let (res, cons, _) = self.symbol(&name, ret, module);
        if matches!(res, SV::Opaque(_)) {
            return OPAQUE;
        }
        let mut facts = cons;
        let mut renv = penv.clone();
        renv.insert("result".into(), res.clone());
        for (expr, _) in &d.ensures {
            if let Some(phi) = self.formula(expr, &renv, module) {
                facts.push(phi);
            }
        }
        if !facts.is_empty() {
            let mut guard = st.path.clone();
            guard.extend(conds);
            let fact = and(&facts);
            self.assumptions.push(if guard.is_empty() { fact } else { format!("(=> {} {})", and(&guard), fact) });
        }
        res
    }

    /// An obligation that `value` fits a refinement type; the formula, or None.
    #[allow(clippy::too_many_arguments)]
    fn refinement(&mut self, te: &TypeExpr, module: usize, value: &SV, line: usize, col: usize, st: &State, what: &str, values: Vec<(String, SV)>) -> Option<String> {
        let (_, refines) = self.resolve(te, module);
        let mut result = vec![];
        for (expr, text, rmod, alias) in refines {
            let desc = format!("{}: {} needs {}", what, alias, text);
            let phi = if matches!(value, SV::Opaque(_)) {
                None
            } else {
                let env: Env = [("it".to_string(), value.clone())].into_iter().collect();
                self.formula(&expr, &env, rmod)
            };
            match phi {
                None => {
                    if !st.pure {
                        self.unknown(line, &desc);
                    }
                }
                Some(phi) => {
                    self.oblige("refinement", line, col, phi.clone(), st, desc, "E0303", values.clone(), what, &text, &alias);
                    result.push(phi);
                }
            }
        }
        (!result.is_empty()).then(|| and(&result))
    }

    fn unknown(&mut self, line: usize, desc: &str) {
        self.report.push((line, "runtime", format!("{} (value not known to the prover)", desc)));
    }

    #[allow(clippy::too_many_arguments)]
    fn oblige(&mut self, kind: &'static str, line: usize, col: usize, phi: String, st: &State, desc: String, code: &'static str, values: Vec<(String, SV)>, fname: &str, text: &str, alias: &str) {
        if st.pure {
            return;
        }
        self.obligations.push(Obligation {
            kind,
            line,
            col,
            phi,
            path: st.path.clone(),
            complete: st.complete,
            desc,
            code,
            values,
            fname: fname.into(),
            text: text.into(),
            alias: alias.into(),
        });
    }

    // ---------- solving ----------

    /// Check every pending obligation; returns how many `ensures` were proven.
    fn solve(&mut self) -> usize {
        let mut proven_ensures = 0;
        let obligations = std::mem::take(&mut self.obligations);
        for ob in obligations {
            let mut script = format!("(reset)\n(set-option :timeout {})\n", TIMEOUT_MS);
            for (n, sort) in &self.decls {
                script.push_str(&format!("(declare-const {} {})\n", n, sort));
            }
            for a in self.assumptions.iter().chain(ob.path.iter()) {
                script.push_str(&format!("(assert {})\n", a));
            }
            script.push_str(&format!("(assert (not {}))\n(check-sat)\n", ob.phi));
            let out = self.z3.run(&script);
            let answer = out.lines().next().unwrap_or("").trim().to_string();
            if answer == "unsat" {
                self.report.push((ob.line, "proven", ob.desc.clone()));
                if ob.kind == "ensures" {
                    proven_ensures += 1;
                }
            } else if answer == "sat" && ob.complete {
                self.report.push((ob.line, "fails", ob.desc.clone()));
                // the counterexample's values (asked only now: get-value after unsat is an error)
                let mut terms = vec![];
                for (_, v) in &ob.values {
                    collect_terms(v, &mut terms);
                }
                let model = if terms.is_empty() {
                    vec![]
                } else {
                    let out = self.z3.run(&format!("{}(get-value ({}))\n", script, terms.join(" ")));
                    parse_values(out.splitn(2, '\n').nth(1).unwrap_or(""))
                };
                let mut at = 0;
                let values: Vec<(String, String)> = ob.values.iter().map(|(k, v)| (k.clone(), show_value(v, &model, &mut at))).collect();
                self.errors.push(self.error(&ob, values));
            } else {
                let why = if answer == "sat" { "might fail, but only in cases the prover can't fully see" } else { "undecided" };
                self.report.push((ob.line, "runtime", format!("{} ({})", ob.desc, why)));
            }
        }
        proven_ensures
    }

    fn error(&self, ob: &Obligation, values: Vec<(String, String)>) -> JabrError {
        let (msg, fix) = match ob.kind {
            "requires" => (
                format!("requires failed for fn {}: {}", ob.fname, ob.text),
                format!("the caller must make sure `{}` holds, e.g. check it with an `if` first", ob.text),
            ),
            "ensures" => (
                format!("fn {} can break its contract: ensures {}", ob.fname, ob.text),
                "for the values shown, the body returns a result that breaks the contract; fix the body or the contract".to_string(),
            ),
            _ => (
                format!("{}: the value can break {} (needs `{}`)", ob.fname, ob.alias, ob.text),
                format!("make sure `{}` holds for this value", ob.text),
            ),
        };
        let mut e = JabrError::new(msg, ob.line, ob.col, ob.code).with_fix(Some(fix));
        e.extra = vec![("values".into(), Extra::Values(values)), ("found_by".into(), Extra::Text("proof (Z3), before running".into()))];
        e
    }
}

fn equal(a: &SV, b: &SV) -> Option<String> {
    match (a, b) {
        (SV::Int(x), SV::Int(y)) | (SV::Bool(x), SV::Bool(y)) => Some(format!("(= {} {})", x, y)),
        (SV::Rec(ta, fa), SV::Rec(tb, fb)) if Rc::ptr_eq(ta, tb) => {
            let mut parts = vec![];
            for ((_, x), (_, y)) in fa.iter().zip(fb) {
                parts.push(equal(x, y)?);
            }
            Some(and(&parts))
        }
        _ => None,
    }
}

fn ite(c: &str, t: &SV, f: &SV) -> SV {
    match (t, f) {
        (SV::Int(x), SV::Int(y)) => SV::Int(format!("(ite {} {} {})", c, x, y)),
        (SV::Bool(x), SV::Bool(y)) => SV::Bool(format!("(ite {} {} {})", c, x, y)),
        (SV::Rec(ta, fa), SV::Rec(tb, fb)) if Rc::ptr_eq(ta, tb) => {
            let fs = fa.iter().zip(fb).map(|((n, x), (_, y))| (n.clone(), ite(c, x, y))).collect();
            SV::Rec(ta.clone(), fs)
        }
        _ => OPAQUE,
    }
}

fn collect_terms(v: &SV, out: &mut Vec<String>) {
    match v {
        SV::Int(t) | SV::Bool(t) => out.push(t.clone()),
        SV::Rec(_, fs) => fs.iter().for_each(|(_, x)| collect_terms(x, out)),
        SV::Opaque(_) => {}
    }
}

/// The values in Z3's answer to (get-value (t1 t2 ...)): `((t1 v1) (t2 v2))`, in order.
fn parse_values(text: &str) -> Vec<String> {
    // split into s-expressions, then take the second element of each pair
    fn parse(chars: &[char], i: &mut usize) -> Sx {
        while *i < chars.len() && chars[*i].is_whitespace() {
            *i += 1;
        }
        if *i < chars.len() && chars[*i] == '(' {
            *i += 1;
            let mut items = vec![];
            loop {
                while *i < chars.len() && chars[*i].is_whitespace() {
                    *i += 1;
                }
                if *i >= chars.len() || chars[*i] == ')' {
                    *i += 1;
                    return Sx::List(items);
                }
                items.push(parse(chars, i));
            }
        }
        let start = *i;
        if *i < chars.len() && chars[*i] == '|' {
            *i += 1;
            while *i < chars.len() && chars[*i] != '|' {
                *i += 1;
            }
            *i += 1;
        } else {
            while *i < chars.len() && !chars[*i].is_whitespace() && chars[*i] != '(' && chars[*i] != ')' {
                *i += 1;
            }
        }
        Sx::Atom(chars[start..*i].iter().collect())
    }
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let Sx::List(pairs) = parse(&chars, &mut i) else { return vec![] };
    pairs
        .into_iter()
        .map(|p| match p {
            Sx::List(mut kv) if kv.len() == 2 => value_text(&kv.remove(1)),
            _ => "?".into(),
        })
        .collect()
}

enum Sx {
    Atom(String),
    List(Vec<Sx>),
}

/// A model value as Jabr shows it: `5`, `-3`, `true`.
fn value_text(v: &Sx) -> String {
    match v {
        Sx::Atom(a) => a.clone(),
        Sx::List(items) => match items.as_slice() {
            [Sx::Atom(m), Sx::Atom(n)] if m == "-" => format!("-{}", n),
            _ => "?".into(),
        },
    }
}

fn show_value(v: &SV, model: &[String], at: &mut usize) -> String {
    match v {
        SV::Rec(ti, fs) => {
            let parts: Vec<String> = fs.iter().map(|(k, x)| format!("{}: {}", k, show_value(x, model, at))).collect();
            format!("{}({})", ti.name, parts.join(", "))
        }
        SV::Opaque(None) => "?".into(),
        SV::Opaque(Some(text)) => text.clone(),
        SV::Int(_) | SV::Bool(_) => {
            let s = model.get(*at).cloned().unwrap_or_else(|| "?".into());
            *at += 1;
            s
        }
    }
}
