//! Native code generation with Cranelift (JIT): Jabr compiled to machine code in memory.
//!
//! Supported natively: int, float, bool, str and lists ([T], nested too); arithmetic with the
//! same 64-bit overflow checks as the interpreter; comparisons; functions and recursion;
//! let/var; if/else; while; `for` over range(...), lists and strings; `print` and string
//! interpolation; string and list builtins; pipelines (map, where, any, all, count, sum,
//! reduce, sort_by, ...) which are compiled to plain loops with the lambda inlined; and
//! contracts (`requires`, `ensures`, refinement types) checked at runtime.
//!
//! Anything else is reported as "not supported natively yet" (E0801) instead of being
//! compiled wrongly; the interpreter still runs those programs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, BlockArg, FuncRef, InstBuilder, InstructionData, MemFlags, Opcode, Signature, TrapCode, Type, Value, ValueDef};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_object::{ObjectBuilder, ObjectModule};
use cranelift_module::{default_libcall_names, DataDescription, DataId, FuncId, Linkage, Module};

use crate::ast::*;
use crate::error::JabrError;
use crate::lower::{called_names, index_only, let_name, pat_binds, qualify, var_copy_ok, AT_SITE};
use crate::program::{builtin_effects, effect_bits, Program, TiKind, TypeInfo, Val};
use crate::rt;

/// Nested calls allowed before reporting a stack overflow (E0711).
pub const MAX_DEPTH: i64 = 100_000;

// Field offsets in rt::JList.
const LIST_LEN: i32 = 0;
const LIST_DATA: i32 = 16;
const LIST_SHARED: i32 = 24;

/// A record or sum type, compared by identity.
#[derive(Clone)]
struct TI(Rc<TypeInfo>);

impl PartialEq for TI {
    fn eq(&self, o: &Self) -> bool {
        Rc::ptr_eq(&self.0, &o.0)
    }
}

impl std::fmt::Debug for TI {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0.name)
    }
}

#[derive(Clone, PartialEq, Debug)]
enum NT {
    Int,
    Float,
    Bool,
    Str,
    List(Box<NT>),
    Rec(TI),
    Sum(TI),
    Tuple(Vec<NT>),
    /// `{K: V}`: an insertion-ordered map (rt::JMap).
    Map(Box<NT>, Box<NT>),
    /// `T?`: 0 for none, otherwise a pointer to a one-field box.
    Opt(Box<NT>),
    /// `T ! E`: a one-field object, tag 0 = Ok(value), tag 1 = Err(error).
    Res(Box<NT>, Box<NT>),
    /// A function value: parameter types and result type. A pointer to a closure object
    /// (see make_closure): field 0 is the code, field 1 the name shown by print, then the
    /// captured values. The code takes the closure itself as an extra first argument.
    Fn(Vec<NT>, Box<NT>),
    None,
    /// Never finishes normally (`return`, `panic`); as a list item type: not known yet (`[]`).
    Never,
}

impl NT {
    fn list(t: NT) -> NT {
        NT::List(Box::new(t))
    }
    /// `T?`; there's no `T??`: an optional that may be missing is still just `T?`.
    fn opt(t: NT) -> NT {
        match t {
            NT::Opt(_) => t,
            t => NT::Opt(Box::new(t)),
        }
    }
    fn item(&self) -> NT {
        if let NT::List(t) = self {
            (**t).clone()
        } else {
            NT::Never
        }
    }
    fn is_list(&self) -> bool {
        matches!(self, NT::List(_))
    }
    /// Lists and maps can be changed in place through a `var`, so they copy on write.
    fn is_container(&self) -> bool {
        matches!(self, NT::List(_) | NT::Map(..))
    }
    fn is_num(&self) -> bool {
        matches!(self, NT::Int | NT::Float)
    }
    fn is_obj(&self) -> bool {
        matches!(self, NT::Rec(_) | NT::Sum(_) | NT::Tuple(_) | NT::Res(..))
    }
}

fn clif(t: &NT) -> Type {
    match t {
        NT::Float => types::F64,
        NT::Bool => types::I8,
        _ => types::I64,
    }
}

fn has_value(t: &NT) -> bool {
    matches!(t, NT::Int | NT::Float | NT::Bool | NT::Str | NT::List(_) | NT::Rec(_) | NT::Sum(_) | NT::Tuple(_) | NT::Opt(_) | NT::Res(..) | NT::Map(..) | NT::Fn(..))
}

/// The type of a value that's kept: `none` alone is an optional that's always empty.
fn held(t: NT) -> NT {
    if t == NT::None {
        NT::opt(NT::Never)
    } else {
        t
    }
}

/// Always none?
fn only_none(t: &NT) -> bool {
    matches!(t, NT::None) || matches!(t, NT::Opt(x) if **x == NT::Never)
}

fn join(a: &NT, b: &NT) -> NT {
    match (a, b) {
        (NT::Never, x) | (x, NT::Never) => x.clone(),
        (x, y) if x == y => x.clone(),
        (NT::Int, NT::Float) | (NT::Float, NT::Int) => NT::Float,
        (NT::List(x), NT::List(y)) => NT::list(join(x, y)),
        (NT::Tuple(x), NT::Tuple(y)) if x.len() == y.len() => NT::Tuple(x.iter().zip(y).map(|(a, b)| join(a, b)).collect()),
        (NT::Map(a, b), NT::Map(c, d)) => NT::Map(Box::new(join(a, c)), Box::new(join(b, d))),
        (NT::Opt(x), NT::Opt(y)) => NT::opt(join(x, y)),
        (NT::Opt(x), NT::None) | (NT::None, NT::Opt(x)) => NT::Opt(x.clone()),
        (NT::Opt(x), y) | (y, NT::Opt(x)) => NT::opt(join(x, y)),
        (NT::None, y) | (y, NT::None) if has_value(y) => NT::opt(y.clone()),
        (NT::Res(a, b), NT::Res(c, d)) => NT::Res(Box::new(join(a, c)), Box::new(join(b, d))),
        _ => NT::None,
    }
}

/// t with its unknown parts (the items of `[]`) as they are in x, a value used with it.
/// Nothing else changes, so a value of type t already is one of the new type.
fn filled(t: &NT, x: &NT) -> NT {
    match (t, x) {
        (NT::Never, x) => held(x.clone()),
        (NT::List(a), NT::List(b)) => NT::list(filled(a, b)),
        (NT::Tuple(a), NT::Tuple(b)) if a.len() == b.len() => NT::Tuple(a.iter().zip(b).map(|(a, b)| filled(a, b)).collect()),
        (NT::Map(a, b), NT::Map(c, d)) => NT::Map(Box::new(filled(a, c)), Box::new(filled(b, d))),
        (NT::Opt(a), NT::Opt(b)) => NT::opt(filled(a, b)),
        (NT::Opt(a), b) if *b != NT::None => NT::opt(filled(a, b)),
        (NT::Res(a, b), NT::Res(c, d)) => NT::Res(Box::new(filled(a, c)), Box::new(filled(b, d))),
        _ => t.clone(),
    }
}

/// A refinement rule on a parameter or return type.
#[derive(Clone)]
struct Refine {
    expr: Expr,
    text: String,
    alias: String,
    base: String,
    /// the module of the type: names in the rule mean what they mean there
    module: usize,
    /// where the refined value is inside the checked one (empty: it's the value itself)
    path: Vec<Step>,
}

/// One step from a value to a part of it: list items, map keys and values, an optional's value,
/// an Ok (0) or Err (1) value, a tuple's field.
#[derive(Clone, Copy)]
enum Step {
    Item,
    Key,
    Val,
    Some,
    Tag(i64),
    Field(usize),
}

impl Refine {
    fn inside(mut self, step: Step) -> Self {
        self.path.insert(0, step);
        self
    }
}

/// How a closure holds a variable from around it.
#[derive(Clone, Copy, PartialEq)]
enum Cap {
    Copy,
    /// the address of its cell (see lower::cells); true if a closure changes it
    Cell(bool),
}

/// Code for a function value, compiled after the function that makes it.
struct Pending {
    id: FuncId,
    module: usize,
    params: Vec<(String, NT)>,
    ret: NT,
    /// captured names and types, stored in the closure from field 2 on
    caps: Vec<(String, NT, Cap)>,
    /// the lambda body, or the user function this wrapper calls
    body: Result<Expr, Rc<FnInfo>>,
}

struct FnInfo {
    id: FuncId,
    params: Vec<NT>,
    names: Vec<String>,
    refines: Vec<Vec<Refine>>,
    ret: NT,
    ret_refines: Vec<Refine>,
    def: Rc<FnDef>,
    /// the module the function is defined in: names in its body resolve there
    module: usize,
}

struct Cx<'p, M: Module> {
    p: &'p Program,
    mid: usize,
    module: M,
    /// compiled functions by (module, name)
    fns: HashMap<(usize, String), Rc<FnInfo>>,
    rt: HashMap<&'static str, FuncId>,
    depth: DataId,
    gc_flag: DataId,
    /// top-level variables that functions use: their place in `globals_data`, their type (once
    /// the top level is compiled) and whether they're `var`s
    globals: HashMap<(usize, String), (usize, Option<NT>, bool)>,
    /// the ones that functions change
    assigned: HashSet<(usize, String)>,
    globals_data: DataId,
    /// rt::SITE: the message id of the last indirect call's place
    site: DataId,
    /// rt::CALL_NAMES: the running function at each depth
    call_names: DataId,
    strings: HashMap<String, DataId>,
    messages: Vec<String>,
    errors: Vec<JabrError>,
    file: String,
    descs: Vec<rt::ObjDesc>,
    /// Lambda bodies and function wrappers waiting to be compiled (see make_closure).
    pending: Vec<Pending>,
    /// The wrapper that lets each user function be used as a value.
    wrappers: HashMap<(usize, String), FuncId>,
    /// lambdas made so far (for unique names)
    lambdas: usize,
    /// compiling for property tests (props.rs)
    props_mode: bool,
    desc_index: HashMap<String, usize>,
}

impl<'p, M: Module> Cx<'p, M> {
    /// Type descriptor passed to the runtime: low 3 bits = kind, the rest says more.
    fn desc(&mut self, t: &NT) -> i64 {
        match t {
            NT::Int => 1,
            NT::Float => 2,
            NT::Bool => 3,
            NT::Str => 4,
            NT::List(x) => 5 | (self.desc(x) << 3),
            NT::Rec(ti) | NT::Sum(ti) => {
                let key = format!("ti:{:p}", Rc::as_ptr(&ti.0));
                if let Some(i) = self.desc_index.get(&key) {
                    return 6 | ((*i as i64) << 3);
                }
                let idx = self.descs.len();
                self.desc_index.insert(key, idx); // registered first, so recursive types work
                self.descs.push(rt::ObjDesc { name: ti.0.name.clone(), style: 0, variants: vec![] });
                let variants: Vec<(String, Vec<(String, TypeExpr)>)> = match &ti.0.kind {
                    TiKind::Record(f) => vec![(ti.0.name.clone(), f.clone())],
                    TiKind::Sum(v) => v.clone(),
                    TiKind::Alias(..) => vec![],
                };
                let ti_module = ti.0.module;
                let mut out = vec![];
                for (vname, fields) in variants {
                    let mut names = vec![];
                    let mut ds = vec![];
                    for (fname, fte) in fields {
                        names.push(fname);
                        let r = self.resolve_in(&fte, ti_module);
                        ds.push(match r {
                            Some((nt, _)) => self.desc(&nt),
                            None => 0,
                        });
                    }
                    out.push((vname, names, ds));
                }
                self.descs[idx].variants = out;
                6 | ((idx as i64) << 3)
            }
            NT::Tuple(items) => {
                let ds: Vec<i64> = items.iter().map(|x| self.desc(x)).collect();
                let key = format!("tuple:{:?}", ds);
                if let Some(i) = self.desc_index.get(&key) {
                    return 6 | ((*i as i64) << 3);
                }
                let idx = self.descs.len();
                self.desc_index.insert(key, idx);
                let names = vec![String::new(); ds.len()];
                self.descs.push(rt::ObjDesc { name: String::new(), style: 1, variants: vec![(String::new(), names, ds)] });
                6 | ((idx as i64) << 3)
            }
            NT::Opt(x) => 7 | (self.desc(x) << 3),
            NT::Fn(..) => {
                // every function value prints as <fn NAME>, so one descriptor serves them all
                if let Some(i) = self.desc_index.get("fn") {
                    return 6 | ((*i as i64) << 3);
                }
                let idx = self.descs.len();
                self.desc_index.insert("fn".into(), idx);
                self.descs.push(rt::ObjDesc { name: "fn".into(), style: 4, variants: vec![(String::new(), vec![], vec![])] });
                6 | ((idx as i64) << 3)
            }
            NT::Map(k, v) => {
                let (kd, vd) = (self.desc(k), self.desc(v));
                let key = format!("map:{}:{}", kd, vd);
                if let Some(i) = self.desc_index.get(&key) {
                    return 6 | ((*i as i64) << 3);
                }
                let idx = self.descs.len();
                self.desc_index.insert(key, idx);
                let variants = vec![(String::new(), vec!["key".to_string(), "value".to_string()], vec![kd, vd])];
                self.descs.push(rt::ObjDesc { name: "map".into(), style: 3, variants });
                6 | ((idx as i64) << 3)
            }
            NT::Res(ok, er) => {
                let (od, ed) = (self.desc(ok), self.desc(er));
                let key = format!("res:{}:{}", od, ed);
                if let Some(i) = self.desc_index.get(&key) {
                    return 6 | ((*i as i64) << 3);
                }
                let idx = self.descs.len();
                self.desc_index.insert(key, idx);
                let variants = vec![("Ok".to_string(), vec![String::new()], vec![od]), ("Err".to_string(), vec![String::new()], vec![ed])];
                self.descs.push(rt::ObjDesc { name: "Result".into(), style: 2, variants });
                6 | ((idx as i64) << 3)
            }
            _ => 0,
        }
    }

    /// What a name means in module `mid`. A name "lib.x" (see qualify) is item x of the
    /// module imported as lib.
    fn env_get(&self, mid: usize, name: &str) -> Option<Val> {
        crate::lower::env_get(self.p, mid, name)
    }

    /// The compiled user function a name refers to in the current module.
    fn user_fn(&self, name: &str) -> Option<Rc<FnInfo>> {
        match self.env_get(self.mid, name)? {
            Val::UserFn(d, id) => self.fns.get(&(id, d.name.clone() + name.find('<').map_or("", |i| &name[i..]))).cloned(),
            _ => None,
        }
    }

    /// A constructor by name: its type and variant index (0 for a record).
    fn ctor(&self, name: &str) -> Option<(TI, usize)> {
        let v = self.env_get(self.mid, name)?;
        let item = name.rsplit('.').next().unwrap_or(name);
        let ti = match &v {
            Val::Ctor(c) => c.ti.clone(),
            Val::Variant(ti) => ti.clone(),
            _ => return None,
        };
        let idx = match &ti.kind {
            TiKind::Sum(vs) => vs.iter().position(|(n, _)| n == item)?,
            _ => 0,
        };
        Some((TI(ti), idx))
    }

    /// Fields of one variant (or of a record), with native types and refinement rules.
    fn variant_fields(&self, ti: &TI, vidx: usize) -> Option<Vec<(String, NT, Vec<Refine>)>> {
        let fields = match &ti.0.kind {
            TiKind::Record(f) => f.clone(),
            TiKind::Sum(v) => v.get(vidx)?.1.clone(),
            TiKind::Alias(..) => return None,
        };
        fields.iter().map(|(n, te)| self.resolve_in(te, ti.0.module).map(|(t, r)| (n.clone(), t, r))).collect()
    }

    /// Field slots an object of this type has: every variant of a sum type gets the same size.
    fn slots(&self, ti: &TI) -> usize {
        match &ti.0.kind {
            TiKind::Record(f) => f.len(),
            TiKind::Sum(v) => v.iter().map(|(_, f)| f.len()).max().unwrap_or(0),
            TiKind::Alias(..) => 0,
        }
    }

    fn is_record(ti: &TI) -> bool {
        matches!(ti.0.kind, TiKind::Record(_))
    }

    /// Register a runtime error message; returns its id.
    fn msg(&mut self, line: usize, col: usize, code: &str, text: String, fix: Option<String>) -> i64 {
        let text = crate::lower::message(self.p, self.mid, line, col, code, &text, fix);
        self.messages.push(text);
        (self.messages.len() - 1) as i64
    }

    fn string_data(&mut self, s: &str) -> DataId {
        if let Some(id) = self.strings.get(s) {
            return *id;
        }
        let name = format!("jabr_str_{}", self.strings.len());
        let id = self.module.declare_data(&name, Linkage::Local, false, false).expect("declare string");
        let mut desc = DataDescription::new();
        let mut bytes = s.as_bytes().to_vec();
        bytes.push(0); // never empty, so every literal has its own address
        desc.define(bytes.into_boxed_slice());
        self.module.define_data(id, &desc).expect("define string");
        self.strings.insert(s.to_string(), id);
        id
    }

    /// A written type as a native type plus its refinement rules (None if not supported).
    fn resolve(&self, te: &TypeExpr) -> Option<(NT, Vec<Refine>)> {
        self.resolve_in(te, self.mid)
    }

    /// A type written in module `mid`, as a native type with its refinement rules (also those of
    /// the types inside it: `[Pos]`, `Pos?`, ...).
    fn resolve_in(&self, te: &TypeExpr, mid: usize) -> Option<(NT, Vec<Refine>)> {
        let one = |x: &TypeExpr, step: Step| -> Option<(NT, Vec<Refine>)> {
            let (t, rs) = self.resolve_in(x, mid)?;
            Some((t, rs.into_iter().map(|r| r.inside(step)).collect()))
        };
        Some(match &te.k {
            T::Name(n) => match n.as_str() {
                "int" => (NT::Int, vec![]),
                "float" => (NT::Float, vec![]),
                "bool" => (NT::Bool, vec![]),
                "str" => (NT::Str, vec![]),
                "none" => (held(NT::None), vec![]),
                _ => {
                    let ti = self.p.find_type(n, mid)?;
                    match &ti.kind {
                        TiKind::Record(_) => (NT::Rec(TI(ti.clone())), vec![]),
                        TiKind::Sum(_) => (NT::Sum(TI(ti.clone())), vec![]),
                        TiKind::Alias(base, refine) => {
                            let (t, mut refines) = self.resolve_in(base, ti.module)?;
                            if let Some((expr, text)) = refine {
                                refines.push(Refine { module: ti.module, expr: crate::lower::qualify(self.p, ti.module, expr), text: text.clone(), alias: ti.name.clone(), base: crate::lower::fmt_type(base), path: vec![] });
                            }
                            (t, refines)
                        }
                    }
                }
            },
            T::List(x) => {
                let (t, r) = one(x, Step::Item)?;
                (NT::list(t), r)
            }
            T::Opt(x) => {
                let (t, r) = self.resolve_in(x, mid)?;
                if matches!(t, NT::Opt(_)) {
                    return Some((t, r));
                }
                let r = r.into_iter().map(|r| r.inside(Step::Some)).collect();
                (NT::opt(t), r)
            }
            T::Map(k, v) => {
                let ((kt, mut r), (vt, rv)) = (one(k, Step::Key)?, one(v, Step::Val)?);
                r.extend(rv);
                (NT::Map(Box::new(kt), Box::new(vt)), r)
            }
            T::Res(ok, er) => {
                let ((o, mut r), (e, re)) = (one(ok, Step::Tag(0))?, one(er, Step::Tag(1))?);
                r.extend(re);
                (NT::Res(Box::new(o), Box::new(e)), r)
            }
            T::Tuple(items) => {
                let (mut ts, mut rs) = (vec![], vec![]);
                for (i, x) in items.iter().enumerate() {
                    let (t, r) = one(x, Step::Field(i))?;
                    ts.push(t);
                    rs.extend(r);
                }
                (NT::Tuple(ts), rs)
            }
            T::Fn(params, ret) => {
                let mut ps = vec![];
                for x in params {
                    let (t, r) = self.resolve_in(x, mid)?;
                    if !r.is_empty() || !has_value(&t) {
                        return None;
                    }
                    ps.push(t);
                }
                let (r, rr) = self.resolve_in(ret, mid)?;
                if !rr.is_empty() {
                    return None;
                }
                (NT::Fn(ps, Box::new(r)), vec![])
            }
        })
    }
}

/// Where an argument comes from: an expression still to generate, or a value already computed.
enum Src<'e> {
    E(&'e Expr),
    V(Value, NT),
}

type R<T> = Result<T, ()>;

/// Builtins that take a function and are compiled as loops with the function inlined.
/// Builtins that always give a new list or map.
const MAKES_NEW: [&str; 27] = [
    "map", "where", "sort", "sort_desc", "sort_by", "sort_desc_by", "take", "skip", "zip", "enumerate", "flat", "unique", "reverse", "somes",
    "group_by", "count_by", "keys", "values", "items", "to_map", "put", "remove", "split", "lines", "chars", "range", "args",
];

const PIPELINE: [&str; 12] =
    ["map", "where", "any", "all", "count", "reduce", "sort_by", "sort_desc_by", "sum", "find", "group_by", "count_by"];

struct Lp {
    head: cranelift_codegen::ir::Block,
    exit: cranelift_codegen::ir::Block,
    idx: Variable,
    /// for a range: the step; for a list: none (the index goes up by one)
    step: Option<Value>,
}

/// What a loop goes over: a list, or the numbers of range(start, end, step) without making
/// a list of them.
#[derive(Clone, Copy)]
enum Seq {
    L(Value),
    R(Value, Value, Value),
}

/// The size of one list item in bytes: bools are stored as bytes, everything else as words.
fn width(item: &NT) -> i64 {
    if *item == NT::Bool {
        1
    } else {
        8
    }
}

/// The arguments of a call to the built-in range, if `e` is one.
fn range_call(e: &Expr) -> Option<&[Expr]> {
    match &e.k {
        E::Call(f, args, kw) if matches!(&f.k, E::Name(n) if n == "range") && kw.is_empty() && !args.is_empty() && args.len() <= 3 => {
            Some(args)
        }
        _ => None,
    }
}

/// Whose effects the code being compiled may use.
#[derive(Clone)]
enum Who {
    /// the top level and tests: any
    Any,
    /// this function's
    Fn(Rc<FnDef>),
    /// a function value: those of the function that calls it, known when it runs
    Caller,
}

struct Gen<'a, 'p, M: Module> {
    cx: &'a mut Cx<'p, M>,
    b: FunctionBuilder<'a>,
    scopes: Vec<HashMap<String, (Variable, NT, bool)>>,
    info: Option<Rc<FnInfo>>,
    frefs: HashMap<FuncId, FuncRef>,
    toplevel_names: HashSet<String>,
    /// this function's copies of the top-level variables it shares, by (module, name)
    globals: HashMap<(usize, String), Variable>,
    /// variables that live in a cell shared with closures: the variable holding a copy ->
    /// (the cell's address, whether a closure changes it)
    cells: HashMap<u32, (Variable, bool)>,
    cell_names: Option<crate::lower::Cells>,
    /// compiling the top level
    top: bool,
    /// Lists whose length and items pointer were read once before the current loop (see
    /// hoist_lists): name -> (length, items pointer, item type).
    hoisted: HashMap<String, (Value, Value, NT)>,
    /// The code of the function (or top level) being compiled: to see where its `var`s change
    /// (see var_copy_ok).
    root: Rc<Vec<Expr>>,
    /// the loops around the code being compiled: where `break` and `continue` go
    loops: Vec<(cranelift_codegen::ir::Block, cranelift_codegen::ir::Block)>,
    who: Who,
}

impl<'a, 'p, M: Module> Gen<'a, 'p, M> {
    fn unsupported<X>(&mut self, line: usize, col: usize, what: &str) -> R<X> {
        let mut e = JabrError::new(format!("the native backend doesn't support {} yet", what), line, col, "E0801")
            .with_fix(Some("run this program with the interpreter: python -m jabr run FILE".into()));
        e.file = Some(self.cx.p.modules[self.cx.mid].file.clone());
        self.cx.errors.push(e);
        Err(())
    }

    fn fref(&mut self, id: FuncId) -> FuncRef {
        if let Some(f) = self.frefs.get(&id) {
            return *f;
        }
        let f = self.cx.module.declare_func_in_func(id, self.b.func);
        self.frefs.insert(id, f);
        f
    }

    fn rt(&mut self, name: &'static str, args: &[Value]) -> Option<Value> {
        let id = *self.cx.rt.get(name).unwrap_or_else(|| panic!("runtime function {} is declared", name));
        let f = self.fref(id);
        let call = self.b.ins().call(f, args);
        self.b.inst_results(call).first().copied()
    }

    fn rt1(&mut self, name: &'static str, args: &[Value]) -> Value {
        self.rt(name, args).expect("runtime function returns a value")
    }

    fn ic(&mut self, v: i64) -> Value {
        self.b.ins().iconst(types::I64, v)
    }

    /// A type descriptor as a value.
    fn dc(&mut self, t: &NT) -> Value {
        let d = self.cx.desc(t);
        self.ic(d)
    }

    fn obj_new(&mut self, tag: usize, n: usize) -> Value {
        let tg = self.ic(tag as i64);
        let nn = self.ic(n as i64);
        self.rt1("jabr_obj_new", &[tg, nn])
    }

    fn obj_get(&mut self, obj: Value, i: usize, t: &NT) -> Value {
        let bits = self.b.ins().load(types::I64, MemFlags::trusted(), obj, 16 + 8 * i as i32);
        self.from_bits(bits, t)
    }

    fn obj_set(&mut self, obj: Value, i: usize, v: Value, t: &NT) {
        let bits = self.to_bits(v, t);
        self.b.ins().store(MemFlags::trusted(), bits, obj, 16 + 8 * i as i32);
    }

    /// A field of a record or sum-type value (None if it has no such field).
    fn field_of(&mut self, obj: Value, t: &NT, name: &str) -> Option<(Value, NT)> {
        match t {
            NT::Rec(ti) => {
                let fields = self.cx.variant_fields(ti, 0)?;
                let i = fields.iter().position(|(n, _, _)| n == name)?;
                let ft = fields[i].1.clone();
                Some((self.obj_get(obj, i, &ft), ft))
            }
            NT::Sum(ti) => {
                let TiKind::Sum(vs) = &ti.0.kind else { return None };
                let mut places = vec![]; // (variant, field index, type)
                for vidx in 0..vs.len() {
                    let fields = self.cx.variant_fields(ti, vidx)?;
                    let i = fields.iter().position(|(n, _, _)| n == name)?;
                    places.push((vidx, i, fields[i].1.clone()));
                }
                let ft = places.first()?.2.clone();
                let mut v = self.obj_get(obj, places[0].1, &ft);
                if places.iter().any(|p| p.1 != places[0].1) {
                    let tag = self.b.ins().load(types::I64, MemFlags::trusted(), obj, 0);
                    for (vidx, i, _) in &places[1..] {
                        let x = self.obj_get(obj, *i, &ft);
                        let is = self.b.ins().icmp_imm(IntCC::Equal, tag, *vidx as i64);
                        v = self.b.ins().select(is, x, v);
                    }
                }
                Some((v, ft))
            }
            _ => None,
        }
    }

    /// Bind a let/for pattern: a name, `_`, or a tuple of patterns.
    fn bind_pat(&mut self, pat: &Pat, v: Value, t: &NT, mutable: bool) -> R<()> {
        match (&pat.k, t) {
            (P::Bind(n), _) => {
                self.bind(n, v, t.clone(), mutable);
                Ok(())
            }
            (P::Wild, _) => Ok(()),
            (P::Tuple(items), NT::Tuple(ts)) if items.len() == ts.len() => {
                for (i, (p, it)) in items.iter().zip(ts.iter()).enumerate() {
                    let x = self.obj_get(v, i, it);
                    self.bind_pat(p, x, it, mutable)?;
                }
                Ok(())
            }
            (_, NT::Never) => {
                // an item of `[]`: this never runs
                for n in pat_binds(pat) {
                    self.bind(&n, v, NT::Never, mutable);
                }
                Ok(())
            }
            _ => self.unsupported(pat.line, pat.col, "this pattern here"),
        }
    }

    /// Types of the names a pattern binds.
    fn pat_types(&self, pat: &Pat, t: &NT, out: &mut HashMap<String, NT>) {
        match (&pat.k, t) {
            (P::Bind(n), _) => {
                out.insert(n.clone(), t.clone());
            }
            (P::Tuple(items), NT::Tuple(ts)) => {
                for (p, it) in items.iter().zip(ts) {
                    self.pat_types(p, it, out);
                }
            }
            (P::Guard(inner, _), _) => self.pat_types(inner, t, out),
            (P::List(items, rest), NT::List(item)) => {
                for p in items {
                    self.pat_types(p, item, out);
                }
                if let Some(r) = rest {
                    if r != "_" {
                        out.insert(r.clone(), t.clone());
                    }
                }
            }
            (P::Ctor(name, args), NT::Res(ok, er)) if name == "Ok" || name == "Err" => {
                if let Some(p) = args.first() {
                    self.pat_types(p, if name == "Ok" { ok } else { er }, out);
                }
            }
            (P::Ctor(name, args), _) => {
                if let Some((ti, vidx)) = self.cx.ctor(name) {
                    if let Some(fields) = self.cx.variant_fields(&ti, vidx) {
                        for (p, (_, ft, _)) in args.iter().zip(fields) {
                            self.pat_types(p, &ft, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // ---------- top-level variables shared with functions ----------
    //
    // Each has a place in memory. A function (and the top level) works on a copy in a variable:
    // read when the function starts, stored after an assignment, and read again after a call
    // that could have changed it.

    fn global_addr(&mut self, i: usize) -> Value {
        let gv = self.cx.module.declare_data_in_func(self.cx.globals_data, self.b.func);
        let base = self.b.ins().global_value(types::I64, gv);
        self.b.ins().iadd_imm(base, 8 * i as i64)
    }

    fn load_global(&mut self, i: usize, t: &NT) -> Value {
        let at = self.global_addr(i);
        self.b.ins().load(clif(t), MemFlags::trusted(), at, 0)
    }

    /// Bind the shared variables that this code of the current module mentions.
    fn bind_globals<'x>(&mut self, code: impl IntoIterator<Item = &'x Expr>) {
        let mut names: Vec<String> = vec![];
        for e in code {
            e.walk(&mut |n: &Expr| {
                if let E::Name(x) = &n.k {
                    if !names.contains(x) {
                        names.push(x.clone());
                    }
                }
            });
        }
        for n in names {
            let key = (self.cx.mid, n.clone());
            if let Some((i, Some(t), mutable)) = self.cx.globals.get(&key).cloned() {
                let v = self.load_global(i, &t);
                self.bind(&n, v, t, mutable);
                let var = self.lookup(&n).unwrap().0;
                self.globals.insert(key, var);
            }
        }
    }

    /// Is `name`, here, the shared top-level variable (and not a local one with its name)?
    fn shared_var(&self, name: &str) -> Option<(usize, Variable, NT)> {
        let key = (self.cx.mid, name.to_string());
        let var = *self.globals.get(&key)?;
        let (v, t, _) = self.lookup(name)?;
        (v == var).then(|| (self.cx.globals[&key].0, var, t))
    }

    /// Store a shared variable after it was set.
    fn store_global(&mut self, name: &str) {
        if let Some((i, var, _)) = self.shared_var(name) {
            let at = self.global_addr(i);
            let v = self.b.use_var(var);
            self.b.ins().store(MemFlags::trusted(), v, at, 0);
        } else if let Some((var, t, _)) = self.lookup(name) {
            if let Some((cell, _)) = self.cells.get(&var.as_u32()).copied() {
                let at = self.b.use_var(cell);
                let v = self.b.use_var(var);
                self.obj_set(at, 0, v, &t);
            }
        }
    }

    /// Move the `var` called name, just made, to a cell if a closure shares it.
    fn make_cell(&mut self, name: &str) {
        if self.cell_names.is_none() {
            self.cell_names = Some(crate::lower::cells(&self.root));
        }
        let names = self.cell_names.as_ref().unwrap();
        if !names.names.contains(name) || self.shared_var(name).is_some() {
            return;
        }
        let changed = names.changed.contains(name);
        let (var, _, _) = self.lookup(name).unwrap();
        let at = self.obj_new(0, 1);
        let cell = self.b.declare_var(types::I64);
        self.b.def_var(cell, at);
        self.cells.insert(var.as_u32(), (cell, changed));
        self.store_global(name);
    }

    /// Can a function or closure called from here change this variable?
    fn changeable(&self, name: &str) -> bool {
        if self.shared_var(name).is_some() {
            return self.cx.assigned.contains(&(self.cx.mid, name.to_string()));
        }
        self.lookup(name).and_then(|(var, _, _)| self.cells.get(&var.as_u32())).map_or(false, |c| c.1)
    }

    /// After a call: read the variables again that closures change.
    fn reload_cells(&mut self) {
        if self.cells.is_empty() {
            return;
        }
        // (only those in scope: another may not have been made on the way here)
        let mut again: Vec<(Variable, Variable, NT)> = vec![];
        for (var, t, _) in self.scopes.iter().flat_map(|s| s.values()) {
            if let Some((cell, true)) = self.cells.get(&var.as_u32()) {
                again.push((*var, *cell, t.clone()));
            }
        }
        again.sort_by_key(|x| x.0.as_u32());
        for (var, cell, t) in again {
            let at = self.b.use_var(cell);
            let v = self.obj_get(at, 0, &t);
            self.b.def_var(var, v);
        }
    }

    /// After a call: read the shared variables again that functions change.
    fn reload_globals(&mut self) {
        let mut again: Vec<(usize, Variable, NT)> = vec![];
        for (key, var) in &self.globals {
            if self.cx.assigned.contains(key) {
                if let (i, Some(t), _) = &self.cx.globals[key] {
                    again.push((*i, *var, t.clone()));
                }
            }
        }
        again.sort_by_key(|x| x.0);
        for (i, var, t) in again {
            let v = self.load_global(i, &t);
            self.b.def_var(var, v);
        }
        self.reload_cells();
    }

    /// Compile code of another module (a contract or a refinement rule), which sees only these
    /// names besides that module's own.
    fn elsewhere<X>(&mut self, module: usize, names: Vec<(String, Value, NT)>, code: &Expr, f: impl FnOnce(&mut Self) -> R<X>) -> R<X> {
        let scopes = std::mem::replace(&mut self.scopes, vec![HashMap::new()]);
        let globals = std::mem::take(&mut self.globals);
        let hoisted = std::mem::take(&mut self.hoisted);
        let mid = std::mem::replace(&mut self.cx.mid, module);
        self.bind_globals([code]);
        for (n, v, t) in names {
            self.bind(&n, v, t, false);
        }
        let r = f(self);
        self.scopes = scopes;
        self.globals = globals;
        self.hoisted = hoisted;
        self.cx.mid = mid;
        self.reload_cells();
        r
    }

    fn lookup(&self, name: &str) -> Option<(Variable, NT, bool)> {
        self.scopes.iter().rev().find_map(|s| s.get(name).cloned())
    }

    fn set_type(&mut self, name: &str, t: NT) {
        for s in self.scopes.iter_mut().rev() {
            if let Some(entry) = s.get_mut(name) {
                if entry.1 != t && self.cells.contains_key(&entry.0.as_u32()) {
                    // a closure was compiled for the type it had
                    let mut e = JabrError::new(format!("the native backend needs the type of '{}', which a lambda shares", name), 0, 0, "E0801")
                        .with_fix(Some(format!("give the variable a type: `var {}: ... = ...`", name)));
                    e.file = Some(self.cx.p.modules[self.cx.mid].file.clone());
                    self.cx.errors.push(e);
                }
                entry.1 = t.clone();
                let key = (self.cx.mid, name.to_string());
                if self.globals.get(&key) == Some(&entry.0) {
                    self.cx.globals.get_mut(&key).unwrap().1 = Some(t);
                }
                return;
            }
        }
    }

    fn bind(&mut self, name: &str, v: Value, t: NT, mutable: bool) {
        let var = self.b.declare_var(clif(&t));
        self.b.def_var(var, v);
        self.scopes.last_mut().unwrap().insert(name.to_string(), (var, t, mutable));
    }

    fn dummy(&mut self, t: &NT) -> Value {
        match t {
            NT::Float => self.b.ins().f64const(0.0),
            NT::Bool => self.b.ins().iconst(types::I8, 0),
            _ => self.b.ins().iconst(types::I64, 0),
        }
    }

    fn to_bits(&mut self, v: Value, t: &NT) -> Value {
        match t {
            NT::Float => self.b.ins().bitcast(types::I64, MemFlags::new(), v),
            NT::Bool => self.b.ins().uextend(types::I64, v),
            _ => v,
        }
    }

    fn from_bits(&mut self, bits: Value, t: &NT) -> Value {
        match t {
            NT::Float => self.b.ins().bitcast(types::F64, MemFlags::new(), bits),
            NT::Bool => self.b.ins().ireduce(types::I8, bits),
            _ => bits,
        }
    }

    /// Branch to a runtime error when `cond` is true. `value` is shown in the message.
    /// Branch to a contract error when `cond` is true, showing `values` (names and values) in
    /// a `values:` line, as the interpreter does.
    fn fail_if_values(&mut self, cond: Value, msg: i64, values: Vec<(String, Value, NT)>) {
        let values: Vec<(String, Value, NT)> = values.into_iter().filter(|(_, _, t)| has_value(t)).collect();
        if values.is_empty() {
            return self.fail_if(cond, msg, None);
        }
        let line = format!("\n  values: {}", values.iter().map(|(n, _, _)| format!("{} = \u{1}", n)).collect::<Vec<_>>().join(", "));
        let text = &mut self.cx.messages[msg as usize];
        match text.find("\n  fix: ") {
            Some(at) => text.insert_str(at, &line),
            None => text.push_str(&line),
        }
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(fail);
        self.b.ins().brif(cond, fail, &[], cont, &[]);
        self.b.switch_to_block(fail);
        let o = self.obj_new(0, values.len());
        for (i, (_, v, t)) in values.iter().enumerate() {
            self.obj_set(o, i, *v, t);
        }
        let d = self.dc(&NT::Tuple(values.iter().map(|(_, _, t)| t.clone()).collect()));
        let id = self.ic(msg);
        self.rt("jabr_fail_values", &[id, o, d]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.b.switch_to_block(cont);
    }

    fn fail_if(&mut self, cond: Value, msg: i64, value: Option<(Value, NT)>) {
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(fail);
        self.b.ins().brif(cond, fail, &[], cont, &[]);
        self.b.switch_to_block(fail);
        let id = self.ic(msg);
        match value {
            Some((v, NT::Int)) => self.rt("jabr_fail_int", &[id, v]),
            Some((v, NT::Float)) => self.rt("jabr_fail_float", &[id, v]),
            Some((v, NT::Bool)) => self.rt("jabr_fail_bool", &[id, v]),
            Some((v, t)) if has_value(&t) => {
                let d = self.dc(&t);
                self.rt("jabr_fail_val", &[id, v, d])
            }
            _ => self.rt("jabr_fail", &[id]),
        };
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.b.switch_to_block(cont);
    }

    fn fail_now(&mut self, msg: i64) {
        let id = self.ic(msg);
        self.rt("jabr_fail", &[id]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        let dead = self.b.create_block();
        self.b.switch_to_block(dead);
    }

    /// A one-field box (an optional that isn't none, or Ok/Err).
    fn boxed(&mut self, tag: usize, v: Value, t: &NT) -> Value {
        let b = self.obj_new(tag, 1);
        if has_value(t) {
            self.obj_set(b, 0, v, t);
        }
        b
    }

    /// An optional holding v, which is of type t (and may be an optional itself, or none).
    fn some(&mut self, v: Value, t: &NT) -> Value {
        match t {
            NT::Opt(_) => v,
            NT::None => self.ic(0),
            _ => self.boxed(0, v, t),
        }
    }

    fn coerce(&mut self, v: Option<Value>, from: &NT, to: &NT, e: &Expr) -> R<Option<Value>> {
        if *from == NT::Never {
            return Ok(if has_value(to) { Some(self.dummy(to)) } else { None });
        }
        if *to == NT::Never {
            return self.unsupported(e.line, e.col, "a value where there's never one");
        }
        if !has_value(to) {
            return Ok(None);
        }
        match (from, to) {
            // a plain value where an optional is expected: box it; none is 0
            (NT::None, NT::Opt(_)) => return Ok(Some(self.ic(0))),
            (NT::Opt(a), NT::Opt(b)) if **a == NT::Never || a == b => return Ok(v),
            (f, NT::Opt(inner)) if !matches!(f, NT::Opt(_)) => {
                let x = self.coerce(v, f, inner, e)?;
                let x = match x {
                    Some(x) => x,
                    None => self.ic(0),
                };
                return Ok(Some(self.boxed(0, x, inner)));
            }
            // results: the same representation when the parts match
            (NT::Res(a, b), NT::Res(c, d))
                if (**a == NT::Never || a == c) && (**b == NT::Never || b == d) =>
            {
                return Ok(v)
            }
            // the parts need converting: a new result, of the same kind
            (NT::Res(a, b), NT::Res(c, d)) if v.is_some() => {
                let v = v.unwrap();
                let tag = self.b.ins().load(types::I64, MemFlags::trusted(), v, 0);
                let (ok_b, err_b, merge) = (self.b.create_block(), self.b.create_block(), self.b.create_block());
                self.b.append_block_param(merge, types::I64);
                self.b.ins().brif(tag, err_b, &[], ok_b, &[]);
                for (block, tag, from, to) in [(ok_b, 0, a, c), (err_b, 1, b, d)] {
                    self.b.switch_to_block(block);
                    let y = if **from == NT::Never || from == to {
                        v
                    } else {
                        let x = self.obj_get(v, 0, from);
                        let y = self.coerce(Some(x), from, to, e)?.unwrap_or(x);
                        self.boxed(tag, y, to)
                    };
                    self.b.ins().jump(merge, &[BlockArg::Value(y)]);
                }
                self.b.switch_to_block(merge);
                return Ok(Some(self.b.block_params(merge)[0]));
            }
            // a function returning `T ! E` gives back a plain T (Ok) or an E (Err)
            (f, NT::Res(ok, er)) if !matches!(f, NT::Res(..)) => {
                if f == &**er && er.is_obj() {
                    return Ok(Some(self.boxed(1, v.unwrap(), er)));
                }
                let x = self.coerce(v, f, ok, e)?;
                let x = match x {
                    Some(x) => x,
                    None => self.ic(0),
                };
                return Ok(Some(self.boxed(0, x, ok)));
            }
            _ => {}
        }
        let Some(v) = v else { return self.unsupported(e.line, e.col, "a value of type none here") };
        match (from, to) {
            (NT::Int, NT::Float) => Ok(Some(self.b.ins().fcvt_from_sint(types::F64, v))),
            // `[]` fits any list type; otherwise items must already have the same machine form
            (NT::List(a), NT::List(b)) if **a == NT::Never || a == b => Ok(Some(v)),
            (NT::Tuple(a), NT::Tuple(b)) if a == b => Ok(Some(v)),
            // `{}` fits any map type
            (NT::Map(a, b), NT::Map(c, d)) if (**a == NT::Never || a == c) && (**b == NT::Never || b == d) => Ok(Some(v)),
            (a, b) if a == b => Ok(Some(v)),
            // the parts need converting ([int] where a [float] is expected): a new value
            (NT::List(a), NT::List(b)) => {
                let n = self.list_len(v);
                let out = self.new_list(n, b);
                let (lp, x) = self.loop_begin(v, a);
                let y = self.coerce(Some(x), a, b, e)?.unwrap_or(x);
                self.list_push(out, y, b);
                self.loop_end(&lp);
                Ok(Some(out))
            }
            (NT::Tuple(a), NT::Tuple(b)) if a.len() == b.len() => {
                let mut parts = vec![];
                for (i, (f, t)) in a.iter().zip(b).enumerate() {
                    let x = self.obj_get(v, i, f);
                    parts.push(self.coerce(Some(x), f, t, e)?.unwrap_or(x));
                }
                let o = self.obj_new(0, b.len());
                for (i, (x, t)) in parts.into_iter().zip(b).enumerate() {
                    self.obj_set(o, i, x, t);
                }
                Ok(Some(o))
            }
            (NT::Opt(a), NT::Opt(b)) => {
                let (some, merge) = (self.b.create_block(), self.b.create_block());
                self.b.append_block_param(merge, types::I64);
                self.b.ins().brif(v, some, &[], merge, &[BlockArg::Value(v)]);
                self.b.switch_to_block(some);
                let x = self.obj_get(v, 0, a);
                let y = self.coerce(Some(x), a, b, e)?.unwrap_or(x);
                let bx = self.boxed(0, y, b);
                self.b.ins().jump(merge, &[BlockArg::Value(bx)]);
                self.b.switch_to_block(merge);
                Ok(Some(self.b.block_params(merge)[0]))
            }
            (NT::Map(a, b), NT::Map(c, d)) => {
                let items = self.rt1("jabr_map_items", &[v]);
                let pair = |k: &NT, x: &NT| NT::list(NT::Tuple(vec![k.clone(), x.clone()]));
                let items = self.coerce(Some(items), &pair(a, b), &pair(c, d), e)?.unwrap_or(items);
                let kd = self.dc(c);
                Ok(Some(self.rt1("jabr_to_map", &[items, kd])))
            }
            _ => self.unsupported(e.line, e.col, &format!("converting {:?} to {:?}", from, to)),
        }
    }

    /// A list and a value to look for in it, with the type that fits the items and the value.
    fn fit_item(&mut self, list: Value, item: &NT, x: Value, xt: &NT, e: &Expr) -> R<(Value, Value, NT)> {
        let t = join(item, xt);
        let t = if has_value(&t) { t } else { item.clone() };
        let list = self.coerce(Some(list), &NT::list(item.clone()), &NT::list(t.clone()), e)?.unwrap_or(list);
        let x = self.coerce(Some(x), xt, &t, e)?.unwrap_or(x);
        Ok((list, x, t))
    }

    /// Two values to compare, both as the type that fits either ([1] == [1.0]).
    fn same_type(&mut self, a: Value, at: &NT, b: Value, bt: &NT, e: &Expr) -> R<(Value, Value, NT)> {
        let t = join(at, bt);
        if !has_value(&t) {
            return Ok((a, b, t));
        }
        let a = self.coerce(Some(a), at, &t, e)?.unwrap_or(a);
        let b = self.coerce(Some(b), bt, &t, e)?.unwrap_or(b);
        Ok((a, b, t))
    }

    fn gen_as(&mut self, e: &Expr, t: &NT) -> R<Option<Value>> {
        let (v, vt) = self.gen(e, Some(t))?;
        self.coerce(v, &vt, t, e)
    }

    /// Run e for what it does; nothing uses its value.
    fn gen_stmt(&mut self, e: &Expr) -> R<(Option<Value>, NT)> {
        let unused = matches!(e.k, E::If(..) | E::Match(..) | E::Block(_));
        self.gen(e, unused.then_some(&NT::None))
    }

    fn gen_val(&mut self, e: &Expr, t: &NT) -> R<Value> {
        if *t == NT::Never {
            // a key looked up in a map that's always empty, say: its own bits will do
            let (v, real) = self.gen(e, None)?;
            return Ok(match v {
                Some(v) if real != NT::Never => self.to_bits(v, &real),
                _ if real == NT::None => self.ic(0),
                _ => self.never(),
            });
        }
        match self.gen_as(e, t)? {
            Some(v) => Ok(v),
            None => self.unsupported(e.line, e.col, "a value of type none here"),
        }
    }

    /// Stands for a value that's never there: what uses it never runs, and this makes sure of it.
    fn never(&mut self) -> Value {
        self.b.ins().trap(TrapCode::unwrap_user(1));
        let after = self.b.create_block();
        self.b.switch_to_block(after);
        self.ic(0)
    }

    /// Generate an expression with its own type.
    fn gen_any(&mut self, e: &Expr) -> R<(Value, NT)> {
        let t = self.ty_of(e, &mut vec![])?;
        if t == NT::Never {
            let (v, real) = self.gen(e, None)?;
            if let (Some(v), true) = (v, real != NT::Never) {
                return Ok((v, real));
            }
            return Ok((self.never(), t));
        }
        let v = self.gen_val(e, &t)?;
        Ok((v, t))
    }

    /// A list value read from a name or an item may be seen elsewhere: mark it shared, so
    /// changing an item through another name copies it first.
    fn share(&mut self, e: &Expr, v: Value, t: &NT) {
        if t.is_container() && self.may_alias(e) {
            let one = self.ic(1);
            self.b.ins().store(MemFlags::trusted(), one, v, LIST_SHARED);
        }
    }

    /// Could the list or map that e gives also be reached some other way? Only what certainly
    /// makes a new one doesn't: saying yes costs a copy, a wrong no changes someone else's list.
    fn may_alias(&self, e: &Expr) -> bool {
        match &e.k {
            E::List(_) | E::Map(_) | E::Binary(..) | E::Lit(_) => false,
            E::If(_, a, b) => self.may_alias(a) || b.as_ref().map_or(false, |b| self.may_alias(b)),
            E::Match(_, arms) => arms.iter().any(|(_, x)| self.may_alias(x)),
            E::Block(ss) => ss.last().map_or(false, |x| self.may_alias(x)),
            E::Call(f, ..) | E::Pipe(_, f, _) => match &f.k {
                E::Name(n) => {
                    // (functions and closures mark what they return)
                    let own = matches!(self.lookup(n), Some((_, NT::Fn(..), _))) || self.cx.user_fn(n).is_some();
                    !own && !MAKES_NEW.contains(&n.as_str())
                }
                E::Call(..) => false,
                _ => true,
            },
            _ => true,
        }
    }

    // ---------- static types of expressions ----------

    fn ty_of(&mut self, e: &Expr, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        self.plain_type(e, extra).map(held)
    }

    fn plain_type(&mut self, e: &Expr, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        Ok(match &e.k {
            E::Lit(Lit::Int(_)) => NT::Int,
            E::Lit(Lit::Float(_)) => NT::Float,
            E::Lit(Lit::Bool(_)) => NT::Bool,
            E::Lit(Lit::None) => NT::None,
            E::Lit(Lit::Str(_)) | E::Str(_) => NT::Str,
            E::List(items) => {
                let mut t = NT::Never;
                for x in crate::lower::typed(items) {
                    let xt = self.ty_of(x, extra)?;
                    t = join(&t, &xt);
                }
                NT::list(t)
            }
            E::Tuple(items) => {
                let mut ts = vec![];
                for x in items {
                    ts.push(self.ty_of(x, extra)?);
                }
                NT::Tuple(ts)
            }
            E::Map(pairs) => {
                let (mut kt, mut vt) = (NT::Never, NT::Never);
                for (k, v) in pairs {
                    let a = self.ty_of(k, extra)?;
                    let b = self.ty_of(v, extra)?;
                    kt = join(&kt, &a);
                    vt = join(&vt, &b);
                }
                NT::Map(Box::new(kt), Box::new(vt))
            }
            E::With(obj, _) => self.ty_of(obj, extra)?,
            E::Try(x) => match self.ty_of(x, extra)? {
                NT::Res(ok, _) => *ok,
                NT::Opt(t) => *t,
                _ => return self.unsupported(e.line, e.col, "`?` on this value"),
            },
            E::Match(subject, arms) => {
                let st = self.ty_of(subject, extra)?;
                let mut t = NT::Never;
                for (i, (pat, body)) in arms.iter().enumerate() {
                    let mut binds = HashMap::new();
                    let at = arm_type(&st, arms, i);
                    self.pat_types(pat, &at, &mut binds);
                    extra.push(binds);
                    let bt = self.ty_of(body, extra);
                    extra.pop();
                    t = join(&t, &bt?);
                }
                t
            }
            E::Attr(obj, AttrName::Index(i)) => match self.ty_of(obj, extra)? {
                NT::Tuple(ts) => ts.get(*i as usize).cloned().unwrap_or(NT::Never),
                NT::List(t) => *t,
                _ => return self.unsupported(e.line, e.col, "this field access"),
            },
            E::Name(n) => {
                if let Some(t) = extra.iter().rev().find_map(|s| s.get(n).cloned()) {
                    t
                } else if let Some((_, t, _)) = self.lookup(n) {
                    t
                } else if let Some(info) = self.cx.user_fn(n) {
                    NT::Fn(info.params.clone(), Box::new(info.ret.clone()))
                } else if let Some((ti, _)) = self.cx.ctor(n) {
                    if Cx::<M>::is_record(&ti) {
                        return self.unsupported(e.line, e.col, "using a constructor as a value");
                    }
                    NT::Sum(ti)
                } else if self.toplevel_names.contains(n) {
                    return self.unsupported(e.line, e.col, "a top-level variable in a function that could run before it's set");
                } else {
                    return self.unsupported(e.line, e.col, &format!("the name '{}' here", n));
                }
            }
            E::Unary(op, x) => {
                if op == "not" {
                    NT::Bool
                } else {
                    self.ty_of(x, extra)?
                }
            }
            E::Binary(op, l, r) => match op.as_str() {
                "and" | "or" | "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" => NT::Bool,
                "/" => NT::Float,
                _ => {
                    let (a, b) = (self.ty_of(l, extra)?, self.ty_of(r, extra)?);
                    match (&a, &b) {
                        (NT::Never, _) | (_, NT::Never) => NT::Never,
                        (NT::Str, _) => NT::Str,
                        (NT::List(_), _) => join(&a, &b),
                        _ if a == NT::Float || b == NT::Float => NT::Float,
                        _ => NT::Int,
                    }
                }
            },
            E::Index(obj, idx) => match self.ty_of(obj, extra)? {
                NT::Str => NT::Str,
                NT::List(t) => *t,
                NT::Map(_, v) => *v,
                NT::Tuple(ts) => match &idx.k {
                    E::Lit(Lit::Int(i)) if (*i as usize) < ts.len() => ts[*i as usize].clone(),
                    _ => return self.unsupported(e.line, e.col, "indexing a tuple with a computed index"),
                },
                _ => return self.unsupported(e.line, e.col, "indexing this value"),
            },
            E::If(_, t, el) => match el {
                None => join(&self.ty_of(t, extra)?, &NT::None),
                Some(el) => {
                    let a = self.ty_of(t, extra)?;
                    let b = self.ty_of(el, extra)?;
                    join(&a, &b)
                }
            },
            E::Block(stmts) => {
                extra.push(HashMap::new());
                let mut t = NT::None;
                for (i, s) in stmts.iter().enumerate() {
                    t = match &s.k {
                        E::Let(pat, _, ann, value) => {
                            let vt = match ann {
                                Some(a) => self.cx.resolve(a).map(|r| r.0).unwrap_or(NT::None),
                                None => self.ty_of(value, extra)?,
                            };
                            let mut binds = HashMap::new();
                            self.pat_types(pat, &vt, &mut binds);
                            extra.last_mut().unwrap().extend(binds);
                            NT::None
                        }
                        E::Assign(..) | E::For(..) | E::While(..) => NT::None,
                        _ if i + 1 < stmts.len() => NT::None,
                        _ => self.ty_of(s, extra)?,
                    };
                }
                extra.pop();
                t
            }
            E::Return(_) | E::Break | E::Continue => NT::Never,
            E::Call(f, args, _) => match &f.k {
                E::Name(n) => {
                    let srcs: Vec<&Expr> = args.iter().collect();
                    self.call_type(n, &srcs, None, e, extra)?
                }
                E::Index(..) | E::Call(..) => match self.ty_of(f, extra)? {
                    NT::Fn(_, ret) => *ret,
                    _ => return self.unsupported(e.line, e.col, "this kind of call"),
                },
                E::Attr(obj, AttrName::Field(n)) => {
                    let ot = self.ty_of(obj, extra)?;
                    if let Some(NT::Fn(_, ret)) = self.field_type(&ot, n) {
                        *ret
                    } else {
                        let srcs: Vec<&Expr> = args.iter().collect();
                        self.call_type(n, &srcs, Some(ot), e, extra)?
                    }
                }
                _ => return self.unsupported(e.line, e.col, "this kind of call"),
            },
            E::Pipe(left, f, args) => {
                let E::Name(n) = &f.k else { return self.unsupported(e.line, e.col, "this kind of pipe") };
                let lt = self.ty_of(left, extra)?;
                let srcs: Vec<&Expr> = args.iter().collect();
                self.call_type(n, &srcs, Some(lt), e, extra)?
            }
            E::Attr(obj, AttrName::Field(n)) => {
                let ot = self.ty_of(obj, extra)?;
                if let Some(ft) = self.field_type(&ot, n) {
                    ft
                } else {
                    self.call_type(n, &[], Some(ot), e, extra)?
                }
            }
            E::Let(..) | E::Assign(..) | E::For(..) | E::While(..) => NT::None,
            _ => return self.unsupported(e.line, e.col, kind_name(e)),
        })
    }

    /// Result type of applying a function expression (lambda or name) to arguments.
    fn fn_result_type(&mut self, f: &Expr, args: Vec<NT>, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        match &f.k {
            E::Lambda(params, body) => {
                // a lambda with n parameters given one n-item tuple takes it apart
                let args = match args.as_slice() {
                    [NT::Tuple(ts)] if params.len() > 1 && ts.len() == params.len() => ts.clone(),
                    _ => args,
                };
                if params.len() != args.len() {
                    return self.unsupported(f.line, f.col, "this lambda");
                }
                extra.push(params.iter().cloned().zip(args).collect());
                let t = self.ty_of(body, extra);
                extra.pop();
                t
            }
            E::Name(n) => {
                let n = n.clone();
                self.call_type_with(&n, args, f)
            }
            _ => match self.ty_of(f, extra)? {
                NT::Fn(_, ret) => Ok(*ret),
                _ => self.unsupported(f.line, f.col, "this kind of function value"),
            },
        }
    }

    /// The same for a list whose item type is never known (`[]`): the code never runs, and what
    /// its result would be may not be known either.
    fn fn_result_type_of(&mut self, f: &Expr, args: Vec<NT>, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        let unknown = args.contains(&NT::Never);
        let errors = self.cx.errors.len();
        match self.fn_result_type(f, args, extra) {
            Err(()) if unknown => {
                self.cx.errors.truncate(errors);
                Ok(NT::Never)
            }
            r => r.map(held),
        }
    }

    /// The type `reduce` gives: the first value's, joined with what the function makes of it.
    fn reduce_type(&mut self, init: &NT, item: &NT, f: &Expr, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        let mut t = init.clone();
        for _ in 0..2 {
            let ft = self.fn_result_type_of(f, vec![t.clone(), item.clone()], extra)?;
            t = join(&t, &ft);
        }
        Ok(t)
    }

    /// The type of a record or sum-type field, if `t` has it.
    fn field_type(&self, t: &NT, name: &str) -> Option<NT> {
        match t {
            NT::Rec(ti) => self.cx.variant_fields(ti, 0)?.into_iter().find(|(n, _, _)| n == name).map(|f| f.1),
            NT::Sum(ti) => {
                let TiKind::Sum(vs) = &ti.0.kind else { return None };
                let mut found = None;
                for vidx in 0..vs.len() {
                    found = Some(self.cx.variant_fields(ti, vidx)?.into_iter().find(|(n, _, _)| n == name)?.1);
                }
                found
            }
            _ => None,
        }
    }

    fn call_type(&mut self, name: &str, args: &[&Expr], first: Option<NT>, e: &Expr, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        let local = extra.iter().rev().find_map(|s| s.get(name).cloned()).or_else(|| self.lookup(name).map(|x| x.1));
        if let Some(NT::Fn(_, ret)) = local {
            return Ok(*ret);
        }
        if let Some(info) = self.cx.user_fn(name) {
            return Ok(info.ret.clone());
        }
        if let Some((ti, _)) = self.cx.ctor(name) {
            return Ok(if Cx::<M>::is_record(&ti) { NT::Rec(ti) } else { NT::Sum(ti) });
        }
        if PIPELINE.contains(&name) {
            let list = if first.is_none() && !args.is_empty() { Some(self.ty_of(args[0], extra)?) } else { first.clone() };
            if list == Some(NT::Never) {
                return Ok(NT::Never);
            }
            // the function argument's result type depends on the list's item type
            let mut all: Vec<Option<NT>> = vec![first];
            let mut fn_arg: Option<&Expr> = None;
            for (i, a) in args.iter().enumerate() {
                let is_fn = match &a.k {
                    // (`reduce A f`: the function comes last, A is a value)
                    _ if i + 1 < args.len() => false,
                    E::Lambda(..) => true,
                    // a name that isn't a variable is a function passed in: `map square`
                    E::Name(n) => self.lookup(n).is_none() && !extra.iter().any(|s| s.contains_key(n)),
                    _ => false,
                };
                let t = if is_fn { None } else { Some(self.ty_of(a, extra)?) };
                if is_fn || matches!(t, Some(NT::Fn(..))) {
                    fn_arg = Some(*a);
                }
                all.push(if matches!(t, Some(NT::Fn(..))) { None } else { t });
            }
            if all.first().map_or(true, |x| x.is_none()) {
                all.remove(0);
            }
            let list_t = all.first().cloned().flatten().unwrap_or(NT::Never);
            let item = list_t.item();
            let fexpr = fn_arg;
            return Ok(match name {
                "map" => {
                    let fe = fexpr.ok_or(()).or_else(|_| self.unsupported(e.line, e.col, "map without a function"))?;
                    NT::list(self.fn_result_type_of(fe, vec![item], extra)?)
                }
                "where" | "sort_by" | "sort_desc_by" => list_t,
                "any" | "all" => NT::Bool,
                "find" => NT::opt(item),
                "group_by" => {
                    let fe = fexpr.ok_or(()).or_else(|_| self.unsupported(e.line, e.col, "group_by without a function"))?;
                    NT::Map(Box::new(self.fn_result_type_of(fe, vec![item], extra)?), Box::new(list_t))
                }
                "count_by" => {
                    let kt = match fexpr {
                        Some(fe) => self.fn_result_type_of(fe, vec![item], extra)?,
                        None => item,
                    };
                    NT::Map(Box::new(kt), Box::new(NT::Int))
                }
                "count" => NT::Int,
                "sum" => if item == NT::Never { NT::Int } else { item },
                "reduce" => {
                    let init = all.get(1).cloned().flatten().unwrap_or(NT::Never);
                    match fexpr {
                        Some(fe) => self.reduce_type(&init, &item, fe, extra)?,
                        None => init,
                    }
                }
                _ => NT::None,
            });
        }
        let mut ts: Vec<NT> = first.into_iter().collect();
        for a in args {
            ts.push(self.ty_of(a, extra)?);
        }
        self.call_type_with(name, ts, e)
    }

    fn call_type_with(&mut self, name: &str, ts: Vec<NT>, e: &Expr) -> R<NT> {
        if let Some((_, NT::Fn(_, ret), _)) = self.lookup(name) {
            return Ok(*ret);
        }
        if let Some(info) = self.cx.user_fn(name) {
            return Ok(info.ret.clone());
        }
        let num = if ts.iter().any(|t| *t == NT::Float) { NT::Float } else { NT::Int };
        if ts.contains(&NT::Never) && !matches!(name, "print" | "panic" | "assert") {
            return Ok(NT::Never);
        }
        let first = ts.first().cloned().unwrap_or(NT::Never);
        let io_err = || NT::Sum(TI(self.cx.p.prelude_types["IoErr"].clone()));
        let prelude = |n: &str| NT::Sum(TI(self.cx.p.prelude_types[n].clone()));
        Ok(match (name, ts.len()) {
            ("first", 1) | ("last", 1) => NT::opt(first.item()),
            ("keys", 1) => match &first {
                NT::Map(k, _) => NT::List(k.clone()),
                _ => return self.unsupported(e.line, e.col, "keys on this value"),
            },
            ("values", 1) => match &first {
                NT::Map(_, v) => NT::List(v.clone()),
                _ => return self.unsupported(e.line, e.col, "values on this value"),
            },
            ("items", 1) => match &first {
                NT::Map(k, v) => NT::list(NT::Tuple(vec![(**k).clone(), (**v).clone()])),
                _ => return self.unsupported(e.line, e.col, "items on this value"),
            },
            ("zip", 2) => NT::list(NT::Tuple(vec![first.item(), ts[1].item()])),
            ("enumerate", 1) => NT::list(NT::Tuple(vec![NT::Int, first.item()])),
            ("round", 2) => NT::Float,
            ("type_of", 1) => NT::Str,
            ("somes", 1) => match first.item() {
                NT::Opt(inner) => NT::List(inner),
                NT::Never => NT::list(NT::Never),
                _ => return self.unsupported(e.line, e.col, "somes on this value"),
            },
            ("to_map", 1) => match first.item() {
                NT::Tuple(kv) if kv.len() == 2 => NT::Map(Box::new(kv[0].clone()), Box::new(kv[1].clone())),
                NT::Never => NT::Map(Box::new(NT::Never), Box::new(NT::Never)),
                _ => return self.unsupported(e.line, e.col, "to_map on this value"),
            },
            ("put", 3) | ("remove", 2) => match first {
                // `{}` holds what's put in it
                NT::Map(k, v) => {
                    let known = |t: Box<NT>, i: usize| ts.get(i).map_or(t.clone(), |x| Box::new(filled(&t, x)));
                    NT::Map(known(k, 1), known(v, 2))
                }
                t => t,
            },
            ("get", 2) => match &first {
                NT::List(x) => NT::opt((**x).clone()),
                NT::Map(_, v) => NT::opt((**v).clone()),
                NT::Str => NT::opt(NT::Str),
                _ => return self.unsupported(e.line, e.col, "get on this value"),
            },
            ("unwrap_or", 2) => match &first {
                NT::Opt(x) | NT::Res(x, _) => join(x, &ts[1]),
                _ => join(&first, &ts[1]),
            },
            ("unwrap", 1) => match &first {
                NT::Opt(x) | NT::Res(x, _) => (**x).clone(),
                _ => first.clone(),
            },
            ("Ok", 1) => NT::Res(Box::new(first.clone()), Box::new(NT::Never)),
            ("Err", 1) => NT::Res(Box::new(NT::Never), Box::new(first.clone())),
            ("read_line", 0) => NT::opt(NT::Str),
            ("read_file", 1) => NT::Res(Box::new(NT::Str), Box::new(io_err())),
            ("write_file", 2) | ("append_file", 2) => NT::Res(Box::new(NT::None), Box::new(io_err())),
            ("file_exists", 1) => NT::Bool,
            ("list_dir", 1) => NT::Res(Box::new(NT::list(NT::Str)), Box::new(io_err())),
            ("args", 0) => NT::list(NT::Str),
            ("env", 1) => NT::opt(NT::Str),
            ("parse_json", 1) => NT::Res(Box::new(prelude("Json")), Box::new(prelude("JsonErr"))),
            ("to_json", 1) => NT::Str,
            ("json_get", 2) => prelude("Json"),
            ("http_get", 1) | ("http_post", 2) => NT::Res(Box::new(NT::Str), Box::new(prelude("HttpErr"))),
            ("print", _) | ("assert", _) => NT::None,
            ("panic", _) => NT::Never,
            ("abs", 1) | ("pow", 2) => num,
            ("min", 2) | ("max", 2) => num,
            ("sum", 1) if first.item() == NT::Never => NT::Int,
            ("min", 1) | ("max", 1) | ("sum", 1) => first.item(),
            ("div", _) | ("floor", _) | ("ceil", _) | ("int", _) | ("len", _) | ("count", 1) => NT::Int,
            ("round", 1) => NT::Int,
            ("sqrt", _) | ("float", _) | ("now" | "random", _) => NT::Float,
            ("str", _) | ("lower", _) | ("upper", _) | ("trim", _) | ("replace", _) | ("join", _) => NT::Str,
            ("reverse", 1) => first,
            ("contains", 2) | ("starts_with", 2) | ("ends_with", 2) | ("is_digits", 1) | ("is_letters", 1)
            | ("is_empty", 1) => NT::Bool,
            ("split", _) | ("chars", 1) | ("lines", 1) => NT::list(NT::Str),
            ("range", _) => NT::list(NT::Int),
            ("take", 2) | ("skip", 2) | ("sort", 1) | ("sort_desc", 1) | ("unique", 1) => first,
            ("flat", 1) => if first.item() == NT::Never { first } else { first.item() },
            _ => return self.unsupported(e.line, e.col, &format!("calling '{}'", name)),
        })
    }

    // ---------- code generation ----------

    fn str_lit(&mut self, s: &str) -> Value {
        let id = self.cx.string_data(s);
        let gv = self.cx.module.declare_data_in_func(id, self.b.func);
        let ptr_ty = self.cx.module.target_config().pointer_type();
        let p = self.b.ins().global_value(ptr_ty, gv);
        let n = self.ic(s.len() as i64);
        self.rt1("jabr_str_lit", &[p, n])
    }

    fn gen(&mut self, e: &Expr, want: Option<&NT>) -> R<(Option<Value>, NT)> {
        match &e.k {
            E::Lit(Lit::Int(v)) => Ok((Some(self.ic(*v as i64)), NT::Int)),
            E::Lit(Lit::Float(v)) => Ok((Some(self.b.ins().f64const(*v)), NT::Float)),
            E::Lit(Lit::Bool(v)) => Ok((Some(self.b.ins().iconst(types::I8, *v as i64)), NT::Bool)),
            E::Lit(Lit::None) => Ok((None, NT::None)),
            E::Lit(Lit::Str(s)) => Ok((Some(self.str_lit(s)), NT::Str)),
            E::Str(parts) => {
                let sb = self.rt1("jabr_sb_new", &[]);
                for part in parts {
                    match part {
                        StrPart::Text(t) => {
                            let id = self.cx.string_data(t);
                            let gv = self.cx.module.declare_data_in_func(id, self.b.func);
                            let ptr_ty = self.cx.module.target_config().pointer_type();
                            let p = self.b.ins().global_value(ptr_ty, gv);
                            let n = self.ic(t.len() as i64);
                            self.rt("jabr_sb_text", &[sb, p, n]);
                        }
                        StrPart::Code(x) => {
                            let (v, t) = self.gen_any(x)?;
                            let bits = self.to_bits(v, &t);
                            let d = self.dc(&t);
                            self.rt("jabr_sb_val", &[sb, bits, d]);
                        }
                    }
                }
                Ok((Some(sb), NT::Str))
            }
            E::List(items) => {
                let t = match want {
                    Some(t @ NT::List(_)) if t.item() != NT::Never => t.clone(),
                    _ => self.ty_of(e, &mut vec![])?,
                };
                let item = t.item();
                let n = self.ic(items.len() as i64);
                let w = self.ic(width(&item));
                let list = self.rt1("jabr_list_new", &[n, w]);
                for x in items {
                    let v = self.gen_val(x, &item)?;
                    self.share(x, v, &item);
                    self.list_push(list, v, &item);
                }
                Ok((Some(list), t))
            }
            E::Tuple(items) => {
                let t = match want {
                    Some(NT::Tuple(ts)) if ts.len() == items.len() => NT::Tuple(ts.clone()),
                    _ => self.ty_of(e, &mut vec![])?,
                };
                let NT::Tuple(ts) = t.clone() else { unreachable!() };
                let o = self.obj_new(0, items.len());
                for (i, (x, xt)) in items.iter().zip(ts.iter()).enumerate() {
                    let v = self.gen_val(x, xt)?;
                    self.share(x, v, xt);
                    self.obj_set(o, i, v, xt);
                }
                Ok((Some(o), t))
            }
            E::Map(pairs) => {
                let t = match want {
                    Some(t @ NT::Map(k, v)) if **k != NT::Never && **v != NT::Never => t.clone(),
                    _ => self.ty_of(e, &mut vec![])?,
                };
                let NT::Map(kt, vt) = t.clone() else { unreachable!() };
                let m = self.rt1("jabr_map_new", &[]);
                for (k, v) in pairs {
                    let kv = self.gen_val(k, &kt)?;
                    let vv = self.gen_val(v, &vt)?;
                    self.share(v, vv, &vt);
                    self.map_put(m, kv, &kt, vv, &vt);
                }
                Ok((Some(m), t))
            }
            E::Attr(obj, AttrName::Index(i)) => {
                let (o, ot) = self.gen_any(obj)?;
                match &ot {
                    NT::Tuple(ts) if (*i as usize) < ts.len() => {
                        let it = ts[*i as usize].clone();
                        Ok((Some(self.obj_get(o, *i as usize, &it)), it))
                    }
                    NT::List(item) => {
                        let item = (**item).clone();
                        let msg = self.index_msg(e);
                        let idx = self.ic(*i as i64);
                        Ok((Some(self.list_get(o, idx, &item, msg)), item))
                    }
                    _ => self.unsupported(e.line, e.col, "this field access"),
                }
            }
            E::With(obj, updates) => {
                let (o, ot) = self.gen_any(obj)?;
                let NT::Rec(ti) = &ot else { return self.unsupported(e.line, e.col, "`with` on this value") };
                let Some(fields) = self.cx.variant_fields(ti, 0) else {
                    return self.unsupported(e.line, e.col, "a record with these field types");
                };
                let copy = self.rt1("jabr_obj_copy", &[o]);
                for (fname, vexpr) in updates {
                    let Some(i) = fields.iter().position(|(n, _, _)| n == fname) else {
                        return self.unsupported(vexpr.line, vexpr.col, "this field");
                    };
                    let (_, ft, refines) = fields[i].clone();
                    let v = self.gen_val(vexpr, &ft)?;
                    self.share(vexpr, v, &ft);
                    let what = format!("field '{}' of {}", fname, ti.0.name);
                    self.check_refines(&refines, v, &ft, &what, vexpr.line, vexpr.col)?;
                    self.obj_set(copy, i, v, &ft);
                }
                Ok((Some(copy), ot))
            }
            E::Match(subject, arms) => self.gen_match(e, subject, arms, want),
            E::Try(x) => {
                let (v, t) = self.gen_any(x)?;
                let (fail_cond, inner) = match &t {
                    NT::Res(ok, _) => {
                        let tag = self.b.ins().load(types::I64, MemFlags::trusted(), v, 0);
                        (self.b.ins().icmp_imm(IntCC::NotEqual, tag, 0), (**ok).clone())
                    }
                    NT::Opt(inner) => (self.b.ins().icmp_imm(IntCC::Equal, v, 0), (**inner).clone()),
                    _ => return self.unsupported(e.line, e.col, "`?` on this value"),
                };
                if self.info.is_none() {
                    return self.unsupported(e.line, e.col, "`?` outside a function");
                }
                // pass the error (or none) up: return it from this function as it is
                let up = self.b.create_block();
                let cont = self.b.create_block();
                self.b.ins().brif(fail_cond, up, &[], cont, &[]);
                self.b.switch_to_block(up);
                let back = if matches!(t, NT::Opt(_)) { self.ic(0) } else { v };
                self.emit_return(Some(back))?;
                self.b.ins().jump(cont, &[]);
                self.b.switch_to_block(cont);
                if !has_value(&inner) {
                    return Ok((None, inner));
                }
                Ok((Some(self.obj_get(v, 0, &inner)), inner))
            }
            E::Name(n) => match self.lookup(n) {
                Some((var, t, _)) => {
                    let v = self.b.use_var(var);
                    if t.is_container() && self.changeable(n) {
                        // a function called before this value is used could change it in place
                        let one = self.ic(1);
                        self.b.ins().store(MemFlags::trusted(), one, v, LIST_SHARED);
                    }
                    Ok((Some(v), t))
                }
                None if self.cx.ctor(n).is_some() => {
                    let (ti, vidx) = self.cx.ctor(n).unwrap();
                    if Cx::<M>::is_record(&ti) {
                        return self.unsupported(e.line, e.col, "using a constructor as a value");
                    }
                    let n_slots = self.cx.slots(&ti);
                    Ok((Some(self.obj_new(vidx, n_slots)), NT::Sum(ti)))
                }
                None if self.cx.user_fn(n).is_some() => {
                    let info = self.cx.user_fn(n).unwrap();
                    let v = self.fn_value(&info);
                    Ok((Some(v), NT::Fn(info.params.clone(), Box::new(info.ret.clone()))))
                }
                None if self.toplevel_names.contains(n) => {
                    self.unsupported(e.line, e.col, "a top-level variable in a function that could run before it's set")
                }
                None => self.unsupported(e.line, e.col, &format!("the name '{}' here", n)),
            },
            E::Unary(op, x) => {
                if op == "not" {
                    let v = self.gen_val(x, &NT::Bool)?;
                    return Ok((Some(self.b.ins().bxor_imm(v, 1)), NT::Bool));
                }
                let (v, t) = self.gen_any(x)?;
                if t == NT::Float {
                    return Ok((Some(self.b.ins().fneg(v)), NT::Float));
                }
                let zero = self.ic(0);
                let (r, of) = self.b.ins().ssub_overflow(zero, v);
                let msg = self.overflow_msg(e);
                self.fail_if(of, msg, None);
                Ok((Some(r), NT::Int))
            }
            E::Binary(op, l, r) => self.binary(e, op, l, r),
            E::Index(obj, idx) if matches!(self.ty_of(obj, &mut vec![]), Ok(NT::Map(..))) => {
                let (m, mt) = self.gen_any(obj)?;
                let NT::Map(mut kt, vt) = mt else { unreachable!() };
                *kt = filled(&kt, &self.ty_of(idx, &mut vec![])?); // always empty: the error shows the key
                let k = self.gen_val(idx, &kt)?;
                let msg = self.cx.msg(
                    e.line,
                    e.col,
                    "E0708",
                    "key \u{1} is not in the map".into(),
                    Some("use get(m, key), which returns none for a missing key".into()),
                );
                let bits = self.to_bits(k, &kt);
                let kd = self.dc(&kt);
                let id = self.ic(msg);
                let v = self.rt1("jabr_map_get", &[m, bits, kd, id]);
                Ok((Some(self.from_bits(v, &vt)), *vt))
            }
            E::Index(obj, idx) if matches!(&obj.k, E::Name(n) if self.hoisted.contains_key(n)) => {
                let E::Name(n) = &obj.k else { unreachable!() };
                let (len, data, item) = self.hoisted[n].clone();
                let i = self.gen_val(idx, &NT::Int)?;
                let msg = self.index_msg(e);
                let j = self.check_index(i, len, msg);
                Ok((Some(self.load_at(data, j, &item)), item))
            }
            E::Index(obj, idx) => {
                let (o, ot) = match &obj.k {
                    // (nothing can change it before the item is read)
                    E::Name(n) if self.lookup(n).is_some() && crate::lower::quiet(idx) => {
                        let (var, t, _) = self.lookup(n).unwrap();
                        (self.b.use_var(var), t)
                    }
                    _ => self.gen_any(obj)?,
                };
                let i = self.gen_val(idx, &NT::Int)?;
                let msg = self.cx.msg(
                    e.line,
                    e.col,
                    "E0708",
                    "index \u{1} is out of range (length \u{1})".into(),
                    Some("use get(xs, i), which returns none when the index is out of range".into()),
                );
                match ot {
                    NT::Str => {
                        let id = self.ic(msg);
                        Ok((Some(self.rt1("jabr_str_index", &[o, i, id])), NT::Str))
                    }
                    NT::List(item) => {
                        let v = self.list_get(o, i, &item, msg);
                        Ok((Some(v), *item))
                    }
                    NT::Map(..) => unreachable!("map indexing is handled above"),
                    NT::Tuple(ts) => match &idx.k {
                        E::Lit(Lit::Int(k)) if (*k as usize) < ts.len() => {
                            let it = ts[*k as usize].clone();
                            Ok((Some(self.obj_get(o, *k as usize, &it)), it))
                        }
                        _ => self.unsupported(e.line, e.col, "indexing a tuple with a computed index"),
                    },
                    _ => self.unsupported(e.line, e.col, "indexing this value"),
                }
            }
            E::If(cond, then, else_) => {
                let t = match want {
                    Some(t) => t.clone(),
                    None => self.ty_of(e, &mut vec![])?,
                };
                let c = self.gen_val(cond, &NT::Bool)?;
                let then_b = self.b.create_block();
                let else_b = self.b.create_block();
                let merge = self.b.create_block();
                if has_value(&t) {
                    self.b.append_block_param(merge, clif(&t));
                }
                self.b.ins().brif(c, then_b, &[], else_b, &[]);
                for (block, branch) in [(then_b, Some(then.as_ref())), (else_b, else_.as_deref())] {
                    self.b.switch_to_block(block);
                    self.scopes.push(HashMap::new());
                    let v = match branch {
                        Some(x) if has_value(&t) => self.gen_as(x, &t)?,
                        Some(x) => {
                            self.gen_stmt(x)?;
                            None
                        }
                        None => self.coerce(None, &NT::None, &t, e)?,
                    };
                    self.scopes.pop();
                    let args: Vec<BlockArg> = v.into_iter().map(BlockArg::Value).collect();
                    self.b.ins().jump(merge, &args);
                }
                self.b.switch_to_block(merge);
                let v = if has_value(&t) { Some(self.b.block_params(merge)[0]) } else { None };
                Ok((v, t))
            }
            E::Block(stmts) => {
                self.scopes.push(HashMap::new());
                let mut last = (None, NT::None);
                for (i, s) in stmts.iter().enumerate() {
                    let is_last = i + 1 == stmts.len();
                    last = if is_last && want != Some(&NT::None) { self.gen(s, want)? } else { self.gen_stmt(s)? };
                }
                self.scopes.pop();
                Ok(last)
            }
            E::Let(pat, mutable, ann, value) => {
                let mut refines = vec![];
                let mut t = match ann {
                    Some(a) => match self.cx.resolve(a) {
                        Some((t, r)) => {
                            refines = r;
                            t
                        }
                        None => return self.unsupported(a.line, a.col, "this type"),
                    },
                    None if matches!(value.k, E::Lambda(..)) => {
                        let text = self.cx.p.inferred.get(&(self.cx.mid, e.line, e.col)).cloned().unwrap_or_default();
                        match crate::parser::parse_type_text(&text).ok().and_then(|te| self.cx.resolve(&te)) {
                            Some((t @ NT::Fn(..), _)) => t,
                            _ => {
                                self.cx.errors.push(
                                    JabrError::new("the native backend needs the parameter types of this lambda", value.line, value.col, "E0801")
                                        .with_fix(Some("give the variable a type, for example `let f: int -> int = x -> x * 2`".into())),
                                );
                                return Err(());
                            }
                        }
                    }
                    None => self.ty_of(value, &mut vec![])?,
                };
                if has_unknown(&t) {
                    // `var m = {}`: the type checker worked out what it will hold
                    if let Some(text) = self.cx.p.inferred.get(&(self.cx.mid, e.line, e.col)).cloned() {
                        if let Some((known, _)) = crate::parser::parse_type_text(&text).ok().and_then(|te| self.cx.resolve(&te)) {
                            t = held(known);
                        }
                    }
                }
                let t = held(t);
                if t == NT::Never && !matches!(pat.k, P::Wild) {
                    self.gen(value, None)?;
                    let v = self.ic(0);
                    self.bind_pat(pat, v, &t, *mutable)?;
                } else if has_value(&t) {
                    let v = self.gen_val(value, &t)?;
                    self.share(value, v, &t);
                    self.check_refines(&refines, v, &t, &format!("let {}", let_name(pat)), e.line, e.col)?;
                    self.bind_pat(pat, v, &t, *mutable)?;
                    if self.top && self.scopes.len() == 2 {
                        for n in pat_binds(pat) {
                            let key = (self.cx.mid, n.clone());
                            if self.cx.globals.contains_key(&key) {
                                let (var, t, _) = self.lookup(&n).unwrap();
                                self.cx.globals.get_mut(&key).unwrap().1 = Some(t);
                                self.globals.insert(key, var);
                                self.store_global(&n);
                            }
                        }
                    }
                    if *mutable {
                        for n in pat_binds(pat) {
                            self.make_cell(&n);
                        }
                    }
                } else if matches!(pat.k, P::Wild) {
                    self.gen_stmt(value)?;
                } else {
                    return self.unsupported(pat.line, pat.col, "a variable holding none");
                }
                Ok((None, NT::None))
            }
            E::Assign(target, op, value) => self.gen_assign(e, target, op, value),
            E::While(cond, body) => {
                let hoisted = self.hoist_lists(&[cond, body]);
                let head = self.b.create_block();
                let body_b = self.b.create_block();
                let exit = self.b.create_block();
                self.b.ins().jump(head, &[]);
                self.b.switch_to_block(head);
                if self.may_allocate(cond) || self.may_allocate(body) {
                    self.gc_poll();
                }
                let c = self.gen_val(cond, &NT::Bool)?;
                self.b.ins().brif(c, body_b, &[], exit, &[]);
                self.b.switch_to_block(body_b);
                self.loops.push((exit, head));
                self.gen_stmt(body)?;
                self.loops.pop();
                self.b.ins().jump(head, &[]);
                self.b.switch_to_block(exit);
                self.unhoist(hoisted);
                Ok((None, NT::None))
            }
            E::For(pat, iter, body) => self.gen_for(pat, iter, body),
            E::Break | E::Continue => {
                let Some(&(exit, next)) = self.loops.last() else { return self.unsupported(e.line, e.col, "`break` or `continue` here") };
                self.b.ins().jump(if matches!(e.k, E::Break) { exit } else { next }, &[]);
                let dead = self.b.create_block();
                self.b.switch_to_block(dead);
                Ok((None, NT::Never))
            }
            E::Return(value) => {
                let ret = self.info.as_ref().map(|i| i.ret.clone());
                let Some(ret) = ret else { return self.unsupported(e.line, e.col, "`return` outside a function") };
                let v = match value {
                    Some(x) if has_value(&ret) => {
                        let v = self.gen_as(x, &ret)?;
                        if let Some(v) = v {
                            self.share(x, v, &ret);
                        }
                        v
                    }
                    Some(x) => {
                        self.gen_stmt(x)?;
                        None
                    }
                    None => self.coerce(None, &NT::None, &ret, e)?,
                };
                self.emit_return(v)?;
                Ok((None, NT::Never))
            }
            E::Call(f, args, kwargs) => {
                let mut srcs: Vec<Src> = vec![];
                let name = match &f.k {
                    E::Name(n) => n.clone(),
                    E::Attr(obj, AttrName::Field(n)) => {
                        let ot = self.ty_of(obj, &mut vec![])?;
                        if let Some(NT::Fn(ps, ret)) = self.field_type(&ot, n) {
                            // a record field holding a function: op.run(x)
                            let (o, ot) = self.gen_any(obj)?;
                            let Some((fv, _)) = self.field_of(o, &ot, n) else {
                                return self.unsupported(e.line, e.col, "this field");
                            };
                            return self.call_closure(fv, &ps, &ret, args.iter().map(Src::E).collect(), e);
                        }
                        srcs.push(Src::E(obj));
                        n.clone()
                    }
                    _ => {
                        // calling a function value: fs[0](x), make_adder(1)(2)
                        if let NT::Fn(ps, ret) = self.ty_of(f, &mut vec![])? {
                            let fv = self.gen_val(f, &NT::Fn(ps.clone(), ret.clone()))?;
                            return self.call_closure(fv, &ps, &ret, args.iter().map(Src::E).collect(), e);
                        }
                        return self.unsupported(e.line, e.col, "this kind of call");
                    }
                };
                srcs.extend(args.iter().map(Src::E));
                self.call(&name, srcs, kwargs, e)
            }
            E::Pipe(left, f, args) => {
                let E::Name(n) = &f.k else { return self.unsupported(e.line, e.col, "this kind of pipe") };
                let mut srcs = vec![Src::E(left.as_ref())];
                srcs.extend(args.iter().map(Src::E));
                self.call(n, srcs, &[], e)
            }
            E::Attr(obj, AttrName::Field(n)) => {
                let ot = self.ty_of(obj, &mut vec![])?;
                if ot.is_obj() {
                    let (o, ot) = self.gen_any(obj)?;
                    if let Some((v, t)) = self.field_of(o, &ot, n) {
                        return Ok((Some(v), t));
                    }
                    return self.call(n, vec![Src::V(o, ot)], &[], e);
                }
                self.call(n, vec![Src::E(obj)], &[], e)
            }
            E::Lambda(params, body) => match want {
                Some(NT::Fn(ps, ret)) => {
                    let (ps, ret) = (ps.clone(), (**ret).clone());
                    let v = self.make_lambda(params, body, &ps, &ret, e)?;
                    Ok((Some(v), NT::Fn(ps, Box::new(ret))))
                }
                _ => {
                    self.cx.errors.push(
                        JabrError::new("the native backend needs the parameter types of this lambda", e.line, e.col, "E0801")
                            .with_fix(Some("use it in a pipeline, pass it to a function, or give it a type: `let f: int -> int = x -> x * 2`".into())),
                    );
                    Err(())
                }
            },
        }
    }

    // ---------- match ----------

    fn gen_match(&mut self, e: &Expr, subject: &Expr, arms: &[(Pat, Expr)], want: Option<&NT>) -> R<(Option<Value>, NT)> {
        let t = match want {
            Some(t) => t.clone(),
            None => self.ty_of(e, &mut vec![])?,
        };
        let (v, st) = self.gen_any(subject)?;
        // `match a  b -> ...`: b stays as a was, whatever happens to a
        if arms.iter().any(|(p, _)| match &p.k {
            P::Bind(_) => true,
            P::Guard(p, _) => matches!(p.k, P::Bind(_)),
            _ => false,
        }) {
            self.share(subject, v, &st);
        }
        let merge = self.b.create_block();
        if has_value(&t) {
            self.b.append_block_param(merge, clif(&t));
        }
        for (i, (pat, body)) in arms.iter().enumerate() {
            let next = self.b.create_block();
            self.scopes.push(HashMap::new());
            // after a `none ->` arm the value is known to be there: match the value itself
            let at = arm_type(&st, arms, i);
            let pv = if at != st { self.obj_get(v, 0, &at) } else { v };
            self.test_pat(pat, pv, &at, next)?;
            let r = if has_value(&t) {
                self.gen_as(body, &t)?
            } else {
                self.gen_stmt(body)?;
                None
            };
            self.scopes.pop();
            let args: Vec<BlockArg> = r.into_iter().map(BlockArg::Value).collect();
            self.b.ins().jump(merge, &args);
            self.b.switch_to_block(next);
        }
        let msg = self.cx.msg(
            e.line,
            e.col,
            "E0705",
            "no match arm handles \u{1}".into(),
            Some("add an arm for this case, or `_ -> ...` as the last arm".into()),
        );
        let id = self.ic(msg);
        let bits = self.to_bits(v, &st);
        let d = self.dc(&st);
        self.rt("jabr_fail_val", &[id, bits, d]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.b.switch_to_block(merge);
        let r = if has_value(&t) { Some(self.b.block_params(merge)[0]) } else { None };
        Ok((r, t))
    }

    /// Check that `v` matches `pat` (jumping to `fail` if not) and bind its names.
    fn test_pat(&mut self, pat: &Pat, v: Value, t: &NT, fail: cranelift_codegen::ir::Block) -> R<()> {
        if *t == NT::Never {
            return self.bind_pat(pat, v, t, false);
        }
        let cont = self.b.create_block();
        match &pat.k {
            P::Wild => {}
            P::Bind(n) => self.bind(n, v, t.clone(), false),
            P::Lit(l) => {
                let ok = match (l, t) {
                    (Lit::Int(x), NT::Int) => self.b.ins().icmp_imm(IntCC::Equal, v, *x as i64),
                    (Lit::Int(x), NT::Float) => {
                        let c = self.b.ins().f64const(*x as f64);
                        self.b.ins().fcmp(FloatCC::Equal, v, c)
                    }
                    (Lit::Float(x), NT::Float) => {
                        let c = self.b.ins().f64const(*x);
                        self.b.ins().fcmp(FloatCC::Equal, v, c)
                    }
                    (Lit::Bool(x), NT::Bool) => self.b.ins().icmp_imm(IntCC::Equal, v, *x as i64),
                    (Lit::Str(x), NT::Str) => {
                        let lit = self.str_lit(x);
                        self.rt1("jabr_str_eq", &[v, lit])
                    }
                    (Lit::None, NT::Opt(_)) => self.b.ins().icmp_imm(IntCC::Equal, v, 0),
                    _ => return self.unsupported(pat.line, pat.col, "this pattern"),
                };
                self.b.ins().brif(ok, cont, &[], fail, &[]);
                self.b.switch_to_block(cont);
                return Ok(());
            }
            P::Tuple(items) => {
                let NT::Tuple(ts) = t else { return self.unsupported(pat.line, pat.col, "this pattern") };
                for (i, (p, it)) in items.iter().zip(ts.clone().iter()).enumerate() {
                    let x = self.obj_get(v, i, it);
                    self.test_pat(p, x, it, fail)?;
                }
            }
            P::Guard(inner, cond) => {
                // the pattern's names are bound by now, so the guard can use them
                self.test_pat(inner, v, t, fail)?;
                let ok = self.gen_val(cond, &NT::Bool)?;
                self.b.ins().brif(ok, cont, &[], fail, &[]);
                self.b.switch_to_block(cont);
                return Ok(());
            }
            P::List(items, rest) => {
                let NT::List(item) = t else { return self.unsupported(pat.line, pat.col, "this pattern") };
                let item = (**item).clone();
                let len = self.list_len(v);
                let n = items.len() as i64;
                let ok = if rest.is_none() {
                    self.b.ins().icmp_imm(IntCC::Equal, len, n)
                } else {
                    self.b.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, len, n)
                };
                let inner = self.b.create_block();
                self.b.ins().brif(ok, inner, &[], fail, &[]);
                self.b.switch_to_block(inner);
                for (i, p) in items.iter().enumerate() {
                    let idx = self.ic(i as i64);
                    let x = self.load_item(v, idx, &item);
                    self.test_pat(p, x, &item, fail)?;
                }
                if let Some(r) = rest {
                    if r != "_" {
                        let from = self.ic(n);
                        let to = self.ic(i64::MAX);
                        let tail = self.rt1("jabr_list_slice", &[v, from, to]);
                        self.bind(r, tail, t.clone(), false);
                    }
                }
            }
            P::Ctor(name, args) if (name == "Ok" || name == "Err") && matches!(t, NT::Res(..)) => {
                let NT::Res(ok, er) = t else { unreachable!() };
                let tag = self.b.ins().load(types::I64, MemFlags::trusted(), v, 0);
                let ok_tag = self.b.ins().icmp_imm(IntCC::Equal, tag, (name == "Err") as i64);
                let inner = self.b.create_block();
                self.b.ins().brif(ok_tag, inner, &[], fail, &[]);
                self.b.switch_to_block(inner);
                if let Some(p) = args.first() {
                    let ft = if name == "Ok" { (**ok).clone() } else { (**er).clone() };
                    let x = if has_value(&ft) { self.obj_get(v, 0, &ft) } else { self.ic(0) };
                    self.test_pat(p, x, &ft, fail)?;
                }
            }
            P::Ctor(name, args) => {
                let Some((ti, vidx)) = self.cx.ctor(name) else {
                    return self.unsupported(pat.line, pat.col, &format!("the pattern {}", name));
                };
                let Some(fields) = self.cx.variant_fields(&ti, vidx) else {
                    return self.unsupported(pat.line, pat.col, "a type with these field types");
                };
                if !Cx::<M>::is_record(&ti) {
                    let tag = self.b.ins().load(types::I64, MemFlags::trusted(), v, 0);
                    let ok = self.b.ins().icmp_imm(IntCC::Equal, tag, vidx as i64);
                    let inner = self.b.create_block();
                    self.b.ins().brif(ok, inner, &[], fail, &[]);
                    self.b.switch_to_block(inner);
                }
                for (i, (p, (_, ft, _))) in args.iter().zip(fields.iter()).enumerate() {
                    let x = self.obj_get(v, i, ft);
                    self.test_pat(p, x, ft, fail)?;
                }
            }
        }
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
        Ok(())
    }

    fn overflow_msg(&mut self, e: &Expr) -> i64 {
        self.cx.msg(e.line, e.col, "E0703", "integer overflow (result doesn't fit in 64 bits)".into(), None)
    }

    // ---------- lists ----------

    fn list_len(&mut self, list: Value) -> Value {
        self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_LEN)
    }

    fn item_addr(&mut self, list: Value, i: Value, item: &NT) -> Value {
        let data = self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_DATA);
        self.addr_at(data, i, item)
    }

    fn addr_at(&mut self, data: Value, i: Value, item: &NT) -> Value {
        let off = if width(item) == 1 { i } else { self.b.ins().ishl_imm(i, 3) };
        self.b.ins().iadd(data, off)
    }

    /// xs[i], with no bounds check.
    fn load_item(&mut self, list: Value, i: Value, item: &NT) -> Value {
        let data = self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_DATA);
        self.load_at(data, i, item)
    }

    /// Item i of the items at `data`, with no bounds check.
    fn load_at(&mut self, data: Value, i: Value, item: &NT) -> Value {
        let addr = self.addr_at(data, i, item);
        if width(item) == 1 {
            self.b.ins().load(types::I8, MemFlags::trusted(), addr, 0)
        } else {
            let bits = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
            self.from_bits(bits, item)
        }
    }

    /// xs[i] = v, with no bounds check.
    fn store_item(&mut self, list: Value, i: Value, v: Value, item: &NT) {
        let data = self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_DATA);
        self.store_at(data, i, v, item);
    }

    fn store_at(&mut self, data: Value, i: Value, v: Value, item: &NT) {
        let addr = self.addr_at(data, i, item);
        let v = if width(item) == 1 { v } else { self.to_bits(v, item) };
        self.b.ins().store(MemFlags::trusted(), v, addr, 0);
    }

    /// A new empty list with room for `n` items.
    fn new_list(&mut self, n: Value, item: &NT) -> Value {
        let w = self.ic(width(item));
        self.rt1("jabr_list_new", &[n, w])
    }

    fn map_put(&mut self, m: Value, k: Value, kt: &NT, v: Value, vt: &NT) {
        let kb = self.to_bits(k, kt);
        let vb = self.to_bits(v, vt);
        let kd = self.dc(kt);
        self.rt("jabr_map_put", &[m, kb, vb, kd]);
    }

    /// The position of a key in a map, or -1.
    fn map_find(&mut self, m: Value, k: Value, kt: &NT) -> Value {
        let kb = self.to_bits(k, kt);
        let kd = self.dc(kt);
        self.rt1("jabr_map_find", &[m, kb, kd])
    }

    /// The right side of an assignment to something of type t: converted to it already for `=`.
    fn assigned_value(&mut self, value: &Expr, t: &NT, op: &str) -> R<(Value, NT)> {
        if op != "=" {
            return self.gen_any(value);
        }
        let v = self.gen_val(value, t)?;
        self.share(value, v, t);
        Ok((v, t.clone()))
    }

    /// What `x op= new` gives x, which holds `cur` now.
    fn updated(&mut self, cur: Value, new: (Value, NT), t: &NT, op: &str, e: &Expr) -> R<Value> {
        let (res, rt) = self.arith(&op[..1], cur, t, new.0, &new.1, e)?;
        Ok(self.coerce(Some(res), &rt, t, e)?.unwrap_or(res))
    }

    /// m[k] = v (or m[k] += v) on a `var` map: copy first if another name may see it.
    fn map_assign(&mut self, e: &Expr, target: &Expr, var: Variable, kt: &NT, vt: &NT, idx: &Expr, op: &str, value: &Expr) -> R<(Option<Value>, NT)> {
        let new = self.assigned_value(value, vt, op)?;
        let k = self.gen_val(idx, kt)?;
        let m = self.b.use_var(var);
        let v = if op == "=" {
            new.0
        } else {
            let msg = self.cx.msg(target.line, target.col, "E0708", "key \u{1} is not in the map".into(),
                Some("use get(m, key), which returns none for a missing key".into()));
            let bits = self.to_bits(k, kt);
            let kd = self.dc(kt);
            let id = self.ic(msg);
            let cur = self.rt1("jabr_map_get", &[m, bits, kd, id]);
            let cur = self.from_bits(cur, vt);
            self.updated(cur, new, vt, op, e)?
        };
        let shared = self.b.ins().load(types::I64, MemFlags::trusted(), m, LIST_SHARED);
        let copy_b = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(shared, copy_b, &[], cont, &[]);
        self.b.switch_to_block(copy_b);
        let copied = self.rt1("jabr_map_copy", &[m]);
        self.b.def_var(var, copied);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
        let m = self.b.use_var(var);
        self.map_put(m, k, kt, v, vt);
        Ok((None, NT::None))
    }

    /// Append to a list: inline when there's room, otherwise the runtime grows it.
    fn list_push(&mut self, list: Value, v: Value, item: &NT) {
        let len = self.list_len(list);
        let cap = self.b.ins().load(types::I64, MemFlags::trusted(), list, 8);
        let full = self.b.ins().icmp(IntCC::SignedGreaterThanOrEqual, len, cap);
        let slow = self.b.create_block();
        let fast = self.b.create_block();
        let done = self.b.create_block();
        self.b.set_cold_block(slow);
        self.b.ins().brif(full, slow, &[], fast, &[]);
        self.b.switch_to_block(slow);
        let bits = self.to_bits(v, item);
        let w = self.ic(width(item));
        self.rt("jabr_list_push", &[list, bits, w]);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(fast);
        self.store_item(list, len, v, item);
        let len1 = self.b.ins().iadd_imm(len, 1);
        self.b.ins().store(MemFlags::trusted(), len1, list, LIST_LEN);
        self.b.ins().jump(done, &[]);
        self.b.switch_to_block(done);
    }

    /// xs[i] with a bounds check (message `msg` shows the index and the length).
    fn list_get(&mut self, list: Value, i: Value, item: &NT, msg: i64) -> Value {
        let len = self.list_len(list);
        let j = self.check_index(i, len, msg);
        self.load_item(list, j, item)
    }

    /// A negative index counts from the end (-1 is the last item): i, or len + i when i < 0.
    /// (Without a branch: the sign of i, as all ones or all zeros, selects len.)
    fn norm_index(&mut self, i: Value, len: Value) -> Value {
        let sign = self.b.ins().sshr_imm(i, 63);
        let back = self.b.ins().band(sign, len);
        self.b.ins().iadd(i, back)
    }

    /// The position for index i (negative counts from the end); fails (message `msg`, which
    /// shows i and the length) unless -len <= i < len. The usual case, 0 <= i < len, costs one
    /// compare; a negative index is handled on the side path that also reports errors.
    fn check_index(&mut self, i: Value, len: Value, msg: i64) -> Value {
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
        let other = self.b.create_block();
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.append_block_param(cont, types::I64);
        self.b.set_cold_block(other);
        self.b.set_cold_block(fail);
        self.b.ins().brif(inside, cont, &[BlockArg::Value(i)], other, &[]);
        self.b.switch_to_block(other);
        // a negative i from -len to -1 is position len + i
        let j = self.b.ins().iadd(i, len);
        let negative = self.b.ins().icmp_imm(IntCC::SignedLessThan, i, 0);
        let fits = self.b.ins().icmp(IntCC::UnsignedLessThan, j, len);
        let ok = self.b.ins().band(negative, fits);
        self.b.ins().brif(ok, cont, &[BlockArg::Value(j)], fail, &[]);
        self.b.switch_to_block(fail);
        let id = self.ic(msg);
        self.rt("jabr_fail_index", &[id, i, len]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.b.switch_to_block(cont);
        self.b.block_params(cont)[0]
    }

    /// Before a loop: a list the loop uses only as `xs[i]` (to read or to change items) is
    /// copied once here if another name may see it, and its length and items pointer are read
    /// once, instead of on every iteration. Only for loops that can't allocate, so the collector
    /// can't run inside them (it doesn't move objects, but could free one the loop no longer
    /// names). Returns the names to pass to unhoist after the loop.
    fn hoist_lists(&mut self, parts: &[&Expr]) -> Vec<String> {
        if parts.iter().any(|p| self.may_allocate(p)) {
            return vec![];
        }
        let mut names: Vec<String> = vec![];
        for p in parts {
            p.walk(&mut |n: &Expr| {
                if let E::Index(o, _) = &n.k {
                    if let E::Name(x) = &o.k {
                        if !names.contains(x) {
                            names.push(x.clone());
                        }
                    }
                }
            });
        }
        let mut done = vec![];
        for x in names {
            if self.hoisted.contains_key(&x) {
                continue;
            }
            let Some((var, NT::List(item), _)) = self.lookup(&x) else { continue };
            let item = *item;
            if item == NT::Never || has_unknown(&item) {
                continue;
            }
            let mut writes = false;
            if !parts.iter().all(|p| index_only(p, &x, &mut writes)) {
                continue;
            }
            if writes {
                let list = self.b.use_var(var);
                let shared = self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_SHARED);
                let copy_b = self.b.create_block();
                let cont = self.b.create_block();
                self.b.ins().brif(shared, copy_b, &[], cont, &[]);
                self.b.switch_to_block(copy_b);
                let copied = self.rt1("jabr_list_copy", &[list]);
                self.b.def_var(var, copied);
                self.b.ins().jump(cont, &[]);
                self.b.switch_to_block(cont);
            }
            let list = self.b.use_var(var);
            let len = self.list_len(list);
            let data = self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_DATA);
            self.hoisted.insert(x.clone(), (len, data, item));
            done.push(x);
        }
        done
    }

    fn unhoist(&mut self, names: Vec<String>) {
        for n in names {
            self.hoisted.remove(&n);
        }
    }

    /// sort, min and max order only numbers, strings and tuples, as the interpreter does:
    /// a non-empty list of anything else is an error (E0402).
    fn check_sortable(&mut self, list: Value, item: &NT, fname: &str, e: &Expr) {
        let kind = match item {
            NT::Bool => "bool",
            NT::List(_) => "list",
            NT::Map(..) => "map",
            _ => return,
        };
        let text = format!("{} can only sort numbers, strings or tuples (all of one kind); got {}", fname, kind);
        let msg = self.cx.msg(e.line, e.col, "E0402", text, None);
        let len = self.list_len(list);
        let nonempty = self.b.ins().icmp_imm(IntCC::NotEqual, len, 0);
        self.fail_if(nonempty, msg, None);
    }

    /// Can this code create new strings, lists or other objects? A loop that can't doesn't
    /// need a safe point: it makes no garbage (calls to user functions have their own).
    fn may_allocate(&self, e: &Expr) -> bool {
        if self.cx.props_mode {
            return true; // property tests: every loop is a safe point, where a slow call can stop
        }
        let mut alloc = false;
        e.walk(&mut |n: &Expr| {
            alloc |= match &n.k {
                E::Call(..) | E::Pipe(..) | E::List(_) | E::Map(_) | E::Tuple(_) | E::Str(_) | E::With(..) => true,
                E::Lambda(..) | E::Match(..) | E::Try(_) | E::Lit(Lit::Str(_)) => true,
                E::Attr(_, AttrName::Field(_)) => true, // may be a dot call
                E::Binary(op, l, r) if op == "+" => !(self.is_number(l) && self.is_number(r)),
                E::Assign(t, op, v) if op == "+=" => !(self.is_number(t) && self.is_number(v)),
                _ => false,
            }
        });
        alloc
    }

    /// Is this certainly an int or float? (Unknown means no.)
    fn is_number(&self, e: &Expr) -> bool {
        match &e.k {
            E::Lit(Lit::Int(_)) | E::Lit(Lit::Float(_)) => true,
            E::Name(n) => matches!(self.lookup(n), Some((_, NT::Int | NT::Float, _))),
            E::Unary(op, x) => op == "-" && self.is_number(x),
            E::Binary(op, l, r) => ["+", "-", "*", "/", "%"].contains(&op.as_str()) && self.is_number(l) && self.is_number(r),
            E::Index(obj, _) => match &obj.k {
                E::Name(n) => matches!(self.lookup(n), Some((_, NT::List(t), _)) if t.is_num()),
                _ => false,
            },
            _ => false,
        }
    }

    /// Start a loop over a list; returns the loop state and the current item.
    fn loop_begin(&mut self, list: Value, item: &NT) -> (Lp, Value) {
        self.loop_begin_poll(list, item, true)
    }

    fn loop_begin_poll(&mut self, list: Value, item: &NT, poll: bool) -> (Lp, Value) {
        self.seq_begin(Seq::L(list), item, poll)
    }

    /// Start a loop over a list or a range; returns the loop state and the current item.
    fn seq_begin(&mut self, seq: Seq, item: &NT, poll: bool) -> (Lp, Value) {
        let idx = self.b.declare_var(types::I64);
        let first = match seq {
            Seq::L(_) => self.ic(0),
            Seq::R(start, _, _) => start,
        };
        self.b.def_var(idx, first);
        let head = self.b.create_block();
        let body = self.b.create_block();
        let exit = self.b.create_block();
        self.b.ins().jump(head, &[]);
        self.b.switch_to_block(head);
        if poll {
            self.gc_poll();
        }
        let i = self.b.use_var(idx);
        let go = match seq {
            Seq::L(list) => {
                let len = self.list_len(list);
                self.b.ins().icmp(IntCC::SignedLessThan, i, len)
            }
            Seq::R(_, end, step) => {
                let below = self.b.ins().icmp(IntCC::SignedLessThan, i, end);
                let above = self.b.ins().icmp(IntCC::SignedGreaterThan, i, end);
                let up = self.b.ins().icmp_imm(IntCC::SignedGreaterThan, step, 0);
                self.b.ins().select(up, below, above)
            }
        };
        self.b.ins().brif(go, body, &[], exit, &[]);
        self.b.switch_to_block(body);
        let (v, step) = match seq {
            Seq::L(list) => (self.load_item(list, i, item), None),
            Seq::R(_, _, step) => (i, Some(step)),
        };
        (Lp { head, exit, idx, step }, v)
    }

    /// The number of items a loop over `seq` sees.
    fn seq_len(&mut self, seq: Seq) -> Value {
        match seq {
            Seq::L(list) => self.list_len(list),
            Seq::R(a, b, step) => self.rt1("jabr_range_len", &[a, b, step]),
        }
    }

    /// start, end and step of range(...), with the check that the step isn't 0.
    fn range_vals(&mut self, args: &[Expr], at: &Expr) -> R<(Value, Value, Value)> {
        let vals: Vec<Value> = args.iter().map(|a| self.gen_val(a, &NT::Int)).collect::<R<_>>()?;
        let (start, end, step) = match vals.len() {
            1 => (self.ic(0), vals[0], self.ic(1)),
            2 => (vals[0], vals[1], self.ic(1)),
            _ => (vals[0], vals[1], vals[2]),
        };
        if vals.len() == 3 {
            let zero_step = self.b.ins().icmp_imm(IntCC::Equal, step, 0);
            let msg = self.cx.msg(at.line, at.col, "E0420", "range step can't be 0".into(), None);
            self.fail_if(zero_step, msg, None);
        }
        Ok((start, end, step))
    }

    fn loop_end(&mut self, lp: &Lp) {
        let i = self.b.use_var(lp.idx);
        let next = match lp.step {
            Some(step) => self.b.ins().iadd(i, step),
            None => self.b.ins().iadd_imm(i, 1),
        };
        self.b.def_var(lp.idx, next);
        self.b.ins().jump(lp.head, &[]);
        self.b.switch_to_block(lp.exit);
    }

    // ---------- tests ----------

    /// The last line of a test: report whether it passed (see rt::jabr_test_result).
    fn gen_test_check(&mut self, c: &TestCheck) -> R<()> {
        match c {
            TestCheck::Eq(e) => {
                let ok = self.gen_val(e, &NT::Bool)?;
                let (lv, lt) = match self.lookup("%left") {
                    Some((v, t, _)) => (self.b.use_var(v), t),
                    None => return self.unsupported(e.line, e.col, "comparing these values in a test"),
                };
                let (rv, rt) = match self.lookup("%right") {
                    Some((v, t, _)) => (self.b.use_var(v), t),
                    None => return self.unsupported(e.line, e.col, "comparing these values in a test"),
                };
                let (lb, rb) = (self.to_bits(lv, &lt), self.to_bits(rv, &rt));
                let (ld, rd) = (self.dc(&lt), self.dc(&rt));
                self.rt("jabr_test_result", &[ok, lb, ld, rb, rd]);
            }
            TestCheck::True(e) => {
                let ok = self.gen_val(e, &NT::Bool)?;
                let zero = self.ic(0);
                self.rt("jabr_test_result", &[ok, zero, zero, zero, zero]);
            }
        }
        Ok(())
    }

    // ---------- function values ----------

    /// The machine signature of a function value's code: the closure, then the arguments.
    fn closure_sig(&self, params: &[NT], ret: &NT) -> Signature {
        let mut sig = self.cx.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.extend(params.iter().map(|t| AbiParam::new(clif(t))));
        if has_value(ret) {
            sig.returns.push(AbiParam::new(clif(ret)));
        }
        sig
    }

    /// A closure object for code `id`, named `name` when printed, holding `caps`.
    fn closure_obj(&mut self, id: FuncId, name: &str, caps: &[(Value, NT)]) -> Value {
        let o = self.obj_new(0, 2 + caps.len());
        let f = self.fref(id);
        let code = self.b.ins().func_addr(types::I64, f);
        self.b.ins().store(MemFlags::trusted(), code, o, 16);
        let label = self.str_lit(name);
        self.b.ins().store(MemFlags::trusted(), label, o, 24);
        for (i, (v, t)) in caps.iter().enumerate() {
            self.obj_set(o, 2 + i, *v, t);
        }
        o
    }

    /// A lambda as a value of type `(ps) -> ret`. Its body is compiled later as a function of
    /// its own; the variables it uses from around it are copied into the closure (they are
    /// `let`s, so they can't change afterwards).
    fn make_lambda(&mut self, params: &[String], body: &Expr, ps: &[NT], ret: &NT, e: &Expr) -> R<Value> {
        if let [NT::Tuple(ts)] = ps {
            if params.len() > 1 && ts.len() == params.len() {
                // `(a, b) -> body` where a function of one tuple is expected:
                // `t -> match t (a, b) -> body`
                let (l, c) = (e.line, e.col);
                let pat = Pat { k: P::Tuple(params.iter().map(|n| Pat { k: P::Bind(n.clone()), line: l, col: c }).collect()), line: l, col: c };
                let subject = Box::new(Expr::new(E::Name("%tuple".into()), l, c));
                let unpacked = Expr::new(E::Match(subject, vec![(pat, body.clone())]), l, c);
                return self.make_lambda(&["%tuple".to_string()], &unpacked, ps, ret, e);
            }
        }
        if params.len() != ps.len() {
            return self.unsupported(e.line, e.col, "a lambda with this many parameters here");
        }
        let mut bad = None;
        body.walk(&mut |n: &Expr| {
            if matches!(n.k, E::Return(_) | E::Try(_)) {
                bad = Some("`return` or `?` inside a lambda");
            }
        });
        if let Some(what) = bad {
            return self.unsupported(e.line, e.col, what);
        }
        let mut used: Vec<String> = vec![];
        body.walk(&mut |n: &Expr| {
            if let E::Name(x) = &n.k {
                if !params.contains(x) && !used.contains(x) {
                    used.push(x.clone());
                }
            }
        });
        let mut caps: Vec<(String, Value, NT, Cap)> = vec![];
        for x in used {
            let Some((var, t, mutable)) = self.lookup(&x) else { continue };
            if self.shared_var(&x).is_some() {
                continue; // it reads the shared variable itself
            }
            if let Some((cell, changed)) = self.cells.get(&var.as_u32()).copied() {
                let at = self.b.use_var(cell);
                caps.push((x, at, t, Cap::Cell(changed)));
                continue;
            }
            if mutable && !var_copy_ok(&self.root, &x, e, body) {
                self.cx.errors.push(
                    JabrError::new(
                        format!("the native backend doesn't support a lambda that uses `var {}` when the variable changes after the lambda is made (or the lambda changes it) yet", x),
                        e.line,
                        e.col,
                        "E0801",
                    )
                    .with_fix(Some(format!("copy it first: `let {0}_now = {0}`, and use that in the lambda", x))),
                );
                return Err(());
            }
            let v = self.b.use_var(var);
            if t.is_container() {
                let one = self.ic(1);
                self.b.ins().store(MemFlags::trusted(), one, v, LIST_SHARED); // now two names see it
            }
            caps.push((x, v, t, Cap::Copy));
        }
        let sig = self.closure_sig(ps, ret);
        self.cx.lambdas += 1;
        let id = self.cx.module.declare_function(&format!("jabr_lambda_{}", self.cx.lambdas), Linkage::Local, &sig).expect("declare lambda");
        self.cx.pending.push(Pending {
            id,
            module: self.cx.mid,
            params: params.iter().cloned().zip(ps.iter().cloned()).collect(),
            ret: ret.clone(),
            caps: caps.iter().map(|(n, _, t, how)| (n.clone(), t.clone(), *how)).collect(),
            body: Ok(body.clone()),
        });
        let vals: Vec<(Value, NT)> = caps.into_iter().map(|(_, v, t, how)| (v, if how == Cap::Copy { t } else { NT::Int })).collect();
        Ok(self.closure_obj(id, "lambda", &vals))
    }

    /// A user function as a value, through a wrapper with the closure calling convention.
    fn fn_value(&mut self, info: &Rc<FnInfo>) -> Value {
        let key = (info.module, format!("{}{}", info.def.name, info.def.inst));
        let id = match self.cx.wrappers.get(&key) {
            Some(id) => *id,
            None => {
                let sig = self.closure_sig(&info.params, &info.ret);
                let id = self.cx.module.declare_function(&format!("jabr_fnval_{}_{}", key.0, key.1), Linkage::Local, &sig).expect("declare wrapper");
                self.cx.wrappers.insert(key, id);
                self.cx.pending.push(Pending {
                    id,
                    module: info.module,
                    params: info.names.iter().cloned().zip(info.params.iter().cloned()).collect(),
                    ret: info.ret.clone(),
                    caps: vec![],
                    body: Err(info.clone()),
                });
                id
            }
        };
        let name = info.def.name.clone();
        self.closure_obj(id, &name, &[])
    }

    /// Call the function value `f` of type `(ps) -> ret` with arguments.
    fn call_closure(&mut self, f: Value, ps: &[NT], ret: &NT, srcs: Vec<Src>, e: &Expr) -> R<(Option<Value>, NT)> {
        if srcs.len() != ps.len() {
            return self.unsupported(e.line, e.col, "calling a function value with this many arguments");
        }
        let mut args = vec![f];
        for (s, t) in srcs.into_iter().zip(ps) {
            args.push(self.arg_val(s, t, e)?);
        }
        // where the call is, for errors in the contract of the function called (see fn_value)
        let site = crate::lower::site_message(self.cx.p, self.cx.mid, e.line, e.col);
        self.cx.messages.push(site);
        let site = self.ic(self.cx.messages.len() as i64 - 1);
        let gv = self.cx.module.declare_data_in_func(self.cx.site, self.b.func);
        let addr = self.b.ins().global_value(types::I64, gv);
        self.b.ins().store(MemFlags::trusted(), site, addr, 0);
        let code = self.b.ins().load(types::I64, MemFlags::trusted(), f, 16);
        let sig = self.closure_sig(ps, ret);
        let sref = self.b.import_signature(sig);
        let call = self.b.ins().call_indirect(sref, code, &args);
        let r = self.b.inst_results(call).first().copied();
        self.reload_globals();
        Ok((r, ret.clone()))
    }

    /// Apply a function expression (inlined lambda, or a named function) to values.
    fn apply(&mut self, f: &Expr, args: Vec<(Value, NT)>, e: &Expr) -> R<(Option<Value>, NT)> {
        match &f.k {
            E::Lambda(params, body) => {
                // a lambda with n parameters given one n-item tuple takes it apart
                let args = match args.as_slice() {
                    [(v, NT::Tuple(ts))] if params.len() > 1 && ts.len() == params.len() => {
                        let (v, ts) = (*v, ts.clone());
                        ts.iter().enumerate().map(|(i, t)| (self.obj_get(v, i, t), t.clone())).collect()
                    }
                    _ => args,
                };
                if params.len() != args.len() {
                    return self.unsupported(f.line, f.col, "this lambda");
                }
                let mut has_return = false;
                body.walk(&mut |n: &Expr| has_return |= matches!(n.k, E::Return(_) | E::Try(_)));
                if has_return {
                    return self.unsupported(f.line, f.col, "`return` or `?` inside a lambda");
                }
                self.scopes.push(HashMap::new());
                for (p, (v, t)) in params.iter().zip(args) {
                    self.bind(p, v, t, false);
                }
                let r = self.gen(body, None);
                if let Ok((Some(v), t)) = &r {
                    self.share(body, *v, t); // (`xs | map (x -> a)` keeps a)
                }
                self.scopes.pop();
                r
            }
            E::Name(n) => {
                let srcs = args.into_iter().map(|(v, t)| Src::V(v, t)).collect();
                self.call(n, srcs, &[], e)
            }
            _ => match self.ty_of(f, &mut vec![])? {
                // a function computed by an expression: `xs | map adder(1)`
                NT::Fn(ps, ret) => {
                    let fv = self.gen_val(f, &NT::Fn(ps.clone(), ret.clone()))?;
                    let srcs = args.into_iter().map(|(v, t)| Src::V(v, t)).collect();
                    self.call_closure(fv, &ps, &ret, srcs, e)
                }
                _ => self.unsupported(f.line, f.col, "this kind of function value"),
            },
        }
    }

    fn apply_as(&mut self, f: &Expr, args: Vec<(Value, NT)>, t: &NT, e: &Expr) -> R<Value> {
        let (v, vt) = self.apply(f, args, e)?;
        match self.coerce(v, &vt, t, e)? {
            Some(v) => Ok(v),
            None => Ok(self.dummy(t)), // (it never gives anything back)
        }
    }

    /// map, where, any, all, count, reduce, sort_by, sort_desc_by and sum, as inline loops.
    fn pipeline(&mut self, name: &str, srcs: Vec<Src>, e: &Expr) -> R<(Option<Value>, NT)> {
        // range(...) | map ... loops over the numbers without making a list of them
        let fused = match srcs.first() {
            Some(Src::E(x)) => range_call(x).filter(|_| {
                matches!(name, "map" | "where" | "any" | "all" | "find" | "sum" | "reduce" | "group_by" | "count_by")
                    || (name == "count" && srcs.len() > 1)
            }),
            _ => None,
        };
        let mut it = srcs.into_iter();
        let (seq, lt) = match (it.next(), fused) {
            (Some(Src::E(x)), Some(args)) => {
                let (a, b, step) = self.range_vals(args, x)?;
                (Seq::R(a, b, step), NT::list(NT::Int))
            }
            (Some(Src::E(x)), None) => {
                let (v, t) = self.gen_any(x)?;
                (Seq::L(v), t)
            }
            (Some(Src::V(v, t)), _) => (Seq::L(v), t),
            (None, _) => return self.unsupported(e.line, e.col, &format!("{} without a list", name)),
        };
        // only the cases that can't be fused use `list`
        let list = match seq {
            Seq::L(v) => v,
            Seq::R(..) => self.ic(0),
        };
        let NT::List(item) = lt.clone() else { return self.unsupported(e.line, e.col, &format!("{} on this value", name)) };
        let item = *item;
        let rest: Vec<Src> = it.collect();
        if name == "count_by" && rest.is_empty() {
            let m = self.rt1("jabr_map_new", &[]);
            let (lp, v) = self.seq_begin(seq, &item, true);
            let bits = self.to_bits(v, &item);
            let kd = self.dc(&item);
            self.rt("jabr_map_count_add", &[m, bits, kd]);
            self.loop_end(&lp);
            return Ok((Some(m), NT::Map(Box::new(item), Box::new(NT::Int))));
        }
        if name == "sum" && item == NT::Never {
            return Ok((Some(self.ic(0)), NT::Int)); // `[] | sum`
        }
        if name == "sum" || (name == "count" && rest.is_empty()) {
            if name == "count" {
                return Ok((Some(self.list_len(list)), NT::Int));
            }
            let acc = self.b.declare_var(clif(&item));
            let zero = self.dummy(&item);
            self.b.def_var(acc, zero);
            let (lp, v) = self.seq_begin(seq, &item, true);
            let cur = self.b.use_var(acc);
            let next = if item == NT::Float {
                self.b.ins().fadd(cur, v)
            } else {
                let (r, of) = self.b.ins().sadd_overflow(cur, v);
                let msg = self.overflow_msg(e);
                self.fail_if(of, msg, None);
                r
            };
            self.b.def_var(acc, next);
            self.loop_end(&lp);
            return Ok((Some(self.b.use_var(acc)), item));
        }
        if name == "reduce" {
            let mut rest = rest.into_iter();
            let (Some(init), Some(Src::E(f))) = (rest.next(), rest.next()) else {
                return self.unsupported(e.line, e.col, "this reduce");
            };
            let (iv, it) = match init {
                Src::E(x) => self.gen_any(x)?,
                Src::V(v, t) => (v, t),
            };
            let acc_t = self.reduce_type(&it, &item, f, &mut vec![])?;
            let iv = self.coerce(Some(iv), &it, &acc_t, e)?.unwrap();
            if item == NT::Never {
                return Ok((Some(iv), acc_t));
            }
            let acc = self.b.declare_var(clif(&acc_t));
            self.b.def_var(acc, iv);
            let (lp, v) = self.seq_begin(seq, &item, true);
            let cur = self.b.use_var(acc);
            let r = self.apply_as(f, vec![(cur, acc_t.clone()), (v, item.clone())], &acc_t, e)?;
            self.b.def_var(acc, r);
            self.loop_end(&lp);
            return Ok((Some(self.b.use_var(acc)), acc_t));
        }
        let Some(Src::E(f)) = rest.into_iter().next() else {
            return self.unsupported(e.line, e.col, &format!("{} without a function", name));
        };
        if item == NT::Never {
            // `[]`: there's never an item to call the function with
            let zero = self.ic(0);
            return Ok(match name {
                "map" => {
                    let rt = self.fn_result_type_of(f, vec![item], &mut vec![])?;
                    (Some(self.new_list(zero, &rt)), NT::list(rt))
                }
                "count" => (Some(zero), NT::Int),
                "any" | "all" => (Some(self.b.ins().iconst(types::I8, (name == "all") as i64)), NT::Bool),
                "find" => (Some(zero), NT::opt(item)),
                "group_by" | "count_by" => {
                    let kt = self.fn_result_type_of(f, vec![item], &mut vec![])?;
                    let vt = if name == "group_by" { lt.clone() } else { NT::Int };
                    (Some(self.rt1("jabr_map_new", &[])), NT::Map(Box::new(kt), Box::new(vt)))
                }
                _ => (Some(list), lt),
            });
        }
        match name {
            "map" => {
                let rt = self.fn_result_type(f, vec![item.clone()], &mut vec![])?;
                let n = self.seq_len(seq);
                let out = self.new_list(n, &rt);
                let (lp, v) = self.seq_begin(seq, &item, true);
                let r = self.apply_as(f, vec![(v, item.clone())], &rt, e)?;
                self.list_push(out, r, &rt);
                self.loop_end(&lp);
                Ok((Some(out), NT::list(rt)))
            }
            "where" | "count" => {
                let zero = self.ic(0);
                let out = self.new_list(zero, &item);
                let counter = self.b.declare_var(types::I64);
                self.b.def_var(counter, zero);
                let (lp, v) = self.seq_begin(seq, &item, true);
                let keep = self.apply_as(f, vec![(v, item.clone())], &NT::Bool, e)?;
                let yes = self.b.create_block();
                let next = self.b.create_block();
                self.b.ins().brif(keep, yes, &[], next, &[]);
                self.b.switch_to_block(yes);
                if name == "where" {
                    self.list_push(out, v, &item);
                } else {
                    let c = self.b.use_var(counter);
                    let c1 = self.b.ins().iadd_imm(c, 1);
                    self.b.def_var(counter, c1);
                }
                self.b.ins().jump(next, &[]);
                self.b.switch_to_block(next);
                self.loop_end(&lp);
                if name == "where" {
                    Ok((Some(out), lt))
                } else {
                    Ok((Some(self.b.use_var(counter)), NT::Int))
                }
            }
            "any" | "all" => {
                // any: stop at the first true; all: stop at the first false
                let result = self.b.declare_var(types::I8);
                let init = self.b.ins().iconst(types::I8, (name == "all") as i64);
                self.b.def_var(result, init);
                let (lp, v) = self.seq_begin(seq, &item, true);
                let p = self.apply_as(f, vec![(v, item.clone())], &NT::Bool, e)?;
                let stop = if name == "any" { p } else { self.b.ins().bxor_imm(p, 1) };
                let found = self.b.create_block();
                let next = self.b.create_block();
                self.b.ins().brif(stop, found, &[], next, &[]);
                self.b.switch_to_block(found);
                let r = self.b.ins().iconst(types::I8, (name == "any") as i64);
                self.b.def_var(result, r);
                self.b.ins().jump(lp.exit, &[]);
                self.b.switch_to_block(next);
                self.loop_end(&lp);
                Ok((Some(self.b.use_var(result)), NT::Bool))
            }
            "group_by" | "count_by" => {
                let kt = self.fn_result_type(f, vec![item.clone()], &mut vec![])?;
                let m = self.rt1("jabr_map_new", &[]);
                let (lp, v) = self.seq_begin(seq, &item, true);
                let k = self.apply_as(f, vec![(v, item.clone())], &kt, e)?;
                let kb = self.to_bits(k, &kt);
                let kd = self.dc(&kt);
                if name == "group_by" {
                    let xb = self.to_bits(v, &item);
                    let w = self.ic(width(&item));
                    self.rt("jabr_map_group_add", &[m, kb, kd, xb, w]);
                } else {
                    self.rt("jabr_map_count_add", &[m, kb, kd]);
                }
                self.loop_end(&lp);
                let vt = if name == "group_by" { lt.clone() } else { NT::Int };
                Ok((Some(m), NT::Map(Box::new(kt), Box::new(vt))))
            }
            "find" => {
                let result = self.b.declare_var(types::I64);
                let zero = self.ic(0);
                self.b.def_var(result, zero);
                let (lp, v) = self.seq_begin(seq, &item, true);
                let p = self.apply_as(f, vec![(v, item.clone())], &NT::Bool, e)?;
                let found = self.b.create_block();
                let next = self.b.create_block();
                self.b.ins().brif(p, found, &[], next, &[]);
                self.b.switch_to_block(found);
                let bx = self.some(v, &item);
                self.b.def_var(result, bx);
                self.b.ins().jump(lp.exit, &[]);
                self.b.switch_to_block(next);
                self.loop_end(&lp);
                Ok((Some(self.b.use_var(result)), NT::opt(item)))
            }
            "sort_by" | "sort_desc_by" => {
                let kt = self.fn_result_type(f, vec![item.clone()], &mut vec![])?;
                let n = self.list_len(list);
                let keys = self.new_list(n, &kt);
                let (lp, v) = self.seq_begin(seq, &item, true);
                let k = self.apply_as(f, vec![(v, item.clone())], &kt, e)?;
                self.list_push(keys, k, &kt);
                self.loop_end(&lp);
                self.check_sortable(keys, &kt, name, e);
                let kd = self.dc(&kt);
                let dsc = self.ic((name == "sort_desc_by") as i64);
                Ok((Some(self.rt1("jabr_list_sort_by", &[list, keys, kd, dsc])), lt))
            }
            _ => self.unsupported(e.line, e.col, &format!("calling '{}'", name)),
        }
    }

    // ---------- operators ----------

    fn arith(&mut self, op: &str, a: Value, ta: &NT, b: Value, tb: &NT, e: &Expr) -> R<(Value, NT)> {
        if *ta == NT::Never || *tb == NT::Never {
            self.never(); // an item of `[]`: reading it has failed
            return Ok((self.dummy(ta), ta.clone()));
        }
        if op == "+" {
            match (ta, tb) {
                (NT::Str, NT::Str) => return Ok((self.rt1("jabr_str_concat", &[a, b]), NT::Str)),
                (NT::List(_), NT::List(_)) => {
                    let t = join(ta, tb);
                    let a = self.coerce(Some(a), ta, &t, e)?.unwrap_or(a);
                    let b = self.coerce(Some(b), tb, &t, e)?.unwrap_or(b);
                    let w = self.ic(width(&t.item()));
                    return Ok((self.rt1("jabr_list_concat", &[a, b, w]), t));
                }
                _ => {}
            }
        }
        if !ta.is_num() || !tb.is_num() {
            return self.unsupported(e.line, e.col, &format!("`{}` on these values", op));
        }
        if op == "/" || *ta == NT::Float || *tb == NT::Float {
            let fa = self.coerce(Some(a), ta, &NT::Float, e)?.unwrap();
            let fb = self.coerce(Some(b), tb, &NT::Float, e)?.unwrap();
            let v = match op {
                "+" => self.b.ins().fadd(fa, fb),
                "-" => self.b.ins().fsub(fa, fb),
                "*" => self.b.ins().fmul(fa, fb),
                "/" | "%" => {
                    let zero = self.b.ins().f64const(0.0);
                    let is_zero = self.b.ins().fcmp(FloatCC::Equal, fb, zero);
                    let text = if op == "/" { "division by zero" } else { "modulo by zero" };
                    let msg = self.cx.msg(e.line, e.col, "E0707", text.into(), None);
                    self.fail_if(is_zero, msg, None);
                    if op == "/" {
                        self.b.ins().fdiv(fa, fb)
                    } else {
                        self.rt1("jabr_fmod", &[fa, fb])
                    }
                }
                _ => return self.unsupported(e.line, e.col, &format!("`{}` on numbers", op)),
            };
            return Ok((v, NT::Float));
        }
        let v = match op {
            "+" | "-" | "*" => {
                let (r, of) = match op {
                    "+" => self.b.ins().sadd_overflow(a, b),
                    "-" => self.b.ins().ssub_overflow(a, b),
                    _ => self.b.ins().smul_overflow(a, b),
                };
                let msg = self.overflow_msg(e);
                self.fail_if(of, msg, None);
                r
            }
            "%" if self.power_of_two(b).is_some() => {
                // (also right for a negative `a`: the result is never negative)
                let k = self.power_of_two(b).unwrap();
                self.b.ins().band_imm(a, (1i64 << k) - 1)
            }
            "%" => {
                let is_zero = self.b.ins().icmp_imm(IntCC::Equal, b, 0);
                let msg = self.cx.msg(e.line, e.col, "E0707", "modulo by zero".into(), None);
                self.fail_if(is_zero, msg, None);
                // MIN % -1 would trap in hardware; its result is 0
                let minus_one = self.b.ins().icmp_imm(IntCC::Equal, b, -1);
                let one = self.ic(1);
                let safe_b = self.b.ins().select(minus_one, one, b);
                let r = self.b.ins().srem(a, safe_b);
                // the result has the sign of the divisor, as in Python
                let r_nonzero = self.b.ins().icmp_imm(IntCC::NotEqual, r, 0);
                let x = self.b.ins().bxor(r, safe_b);
                let signs_differ = self.b.ins().icmp_imm(IntCC::SignedLessThan, x, 0);
                let adjust = self.b.ins().band(r_nonzero, signs_differ);
                let fixed = self.b.ins().iadd(r, safe_b);
                self.b.ins().select(adjust, fixed, r)
            }
            _ => return self.unsupported(e.line, e.col, &format!("`{}` on ints", op)),
        };
        Ok((v, NT::Int))
    }

    /// k, if the value is the constant 2^k.
    fn power_of_two(&self, v: Value) -> Option<i64> {
        let ValueDef::Result(inst, 0) = self.b.func.dfg.value_def(v) else { return None };
        let InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } = self.b.func.dfg.insts[inst] else { return None };
        let n: i64 = imm.into();
        (n > 0 && n & (n - 1) == 0).then(|| n.trailing_zeros() as i64)
    }

    fn binary(&mut self, e: &Expr, op: &str, l: &Expr, r: &Expr) -> R<(Option<Value>, NT)> {
        if op == "and" || op == "or" {
            let lv = self.gen_val(l, &NT::Bool)?;
            let rb = self.b.create_block();
            let merge = self.b.create_block();
            self.b.append_block_param(merge, types::I8);
            if op == "and" {
                self.b.ins().brif(lv, rb, &[], merge, &[BlockArg::Value(lv)]);
            } else {
                self.b.ins().brif(lv, merge, &[BlockArg::Value(lv)], rb, &[]);
            }
            self.b.switch_to_block(rb);
            let rv = self.gen_val(r, &NT::Bool)?;
            self.b.ins().jump(merge, &[BlockArg::Value(rv)]);
            self.b.switch_to_block(merge);
            return Ok((Some(self.b.block_params(merge)[0]), NT::Bool));
        }
        let lt = self.ty_of(l, &mut vec![])?;
        let rt = self.ty_of(r, &mut vec![])?;
        let optional = |t: &NT| matches!(t, NT::Opt(_) | NT::None);
        if (op == "==" || op == "!=") && (optional(&lt) || optional(&rt)) {
            let eq = if only_none(&lt) || only_none(&rt) {
                // x == none: an optional is none when it's 0; anything else never is
                let (other, ot) = if only_none(&lt) { (r, &rt) } else { (l, &lt) };
                if only_none(&lt) {
                    self.gen(l, None)?;
                }
                let (v, _) = self.gen(other, None)?;
                if !only_none(&lt) {
                    self.gen(r, None)?;
                }
                match (ot, v) {
                    _ if only_none(ot) => self.b.ins().iconst(types::I8, 1),
                    (NT::Opt(_), Some(v)) => self.b.ins().icmp_imm(IntCC::Equal, v, 0),
                    _ => self.b.ins().iconst(types::I8, 0),
                }
            } else {
                let both = join(&lt, &rt);
                let a = self.gen_val(l, &both)?;
                let b = self.gen_val(r, &both)?;
                let d = self.dc(&both);
                self.rt1("jabr_list_eq", &[a, b, d])
            };
            let v = if op == "==" { eq } else { self.b.ins().bxor_imm(eq, 1) };
            return Ok((Some(v), NT::Bool));
        }
        if lt == NT::Never || rt == NT::Never {
            // an item of `[]`: reading it fails
            self.gen(l, None)?;
            self.gen(r, None)?;
            let t = self.ty_of(e, &mut vec![])?;
            let v = has_value(&t).then(|| self.dummy(&t));
            return Ok((v, t));
        }
        let a = self.gen_val(l, &lt)?;
        let b = self.gen_val(r, &rt)?;
        if op == "in" {
            return match &rt {
                NT::Str => Ok((Some(self.str_test(b, a, 0)), NT::Bool)),
                NT::Map(kt, _) if **kt == NT::Never => Ok((Some(self.b.ins().iconst(types::I8, 0)), NT::Bool)),
                NT::Map(kt, _) => {
                    let kt = filled(kt, &lt);
                    let k = self.coerce(Some(a), &lt, &kt, e)?.unwrap_or(a);
                    let i = self.map_find(b, k, &kt);
                    Ok((Some(self.b.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, i, 0)), NT::Bool))
                }
                NT::List(item) => {
                    let (b, a, item) = self.fit_item(b, item, a, &lt, e)?;
                    let bits = self.to_bits(a, &item);
                    let d = self.dc(&item);
                    Ok((Some(self.rt1("jabr_list_contains", &[b, bits, d])), NT::Bool))
                }
                _ => self.unsupported(e.line, e.col, "`in` on this value"),
            };
        }
        let cmp = |op: &str| -> Option<(IntCC, FloatCC)> {
            Some(match op {
                "==" => (IntCC::Equal, FloatCC::Equal),
                "!=" => (IntCC::NotEqual, FloatCC::NotEqual),
                "<" => (IntCC::SignedLessThan, FloatCC::LessThan),
                "<=" => (IntCC::SignedLessThanOrEqual, FloatCC::LessThanOrEqual),
                ">" => (IntCC::SignedGreaterThan, FloatCC::GreaterThan),
                ">=" => (IntCC::SignedGreaterThanOrEqual, FloatCC::GreaterThanOrEqual),
                _ => return None,
            })
        };
        if let Some((icc, fcc)) = cmp(op) {
            let v = match (&lt, &rt) {
                (NT::Str, NT::Str) => {
                    if op == "==" || op == "!=" {
                        let eq = self.rt1("jabr_str_eq", &[a, b]);
                        if op == "==" {
                            eq
                        } else {
                            self.b.ins().bxor_imm(eq, 1)
                        }
                    } else {
                        let c = self.rt1("jabr_str_cmp", &[a, b]);
                        let zero = self.ic(0);
                        self.b.ins().icmp(icc, c, zero)
                    }
                }
                (NT::List(_), NT::List(_)) | (NT::Map(..), NT::Map(..)) if op == "==" || op == "!=" => {
                    let (a, b, t) = self.same_type(a, &lt, b, &rt, e)?;
                    let d = self.dc(&t);
                    let eq = self.rt1("jabr_list_eq", &[a, b, d]);
                    if op == "==" {
                        eq
                    } else {
                        self.b.ins().bxor_imm(eq, 1)
                    }
                }
                (x, _) if x.is_obj() => {
                    let (a, b, t) = self.same_type(a, &lt, b, &rt, e)?;
                    let d = self.dc(&t);
                    if op == "==" || op == "!=" {
                        let eq = self.rt1("jabr_list_eq", &[a, b, d]);
                        if op == "==" {
                            eq
                        } else {
                            self.b.ins().bxor_imm(eq, 1)
                        }
                    } else {
                        let c = self.rt1("jabr_val_cmp", &[a, b, d]);
                        let zero = self.ic(0);
                        self.b.ins().icmp(icc, c, zero)
                    }
                }
                _ if lt == NT::Float || rt == NT::Float => {
                    let fa = self.coerce(Some(a), &lt, &NT::Float, e)?.unwrap();
                    let fb = self.coerce(Some(b), &rt, &NT::Float, e)?.unwrap();
                    self.b.ins().fcmp(fcc, fa, fb)
                }
                (x, y) if matches!(x, NT::Int | NT::Bool) && x == y => self.b.ins().icmp(icc, a, b),
                _ => return self.unsupported(e.line, e.col, &format!("`{}` on these values", op)),
            };
            return Ok((Some(v), NT::Bool));
        }
        let (v, t) = self.arith(op, a, &lt, b, &rt, e)?;
        Ok((Some(v), t))
    }

    /// Before changing the list in `var`: copy it if another name may see it (lists are values).
    fn own_list(&mut self, var: Variable) {
        let list = self.b.use_var(var);
        let shared = self.b.ins().load(types::I64, MemFlags::trusted(), list, LIST_SHARED);
        let copy_b = self.b.create_block();
        let cont = self.b.create_block();
        self.b.ins().brif(shared, copy_b, &[], cont, &[]);
        self.b.switch_to_block(copy_b);
        let copied = self.rt1("jabr_list_copy", &[list]);
        self.b.def_var(var, copied);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
    }

    fn gen_assign(&mut self, e: &Expr, target: &Expr, op: &str, value: &Expr) -> R<(Option<Value>, NT)> {
        let r = self.gen_assign_to(e, target, op, value)?;
        let mut root = target;
        while let E::Index(o, _) | E::Attr(o, _) = &root.k {
            root = o;
        }
        if let E::Name(n) = &root.k {
            self.store_global(n);
        }
        Ok(r)
    }

    fn gen_assign_to(&mut self, e: &Expr, target: &Expr, op: &str, value: &Expr) -> R<(Option<Value>, NT)> {
        match &target.k {
            E::Name(n) => {
                let Some((var, t, _)) = self.lookup(n) else {
                    return self.unsupported(target.line, target.col, &format!("the name '{}' here", n));
                };
                if let (NT::List(item), Some(new)) = (&t, crate::lower::appended(n, op, value)) {
                    // `xs = xs + [x]`: add to the list itself, unless something else can see it
                    let mut it = (**item).clone();
                    for x in new {
                        if matches!((&x.k, &it), (E::Lambda(..), NT::Fn(..))) {
                            continue; // the list's type says what the lambda takes
                        }
                        it = join(&it, &self.ty_of(x, &mut vec![])?);
                    }
                    // (`xs + [f()]` uses xs as it was before f changed it)
                    let changed = op == "=" && self.changeable(n) && !new.iter().all(crate::lower::quiet);
                    if !changed && (it == **item || **item == NT::Never) {
                        let mut vals = vec![];
                        for x in new {
                            let v = self.gen_val(x, &it)?;
                            self.share(x, v, &it);
                            vals.push(v);
                        }
                        self.own_list(var);
                        let list = self.b.use_var(var);
                        for v in vals {
                            self.list_push(list, v, &it);
                        }
                        self.set_type(n, NT::list(it));
                        return Ok((None, NT::None));
                    }
                }
                let v = if op == "=" {
                    let vt = if matches!(value.k, E::Lambda(..)) { t.clone() } else { self.ty_of(value, &mut vec![])? };
                    let t2 = if t.is_container() { join(&t, &vt) } else { t.clone() };
                    let v = self.gen_val(value, &t2)?;
                    self.share(value, v, &t2);
                    if t2 != t {
                        self.set_type(n, t2); // `var xs = []` learns its item type here
                    }
                    v
                } else {
                    let (rv, vt) = self.gen_any(value)?;
                    let cur = self.b.use_var(var);
                    let (res, rt) = self.arith(&op[..1], cur, &t, rv, &vt, e)?;
                    if t.is_list() && rt != t {
                        self.set_type(n, rt.clone());
                    }
                    let to = if t.is_list() { rt.clone() } else { t.clone() };
                    self.coerce(Some(res), &rt, &to, e)?.unwrap()
                };
                self.b.def_var(var, v);
                Ok((None, NT::None))
            }
            E::Index(obj, idx) => {
                let E::Name(n) = &obj.k else {
                    return self.unsupported(target.line, target.col, "assigning into nested lists");
                };
                if let Some((var, NT::Map(kt, vt), _)) = self.lookup(n) {
                    return self.map_assign(e, target, var, &kt, &vt, idx, op, value);
                }
                let Some((var, NT::List(item), _)) = self.lookup(n) else {
                    return self.unsupported(target.line, target.col, "assigning into this value");
                };
                let item = *item;
                if let Some((len, data, _)) = self.hoisted.get(n).cloned() {
                    // already unshared, with length and items read before the loop
                    let new = self.assigned_value(value, &item, op)?;
                    let i = self.gen_val(idx, &NT::Int)?;
                    let v = if op == "=" {
                        new.0
                    } else {
                        let msg = self.index_msg(target);
                        let j = self.check_index(i, len, msg);
                        let cur = self.load_at(data, j, &item);
                        self.updated(cur, new, &item, op, e)?
                    };
                    let msg = self.cx.msg(target.line, target.col, "E0708", "index \u{1} is out of range (length \u{1})".into(), None);
                    let j = self.check_index(i, len, msg);
                    self.store_at(data, j, v, &item);
                    return Ok((None, NT::None));
                }
                let new = self.assigned_value(value, &item, op)?;
                let i = self.gen_val(idx, &NT::Int)?;
                let v = if op == "=" {
                    new.0
                } else {
                    let msg = self.index_msg(target);
                    let list = self.b.use_var(var);
                    let cur = self.list_get(list, i, &item, msg);
                    self.updated(cur, new, &item, op, e)?
                };
                self.own_list(var);
                let list = self.b.use_var(var);
                let len = self.list_len(list);
                let j = self.norm_index(i, len);
                let bad = self.b.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, j, len);
                let msg = self.cx.msg(target.line, target.col, "E0708", "index \u{1} is out of range (length \u{1})".into(), None);
                let fail = self.b.create_block();
                let ok = self.b.create_block();
                self.b.set_cold_block(fail);
                self.b.ins().brif(bad, fail, &[], ok, &[]);
                self.b.switch_to_block(fail);
                let id = self.ic(msg);
                self.rt("jabr_fail_index", &[id, i, len]);
                self.b.ins().trap(TrapCode::unwrap_user(1));
                self.b.switch_to_block(ok);
                self.store_item(list, j, v, &item);
                Ok((None, NT::None))
            }
            E::Attr(obj, AttrName::Field(f)) => {
                let E::Name(n) = &obj.k else {
                    return self.unsupported(target.line, target.col, "assigning into nested fields");
                };
                let Some((var, NT::Rec(ti), _)) = self.lookup(n) else {
                    return self.unsupported(target.line, target.col, "assigning into this value");
                };
                let Some(fields) = self.cx.variant_fields(&ti, 0) else {
                    return self.unsupported(target.line, target.col, "a record with these field types");
                };
                let Some(i) = fields.iter().position(|(x, _, _)| x == f) else {
                    return self.unsupported(target.line, target.col, "this field");
                };
                let (_, ft, refines) = fields[i].clone();
                let new = self.assigned_value(value, &ft, op)?;
                let cur = self.b.use_var(var);
                let v = if op == "=" {
                    new.0
                } else {
                    let old = self.obj_get(cur, i, &ft);
                    self.updated(old, new, &ft, op, e)?
                };
                self.check_refines(&refines, v, &ft, &format!("field '{}'", f), e.line, e.col)?;
                let copy = self.rt1("jabr_obj_copy", &[cur]); // records are values
                self.obj_set(copy, i, v, &ft);
                self.b.def_var(var, copy);
                Ok((None, NT::None))
            }
            _ => self.unsupported(target.line, target.col, "assigning into this"),
        }
    }

    fn index_msg(&mut self, at: &Expr) -> i64 {
        self.cx.msg(
            at.line,
            at.col,
            "E0708",
            "index \u{1} is out of range (length \u{1})".into(),
            Some("use get(xs, i), which returns none when the index is out of range".into()),
        )
    }

    fn gen_for(&mut self, pat: &Pat, iter: &Expr, body: &Expr) -> R<(Option<Value>, NT)> {
        if let E::Call(f, args, kw) = &iter.k {
            if matches!(&f.k, E::Name(n) if n == "range") && kw.is_empty() && !args.is_empty() && args.len() <= 3 {
                return self.gen_for_range(pat, iter, args, body);
            }
        }
        let (v, t) = self.gen_any(iter)?;
        let (list, item) = match &t {
            NT::Map(k, val) => (self.rt1("jabr_map_items", &[v]), NT::Tuple(vec![(**k).clone(), (**val).clone()])),
            NT::List(item) => {
                self.share(iter, v, &t); // changes inside the loop must not affect what it loops over
                (v, (**item).clone())
            }
            NT::Str => (self.rt1("jabr_str_chars", &[v]), NT::Str),
            _ => return self.unsupported(iter.line, iter.col, "looping over this value"),
        };
        if item == NT::Never {
            return Ok((None, NT::None)); // `for x in []`
        }
        let poll = self.may_allocate(body);
        // the loop variable may shadow a list name: don't hoist that one
        let hoisted = if pat_binds(pat).iter().any(|n| self.lookup(n).is_some()) { vec![] } else { self.hoist_lists(&[body]) };
        let (lp, x) = self.loop_begin_poll(list, &item, poll);
        self.scopes.push(HashMap::new());
        self.bind_pat(pat, x, &item, false)?;
        self.for_body(body, lp.exit)?;
        self.scopes.pop();
        self.loop_end(&lp);
        self.unhoist(hoisted);
        Ok((None, NT::None))
    }

    /// The body of a `for`; the code after it moves on to the next item, also for `continue`.
    fn for_body(&mut self, body: &Expr, exit: cranelift_codegen::ir::Block) -> R<()> {
        let next = self.b.create_block();
        self.loops.push((exit, next));
        self.gen_stmt(body)?;
        self.loops.pop();
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
        Ok(())
    }

    fn gen_for_range(&mut self, pat: &Pat, iter: &Expr, args: &[Expr], body: &Expr) -> R<(Option<Value>, NT)> {
        let (start, end, step) = self.range_vals(args, iter)?;
        let hoisted = if pat_binds(pat).iter().any(|n| self.lookup(n).is_some()) { vec![] } else { self.hoist_lists(&[body]) };
        let counter = self.b.declare_var(types::I64);
        self.b.def_var(counter, start);
        let head = self.b.create_block();
        let body_b = self.b.create_block();
        let exit = self.b.create_block();
        self.b.ins().jump(head, &[]);
        self.b.switch_to_block(head);
        if self.may_allocate(body) {
            self.gc_poll();
        }
        let i = self.b.use_var(counter);
        let below = self.b.ins().icmp(IntCC::SignedLessThan, i, end);
        let above = self.b.ins().icmp(IntCC::SignedGreaterThan, i, end);
        let up = self.b.ins().icmp_imm(IntCC::SignedGreaterThan, step, 0);
        let go = self.b.ins().select(up, below, above);
        self.b.ins().brif(go, body_b, &[], exit, &[]);
        self.b.switch_to_block(body_b);
        self.scopes.push(HashMap::new());
        match &pat.k {
            P::Bind(n) => self.bind(n, i, NT::Int, false),
            P::Wild => {}
            _ => return self.unsupported(pat.line, pat.col, "this loop pattern"),
        }
        self.for_body(body, exit)?;
        self.scopes.pop();
        let cur = self.b.use_var(counter);
        let next = self.b.ins().iadd(cur, step);
        self.b.def_var(counter, next);
        self.b.ins().jump(head, &[]);
        self.b.switch_to_block(exit);
        self.unhoist(hoisted);
        Ok((None, NT::None))
    }

    // ---------- calls ----------

    fn arg_type(&mut self, s: &Src) -> R<NT> {
        match s {
            Src::E(e) => self.ty_of(e, &mut vec![]),
            Src::V(_, t) => Ok(t.clone()),
        }
    }

    fn arg_any(&mut self, s: Src) -> R<(Value, NT)> {
        match s {
            Src::E(e) => self.gen_any(e),
            Src::V(v, t) => Ok((v, t)),
        }
    }

    /// xs[i] as an optional: none when i is out of range.
    fn opt_item(&mut self, list: Value, i: Value, item: &NT) -> Value {
        let len = self.list_len(list);
        let i = self.norm_index(i, len);
        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
        let some = self.b.create_block();
        let merge = self.b.create_block();
        self.b.append_block_param(merge, types::I64);
        let zero = self.ic(0);
        self.b.ins().brif(inside, some, &[], merge, &[BlockArg::Value(zero)]);
        self.b.switch_to_block(some);
        let v = self.load_item(list, i, item);
        let bx = self.some(v, item);
        self.b.ins().jump(merge, &[BlockArg::Value(bx)]);
        self.b.switch_to_block(merge);
        self.b.block_params(merge)[0]
    }

    fn arg_val(&mut self, s: Src, t: &NT, node: &Expr) -> R<Value> {
        match s {
            Src::E(e) => {
                let v = self.gen_val(e, t)?;
                self.share(e, v, t);
                Ok(v)
            }
            Src::V(v, vt) => Ok(self.coerce(Some(v), &vt, t, node)?.unwrap()),
        }
    }

    fn call(&mut self, name: &str, srcs: Vec<Src>, kwargs: &[(String, Expr)], e: &Expr) -> R<(Option<Value>, NT)> {
        if let Some((var, NT::Fn(ps, ret), _)) = self.lookup(name) {
            if !kwargs.is_empty() {
                return self.unsupported(e.line, e.col, "named arguments to a function value");
            }
            let f = self.b.use_var(var);
            return self.call_closure(f, &ps, &ret, srcs, e);
        }
        if self.lookup(name).is_some() {
            return self.unsupported(e.line, e.col, "calling a local variable");
        }
        if let Some(info) = self.cx.user_fn(name) {
            return self.call_user(&info, srcs, kwargs, e);
        }
        if let Some((ti, vidx)) = self.cx.ctor(name) {
            return self.construct(&ti, vidx, name, srcs, kwargs, e);
        }
        if !kwargs.is_empty() {
            return self.unsupported(e.line, e.col, "named arguments to builtins");
        }
        if !matches!(name, "print" | "panic" | "assert") && self.takes_never(&srcs) {
            // `len(xs[0])` where xs is always `[]`: reading the item fails
            for s in srcs {
                match s {
                    Src::E(x) if !matches!(x.k, E::Lambda(..)) && !self.is_function(x) => {
                        self.gen(x, None)?;
                    }
                    _ => {}
                }
            }
            return Ok((None, NT::Never));
        }
        let mut has_fn_arg = srcs.iter().skip(1).any(|s| matches!(s, Src::E(Expr { k: E::Lambda(..) | E::Name(_), .. })));
        if PIPELINE.contains(&name) && !has_fn_arg {
            // a function computed by an expression: `xs | map adder(1)`
            for s in srcs.iter().skip(1) {
                if let Src::E(x) = s {
                    if matches!(x.k, E::Call(..) | E::Index(..) | E::Attr(..)) && matches!(self.ty_of(x, &mut vec![])?, NT::Fn(..)) {
                        has_fn_arg = true;
                    }
                }
            }
        }
        let no_fn_ok = matches!(name, "sum" | "count" | "count_by");
        if PIPELINE.contains(&name) && (has_fn_arg || no_fn_ok) {
            if !no_fn_ok || has_fn_arg || srcs.len() == 1 {
                return self.pipeline(name, srcs, e);
            }
        }
        self.call_builtin(name, srcs, e)
    }

    fn is_function(&self, x: &Expr) -> bool {
        matches!(&x.k, E::Name(n) if self.lookup(n).is_none())
    }

    /// Is one of these arguments something that's never there (an item of `[]`)?
    fn takes_never(&mut self, srcs: &[Src]) -> bool {
        srcs.iter().any(|s| match s {
            Src::V(_, t) => *t == NT::Never,
            Src::E(x) if matches!(x.k, E::Lambda(..) | E::Lit(_) | E::Str(_) | E::List(_) | E::Map(_)) || self.is_function(x) => false,
            Src::E(x) => {
                let errors = self.cx.errors.len();
                let t = self.ty_of(x, &mut vec![]);
                self.cx.errors.truncate(errors); // (reported when it's compiled)
                t == Ok(NT::Never)
            }
        })
    }

    /// Build a record or sum-type value: `User("Ada", age: 36)`, `Circle(1.0)`.
    fn construct(&mut self, ti: &TI, vidx: usize, name: &str, srcs: Vec<Src>, kwargs: &[(String, Expr)], e: &Expr) -> R<(Option<Value>, NT)> {
        let Some(fields) = self.cx.variant_fields(ti, vidx) else {
            return self.unsupported(e.line, e.col, "a type with these field types");
        };
        let mut slots: Vec<Option<Src>> = srcs.into_iter().map(Some).collect();
        if slots.len() > fields.len() {
            return self.unsupported(e.line, e.col, "this call");
        }
        slots.resize_with(fields.len(), || None);
        for (k, a) in kwargs {
            let Some(i) = fields.iter().position(|(n, _, _)| n == k) else {
                return self.unsupported(e.line, e.col, "this call");
            };
            slots[i] = Some(Src::E(a));
        }
        let mut vals = vec![];
        for (s, (_, ft, _)) in slots.into_iter().zip(fields.iter()) {
            let Some(s) = s else { return self.unsupported(e.line, e.col, "this call") };
            vals.push(self.arg_val(s, ft, e)?);
        }
        for (v, (fname, ft, refines)) in vals.iter().zip(fields.iter()) {
            let what = format!("field '{}' of {}", fname, name);
            self.check_refines(refines, *v, ft, &what, e.line, e.col)?;
        }
        let n_slots = self.cx.slots(ti);
        let o = self.obj_new(vidx, n_slots);
        for (i, (v, (_, ft, _))) in vals.iter().zip(fields.iter()).enumerate() {
            self.obj_set(o, i, *v, ft);
        }
        Ok((Some(o), if Cx::<M>::is_record(ti) { NT::Rec(ti.clone()) } else { NT::Sum(ti.clone()) }))
    }

    fn check_refines(&mut self, refines: &[Refine], v: Value, t: &NT, what: &str, line: usize, col: usize) -> R<()> {
        for r in refines {
            self.check_refine(r, &r.path, v, t, what, line, col)?;
        }
        Ok(())
    }

    /// Check one rule on the parts of v that `path` leads to.
    #[allow(clippy::too_many_arguments)]
    fn check_refine(&mut self, r: &Refine, path: &[Step], v: Value, t: &NT, what: &str, line: usize, col: usize) -> R<()> {
        if let Some((step, rest)) = path.split_first() {
            // the check is skipped when there's no such part (none, or the other kind of result)
            let cond = match step {
                Step::Some => Some(self.b.ins().icmp_imm(IntCC::NotEqual, v, 0)),
                Step::Tag(k) => {
                    let tag = self.b.ins().load(types::I64, MemFlags::trusted(), v, 0);
                    Some(self.b.ins().icmp_imm(IntCC::Equal, tag, *k))
                }
                _ => None,
            };
            let done = cond.map(|c| {
                let (inner, done) = (self.b.create_block(), self.b.create_block());
                self.b.ins().brif(c, inner, &[], done, &[]);
                self.b.switch_to_block(inner);
                done
            });
            let looped = match (step, t) {
                (Step::Item, NT::List(x)) => Some((v, (**x).clone())),
                (Step::Key, NT::Map(k, _)) => {
                    let w = self.ic(width(k));
                    Some((self.rt1("jabr_map_keys", &[v, w]), (**k).clone()))
                }
                (Step::Val, NT::Map(_, x)) => {
                    let w = self.ic(width(x));
                    Some((self.rt1("jabr_map_values", &[v, w]), (**x).clone()))
                }
                _ => None,
            };
            if let Some((list, item)) = looped {
                let (lp, x) = self.loop_begin(list, &item);
                self.check_refine(r, rest, x, &item, what, line, col)?;
                self.loop_end(&lp);
            } else {
                let (i, part) = match (step, t) {
                    (Step::Some, NT::Opt(x)) | (Step::Tag(0), NT::Res(x, _)) | (Step::Tag(_), NT::Res(_, x)) => (0, (**x).clone()),
                    (Step::Field(i), NT::Tuple(ts)) => (*i, ts[*i].clone()),
                    _ => return self.unsupported(line, col, "a refinement type here"),
                };
                let x = self.obj_get(v, i, &part);
                self.check_refine(r, rest, x, &part, what, line, col)?;
            }
            if let Some(done) = done {
                self.b.ins().jump(done, &[]);
                self.b.switch_to_block(done);
            }
            return Ok(());
        }
        {
            let ok = self.elsewhere(r.module, vec![("it".into(), v, t.clone())], &r.expr, |g| g.gen_val(&r.expr, &NT::Bool))?;
            let bad = self.b.ins().bxor_imm(ok, 1);
            let msg = self.cx.msg(
                line,
                col,
                "E0303",
                format!("{}: \u{1} is not a valid {} (needs `{}`)", what, r.alias, r.text),
                Some(format!("{} is defined as `{} where {}`", r.alias, r.base, r.text)),
            );
            self.fail_if(bad, msg, Some((v, t.clone())));
        }
        Ok(())
    }

    fn call_user(&mut self, info: &Rc<FnInfo>, srcs: Vec<Src>, kwargs: &[(String, Expr)], e: &Expr) -> R<(Option<Value>, NT)> {
        let n = info.params.len();
        let mut slots: Vec<Option<Src>> = srcs.into_iter().map(Some).collect();
        if slots.len() > n {
            return self.unsupported(e.line, e.col, "this call");
        }
        slots.resize_with(n, || None);
        for (k, a) in kwargs {
            let Some(i) = info.names.iter().position(|x| x == k) else {
                return self.unsupported(e.line, e.col, "this call");
            };
            slots[i] = Some(Src::E(a));
        }
        let mut given = vec![];
        for (i, s) in slots.into_iter().enumerate() {
            given.push(match s {
                Some(s) => Some(self.arg_val(s, &info.params[i], e)?),
                None => None,
            });
        }
        self.check_effects(effect_bits(&info.def.effects), &info.def.name, e);
        let part = |g: &Self, part: String| g.cx.fns[&(info.module, format!("{}{}{}", info.def.name, info.def.inst, part))].clone();
        let mut args = vec![];
        for (i, v) in given.into_iter().enumerate() {
            args.push(match (v, &info.def.params[i].default) {
                (Some(v), _) => v,
                (None, None) => return self.unsupported(e.line, e.col, "this call"),
                (None, Some((x, _))) if crate::lower::constant(x) => {
                    self.elsewhere(info.module, vec![], x, |g| g.arg_val(Src::E(x), &info.params[i], e))?
                }
                (None, Some(_)) => {
                    let f = part(self, crate::lower::default_part(i));
                    self.call_code(&f, &args, e).unwrap()
                }
            });
            let what = format!("argument '{}' of {}", info.names[i], info.def.name);
            self.check_refines(&info.refines[i].clone(), args[i], &info.params[i], &what, e.line, e.col)?;
        }
        {
            for (k, (expr, text)) in info.def.requires.iter().enumerate() {
                let ok = if crate::lower::plain(self.cx.p, info.module, expr) {
                    let names = (0..n).map(|i| (info.names[i].clone(), args[i], info.params[i].clone())).collect();
                    self.elsewhere(info.module, names, expr, |g| g.gen_val(expr, &NT::Bool))?
                } else {
                    let f = part(self, crate::lower::requires_part(k));
                    self.call_code(&f, &args, e).unwrap()
                };
                let bad = self.b.ins().bxor_imm(ok, 1);
                let msg = self.cx.msg(
                    e.line,
                    e.col,
                    "E0301",
                    format!("requires failed for fn {}: {}", info.def.name, text),
                    Some(format!("the caller must pass values where `{}` is true", text)),
                );
                // the interpreter counts the call as started: its trace begins with this fn
                self.cx.messages[msg as usize].push_str(&format!("\n  in fn {}", info.def.name));
                let vals = (0..n).map(|i| (info.names[i].clone(), args[i], info.params[i].clone())).collect();
                self.fail_if_values(bad, msg, vals);
            }
        }
        let v = self.call_code(info, &args, e);
        Ok((v, info.ret.clone()))
    }

    /// Run a function's code: everything else a call checks is done.
    fn call_code(&mut self, info: &Rc<FnInfo>, args: &[Value], e: &Expr) -> Option<Value> {
        self.enter(&info.def.name, effect_bits(&info.def.effects), e.line, e.col);
        let f = self.fref(info.id);
        let call = self.b.ins().call(f, args);
        let v = self.b.inst_results(call).first().copied();
        self.leave();
        self.reload_globals();
        v
    }

    fn str_test(&mut self, s: Value, sub: Value, which: i64) -> Value {
        let w = self.ic(which);
        self.rt1("jabr_str_test", &[s, sub, w])
    }

    fn call_builtin(&mut self, name: &str, srcs: Vec<Src>, e: &Expr) -> R<(Option<Value>, NT)> {
        if name == "print" {
            return self.gen_print(srcs, e);
        }
        let needed = effect_bits(builtin_effects(name));
        let mut srcs = srcs;
        if needed != 0 && !matches!(self.who, Who::Any) {
            // checked after the arguments, as in the interpreter
            srcs = srcs.into_iter().map(|s| self.arg_any(s).map(|(v, t)| Src::V(v, t))).collect::<R<_>>()?;
            self.check_effects(needed, name, e);
        }
        let n = srcs.len();
        match (name, n) {
            ("assert", 1) | ("assert", 2) => {
                let mut it = srcs.into_iter();
                let cond = self.arg_val(it.next().unwrap(), &NT::Bool, e)?;
                let text = match it.next() {
                    None => "assertion failed".to_string(),
                    Some(Src::E(Expr { k: E::Lit(Lit::Str(s)), .. })) => s.clone(),
                    Some(_) => return self.unsupported(e.line, e.col, "a non-literal assert message"),
                };
                let bad = self.b.ins().bxor_imm(cond, 1);
                let msg = self.cx.msg(e.line, e.col, "E0706", text, None);
                self.fail_if(bad, msg, None);
                return Ok((None, NT::None));
            }
            ("panic", 1) => {
                let text = match srcs.into_iter().next().unwrap() {
                    Src::E(Expr { k: E::Lit(Lit::Str(s)), .. }) => s.clone(),
                    _ => return self.unsupported(e.line, e.col, "a non-literal panic message"),
                };
                let msg = self.cx.msg(e.line, e.col, "E0710", text, None);
                self.fail_now(msg);
                return Ok((None, NT::Never));
            }
            ("now", 0) => return Ok((self.rt("jabr_now", &[]), NT::Float)),
            ("random", 0) => return Ok((self.rt("jabr_random", &[]), NT::Float)),
            ("Ok" | "Err", 1) => {
                let (v, t) = self.arg_any(srcs.into_iter().next().unwrap())?;
                return Ok(if name == "Ok" {
                    (Some(self.boxed(0, v, &t)), NT::Res(Box::new(t), Box::new(NT::Never)))
                } else {
                    (Some(self.boxed(1, v, &t)), NT::Res(Box::new(NT::Never), Box::new(t)))
                });
            }
            ("read_line", 0) => return Ok((Some(self.rt1("jabr_read_line", &[])), NT::opt(NT::Str))),
            ("zip", 2) | ("enumerate", 1) => {
                let mut lists = vec![];
                for x in srcs {
                    let (l, t) = self.arg_any(x)?;
                    if !t.is_list() {
                        return self.unsupported(e.line, e.col, &format!("{} on this value", name));
                    }
                    lists.push((l, t.item()));
                }
                let t = NT::Tuple(if name == "zip" { vec![lists[0].1.clone(), lists[1].1.clone()] } else { vec![NT::Int, lists[0].1.clone()] });
                let zero = self.ic(0);
                let out = self.new_list(zero, &t);
                if lists.iter().any(|(_, it)| *it == NT::Never) {
                    return Ok((Some(out), NT::list(t))); // nothing to pair with
                }
                let (lp, x) = self.loop_begin(lists[0].0, &lists[0].1.clone());
                let i = self.b.use_var(lp.idx);
                let mut parts = vec![(x, lists[0].1.clone())];
                if name == "zip" {
                    let (other, it) = lists[1].clone();
                    let len = self.list_len(other);
                    let more = self.b.ins().icmp(IntCC::SignedLessThan, i, len);
                    let go = self.b.create_block();
                    self.b.ins().brif(more, go, &[], lp.exit, &[]);
                    self.b.switch_to_block(go);
                    parts.push((self.load_item(other, i, &it), it));
                } else {
                    parts.insert(0, (i, NT::Int));
                }
                let o = self.obj_new(0, 2);
                for (k, (v, vt)) in parts.into_iter().enumerate() {
                    if vt.is_container() {
                        let one = self.ic(1);
                        self.b.ins().store(MemFlags::trusted(), one, v, LIST_SHARED); // now two places see it
                    }
                    self.obj_set(o, k, v, &vt);
                }
                self.list_push(out, o, &t);
                self.loop_end(&lp);
                return Ok((Some(out), NT::list(t)));
            }
            ("round", 2) => {
                let mut it = srcs.into_iter();
                let x = self.arg_val(it.next().unwrap(), &NT::Float, e)?;
                let k = self.arg_val(it.next().unwrap(), &NT::Int, e)?;
                return Ok((Some(self.rt1("jabr_round_to", &[x, k])), NT::Float));
            }
            ("type_of", 1) => {
                let (v, t) = self.arg_any(srcs.into_iter().next().unwrap())?;
                fn kind(t: &NT) -> String {
                    match t {
                        NT::Int => "int".into(),
                        NT::Float => "float".into(),
                        NT::Bool => "bool".into(),
                        NT::Str => "str".into(),
                        NT::List(_) => "list".into(),
                        NT::Map(..) => "map".into(),
                        NT::Tuple(_) => "tuple".into(),
                        NT::Fn(..) => "fn".into(),
                        NT::Res(..) => "result".into(),
                        NT::Rec(ti) | NT::Sum(ti) => ti.0.name.clone(),
                        NT::Opt(x) => kind(x),
                        NT::None | NT::Never => "none".into(),
                    }
                }
                let text = self.str_lit(&kind(&t));
                if !matches!(t, NT::Opt(_)) {
                    return Ok((Some(text), NT::Str));
                }
                let none = self.str_lit("none");
                return Ok((Some(self.b.ins().select(v, text, none)), NT::Str));
            }
            ("int", 1) if matches!(self.arg_type(&srcs[0]), Ok(NT::Bool)) => {
                self.arg_any(srcs.into_iter().next().unwrap())?;
                let msg = self.cx.msg(e.line, e.col, "E0709", "can't convert a bool to int".into(), None);
                self.fail_now(msg);
                return Ok((None, NT::Never));
            }
            ("somes", 1) => {
                let (l, lt) = self.arg_any(srcs.into_iter().next().unwrap())?;
                let t = self.call_type_with(name, vec![lt], e)?;
                let w = self.ic(width(&t.item()));
                return Ok((Some(self.rt1("jabr_somes", &[l, w])), t));
            }
            ("to_map", 1) => {
                let (l, lt) = self.arg_any(srcs.into_iter().next().unwrap())?;
                let t = self.call_type_with(name, vec![lt.clone()], e)?;
                let NT::Map(kt, _) = &t else { return self.unsupported(e.line, e.col, "to_map on this value") };
                let kd = self.dc(kt);
                return Ok((Some(self.rt1("jabr_to_map", &[l, kd])), t));
            }
            ("append_file", 2) | ("file_exists", 1) | ("list_dir", 1) | ("args", 0) | ("env", 1) | ("parse_json", 1) | ("to_json", 1)
            | ("json_get", 2) | ("http_get", 1) | ("http_post", 2) => {
                let json = NT::Sum(TI(self.cx.p.prelude_types["Json"].clone()));
                let ts: Vec<NT> = match name {
                    "to_json" => vec![json],
                    "json_get" => vec![json, NT::Str],
                    _ => vec![NT::Str; srcs.len()],
                };
                let mut args = vec![];
                for (s, t) in srcs.into_iter().zip(&ts) {
                    args.push(self.arg_val(s, t, e)?);
                }
                let t = self.call_type_with(name, ts, e)?;
                let f = match name {
                    "append_file" => "jabr_append_file",
                    "file_exists" => "jabr_file_exists",
                    "list_dir" => "jabr_list_dir",
                    "args" => "jabr_args",
                    "env" => "jabr_env",
                    "parse_json" => "jabr_parse_json",
                    "to_json" => "jabr_to_json",
                    "json_get" => "jabr_json_get",
                    "http_get" => "jabr_http_get",
                    _ => "jabr_http_post",
                };
                return Ok((Some(self.rt1(f, &args)), t));
            }
            ("read_file" | "write_file", _) => {
                let mut args = vec![];
                for s in srcs {
                    args.push(self.arg_val(s, &NT::Str, e)?);
                }
                let t = self.call_type_with(name, vec![NT::Str; args.len()], e)?;
                let f = if name == "read_file" { "jabr_read_file" } else { "jabr_write_file" };
                return Ok((Some(self.rt1(f, &args)), t));
            }
            ("first" | "last", 1) => {
                let (l, lt) = self.arg_any(srcs.into_iter().next().unwrap())?;
                let NT::List(item) = lt else { return self.unsupported(e.line, e.col, &format!("{} on this value", name)) };
                let i = if name == "first" {
                    self.ic(0)
                } else {
                    let len = self.list_len(l);
                    self.b.ins().iadd_imm(len, -1)
                };
                return Ok((Some(self.opt_item(l, i, &item)), NT::opt(*item)));
            }
            ("get", 2) if matches!(self.arg_type(&srcs[0]), Ok(NT::Map(..))) => {
                let mut it = srcs.into_iter();
                let (m, mt) = self.arg_any(it.next().unwrap())?;
                let NT::Map(kt, vt) = mt else { unreachable!() };
                if *vt == NT::Never {
                    self.arg_any(it.next().unwrap())?;
                    return Ok((Some(self.ic(0)), NT::Opt(vt))); // nothing is in `{}`
                }
                let k = it.next().unwrap();
                let kt = filled(&kt, &self.arg_type(&k)?);
                let k = self.arg_val(k, &kt, e)?;
                let i = self.map_find(m, k, &kt);
                let found = self.b.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, i, 0);
                let some = self.b.create_block();
                let merge = self.b.create_block();
                self.b.append_block_param(merge, types::I64);
                let zero = self.ic(0);
                self.b.ins().brif(found, some, &[], merge, &[BlockArg::Value(zero)]);
                self.b.switch_to_block(some);
                let bits = self.rt1("jabr_map_val", &[m, i]);
                let v = self.from_bits(bits, &vt);
                let bx = self.some(v, &vt);
                self.b.ins().jump(merge, &[BlockArg::Value(bx)]);
                self.b.switch_to_block(merge);
                return Ok((Some(self.b.block_params(merge)[0]), NT::opt(*vt)));
            }
            ("keys" | "values" | "items" | "len" | "is_empty" | "contains" | "put" | "remove", _)
                if matches!(srcs.first().map(|x| self.arg_type(x)), Some(Ok(NT::Map(..)))) =>
            {
                let mut it = srcs.into_iter();
                let (m, mt) = self.arg_any(it.next().unwrap())?;
                let NT::Map(mut kt, mut vt) = mt else { unreachable!() };
                let rest: Vec<Src> = it.collect();
                for (t, i) in [(&mut kt, 0), (&mut vt, 1)] {
                    if let Some(x) = rest.get(i) {
                        **t = filled(t, &self.arg_type(x)?); // `{}` holds what's put in it
                    }
                }
                let mt = NT::Map(kt.clone(), vt.clone());
                return match (name, rest.len()) {
                    ("keys", 0) => {
                        let w = self.ic(width(&kt));
                        Ok((Some(self.rt1("jabr_map_keys", &[m, w])), NT::List(kt)))
                    }
                    ("values", 0) => {
                        let w = self.ic(width(&vt));
                        Ok((Some(self.rt1("jabr_map_values", &[m, w])), NT::List(vt)))
                    }
                    ("items", 0) => Ok((Some(self.rt1("jabr_map_items", &[m])), NT::list(NT::Tuple(vec![*kt, *vt])))),
                    ("len", 0) => Ok((Some(self.list_len(m)), NT::Int)),
                    ("is_empty", 0) => {
                        let l = self.list_len(m);
                        Ok((Some(self.b.ins().icmp_imm(IntCC::Equal, l, 0)), NT::Bool))
                    }
                    ("contains", 1) => {
                        let k = self.arg_val(rest.into_iter().next().unwrap(), &kt, e)?;
                        let i = self.map_find(m, k, &kt);
                        Ok((Some(self.b.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, i, 0)), NT::Bool))
                    }
                    ("put", 2) | ("remove", 1) => {
                        // these give a new map; the original is unchanged
                        let copy = self.rt1("jabr_map_copy", &[m]);
                        let mut r = rest.into_iter();
                        let k = self.arg_val(r.next().unwrap(), &kt, e)?;
                        if name == "put" {
                            let v = self.arg_val(r.next().unwrap(), &vt, e)?;
                            self.map_put(copy, k, &kt, v, &vt);
                        } else {
                            let kb = self.to_bits(k, &kt);
                            let kd = self.dc(&kt);
                            self.rt("jabr_map_remove", &[copy, kb, kd]);
                        }
                        Ok((Some(copy), mt))
                    }
                    _ => self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name)),
                };
            }
            ("get", 2) => {
                let mut it = srcs.into_iter();
                let (c, ct) = self.arg_any(it.next().unwrap())?;
                let i = self.arg_val(it.next().unwrap(), &NT::Int, e)?;
                return match ct {
                    NT::Map(..) => unreachable!("get on maps is handled above"),
                    NT::List(item) => Ok((Some(self.opt_item(c, i, &item)), NT::opt(*item))),
                    NT::Str => {
                        let len = self.rt1("jabr_str_len", &[c]);
                        let i = self.norm_index(i, len);
                        let inside = self.b.ins().icmp(IntCC::UnsignedLessThan, i, len);
                        let some = self.b.create_block();
                        let merge = self.b.create_block();
                        self.b.append_block_param(merge, types::I64);
                        let zero = self.ic(0);
                        self.b.ins().brif(inside, some, &[], merge, &[BlockArg::Value(zero)]);
                        self.b.switch_to_block(some);
                        let id = self.ic(0);
                        let ch = self.rt1("jabr_str_index", &[c, i, id]);
                        let bx = self.boxed(0, ch, &NT::Str);
                        self.b.ins().jump(merge, &[BlockArg::Value(bx)]);
                        self.b.switch_to_block(merge);
                        Ok((Some(self.b.block_params(merge)[0]), NT::opt(NT::Str)))
                    }
                    _ => self.unsupported(e.line, e.col, "get on this value"),
                };
            }
            ("unwrap_or", 2) => {
                let mut it = srcs.into_iter();
                let (x, xt) = self.arg_any(it.next().unwrap())?;
                let d_src = it.next().unwrap();
                let dt = self.arg_type(&d_src)?;
                let (inner, missing) = match &xt {
                    NT::Opt(inner) => ((**inner).clone(), self.b.ins().icmp_imm(IntCC::Equal, x, 0)),
                    NT::Res(ok, _) => {
                        let tag = self.b.ins().load(types::I64, MemFlags::trusted(), x, 0);
                        ((**ok).clone(), self.b.ins().icmp_imm(IntCC::NotEqual, tag, 0))
                    }
                    _ => return self.unsupported(e.line, e.col, "unwrap_or on this value"),
                };
                let t = join(&inner, &dt);
                if !has_value(&t) {
                    return self.unsupported(e.line, e.col, "unwrap_or with none");
                }
                // (both arguments are evaluated, as in any call)
                let d = self.arg_val(d_src, &t, e)?;
                let use_default = self.b.create_block();
                let use_value = self.b.create_block();
                let merge = self.b.create_block();
                self.b.append_block_param(merge, clif(&t));
                self.b.ins().brif(missing, use_default, &[], use_value, &[]);
                self.b.switch_to_block(use_default);
                self.b.ins().jump(merge, &[BlockArg::Value(d)]);
                self.b.switch_to_block(use_value);
                let v = self.obj_get(x, 0, &inner);
                let v = self.coerce(Some(v), &inner, &t, e)?.unwrap();
                self.b.ins().jump(merge, &[BlockArg::Value(v)]);
                self.b.switch_to_block(merge);
                return Ok((Some(self.b.block_params(merge)[0]), t));
            }
            ("unwrap", 1) => {
                let (x, xt) = self.arg_any(srcs.into_iter().next().unwrap())?;
                return match &xt {
                    NT::Opt(inner) => {
                        let inner = (**inner).clone();
                        let missing = self.b.ins().icmp_imm(IntCC::Equal, x, 0);
                        let msg = self.cx.msg(e.line, e.col, "E0710", "unwrap on none".into(), Some("handle none with `match`, or use unwrap_or".into()));
                        self.fail_if(missing, msg, None);
                        Ok((Some(self.obj_get(x, 0, &inner)), inner))
                    }
                    NT::Res(ok, _) => {
                        let ok = (**ok).clone();
                        let tag = self.b.ins().load(types::I64, MemFlags::trusted(), x, 0);
                        let is_err = self.b.ins().icmp_imm(IntCC::NotEqual, tag, 0);
                        let msg = self.cx.msg(e.line, e.col, "E0710", "unwrap on \u{1}".into(), Some("handle the error with `match`, or use unwrap_or".into()));
                        self.fail_if(is_err, msg, Some((x, xt.clone())));
                        Ok((Some(self.obj_get(x, 0, &ok)), ok))
                    }
                    // a plain value is already there: unwrap gives it back (as in the interpreter)
                    t if has_value(t) => Ok((Some(x), xt.clone())),
                    _ => self.unsupported(e.line, e.col, "unwrap on this value"),
                };
            }
            ("range", 1..=3) => {
                let mut vals = vec![];
                for s in srcs {
                    vals.push(self.arg_val(s, &NT::Int, e)?);
                }
                let (start, end, step) = match vals.len() {
                    1 => (self.ic(0), vals[0], self.ic(1)),
                    2 => (vals[0], vals[1], self.ic(1)),
                    _ => (vals[0], vals[1], vals[2]),
                };
                if vals.len() == 3 {
                    let zero_step = self.b.ins().icmp_imm(IntCC::Equal, step, 0);
                    let msg = self.cx.msg(e.line, e.col, "E0420", "range step can't be 0".into(), None);
                    self.fail_if(zero_step, msg, None);
                }
                return Ok((Some(self.rt1("jabr_list_range", &[start, end, step])), NT::list(NT::Int)));
            }
            _ => {}
        }
        let ts: Vec<NT> = srcs.iter().map(|s| self.arg_type(s)).collect::<R<_>>()?;
        if ts.iter().any(|t| !has_value(t)) {
            return self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name));
        }
        if let Some(r) = self.text_and_list_builtin(name, &ts, srcs_take(&srcs), e)? {
            // already handled (strings, lists, conversions)
            let _ = srcs;
            return Ok(r);
        }
        let numeric = |t: &NT| t.is_num();
        let any_float = ts.iter().any(|t| *t == NT::Float);
        if !ts.iter().all(numeric) || n == 0 {
            return self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name));
        }
        let want = if any_float { NT::Float } else { NT::Int };
        let mut vals = vec![];
        for (s, t) in srcs.into_iter().zip(ts.iter()) {
            let target = match name {
                "abs" | "min" | "max" | "pow" => want.clone(),
                _ => t.clone(),
            };
            vals.push(self.arg_val(s, &target, e)?);
        }
        let r = match (name, n) {
            ("abs", 1) => {
                if want == NT::Float {
                    (self.b.ins().fabs(vals[0]), NT::Float)
                } else {
                    (self.b.ins().iabs(vals[0]), NT::Int)
                }
            }
            ("min", 2) | ("max", 2) => {
                let v = match (name, &want) {
                    ("min", NT::Float) => self.b.ins().fmin(vals[0], vals[1]),
                    ("max", NT::Float) => self.b.ins().fmax(vals[0], vals[1]),
                    ("min", _) => self.b.ins().smin(vals[0], vals[1]),
                    _ => self.b.ins().smax(vals[0], vals[1]),
                };
                (v, want)
            }
            ("div", 2) if !any_float && self.power_of_two(vals[1]).is_some() => {
                // an arithmetic shift rounds down, like div
                let k = self.power_of_two(vals[1]).unwrap();
                (self.b.ins().sshr_imm(vals[0], k), NT::Int)
            }
            ("div", 2) if !any_float => {
                let is_zero = self.b.ins().icmp_imm(IntCC::Equal, vals[1], 0);
                let msg = self.cx.msg(e.line, e.col, "E0707", "division by zero".into(), None);
                self.fail_if(is_zero, msg, None);
                let is_min = self.b.ins().icmp_imm(IntCC::Equal, vals[0], i64::MIN);
                let is_m1 = self.b.ins().icmp_imm(IntCC::Equal, vals[1], -1);
                let both = self.b.ins().band(is_min, is_m1);
                let msg = self.overflow_msg(e);
                self.fail_if(both, msg, None);
                // floor division: round toward negative infinity like Python's //
                let q = self.b.ins().sdiv(vals[0], vals[1]);
                let r = self.b.ins().srem(vals[0], vals[1]);
                let r_nonzero = self.b.ins().icmp_imm(IntCC::NotEqual, r, 0);
                let x = self.b.ins().bxor(r, vals[1]);
                let neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, x, 0);
                let adjust = self.b.ins().band(r_nonzero, neg);
                let q1 = self.b.ins().iadd_imm(q, -1);
                (self.b.ins().select(adjust, q1, q), NT::Int)
            }
            ("sqrt", 1) => {
                let f = self.coerce(Some(vals[0]), &ts[0], &NT::Float, e)?.unwrap();
                let zero = self.b.ins().f64const(0.0);
                let neg = self.b.ins().fcmp(FloatCC::LessThan, f, zero);
                let msg = self.cx.msg(e.line, e.col, "E0420", "sqrt of a negative number".into(), None);
                self.fail_if(neg, msg, None);
                (self.b.ins().sqrt(f), NT::Float)
            }
            ("floor", 1) | ("ceil", 1) | ("round", 1) | ("int", 1) => {
                if ts[0] == NT::Int {
                    (vals[0], NT::Int)
                } else {
                    let f = match name {
                        "floor" => self.b.ins().floor(vals[0]),
                        "ceil" => self.b.ins().ceil(vals[0]),
                        "round" => self.b.ins().nearest(vals[0]),
                        _ => self.b.ins().trunc(vals[0]),
                    };
                    (self.b.ins().fcvt_to_sint_sat(types::I64, f), NT::Int)
                }
            }
            ("float", 1) => (self.coerce(Some(vals[0]), &ts[0], &NT::Float, e)?.unwrap(), NT::Float),
            ("pow", 2) => {
                if want == NT::Float {
                    (self.rt1("jabr_pow_float", &[vals[0], vals[1]]), NT::Float)
                } else {
                    let neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, vals[1], 0);
                    let msg = self.cx.msg(
                        e.line,
                        e.col,
                        "E0420",
                        "pow of whole numbers needs an exponent of 0 or more".into(),
                        Some("use a float for a fraction: pow(float(b), e)".into()),
                    );
                    self.fail_if(neg, msg, None);
                    let msg = self.overflow_msg(e);
                    let id = self.ic(msg);
                    (self.rt1("jabr_pow_int", &[vals[0], vals[1], id]), NT::Int)
                }
            }
            _ => return self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name)),
        };
        Ok((Some(r.0), r.1))
    }

    /// Builtins on strings and lists, and conversions to and from strings.
    /// Returns None when `name` isn't one of them (the numeric builtins handle it).
    fn text_and_list_builtin(&mut self, name: &str, ts: &[NT], srcs: Vec<&Src>, e: &Expr) -> R<Option<(Option<Value>, NT)>> {
        let is_text_or_list = ts.iter().any(|t| matches!(t, NT::Str | NT::List(_)));
        let conversions = matches!(name, "str" | "len") || (matches!(name, "int" | "float") && ts.first() == Some(&NT::Str));
        if !is_text_or_list && !conversions {
            return Ok(None);
        }
        // generate the arguments in order
        let mut vals = vec![];
        for (s, t) in srcs.iter().zip(ts.iter()) {
            let v = match s {
                Src::E(x) => self.gen_val(x, t)?,
                Src::V(v, _) => *v,
            };
            vals.push(v);
        }
        let t0 = ts.first().cloned().unwrap_or(NT::Never);
        let n = ts.len();
        let r: (Value, NT) = match (name, n, &t0) {
            ("str", 1, t) => {
                let bits = self.to_bits(vals[0], t);
                let d = self.dc(t);
                (self.rt1("jabr_show", &[bits, d]), NT::Str)
            }
            ("len", 1, NT::Str) | ("count", 1, NT::Str) => (self.rt1("jabr_str_len", &[vals[0]]), NT::Int),
            ("len", 1, NT::List(_)) => (self.list_len(vals[0]), NT::Int),
            ("is_empty", 1, NT::Str) => {
                let l = self.rt1("jabr_str_len", &[vals[0]]);
                (self.b.ins().icmp_imm(IntCC::Equal, l, 0), NT::Bool)
            }
            ("is_empty", 1, NT::List(_)) => {
                let l = self.list_len(vals[0]);
                (self.b.ins().icmp_imm(IntCC::Equal, l, 0), NT::Bool)
            }
            ("int", 1, NT::Str) => {
                let msg = self.cx.msg(e.line, e.col, "E0709", "can't convert \u{1} to int".into(), Some("check the text is a whole number first".into()));
                let id = self.ic(msg);
                (self.rt1("jabr_str_to_int", &[vals[0], id]), NT::Int)
            }
            ("float", 1, NT::Str) => {
                let msg = self.cx.msg(e.line, e.col, "E0709", "can't convert \u{1} to float".into(), None);
                let id = self.ic(msg);
                (self.rt1("jabr_str_to_float", &[vals[0], id]), NT::Float)
            }
            ("lower" | "upper" | "trim" | "reverse", 1, NT::Str) => {
                let w = self.ic(["lower", "upper", "trim", "reverse"].iter().position(|x| *x == name).unwrap() as i64);
                (self.rt1("jabr_str_op", &[vals[0], w]), NT::Str)
            }
            ("contains" | "starts_with" | "ends_with", 2, NT::Str) => {
                let w = ["contains", "starts_with", "ends_with"].iter().position(|x| *x == name).unwrap() as i64;
                (self.str_test(vals[0], vals[1], w), NT::Bool)
            }
            ("is_digits" | "is_letters", 1, NT::Str) => {
                let w = self.ic((name == "is_letters") as i64);
                (self.rt1("jabr_str_is", &[vals[0], w]), NT::Bool)
            }
            ("replace", 3, NT::Str) => (self.rt1("jabr_str_replace", &[vals[0], vals[1], vals[2]]), NT::Str),
            ("split", 1 | 2, NT::Str) => {
                let sep = if n == 2 { vals[1] } else { self.ic(0) };
                let msg = self.cx.msg(e.line, e.col, "E0420", "split separator can't be empty".into(), Some("use `s.chars` to get single characters".into()));
                let id = self.ic(msg);
                (self.rt1("jabr_str_split", &[vals[0], sep, id]), NT::list(NT::Str))
            }
            ("chars", 1, NT::Str) => (self.rt1("jabr_str_chars", &[vals[0]]), NT::list(NT::Str)),
            ("lines", 1, NT::Str) => (self.rt1("jabr_str_lines", &[vals[0]]), NT::list(NT::Str)),
            ("join", 1 | 2, NT::List(_)) => {
                let sep = if n == 2 { vals[1] } else { self.ic(0) };
                (self.rt1("jabr_str_join", &[vals[0], sep]), NT::Str)
            }
            ("contains", 2, NT::List(item)) if **item == NT::Never => (self.b.ins().iconst(types::I8, 0), NT::Bool),
            ("contains", 2, NT::List(item)) => {
                let (list, x, item) = self.fit_item(vals[0], item, vals[1], &ts[1], e)?;
                let bits = self.to_bits(x, &item);
                let d = self.dc(&item);
                (self.rt1("jabr_list_contains", &[list, bits, d]), NT::Bool)
            }
            ("reverse", 1, NT::List(_)) => (self.rt1("jabr_list_reverse", &[vals[0]]), t0.clone()),
            ("sort" | "sort_desc", 1, NT::List(item)) => {
                self.check_sortable(vals[0], item, "sort", e);
                let d = self.dc(item);
                let dsc = self.ic((name == "sort_desc") as i64);
                (self.rt1("jabr_list_sort", &[vals[0], d, dsc]), t0.clone())
            }
            ("unique", 1, NT::List(item)) => {
                let d = self.dc(item);
                (self.rt1("jabr_list_unique", &[vals[0], d]), t0.clone())
            }
            ("flat", 1, NT::List(_)) => {
                let w = self.ic(width(&t0.item().item()));
                (self.rt1("jabr_list_flat", &[vals[0], w]), if t0.item() == NT::Never { t0.clone() } else { t0.item() })
            }
            ("take" | "skip", 2, NT::List(_)) => {
                let neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, vals[1], 0);
                let msg = self.cx.msg(e.line, e.col, "E0420", format!("{} needs a count of 0 or more", name), None);
                self.fail_if(neg, msg, None);
                let (from, to) = if name == "take" {
                    (self.ic(0), vals[1])
                } else {
                    let big = self.ic(i64::MAX);
                    (vals[1], big)
                };
                (self.rt1("jabr_list_slice", &[vals[0], from, to]), t0.clone())
            }
            ("min" | "max", 1, NT::List(item)) => {
                let item = (**item).clone();
                self.check_sortable(vals[0], &item, name, e);
                let d = self.dc(&item);
                let is_max = self.ic((name == "max") as i64);
                let msg = self.cx.msg(e.line, e.col, "E0420", format!("{} of an empty list", name), Some(format!("check `xs.is_empty` before calling {}", name)));
                let id = self.ic(msg);
                let bits = self.rt1("jabr_list_minmax", &[vals[0], d, is_max, id]);
                (self.from_bits(bits, &item), item)
            }
            ("range", _, _) => return Ok(None),
            _ => return self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name)),
        };
        Ok(Some((Some(r.0), r.1)))
    }

    fn print_value(&mut self, v: Option<Value>, t: &NT) {
        match (v, t) {
            (Some(v), NT::Int) => {
                self.rt("jabr_print_int", &[v]);
            }
            (Some(v), NT::Float) => {
                self.rt("jabr_print_float", &[v]);
            }
            (Some(v), NT::Bool) => {
                self.rt("jabr_print_bool", &[v]);
            }
            (Some(v), t) if has_value(t) => {
                let d = self.dc(t);
                self.rt("jabr_print_val", &[v, d]);
            }
            _ => {
                self.rt("jabr_print_none", &[]);
            }
        }
    }

    fn print_text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let id = self.cx.string_data(s);
        let gv = self.cx.module.declare_data_in_func(id, self.b.func);
        let ptr_ty = self.cx.module.target_config().pointer_type();
        let p = self.b.ins().global_value(ptr_ty, gv);
        let n = self.ic(s.len() as i64);
        self.rt("jabr_print_str", &[p, n]);
    }

    /// All the arguments are evaluated before anything is printed: they may print too, or fail.
    fn gen_print(&mut self, srcs: Vec<Src>, e: &Expr) -> R<(Option<Value>, NT)> {
        enum Piece<'t> {
            Text(&'t str),
            Val(Option<Value>, NT),
            Sep,
        }
        let mut pieces = vec![];
        for (i, s) in srcs.iter().enumerate() {
            if i > 0 {
                pieces.push(Piece::Sep);
            }
            match s {
                Src::E(Expr { k: E::Lit(Lit::Str(text)), .. }) => pieces.push(Piece::Text(text)),
                Src::E(Expr { k: E::Str(parts), .. }) => {
                    for part in parts {
                        pieces.push(match part {
                            StrPart::Text(t) => Piece::Text(t),
                            StrPart::Code(x) => {
                                let (v, t) = self.gen(x, None)?;
                                Piece::Val(v, t)
                            }
                        });
                    }
                }
                Src::E(x) => {
                    let (v, t) = self.gen(x, None)?;
                    pieces.push(Piece::Val(v, t));
                }
                Src::V(v, t) => pieces.push(Piece::Val(Some(*v), t.clone())),
            }
        }
        self.check_effects(effect_bits(builtin_effects("print")), "print", e);
        for p in pieces {
            match p {
                Piece::Text(t) => self.print_text(t),
                Piece::Val(v, t) => self.print_value(v, &t),
                Piece::Sep => {
                    self.rt("jabr_print_sep", &[]);
                }
            }
        }
        self.rt("jabr_print_end", &[]);
        Ok((None, NT::None))
    }

    // ---------- function entry and exit ----------

    fn depth_addr(&mut self) -> Value {
        let gv = self.cx.module.declare_data_in_func(self.cx.depth, self.b.func);
        let ptr_ty = self.cx.module.target_config().pointer_type();
        self.b.ins().global_value(ptr_ty, gv)
    }

    /// A safe point: if the collector asked for a collection, run it here.
    fn gc_poll(&mut self) {
        let gv = self.cx.module.declare_data_in_func(self.cx.gc_flag, self.b.func);
        let ptr_ty = self.cx.module.target_config().pointer_type();
        let addr = self.b.ins().global_value(ptr_ty, gv);
        let due = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let collect = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(collect);
        self.b.ins().brif(due, collect, &[], cont, &[]);
        self.b.switch_to_block(collect);
        self.rt("jabr_gc_poll", &[]);
        self.b.ins().jump(cont, &[]);
        self.b.switch_to_block(cont);
    }

    /// Stop unless the function running may use the effects `needed` (bits).
    fn check_effects(&mut self, needed: u8, via: &str, e: &Expr) {
        let (text, fix) = crate::lower::effect_error(via);
        let def = match self.who.clone() {
            Who::Any => return,
            Who::Caller if needed == 0 => return,
            Who::Caller => {
                let msg = self.cx.msg(e.line, e.col, "E0501", text, fix);
                let (msg, needed) = (self.ic(msg), self.ic(needed as i64));
                self.rt("jabr_effects", &[msg, needed]);
                return;
            }
            Who::Fn(d) => d,
        };
        let has = effect_bits(&def.effects);
        if needed & !has == 0 {
            return;
        }
        let msg = self.cx.msg(e.line, e.col, "E0501", text, fix);
        let m = &mut self.cx.messages[msg as usize];
        for part in crate::lower::effect_parts(&def.name, has, needed) {
            *m = m.replacen('\u{1}', &part, 1);
        }
        let always = self.b.ins().iconst(types::I8, 1);
        self.fail_if(always, msg, None);
    }

    fn enter(&mut self, name: &str, effects: u8, line: usize, col: usize) {
        self.gc_poll();
        // rt::CALL_TOP points at the innermost running function's name slot; this call takes
        // the next one (so the depth is counted by the pointer itself)
        let addr = self.depth_addr();
        let top = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let slot = self.b.ins().iadd_imm(top, 8);
        let names_gv = self.cx.module.declare_data_in_func(self.cx.call_names, self.b.func);
        let names = self.b.ins().global_value(types::I64, names_gv);
        let limit = self.b.ins().iadd_imm(names, MAX_DEPTH * 8);
        // checked before this call counts, so the error lists the callers (as the interpreter does)
        let too_deep = self.b.ins().icmp(IntCC::UnsignedGreaterThan, slot, limit);
        let msg = self.cx.msg(
            line,
            col,
            "E0711",
            format!("stack overflow: more than {} nested calls (in fn {})", MAX_DEPTH, name),
            Some("check that the recursion reaches its base case".into()),
        );
        self.fail_if(too_deep, msg, None);
        // remember which function runs at this depth, for the "in fn ..." lines of errors
        // (the byte after the name's NUL holds its effects, for rt::jabr_effects)
        let name_id = self.cx.string_data(&format!("{}\0{}", name, (b'@' + effects) as char));
        let name_gv = self.cx.module.declare_data_in_func(name_id, self.b.func);
        let name_ptr = self.b.ins().global_value(types::I64, name_gv);
        self.b.ins().store(MemFlags::trusted(), name_ptr, slot, 0);
        self.b.ins().store(MemFlags::trusted(), slot, addr, 0);
    }

    fn leave(&mut self) {
        let addr = self.depth_addr();
        let top = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let up = self.b.ins().iadd_imm(top, -8);
        self.b.ins().store(MemFlags::trusted(), up, addr, 0);
    }

    fn emit_return(&mut self, v: Option<Value>) -> R<()> {
        if let Some(info) = self.info.clone() {
            if let Some(v) = v {
                let what = format!("return value of fn {}", info.def.name);
                self.check_refines(&info.ret_refines, v, &info.ret.clone(), &what, info.def.line, info.def.col)?;
            }
            if let (Some(v), NT::Res(ok, _)) = (v, &info.ret) {
                // `ensures` applies to an Ok result, not to an error
                if !info.def.ensures.is_empty() {
                    let ok_t = (**ok).clone();
                    let tag = self.b.ins().load(types::I64, MemFlags::trusted(), v, 0);
                    let is_ok = self.b.ins().icmp_imm(IntCC::Equal, tag, 0);
                    let check = self.b.create_block();
                    let done = self.b.create_block();
                    self.b.ins().brif(is_ok, check, &[], done, &[]);
                    self.b.switch_to_block(check);
                    let x = if has_value(&ok_t) { self.obj_get(v, 0, &ok_t) } else { self.ic(0) };
                    self.check_return(&info, x, &ok_t)?;
                    self.b.ins().jump(done, &[]);
                    self.b.switch_to_block(done);
                }
            } else if let Some(v) = v {
                self.check_return(&info, v, &info.ret.clone())?;
            }
        }
        let rets: Vec<Value> = v.into_iter().collect();
        self.b.ins().return_(&rets);
        let dead = self.b.create_block();
        self.b.switch_to_block(dead);
        Ok(())
    }

    /// The `ensures` checks on a function's result.
    fn check_return(&mut self, info: &Rc<FnInfo>, v: Value, t: &NT) -> R<()> {
        // a `return` can be deep in the body, where other variables hide the parameters
        let inner = self.scopes.split_off(1);
        let hoisted = std::mem::take(&mut self.hoisted);
        let r = self.check_ensures(info, v, t);
        self.scopes.truncate(1);
        self.scopes.extend(inner);
        self.hoisted = hoisted;
        r
    }

    fn check_ensures(&mut self, info: &Rc<FnInfo>, v: Value, t: &NT) -> R<()> {
        {
            {
                if !info.def.ensures.is_empty() {
                    self.scopes.push(HashMap::new());
                    self.bind("result", v, t.clone(), false);
                    for (expr, text) in &info.def.ensures {
                        let ok = self.gen_val(expr, &NT::Bool)?;
                        let bad = self.b.ins().bxor_imm(ok, 1);
                        let msg = self.cx.msg(
                            expr.line,
                            expr.col,
                            "E0302",
                            format!("ensures failed for fn {}: {}", info.def.name, text),
                            Some(format!(
                                "fn {} returned a value that breaks `{}`; fix the body or the contract",
                                info.def.name, text
                            )),
                        );
                        let mut vals = vec![];
                        for name in &info.names {
                            if let Some((var, pt, _)) = self.lookup(name) {
                                let pv = self.b.use_var(var);
                                vals.push((name.clone(), pv, pt));
                            }
                        }
                        vals.push(("result".to_string(), v, t.clone()));
                        self.fail_if_values(bad, msg, vals);
                    }
                    self.scopes.pop();
                }
            }
        }
        Ok(())
    }
}

/// A container type whose items aren't known yet (`[]`, `{}`).
fn has_unknown(t: &NT) -> bool {
    match t {
        NT::Never => true,
        NT::List(x) | NT::Opt(x) => has_unknown(x),
        NT::Map(k, v) | NT::Res(k, v) => has_unknown(k) || has_unknown(v),
        NT::Tuple(ts) => ts.iter().any(has_unknown),
        _ => false,
    }
}

/// After a `none ->` arm, later arms of an optional match see the value itself, not `T?`
/// (the same rule as the type checker).
fn arm_type(st: &NT, arms: &[(Pat, Expr)], i: usize) -> NT {
    let NT::Opt(inner) = st else { return st.clone() };
    if matches!(arms[i].0.k, P::Lit(Lit::None)) {
        return st.clone();
    }
    if arms[..i].iter().any(|(p, _)| matches!(p.k, P::Lit(Lit::None))) {
        return (**inner).clone();
    }
    st.clone()
}

fn srcs_take<'s, 'e>(srcs: &'s [Src<'e>]) -> Vec<&'s Src<'e>> {
    srcs.iter().collect()
}

fn kind_name(e: &Expr) -> &'static str {
    match &e.k {
        E::Lambda(..) => "lambdas outside pipelines",

        E::Attr(..) => "this field access",
        _ => "this expression",
    }
}

pub struct Native {
    module: JITModule,
    main: FuncId,
    messages: Vec<String>,
    descs: Vec<rt::ObjDesc>,
}

fn signature(module: &impl Module, params: &[NT], ret: &NT) -> Signature {
    let mut sig = module.make_signature();
    for p in params {
        sig.params.push(AbiParam::new(clif(p)));
    }
    if has_value(ret) {
        sig.returns.push(AbiParam::new(clif(ret)));
    }
    sig
}

/// Compile the main module to machine code. Returns every reason it can't be compiled natively.
/// Machine code for this CPU.
fn host_isa() -> OwnedTargetIsa {
    let mut flags = settings::builder();
    flags.set("use_colocated_libcalls", "false").unwrap();
    flags.set("is_pic", "false").unwrap();
    flags.set("opt_level", "speed").unwrap();
    flags.set("log2_min_function_alignment", "6").unwrap(); // 64-byte aligned functions: steadier timings
    cranelift_native::builder()
        .expect("this CPU is supported by Cranelift")
        .finish(settings::Flags::new(flags))
        .expect("valid Cranelift settings")
}

/// Compile a program to machine code in memory, for `jabr run`.
pub fn compile(p: &Program, mid: usize) -> Result<Native, Vec<JabrError>> {
    compile_jit(p, mid, None)
}

/// Compile test number `i` of the main module (its module's `let`s, then the test), for
/// `jabr test`. It prints a result line that the test runner reads (rt::jabr_test_result).
pub fn compile_test(p: &Program, mid: usize, i: usize) -> Result<Native, Vec<JabrError>> {
    compile_jit(p, mid, Some(i))
}

/// What property tests need compiled (see props.rs): the functions to call with random inputs,
/// and the refinement types (alias, module) whose rules check generated values.
pub struct PropSpec {
    pub targets: Vec<String>,
    pub aliases: Vec<(String, usize)>,
}

/// Compiled property-test entry points: a wrapper per target, `wrapper(args)` where args is a
/// tuple of the arguments (it checks refinements and `requires`, then calls the function), and a
/// checker per alias, `valid(bits) -> 0 or 1`. `setup` sets the top-level variables functions
/// use, if they use any.
pub struct PropNative {
    _module: JITModule,
    pub setup: Option<extern "C" fn(i64)>,
    pub wrappers: Vec<extern "C" fn(i64)>,
    pub validators: Vec<extern "C" fn(i64) -> i8>,
}

pub fn compile_props(p: &Program, mid: usize, spec: &PropSpec) -> Result<PropNative, Vec<JabrError>> {
    let mut jb = JITBuilder::with_isa(host_isa(), default_libcall_names());
    for (name, ptr, _, _) in &rt::functions() {
        jb.symbol(*name, *ptr);
    }
    jb.symbol("jabr_gc_flag", crate::gc::GC_FLAG.as_ptr() as *const u8);
    jb.symbol("jabr_site", rt::SITE.as_ptr() as *const u8);
    jb.symbol("jabr_call_top", rt::CALL_TOP.as_ptr() as *const u8);
    jb.symbol("jabr_call_names", std::ptr::addr_of!(rt::CALL_NAMES) as *const u8);
    let g = generate_with(p, mid, JITModule::new(jb), None, Some(spec))?;
    let mut module = g.module;
    module.finalize_definitions().expect("finalize native code");
    rt::prop_set_tables(g.messages, g.descs);
    let n = spec.targets.len();
    let fns: Vec<*const u8> = g.extra.iter().map(|id| module.get_finalized_function(*id)).collect();
    let wrappers = fns[..n].iter().map(|f| unsafe { std::mem::transmute::<*const u8, extern "C" fn(i64)>(*f) }).collect();
    let validators = fns[n..].iter().map(|f| unsafe { std::mem::transmute::<*const u8, extern "C" fn(i64) -> i8>(*f) }).collect();
    let setup = g.shares.then(|| unsafe { std::mem::transmute::<*const u8, extern "C" fn(i64)>(module.get_finalized_function(g.main)) });
    Ok(PropNative { _module: module, setup, wrappers, validators })
}

/// Can these property-test targets be compiled natively? (Compiles and throws the code away.)
pub fn props_compile(p: &Program, mid: usize, spec: &PropSpec) -> bool {
    let jb = JITBuilder::with_isa(host_isa(), default_libcall_names());
    generate_with(p, mid, JITModule::new(jb), None, Some(spec)).is_ok()
}

fn compile_jit(p: &Program, mid: usize, test: Option<usize>) -> Result<Native, Vec<JabrError>> {
    let mut jb = JITBuilder::with_isa(host_isa(), default_libcall_names());
    for (name, ptr, _, _) in &rt::functions() {
        jb.symbol(*name, *ptr);
    }
    jb.symbol("jabr_gc_flag", crate::gc::GC_FLAG.as_ptr() as *const u8);
    jb.symbol("jabr_site", rt::SITE.as_ptr() as *const u8);
    jb.symbol("jabr_call_top", rt::CALL_TOP.as_ptr() as *const u8);
    jb.symbol("jabr_call_names", std::ptr::addr_of!(rt::CALL_NAMES) as *const u8);
    let g = generate(p, mid, JITModule::new(jb), test)?;
    let mut module = g.module;
    module.finalize_definitions().expect("finalize native code");
    Ok(Native { module, main: g.main, messages: g.messages, descs: g.descs })
}

/// Compile a program ahead of time to an object file, for `jabr build`. The object defines
/// `main`, which hands the program and its tables (error messages, type descriptions) to
/// `jabr_rt_start` in the runtime library; the linker resolves runtime functions by name.
pub fn compile_object(p: &Program, mid: usize) -> Result<Vec<u8>, Vec<JabrError>> {
    let builder = ObjectBuilder::new(host_isa(), "jabr_program", default_libcall_names()).expect("object builder");
    let g = generate(p, mid, ObjectModule::new(builder), None)?;
    let mut module = g.module;
    let tables = rt::encode_tables(&g.messages, &g.descs);
    let tables_len = tables.len() as i64;
    let tables_id = module.declare_data("jabr_tables", Linkage::Local, false, false).expect("declare tables");
    let mut dd = DataDescription::new();
    dd.define(tables.into_boxed_slice());
    module.define_data(tables_id, &dd).expect("define tables");

    let mut start_sig = module.make_signature();
    start_sig.params.extend([AbiParam::new(types::I64), AbiParam::new(types::I64), AbiParam::new(types::I64)]);
    start_sig.returns.push(AbiParam::new(types::I32));
    let start = module.declare_function("jabr_rt_start", Linkage::Import, &start_sig).expect("declare start");
    let mut main_sig = module.make_signature();
    main_sig.params.extend([AbiParam::new(types::I32), AbiParam::new(types::I64)]);
    main_sig.returns.push(AbiParam::new(types::I32));
    let main = module.declare_function("main", Linkage::Export, &main_sig).expect("declare main");

    let mut ctx = module.make_context();
    ctx.func.signature = main_sig;
    let mut fctx = FunctionBuilderContext::new();
    {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.append_block_params_for_function_params(entry);
        b.switch_to_block(entry);
        let start_ref = module.declare_func_in_func(start, b.func);
        let prog_ref = module.declare_func_in_func(g.main, b.func);
        let tables_gv = module.declare_data_in_func(tables_id, b.func);
        let prog = b.ins().func_addr(types::I64, prog_ref);
        let tables_addr = b.ins().global_value(types::I64, tables_gv);
        let len = b.ins().iconst(types::I64, tables_len);
        let call = b.ins().call(start_ref, &[prog, tables_addr, len]);
        let code = b.inst_results(call)[0];
        b.ins().return_(&[code]);
        b.seal_all_blocks();
        b.finalize();
    }
    module.define_function(main, &mut ctx).expect("define main");
    Ok(module.finish().emit().expect("write object file"))
}

/// The output of code generation, before it's finalized in memory or written to a file.
struct Generated<M: Module> {
    module: M,
    main: FuncId,
    messages: Vec<String>,
    descs: Vec<rt::ObjDesc>,
    /// property-test wrappers, then validators (see PropSpec)
    extra: Vec<FuncId>,
    /// whether functions use top-level variables
    shares: bool,
}

/// How a test's last line is checked: `a == b` (showing both values when they differ), or a
/// bool that must be true.
enum TestCheck {
    Eq(Expr),
    True(Expr),
}

fn generate<M: Module>(p: &Program, mid: usize, module: M, test: Option<usize>) -> Result<Generated<M>, Vec<JabrError>> {
    generate_with(p, mid, module, test, None)
}

fn generate_with<M: Module>(p: &Program, mid: usize, mut module: M, test: Option<usize>, props: Option<&PropSpec>) -> Result<Generated<M>, Vec<JabrError>> {
    let m = &p.modules[mid];
    let table = rt::functions();
    let machine = |a: &rt::A| match a {
        rt::A::I => types::I64,
        rt::A::F => types::F64,
        rt::A::B => types::I8,
    };
    let mut rt_ids = HashMap::new();
    for (name, _, params, ret) in &table {
        let mut sig = module.make_signature();
        sig.params.extend(params.iter().map(|t| AbiParam::new(machine(t))));
        sig.returns.extend(ret.iter().map(|t| AbiParam::new(machine(t))));
        rt_ids.insert(*name, module.declare_function(name, Linkage::Import, &sig).expect("declare runtime fn"));
    }
    let depth = module.declare_data("jabr_call_top", Linkage::Import, true, false).expect("declare call top");
    let call_names = module.declare_data("jabr_call_names", Linkage::Import, true, false).expect("declare call names");
    let globals_data = module.declare_data("jabr_globals", Linkage::Local, true, false).expect("declare globals");
    let site = module.declare_data("jabr_site", Linkage::Import, true, false).expect("declare site");
    let gc_flag = module.declare_data("jabr_gc_flag", Linkage::Import, true, false).expect("declare gc flag");

    let mut cx = Cx {
        p,
        mid,
        module,
        fns: HashMap::new(),
        rt: rt_ids,
        depth,
        gc_flag,
        globals: HashMap::new(),
        assigned: HashSet::new(),
        globals_data,
        site,
        call_names,
        strings: HashMap::new(),
        messages: vec![],
        errors: vec![],
        file: m.file.clone(),
        descs: vec![],
        pending: vec![],
        wrappers: HashMap::new(),
        lambdas: 0,
        props_mode: props.is_some(),
        desc_index: HashMap::new(),
    };
    let with_file = |errors: Vec<JabrError>, file: &str| -> Vec<JabrError> {
        errors.into_iter().map(|mut e| {
            if e.file.is_none() {
                e.file = Some(file.to_string());
            }
            e
        }).collect()
    };

    let mut stmts = crate::lower::imported_lets(p, mid);
    // `jabr test`: the main module's `let`s, then one test's statements; its last line is
    // checked (TestCheck) instead of run as a statement.
    let mut check: Option<TestCheck> = None;
    match test {
        None if props.is_some() => {
            stmts.push((mid, m.stmts.iter().filter(|s| matches!(s.k, E::Let(..))).map(|s| qualify(p, mid, s)).collect()));
        }
        None => stmts.push((mid, m.stmts.iter().map(|s| qualify(p, mid, s)).collect())),
        Some(i) => {
            let mut ss: Vec<Expr> = m.stmts.iter().filter(|s| matches!(s.k, E::Let(..))).map(|s| qualify(p, mid, s)).collect();
            let body = qualify(p, mid, &m.tests[i].body);
            let mut lines = match body.k {
                E::Block(items) => items,
                _ => vec![body],
            };
            if let Some(last) = lines.pop() {
                ss.extend(lines);
                let bind = |name: &str, e: Expr| -> Expr {
                    let (l, c) = (e.line, e.col);
                    Expr::new(E::Let(Pat { k: P::Bind(name.into()), line: l, col: c }, false, None, Box::new(e)), l, c)
                };
                check = Some(match last.k {
                    E::Binary(op, a, b) if op == "==" => {
                        let (l, c) = (last.line, last.col);
                        ss.push(bind("%left", *a));
                        ss.push(bind("%right", *b));
                        let n = |x: &str| Box::new(Expr::new(E::Name(x.into()), l, c));
                        TestCheck::Eq(Expr::new(E::Binary("==".into(), n("%left"), n("%right")), l, c))
                    }
                    _ => TestCheck::True(last),
                });
            }
            stmts.push((mid, ss));
        }
    }

    // Only functions reachable from the top level (and main) are compiled, from any module.
    let mut queue: Vec<(usize, String)> = vec![];
    for (id, ss) in &stmts {
        for s in ss {
            let mut names = vec![];
            called_names(p, *id, s, &mut names);
            queue.extend(names.into_iter().map(|n| (*id, n)));
        }
    }
    if let Some(TestCheck::Eq(e) | TestCheck::True(e)) = &check {
        let mut names = vec![];
        called_names(p, mid, e, &mut names);
        queue.extend(names.into_iter().map(|n| (mid, n)));
    }
    if let Some(spec) = props {
        queue.extend(spec.targets.iter().map(|n| (mid, n.clone())));
    }
    if test.is_none() && props.is_none() && matches!(m.env.get("main"), Some(Val::UserFn(d, id)) if *id == mid && d.required() == 0) {
        queue.push((mid, "main".into()));
    }
    queue.extend(crate::lower::rule_uses(p));
    let defs = crate::lower::reachable(p, queue);
    if let Some(e) = crate::lower::endless_copies(p) {
        return Err(vec![e]);
    }
    let mut all_stmts = stmts.clone();
    if let Some(TestCheck::Eq(e) | TestCheck::True(e)) = &check {
        all_stmts.push((mid, vec![e.clone()]));
    }
    let globals = crate::lower::shared_globals(p, &all_stmts, &defs);
    cx.assigned = crate::lower::assigned_globals(&globals, &all_stmts, &defs);
    cx.globals = globals.iter().enumerate().map(|(i, (k, mutable))| (k.clone(), (i, None, *mutable))).collect();
    let mut dd = DataDescription::new();
    dd.define_zeroinit(8 * globals.len().max(1));
    cx.module.define_data(cx.globals_data, &dd).expect("define globals");
    let defs: HashMap<(usize, String), Rc<FnDef>> = defs.into_iter().collect();
    let mut reachable: Vec<(usize, String)> = defs.keys().cloned().collect();
    reachable.sort();

    for key in &reachable {
        let d = defs[key].clone();
        cx.mid = key.0; // parameter and result types are written in the function's module
        let mut params = vec![];
        let mut refines = vec![];
        let mut ok = true;
        let known_errors = cx.errors.len();
        for prm in &d.params {
            match cx.resolve(&prm.ty) {
                Some((t, r)) if has_value(&t) => {
                    params.push(t);
                    refines.push(r);
                }
                _ => {
                    cx.errors.push(
                        JabrError::new(
                            format!("the native backend doesn't support parameters of this type yet (fn {})", d.name),
                            prm.ty.line,
                            prm.ty.col,
                            "E0801",
                        )
                        .with_fix(Some("native code supports int, float, bool, str, lists, tuples, records and sum types for now".into())),
                    );
                    ok = false;
                }
            }
        }
        let (ret, mut ret_refines) = match &d.ret {
            None => (NT::None, vec![]),
            Some(r) => match cx.resolve(r) {
                Some(x) => x,
                None => {
                    cx.errors.push(
                        JabrError::new(
                            format!("the native backend doesn't support returning this type yet (fn {})", d.name),
                            r.line,
                            r.col,
                            "E0801",
                        )
                        .with_fix(Some("native code supports int, float, bool, str, lists, tuples, records, sum types and none for now".into())),
                    );
                    ok = false;
                    (NT::None, vec![])
                }
            },
        };
        if crate::lower::is_part(&d) {
            ret_refines.clear(); // (the call checks the argument)
            cx.errors.truncate(known_errors); // (the function itself has them)
        }
        if !ok {
            continue;
        }
        let sig = signature(&cx.module, &params, &ret);
        let id = cx.module.declare_function(&format!("jabr_fn_{}_{}", key.0, key.1), Linkage::Local, &sig).expect("declare fn");
        let names = d.params.iter().map(|p| p.name.clone()).collect();
        cx.fns.insert(key.clone(), Rc::new(FnInfo { id, params, names, refines, ret, ret_refines, def: d, module: key.0 }));
    }
    cx.mid = mid;
    if !cx.errors.is_empty() {
        let file = cx.file.clone();
        return Err(with_file(cx.errors, &file));
    }

    let toplevel_names = |id: usize| -> HashSet<String> {
        p.modules[id]
            .stmts
            .iter()
            .filter_map(|s| if let E::Let(pat, ..) = &s.k { if let P::Bind(n) = &pat.k { Some(n.clone()) } else { None } } else { None })
            .collect()
    };

    let mut ctx = cx.module.make_context();
    let mut fctx = FunctionBuilderContext::new();
    cx.mid = mid;
    // The top-level statements become one function, which then calls main() if it exists.
    // It's compiled first: it finds the types of the variables functions share.
    let main_sig = cx.module.make_signature();
    let main_id = cx.module.declare_function("jabr_toplevel", Linkage::Local, &main_sig).expect("declare toplevel");
    ctx.func.signature = main_sig;
    let main_ok = {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.switch_to_block(entry);
        let mut g = Gen { cx: &mut cx, b, scopes: vec![HashMap::new()], info: None, frefs: HashMap::new(), toplevel_names: HashSet::new(), hoisted: HashMap::new(), globals: HashMap::new(), cells: HashMap::new(), cell_names: None, top: false, root: Rc::new(vec![]), loops: vec![], who: Who::Any };
        g.root = Rc::new(stmts.iter().flat_map(|(_, ss)| ss.iter().cloned()).collect());
        let mut ok = true;
        g.top = true;
        if !globals.is_empty() {
            // the collector looks for values there too
            let at = g.global_addr(0);
            let n = g.ic(globals.len() as i64);
            g.rt("jabr_set_globals", &[at, n]);
        }
        for (id, ss) in &stmts {
            g.cx.mid = *id;
            g.scopes.push(HashMap::new()); // each module's top-level names are its own
            for s in ss {
                if g.gen_stmt(s).is_err() {
                    ok = false;
                }
            }
            if *id != mid {
                g.scopes.pop();
            }
        }
        g.cx.mid = mid;
        if ok {
            if let Some(c) = &check {
                if g.gen_test_check(c).is_err() {
                    ok = false;
                }
            }
        }
        if ok && test.is_none() && props.is_none() {
            if let Some(info) = g.cx.fns.get(&(mid, "main".to_string())).cloned() {
                if info.def.required() == 0 {
                    let at = Expr::new(E::Lit(Lit::None), info.def.line, info.def.col);
                    ok = g.call_user(&info, vec![], &[], &at).is_ok();
                }
            }
        }
        g.b.ins().return_(&[]);
        g.b.seal_all_blocks();
        g.b.finalize();
        ok
    };
    if main_ok {
        if let Err(e) = cx.module.define_function(main_id, &mut ctx) {
            cx.errors.push(JabrError::new(format!("internal code generation error: {:?}", e), 0, 0, "E0802"));
        }
    }
    cx.module.clear_context(&mut ctx);

    for key in &reachable {
        let name = &key.1;
        let info = cx.fns[key].clone();
        cx.mid = info.module;
        ctx.func.signature = signature(&cx.module, &info.params, &info.ret);
        let body_ok = {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let params: Vec<Value> = b.block_params(entry).to_vec();
            let mut g = Gen {
                cx: &mut cx,
                b,
                scopes: vec![HashMap::new()],
                info: Some(info.clone()),
                frefs: HashMap::new(),
                toplevel_names: toplevel_names(info.module),
                hoisted: HashMap::new(),
                globals: HashMap::new(),
                cells: HashMap::new(),
                cell_names: None,
                top: false,
                root: Rc::new(vec![info.def.body.clone()]),
                loops: vec![],
                who: Who::Fn(info.def.clone()),
            };
            let contracts = info.def.ensures.iter().map(|(e, _)| e);
            g.bind_globals(std::iter::once(&info.def.body).chain(contracts));
            for (i, v) in params.into_iter().enumerate() {
                g.bind(&info.names[i], v, info.params[i].clone(), false);
            }
            let res = if has_value(&info.ret) {
                g.gen_as(&info.def.body, &info.ret).and_then(|v| {
                    if let Some(v) = v {
                        g.share(&info.def.body, v, &info.ret);
                    }
                    g.emit_return(v)
                })
            } else {
                g.gen_stmt(&info.def.body).and_then(|_| g.emit_return(None))
            };
            // the block after the final return is unreachable but still needs an ending
            if has_value(&info.ret) {
                let d = g.dummy(&info.ret);
                g.b.ins().return_(&[d]);
            } else {
                g.b.ins().return_(&[]);
            }
            g.b.seal_all_blocks();
            g.b.finalize();
            res.is_ok()
        };
        if std::env::var("JABR_DUMP_IR").map_or(false, |v| v == *name) {
            eprintln!("{}", ctx.func.display()); // debugging: JABR_DUMP_IR=fn_name
        }
        if body_ok {
            if let Err(e) = cx.module.define_function(info.id, &mut ctx) {
                cx.errors.push(JabrError::new(format!("internal code generation error in fn {}: {:?}", name, e), info.def.line, info.def.col, "E0802"));
            }
        }
        cx.module.clear_context(&mut ctx);
    }

    cx.mid = mid;
    // Property tests: a wrapper per target and a checker per refinement type.
    let mut extra = vec![];
    if let Some(spec) = props {
        for (i, name) in spec.targets.iter().enumerate() {
            let Some(info) = cx.fns.get(&(mid, name.clone())).cloned() else {
                cx.errors.push(JabrError::new(format!("fn {} can't be tested natively", name), 0, 0, "E0801"));
                continue;
            };
            let mut sig = cx.module.make_signature();
            sig.params.push(AbiParam::new(types::I64));
            let id = cx.module.declare_function(&format!("jabr_prop_call_{}", i), Linkage::Local, &sig).expect("declare wrapper");
            ctx.func.signature = sig;
            let ok = {
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
                let entry = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.switch_to_block(entry);
                let args = b.block_params(entry)[0];
                let mut g = Gen { cx: &mut cx, b, scopes: vec![HashMap::new()], info: None, frefs: HashMap::new(), toplevel_names: HashSet::new(), hoisted: HashMap::new(), globals: HashMap::new(), cells: HashMap::new(), cell_names: None, top: false, root: Rc::new(vec![]), loops: vec![], who: Who::Any };
                let srcs: Vec<Src> = info.params.iter().enumerate().map(|(k, t)| Src::V(g.obj_get(args, k, t), t.clone())).collect();
                let at = Expr::new(E::Lit(Lit::None), info.def.line, info.def.col);
                let res = g.call_user(&info, srcs, &[], &at);
                g.b.ins().return_(&[]);
                g.b.seal_all_blocks();
                g.b.finalize();
                res.is_ok()
            };
            if ok {
                if let Err(e) = cx.module.define_function(id, &mut ctx) {
                    cx.errors.push(JabrError::new(format!("internal code generation error: {:?}", e), 0, 0, "E0802"));
                }
            }
            cx.module.clear_context(&mut ctx);
            extra.push(id);
        }
        for (j, (alias, amod)) in spec.aliases.iter().enumerate() {
            let mut sig = cx.module.make_signature();
            sig.params.push(AbiParam::new(types::I64));
            sig.returns.push(AbiParam::new(types::I8));
            let id = cx.module.declare_function(&format!("jabr_prop_valid_{}", j), Linkage::Local, &sig).expect("declare validator");
            ctx.func.signature = sig;
            cx.mid = *amod;
            let te = TypeExpr { k: T::Name(alias.clone()), line: 0, col: 0 };
            let resolved = cx.resolve(&te);
            let ok = {
                let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
                let entry = b.create_block();
                b.append_block_params_for_function_params(entry);
                b.switch_to_block(entry);
                let bits = b.block_params(entry)[0];
                let mut g = Gen { cx: &mut cx, b, scopes: vec![HashMap::new()], info: None, frefs: HashMap::new(), toplevel_names: HashSet::new(), hoisted: HashMap::new(), globals: HashMap::new(), cells: HashMap::new(), cell_names: None, top: false, root: Rc::new(vec![]), loops: vec![], who: Who::Any };
                let mut all = g.b.ins().iconst(types::I8, 1);
                let mut res = Ok(());
                if let Some((nt, refines)) = &resolved {
                    let v = g.from_bits(bits, nt);
                    // (rules on parts of the value are checked part by part, by props.rs)
                    for r in refines.iter().filter(|r| r.path.is_empty()) {
                        g.scopes.push(HashMap::new());
                        g.bind("it", v, nt.clone(), false);
                        match g.gen_val(&r.expr, &NT::Bool) {
                            Ok(x) => all = g.b.ins().band(all, x),
                            Err(()) => res = Err(()),
                        }
                        g.scopes.pop();
                    }
                }
                g.b.ins().return_(&[all]);
                g.b.seal_all_blocks();
                g.b.finalize();
                res.is_ok()
            };
            cx.mid = mid;
            if ok {
                if let Err(e) = cx.module.define_function(id, &mut ctx) {
                    cx.errors.push(JabrError::new(format!("internal code generation error: {:?}", e), 0, 0, "E0802"));
                }
            }
            cx.module.clear_context(&mut ctx);
            extra.push(id);
        }
    }

    // Lambda bodies and function wrappers (they can make more of them while compiling).
    while let Some(pd) = cx.pending.pop() {
        cx.mid = pd.module;
        let ps: Vec<NT> = pd.params.iter().map(|(_, t)| t.clone()).collect();
        let mut sig = cx.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.extend(ps.iter().map(|t| AbiParam::new(clif(t))));
        if has_value(&pd.ret) {
            sig.returns.push(AbiParam::new(clif(&pd.ret)));
        }
        ctx.func.signature = sig;
        let ok = {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
            let entry = b.create_block();
            b.append_block_params_for_function_params(entry);
            b.switch_to_block(entry);
            let vals: Vec<Value> = b.block_params(entry).to_vec();
            let root = Rc::new(match &pd.body {
                Ok(b) => vec![b.clone()],
                Err(_) => vec![],
            });
            let mut g = Gen { cx: &mut cx, b, scopes: vec![HashMap::new()], info: None, frefs: HashMap::new(), toplevel_names: HashSet::new(), hoisted: HashMap::new(), globals: HashMap::new(), cells: HashMap::new(), cell_names: None, top: false, root, loops: vec![], who: Who::Caller };
            let res = match &pd.body {
                Err(info) => {
                    // a user function used as a value: call it, with its contract checked and
                    // reported where the value was called
                    let at = Expr::new(E::Lit(Lit::None), AT_SITE, 0);
                    let srcs = vals[1..].iter().zip(&info.params).map(|(v, t)| Src::V(*v, t.clone())).collect();
                    g.call_user(info, srcs, &[], &at).map(|(r, _)| {
                        g.b.ins().return_(&r.into_iter().collect::<Vec<_>>());
                    })
                }
                Ok(body) => {
                    g.bind_globals([body]);
                    for (i, (n, t, how)) in pd.caps.iter().enumerate() {
                        let Cap::Cell(changed) = how else {
                            let v = g.obj_get(vals[0], 2 + i, t);
                            g.bind(n, v, t.clone(), false);
                            continue;
                        };
                        let at = g.obj_get(vals[0], 2 + i, &NT::Int);
                        let cell = g.b.declare_var(types::I64);
                        g.b.def_var(cell, at);
                        let v = g.obj_get(at, 0, t);
                        g.bind(n, v, t.clone(), true);
                        let var = g.lookup(n).unwrap().0;
                        g.cells.insert(var.as_u32(), (cell, *changed));
                    }
                    for (i, (n, t)) in pd.params.iter().enumerate() {
                        g.bind(n, vals[1 + i], t.clone(), false);
                    }
                    if has_value(&pd.ret) {
                        g.gen_as(body, &pd.ret).and_then(|v| match v {
                            Some(v) => {
                                g.share(body, v, &pd.ret);
                                g.b.ins().return_(&[v]);
                                Ok(())
                            }
                            None => g.unsupported(body.line, body.col, "a lambda that gives none here"),
                        })
                    } else {
                        g.gen_stmt(body).map(|_| {
                            g.b.ins().return_(&[]);
                        })
                    }
                }
            };
            g.b.seal_all_blocks();
            g.b.finalize();
            res.is_ok()
        };
        if ok {
            if let Err(e) = cx.module.define_function(pd.id, &mut ctx) {
                cx.errors.push(JabrError::new(format!("internal code generation error in a lambda: {:?}", e), 0, 0, "E0802"));
            }
        }
        cx.module.clear_context(&mut ctx);
    }
    cx.mid = mid;

    if !cx.errors.is_empty() {
        let file = cx.file.clone();
        return Err(with_file(cx.errors, &file));
    }
    Ok(Generated { module: cx.module, main: main_id, messages: cx.messages, descs: cx.descs, extra, shares: !globals.is_empty() })
}

impl Native {
    /// Run the compiled program (on a thread with a large stack, for deep recursion).
    pub fn run(mut self) {
        let _ = rt::MESSAGES.set(std::mem::take(&mut self.messages));
        let _ = rt::DESCS.set(std::mem::take(&mut self.descs));
        let code = self.module.get_finalized_function(self.main);
        let f: extern "C" fn() = unsafe { std::mem::transmute(code) };
        rt::run_program(f);
        drop(self.module);
    }
}
