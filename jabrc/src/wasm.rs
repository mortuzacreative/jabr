//! `jabr build FILE --wasm`: compile a program to WebAssembly (a .wasm binary, no dependencies).
//!
//! Covered: int, float, bool and str; lists, tuples, records and sum types; optionals (`T?`)
//! and results (`T ! E`, with `?`); functions and recursion; `if`, `match` (with nested, list
//! and guarded patterns), `with`, `let` / `var`, assignment (also `xs[i] = v`), `while`, `for`
//! over ranges, lists and strings, `return`; pipelines with inline lambdas; `requires` /
//! `ensures` and refinement types; string interpolation; most builtins (not maps, files or the
//! network). Overflow, division by zero, bad indexes and contract failures are errors with the
//! same messages as the other toolchains. Anything else is reported as not supported yet (E0801).
//!
//! The module imports host functions from `env` (printing, strings, showing and comparing
//! values, errors); jabrc/wasm/host.mjs provides them, for Node (run.mjs) and the browser
//! playground. Values live in the module's memory, which is never freed (a bump allocator):
//!   int i64 · float f64 · bool i32 · str i64 = (address << 32) | byte length
//!   list: address of [len, shared flag, items...]   record / tuple: address of [fields...]
//!   sum type: address of [tag, fields...]   T?: 0 for none, else address of [value]
//!   T ! E: address of [tag (0 = Ok, 1 = Err), value]
//! Every slot is 8 bytes (a bool takes a whole slot). The host reads values through a table of
//! type descriptors (JSON) that the module exports as `descs()`.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::*;
use crate::error::JabrError;
use crate::program::{Program, TiKind, TypeInfo, Val};

#[derive(Clone, PartialEq, Debug)]
enum Ty {
    Int,
    Float,
    Bool,
    Str,
    List(Box<Ty>),
    Tuple(Vec<Ty>),
    /// a record type or a sum type
    Named(Rc<TypeInfo>),
    Opt(Box<Ty>),
    Res(Box<Ty>, Box<Ty>),
    None,
    /// never finishes normally (`return`, `panic`); as a list item type: not known yet (`[]`)
    Never,
}

impl PartialEq for TypeInfo {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other) || (self.name == other.name && self.module == other.module)
    }
}

impl Ty {
    fn list(t: Ty) -> Ty {
        Ty::List(Box::new(t))
    }
    fn opt(t: Ty) -> Ty {
        Ty::Opt(Box::new(t))
    }
    fn item(&self) -> Ty {
        match self {
            Ty::List(t) => (**t).clone(),
            _ => Ty::Never,
        }
    }
    fn vt(&self) -> Option<u8> {
        match self {
            Ty::Float => Some(F64),
            Ty::Bool => Some(I32),
            Ty::None | Ty::Never => None,
            _ => Some(I64),
        }
    }
    fn has_value(&self) -> bool {
        self.vt().is_some()
    }
    fn is_num(&self) -> bool {
        matches!(self, Ty::Int | Ty::Float)
    }
    fn is_record(&self) -> bool {
        matches!(self, Ty::Named(ti) if matches!(ti.kind, TiKind::Record(_)))
    }
    fn show(&self) -> String {
        match self {
            Ty::Int => "int".into(),
            Ty::Float => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Str => "str".into(),
            Ty::List(t) => format!("[{}]", t.show()),
            Ty::Tuple(ts) => format!("({})", ts.iter().map(|t| t.show()).collect::<Vec<_>>().join(", ")),
            Ty::Named(ti) => ti.name.clone(),
            Ty::Opt(t) => format!("{}?", t.show()),
            Ty::Res(a, b) => format!("{} ! {}", a.show(), b.show()),
            Ty::None => "none".into(),
            Ty::Never => "nothing".into(),
        }
    }
}

/// The type of a value that may be either a or b (the branches of an `if`, list items).
fn join(a: &Ty, b: &Ty) -> Ty {
    match (a, b) {
        (Ty::Never, x) | (x, Ty::Never) => x.clone(),
        (x, y) if x == y => x.clone(),
        (Ty::Int, Ty::Float) | (Ty::Float, Ty::Int) => Ty::Float,
        (Ty::List(x), Ty::List(y)) => Ty::list(join(x, y)),
        (Ty::Tuple(x), Ty::Tuple(y)) if x.len() == y.len() => Ty::Tuple(x.iter().zip(y).map(|(a, b)| join(a, b)).collect()),
        (Ty::Opt(x), Ty::Opt(y)) => Ty::opt(join(x, y)),
        (Ty::Opt(x), Ty::None) | (Ty::None, Ty::Opt(x)) => Ty::Opt(x.clone()),
        (Ty::Opt(x), y) | (y, Ty::Opt(x)) => Ty::opt(join(x, y)),
        (Ty::None, y) | (y, Ty::None) if y.has_value() => Ty::opt(y.clone()),
        (Ty::Res(a, b), Ty::Res(c, d)) => Ty::Res(Box::new(join(a, c)), Box::new(join(b, d))),
        _ => Ty::None,
    }
}

/// A refinement rule (`type Pos = int where it > 0`) on a parameter, field or result.
#[derive(Clone)]
struct Refine {
    expr: Rc<Expr>,
    text: String,
    alias: String,
    base: String,
}

// ---------- the binary format ----------

fn uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn sleb(out: &mut Vec<u8>, mut v: i64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        let done = (v == 0 && byte & 0x40 == 0) || (v == -1 && byte & 0x40 != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            return;
        }
    }
}

fn name(out: &mut Vec<u8>, s: &str) {
    uleb(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn section(out: &mut Vec<u8>, id: u8, body: Vec<u8>) {
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend(body);
}

const I64: u8 = 0x7e;
const I32: u8 = 0x7f;
const F64: u8 = 0x7c;

// host functions, in import order: (name, params, result). `msg` arguments are error messages
// the host shows if the operation fails.
const IMPORTS: &[(&str, &[u8], Option<u8>)] = &[
    ("print_str", &[I64], None),
    ("print_int", &[I64], None),
    ("print_float", &[F64], None),
    ("print_bool", &[I32], None),
    ("print_sep", &[], None),
    ("print_end", &[], None),
    ("fail", &[I64], None),
    ("str_of_int", &[I64], Some(I64)),
    ("str_of_float", &[F64], Some(I64)),
    ("str_of_bool", &[I32], Some(I64)),
    ("str_concat", &[I64, I64], Some(I64)),
    ("str_eq", &[I64, I64], Some(I32)),
    ("str_len", &[I64], Some(I64)),
    ("val_int", &[I64], None),
    ("val_float", &[F64], None),
    ("val_bool", &[I32], None),
    ("val_str", &[I64], None),
    // (bits, descriptor): any value, for error messages
    ("val_any", &[I64, I32], None),
    // (bits, descriptor, nested) -> the value as text
    ("show", &[I64, I32, I32], Some(I64)),
    ("eq", &[I64, I64, I32], Some(I32)),
    ("cmp", &[I64, I64, I32], Some(I32)),
    // (list, item descriptor, descending) -> sorted copy
    ("sort", &[I64, I32, I32], Some(I64)),
    // (items, keys, key descriptor, descending) -> items sorted by key
    ("sort_by", &[I64, I64, I32, I32], Some(I64)),
    ("unique", &[I64, I32], Some(I64)),
    ("str_cmp", &[I64, I64], Some(I32)),
    ("str_at", &[I64, I64, I64], Some(I64)),
    ("str_get", &[I64, I64], Some(I64)),
    ("lower", &[I64], Some(I64)),
    ("upper", &[I64], Some(I64)),
    ("trim", &[I64], Some(I64)),
    ("split", &[I64, I64, I64], Some(I64)),
    ("split_ws", &[I64], Some(I64)),
    ("replace", &[I64, I64, I64], Some(I64)),
    ("starts_with", &[I64, I64], Some(I32)),
    ("ends_with", &[I64, I64], Some(I32)),
    ("str_contains", &[I64, I64], Some(I32)),
    ("chars", &[I64], Some(I64)),
    ("lines", &[I64], Some(I64)),
    ("is_digits", &[I64], Some(I32)),
    ("is_letters", &[I64], Some(I32)),
    ("str_reverse", &[I64], Some(I64)),
    ("join", &[I64, I64], Some(I64)),
    ("str_to_int", &[I64, I64], Some(I64)),
    ("str_to_float", &[I64, I64], Some(F64)),
    ("round_to", &[F64, I64], Some(F64)),
    ("pow_int", &[I64, I64, I64], Some(I64)),
    ("pow_float", &[F64, F64], Some(F64)),
    ("now", &[], Some(F64)),
];

fn import(n: &str) -> u32 {
    IMPORTS.iter().position(|(m, _, _)| *m == n).unwrap_or_else(|| panic!("no import {}", n)) as u32
}

/// The module's own helper functions, right after the imports.
const ALLOC: u32 = IMPORTS.len() as u32;
const DESCS: u32 = ALLOC + 1;
const FIRST_USER: u32 = ALLOC + 2;

/// Nested calls allowed before a stack overflow error (E0711), as in native code.
const MAX_DEPTH: i32 = 100_000;

// list layout
const LIST_LEN: u32 = 0;
const LIST_SHARED: u32 = 8;
const LIST_ITEMS: u32 = 16;

// ---------- compiling ----------

type R<T> = Result<T, ()>;

struct FnSig {
    index: u32,
    params: Vec<(String, Ty, Vec<Refine>)>,
    ret: Ty,
    ret_refines: Vec<Refine>,
    def: Rc<FnDef>,
}

struct Cx<'p> {
    p: &'p Program,
    mid: usize,
    fns: HashMap<String, Rc<FnSig>>,
    data: Vec<u8>,
    strings: HashMap<String, i64>,
    errors: Vec<JabrError>,
    /// refinement rules by type (shared, so each rule's expression has one address)
    rules: std::cell::RefCell<HashMap<String, Rc<Expr>>>,
    /// type descriptors (JSON), by index
    descs: Vec<String>,
    desc_index: HashMap<String, u32>,
}

impl<'p> Cx<'p> {
    /// A string in the data segment, as a string value.
    fn string(&mut self, s: &str) -> i64 {
        if s.is_empty() {
            return 0;
        }
        if let Some(v) = self.strings.get(s) {
            return *v;
        }
        let at = 16 + self.data.len() as i64; // keep address 0 for the empty string
        self.data.extend_from_slice(s.as_bytes());
        let v = (at << 32) | s.len() as i64;
        self.strings.insert(s.to_string(), v);
        v
    }

    fn file(&self) -> String {
        self.p.modules[self.mid].file.clone()
    }

    /// An error message (formatted as the other toolchains print it), as a string value.
    fn msg(&mut self, line: usize, col: usize, code: &str, text: &str, fix: Option<String>) -> i64 {
        self.msg_with(line, col, code, text, fix, &[], None)
    }

    /// An error message with a `values:` line for `names` (each "\u{1}" is filled in by the host
    /// when the error happens) and, optionally, a first "in fn" trace line.
    #[allow(clippy::too_many_arguments)]
    fn msg_with(&mut self, line: usize, col: usize, code: &str, text: &str, fix: Option<String>, names: &[String], first_fn: Option<&str>) -> i64 {
        let file = self.file();
        let mut e = JabrError::new(text, line, col, code).with_fix(fix);
        e.file = Some(file.clone());
        let src = self.p.sources.get(&file).map(|s| s.as_str());
        let mut s = e.format(src);
        if !names.is_empty() {
            let vl = format!("\n  values: {}", names.iter().map(|n| format!("{} = \u{1}", n)).collect::<Vec<_>>().join(", "));
            match s.find("\n  fix: ") {
                Some(at) => s.insert_str(at, &vl),
                None => s.push_str(&vl),
            }
        }
        if let Some(f) = first_fn {
            s.push_str(&format!("\n  in fn {}", f));
        }
        self.string(&s)
    }

    fn unsupported<X>(&mut self, line: usize, col: usize, what: &str) -> R<X> {
        let mut e = JabrError::new(format!("the WebAssembly backend doesn't support {} yet", what), line, col, "E0801")
            .with_fix(Some("run the program with `jabr run`, which supports the whole language".into()));
        e.file = Some(self.file());
        self.errors.push(e);
        Err(())
    }

    fn env_get(&self, name: &str) -> Option<Val> {
        self.p.modules[self.mid].env.get(name).or_else(|| self.p.globals.get(name)).cloned()
    }

    fn type_info(&self, name: &str, module: usize) -> Option<Rc<TypeInfo>> {
        self.p.modules[module].types.get(name).or_else(|| self.p.prelude_types.get(name)).cloned()
    }

    /// A type written in the source (in module `module`), with its refinement rules.
    fn resolve_in(&self, te: &TypeExpr, module: usize) -> Option<(Ty, Vec<Refine>)> {
        let t = match &te.k {
            T::Name(n) => match n.as_str() {
                "int" => Ty::Int,
                "float" => Ty::Float,
                "bool" => Ty::Bool,
                "str" => Ty::Str,
                "none" => Ty::None,
                _ => {
                    let ti = self.type_info(n, module)?;
                    return match &ti.kind {
                        TiKind::Alias(base, rule) => {
                            let (t, mut refines) = self.resolve_in(base, ti.module)?;
                            if let Some((expr, text)) = rule {
                                let base = match &base.k {
                                    T::Name(b) => b.clone(),
                                    _ => t.show(),
                                };
                                let key = format!("{}#{}", ti.name, ti.module);
                                let expr = self.rules.borrow_mut().entry(key).or_insert_with(|| Rc::new(expr.clone())).clone();
                                refines.push(Refine { expr, text: text.clone(), alias: ti.name.clone(), base });
                            }
                            Some((t, refines))
                        }
                        _ => Some((Ty::Named(ti), vec![])),
                    };
                }
            },
            T::List(x) => Ty::list(self.resolve_in(x, module)?.0),
            T::Opt(x) => Ty::opt(self.resolve_in(x, module)?.0),
            T::Res(a, b) => Ty::Res(Box::new(self.resolve_in(a, module)?.0), Box::new(self.resolve_in(b, module)?.0)),
            T::Tuple(ts) => Ty::Tuple(ts.iter().map(|t| self.resolve_in(t, module).map(|r| r.0)).collect::<Option<Vec<_>>>()?),
            T::Map(..) | T::Fn(..) => return None,
        };
        Some((t, vec![]))
    }

    fn resolve(&mut self, te: &TypeExpr) -> R<(Ty, Vec<Refine>)> {
        match self.resolve_in(te, self.mid) {
            Some(r) => Ok(r),
            None => self.unsupported(te.line, te.col, "this type"),
        }
    }

    /// Fields of a record, or of one variant of a sum type, with their types.
    fn fields(&self, ti: &TypeInfo, variant: &str) -> Option<Vec<(String, Ty, Vec<Refine>)>> {
        let fields = match &ti.kind {
            TiKind::Record(f) => f.clone(),
            TiKind::Sum(vs) => vs.iter().find(|(n, _)| n == variant)?.1.clone(),
            TiKind::Alias(..) => return None,
        };
        fields.iter().map(|(n, te)| self.resolve_in(te, ti.module).map(|(t, r)| (n.clone(), t, r))).collect()
    }

    fn variant_index(ti: &TypeInfo, variant: &str) -> Option<usize> {
        match &ti.kind {
            TiKind::Sum(vs) => vs.iter().position(|(n, _)| n == variant),
            _ => Some(0),
        }
    }

    /// The constructor a name means here: its type and variant name.
    fn ctor(&self, name: &str) -> Option<(Rc<TypeInfo>, String)> {
        match self.env_get(name)? {
            Val::Ctor(c) => Some((c.ti.clone(), c.name.clone())),
            Val::Variant(ti) => Some((ti, name.to_string())),
            _ => None,
        }
    }

    /// The descriptor of a type, for the host (see host.mjs).
    fn desc(&mut self, t: &Ty) -> u32 {
        let key = match t {
            Ty::Named(ti) => format!("{}#{}", ti.name, ti.module),
            _ => format!("{:?}", t),
        };
        if let Some(i) = self.desc_index.get(&key) {
            return *i;
        }
        let i = self.descs.len() as u32;
        self.descs.push(String::new());
        self.desc_index.insert(key, i);
        let q = |s: &str| crate::error::json_str(s);
        let text = match t {
            Ty::Int => "[\"int\"]".to_string(),
            Ty::Float => "[\"float\"]".to_string(),
            Ty::Bool => "[\"bool\"]".to_string(),
            Ty::Str => "[\"str\"]".to_string(),
            Ty::None | Ty::Never => "[\"none\"]".to_string(),
            Ty::List(x) => format!("[\"list\", {}]", self.desc(x)),
            Ty::Opt(x) => format!("[\"opt\", {}]", self.desc(x)),
            Ty::Res(a, b) => format!("[\"res\", {}, {}]", self.desc(a), self.desc(b)),
            Ty::Tuple(ts) => {
                let ds: Vec<String> = ts.iter().map(|t| self.desc(t).to_string()).collect();
                format!("[\"tuple\", [{}]]", ds.join(", "))
            }
            Ty::Named(ti) => {
                let variants: Vec<String> = match &ti.kind {
                    TiKind::Record(_) => vec![ti.name.clone()],
                    TiKind::Sum(vs) => vs.iter().map(|(n, _)| n.clone()).collect(),
                    TiKind::Alias(..) => vec![],
                };
                let mut vs = vec![];
                for v in variants {
                    let fields = self.fields(ti, &v).unwrap_or_default();
                    let fs: Vec<String> = fields.iter().map(|(n, ft, _)| format!("[{}, {}]", q(n), self.desc(ft))).collect();
                    vs.push(format!("[{}, [{}]]", q(&v), fs.join(", ")));
                }
                let kind = if t.is_record() { "rec" } else { "sum" };
                format!("[\"{}\", {}, [{}]]", kind, q(&ti.name), vs.join(", "))
            }
        };
        self.descs[i as usize] = text;
        i
    }
}

/// One function's code being built.
struct Fb<'a, 'p> {
    cx: &'a mut Cx<'p>,
    code: Vec<u8>,
    locals: Vec<u8>,
    nparams: u32,
    scopes: Vec<HashMap<String, (u32, Ty, bool)>>,
    /// open blocks/loops/ifs, for `br` depths
    depth: u32,
    /// for `return`: the depth of the function's own block, the result local and type
    ret: Option<(u32, Option<u32>, Ty)>,
    /// inside an inlined lambda (types of its expressions depend on where it's used)
    in_lambda: u32,
    memo: HashMap<usize, Ty>,
    /// the builtin calls being compiled: errors in a builtin passed as a function (`map int`)
    /// are reported where it's called
    sites: Vec<(usize, usize)>,
}

impl<'a, 'p> Fb<'a, 'p> {
    fn new(cx: &'a mut Cx<'p>, nparams: u32) -> Self {
        Fb { cx, code: vec![], locals: vec![], nparams, scopes: vec![HashMap::new()], depth: 0, ret: None, in_lambda: 0, memo: HashMap::new(), sites: vec![] }
    }

    // ----- instructions -----

    fn op(&mut self, b: u8) {
        self.code.push(b);
    }
    fn ops(&mut self, bs: &[u8]) {
        self.code.extend_from_slice(bs);
    }
    fn local(&mut self, t: &Ty) -> u32 {
        self.local_vt(t.vt().unwrap_or(I32))
    }
    fn local_vt(&mut self, vt: u8) -> u32 {
        self.locals.push(vt);
        self.nparams + self.locals.len() as u32 - 1
    }
    fn get(&mut self, l: u32) {
        self.op(0x20);
        uleb(&mut self.code, l as u64);
    }
    fn set(&mut self, l: u32) {
        self.op(0x21);
        uleb(&mut self.code, l as u64);
    }
    fn tee(&mut self, l: u32) {
        self.op(0x22);
        uleb(&mut self.code, l as u64);
    }
    fn i64c(&mut self, v: i64) {
        self.op(0x42);
        sleb(&mut self.code, v);
    }
    fn i32c(&mut self, v: i32) {
        self.op(0x41);
        sleb(&mut self.code, v as i64);
    }
    fn f64c(&mut self, v: f64) {
        self.op(0x44);
        self.code.extend_from_slice(&v.to_le_bytes());
    }
    fn call(&mut self, f: u32) {
        self.op(0x10);
        uleb(&mut self.code, f as u64);
    }
    fn host(&mut self, n: &str) {
        self.call(import(n));
    }
    fn begin(&mut self, kind: u8, t: &Ty) {
        self.begin_vt(kind, t.vt().unwrap_or(0x40));
    }
    fn begin_vt(&mut self, kind: u8, vt: u8) {
        self.op(kind);
        self.op(vt);
        self.depth += 1;
    }
    fn else_(&mut self) {
        self.op(0x05);
    }
    fn end(&mut self) {
        self.op(0x0b);
        self.depth -= 1;
    }
    fn br(&mut self, d: u32) {
        self.op(0x0c);
        uleb(&mut self.code, d as u64);
    }
    fn br_if(&mut self, d: u32) {
        self.op(0x0d);
        uleb(&mut self.code, d as u64);
    }
    fn drop_(&mut self) {
        self.op(0x1a);
    }
    /// i64 address on the stack -> i32 address
    fn addr(&mut self) {
        self.op(0xa7);
    }
    fn mem(&mut self, opcode: u8, offset: u32) {
        self.op(opcode);
        uleb(&mut self.code, 3);
        uleb(&mut self.code, offset as u64);
    }
    fn i64_load(&mut self, offset: u32) {
        self.mem(0x29, offset);
    }
    fn i64_store(&mut self, offset: u32) {
        self.mem(0x37, offset);
    }
    fn memcopy(&mut self) {
        self.ops(&[0xfc, 10, 0, 0]);
    }
    /// [i32 address] -> the value of type t in the slot at offset
    fn load_slot(&mut self, t: &Ty, offset: u32) {
        match t {
            Ty::Float => self.mem(0x2b, offset),
            Ty::Bool => {
                self.mem(0x29, offset);
                self.op(0xa7);
            }
            Ty::None | Ty::Never => {
                self.drop_();
                return;
            }
            _ => self.mem(0x29, offset),
        }
        if matches!(t, Ty::List(_)) {
            // a list now reachable from two places: changing it must copy it first
            let l = self.local(t);
            self.tee(l);
            self.mark_shared();
            self.get(l);
        }
    }
    /// [i32 address, value of type t] -> stores it in the slot at offset
    fn store_slot(&mut self, t: &Ty, offset: u32) {
        match t {
            Ty::Float => self.mem(0x39, offset),
            Ty::Bool => {
                self.op(0xad);
                self.mem(0x37, offset);
            }
            Ty::None | Ty::Never => {
                self.i64c(0);
                self.mem(0x37, offset);
            }
            _ => self.mem(0x37, offset),
        }
    }
    /// [list i64] -> sets its shared flag
    fn mark_shared(&mut self) {
        self.addr();
        self.i64c(1);
        self.i64_store(LIST_SHARED);
    }
    /// [value of type t] -> its 64 bits (i64), for the host
    fn to_bits(&mut self, t: &Ty) {
        match t {
            Ty::Float => self.op(0xbd),
            Ty::Bool => self.op(0xad),
            Ty::None | Ty::Never => self.i64c(0),
            _ => {}
        }
    }
    /// [i32 bytes] -> i64 address of fresh memory
    fn alloc_dyn(&mut self) {
        self.call(ALLOC);
        self.op(0xad);
    }
    fn alloc(&mut self, bytes: u32) {
        self.i32c(bytes as i32);
        self.alloc_dyn();
    }
    fn lookup(&self, n: &str) -> Option<(u32, Ty, bool)> {
        self.scopes.iter().rev().find_map(|s| s.get(n).cloned())
    }
    fn bind(&mut self, n: &str, l: u32, t: Ty, mutable: bool) {
        self.scopes.last_mut().unwrap().insert(n.to_string(), (l, t, mutable));
    }
    /// local += 1 (i64)
    fn incr(&mut self, l: u32) {
        self.get(l);
        self.i64c(1);
        self.op(0x7c);
        self.set(l);
    }

    /// If the i32 on the stack is true, stop with error message `msg`.
    fn fail_if(&mut self, msg: i64) {
        self.fail_if_values(msg, &[]);
    }

    /// The same, first handing the host the values (locals) its `values:` line shows.
    fn fail_if_values(&mut self, msg: i64, values: &[(u32, Ty)]) {
        self.begin(0x04, &Ty::None);
        self.fail_now(msg, values);
        self.end();
    }

    fn fail_now(&mut self, msg: i64, values: &[(u32, Ty)]) {
        for (l, t) in values {
            self.get(*l);
            match t {
                Ty::Int => self.host("val_int"),
                Ty::Float => self.host("val_float"),
                Ty::Bool => self.host("val_bool"),
                Ty::Str => self.host("val_str"),
                _ => {
                    self.to_bits(t);
                    let d = self.cx.desc(t);
                    self.i32c(d as i32);
                    self.host("val_any");
                }
            }
        }
        self.i64c(msg);
        self.host("fail");
        self.op(0x00); // unreachable
    }

    // ----- types -----

    /// The type an expression gives, by compiling it into a scratch buffer.
    fn type_of(&mut self, e: &Expr) -> R<Ty> {
        let key = e as *const Expr as usize;
        if self.in_lambda == 0 {
            if let Some(t) = self.memo.get(&key) {
                return Ok(t.clone());
            }
        }
        let saved_code = std::mem::take(&mut self.code);
        let saved_locals = self.locals.len();
        let saved_errors = self.cx.errors.len();
        let (saved_scopes, saved_depth) = (self.scopes.clone(), self.depth);
        let r = self.gen(e, None);
        self.code = saved_code;
        self.locals.truncate(saved_locals);
        if r.is_ok() {
            self.cx.errors.truncate(saved_errors);
        }
        self.scopes = saved_scopes;
        self.depth = saved_depth;
        if let Ok(t) = &r {
            if self.in_lambda == 0 {
                self.memo.insert(key, t.clone());
            }
        }
        r
    }

    /// The value on the stack has type `from`: make it a `to`.
    fn coerce(&mut self, from: &Ty, to: &Ty, e: &Expr) -> R<()> {
        if from == to || *from == Ty::Never {
            return Ok(());
        }
        match (from, to) {
            (Ty::Int, Ty::Float) => self.op(0xb9),
            (_, Ty::None) => {
                if from.has_value() {
                    self.drop_();
                }
            }
            (Ty::None, Ty::Opt(_)) => self.i64c(0),
            (Ty::Opt(a), Ty::Opt(b)) if same_repr(a, b) => {}
            (_, Ty::Opt(inner)) if !matches!(from, Ty::Opt(_)) => {
                self.coerce(from, inner, e)?;
                let v = self.local(inner);
                self.set(v);
                self.boxed(v, inner);
            }
            (Ty::List(a), Ty::List(b)) if same_repr(a, b) => {}
            (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_repr(x, y)) => {}
            (Ty::Res(a, b), Ty::Res(c, d)) if same_repr(a, c) && same_repr(b, d) => {}
            (_, Ty::Res(ok, err)) if !matches!(from, Ty::Res(..)) => {
                // returning an E value from a `T ! E` function makes an error; anything else is Ok
                let (tag, t) = if fits(from, ok) {
                    (0, ok)
                } else if fits(from, err) {
                    (1, err)
                } else {
                    return self.cx.unsupported(e.line, e.col, &format!("a {} here where a {} is expected", from.show(), to.show()));
                };
                let t = (**t).clone();
                self.coerce(from, &t, e)?;
                let v = self.local(&t);
                if t.has_value() {
                    self.set(v);
                }
                self.alloc(16);
                let p = self.local(&Ty::Int);
                self.tee(p);
                self.addr();
                self.i64c(tag);
                self.i64_store(0);
                self.get(p);
                self.addr();
                if t.has_value() {
                    self.get(v);
                }
                self.store_slot(&t, 8);
                self.get(p);
            }
            _ => return self.cx.unsupported(e.line, e.col, &format!("a {} here where a {} is expected", from.show(), to.show())),
        }
        Ok(())
    }

    /// A one-slot box holding local v: an optional's value.
    fn boxed(&mut self, v: u32, t: &Ty) {
        self.alloc(8);
        let p = self.local(&Ty::Int);
        self.tee(p);
        self.addr();
        self.get(v);
        self.store_slot(t, 0);
        self.get(p);
    }

    /// Compile e, leaving a value of type `want` on the stack.
    fn gen_as(&mut self, e: &Expr, want: &Ty) -> R<Ty> {
        let t = self.gen(e, Some(want))?;
        if t == Ty::None && *want != Ty::None && always_returns(e) {
            self.op(0x00); // control never gets here
            return Ok(want.clone());
        }
        self.coerce(&t, want, e)?;
        Ok(want.clone())
    }

    /// Compile e into a new local; returns it and the type.
    fn gen_local(&mut self, e: &Expr, want: Option<&Ty>) -> R<(u32, Ty)> {
        let t = match want {
            Some(w) => self.gen_as(e, w)?,
            None => self.gen(e, None)?,
        };
        if !t.has_value() {
            return self.cx.unsupported(e.line, e.col, "a value that is none here");
        }
        let l = self.local(&t);
        self.set(l);
        Ok((l, t))
    }

    // ----- expressions -----

    fn gen(&mut self, e: &Expr, want: Option<&Ty>) -> R<Ty> {
        match &e.k {
            E::Lit(Lit::Int(v)) => {
                if want == Some(&Ty::Float) {
                    self.f64c(*v as f64);
                    return Ok(Ty::Float);
                }
                self.i64c(*v as i64);
                Ok(Ty::Int)
            }
            E::Lit(Lit::Float(v)) => {
                self.f64c(*v);
                Ok(Ty::Float)
            }
            E::Lit(Lit::Bool(b)) => {
                self.i32c(*b as i32);
                Ok(Ty::Bool)
            }
            E::Lit(Lit::Str(s)) => {
                let v = self.cx.string(s);
                self.i64c(v);
                Ok(Ty::Str)
            }
            E::Lit(Lit::None) => Ok(Ty::None),
            E::Str(parts) => {
                self.i64c(0);
                for part in parts {
                    match part {
                        StrPart::Text(t) => {
                            let v = self.cx.string(t);
                            self.i64c(v);
                        }
                        StrPart::Code(x) => {
                            let t = self.gen(x, None)?;
                            self.to_str(&t, false)?;
                        }
                    }
                    self.host("str_concat");
                }
                Ok(Ty::Str)
            }
            E::Name(n) => {
                if let Some((l, t, _)) = self.lookup(n) {
                    self.get(l);
                    if matches!(t, Ty::List(_)) {
                        // another name can see this list now: changing it must copy it first
                        self.get(l);
                        self.mark_shared();
                    }
                    return Ok(t);
                }
                if let Some((ti, v)) = self.cx.ctor(n) {
                    if self.cx.fields(&ti, &v).is_some_and(|f| f.is_empty()) {
                        return self.construct(&ti, &v, &[], &[], e);
                    }
                }
                self.cx.unsupported(e.line, e.col, &format!("the name '{}' here", n))
            }
            E::List(items) => self.gen_list(items, want),
            E::Tuple(items) => {
                let wants: Vec<Option<Ty>> = match want {
                    Some(Ty::Tuple(ts)) if ts.len() == items.len() => ts.iter().cloned().map(Some).collect(),
                    _ => vec![None; items.len()],
                };
                let mut vals = vec![];
                for (x, w) in items.iter().zip(wants) {
                    vals.push(self.gen_local(x, w.as_ref())?);
                }
                self.new_obj(None, &vals);
                Ok(Ty::Tuple(vals.into_iter().map(|(_, t)| t).collect()))
            }
            E::Unary(op, x) if op == "not" => {
                self.gen_as(x, &Ty::Bool)?;
                self.op(0x45);
                Ok(Ty::Bool)
            }
            E::Unary(op, x) if op == "-" => {
                let w = if want == Some(&Ty::Float) { Some(&Ty::Float) } else { None };
                let t = self.gen(x, w)?;
                match t {
                    Ty::Float => {
                        self.op(0x9a);
                        Ok(Ty::Float)
                    }
                    Ty::Int => {
                        let v = self.local(&Ty::Int);
                        self.set(v);
                        self.get(v);
                        self.i64c(i64::MIN);
                        self.op(0x51);
                        let msg = self.overflow_msg(e);
                        self.fail_if(msg);
                        self.i64c(0);
                        self.get(v);
                        self.op(0x7d);
                        Ok(Ty::Int)
                    }
                    _ => self.cx.unsupported(e.line, e.col, "`-` on this value"),
                }
            }
            E::Binary(op, l, r) => self.binary(e, op, l, r),
            E::If(c, t, f) => {
                let result = match (f, want) {
                    (None, _) => Ty::None,
                    (_, Some(w)) => w.clone(),
                    (Some(f), None) => {
                        let (a, b) = (self.type_of(t)?, self.type_of(f)?);
                        join(&a, &b)
                    }
                };
                self.gen_as(c, &Ty::Bool)?;
                self.begin(0x04, &result);
                self.scopes.push(HashMap::new());
                self.gen_as(t, &result)?;
                self.scopes.pop();
                if let Some(f) = f {
                    self.else_();
                    self.scopes.push(HashMap::new());
                    self.gen_as(f, &result)?;
                    self.scopes.pop();
                }
                self.end();
                Ok(result)
            }
            E::Block(items) => {
                self.scopes.push(HashMap::new());
                let mut t = Ty::None;
                for (i, s) in items.iter().enumerate() {
                    let last = i + 1 == items.len();
                    if last && !s.is_statement() && want != Some(&Ty::None) {
                        t = self.gen(s, want)?;
                    } else {
                        let st = self.gen(s, Some(&Ty::None))?;
                        if st.has_value() {
                            self.drop_();
                        }
                        if st == Ty::Never {
                            t = Ty::Never;
                        }
                    }
                }
                self.scopes.pop();
                Ok(t)
            }
            E::Let(pat, mutable, ann, value) => {
                let (t, refines) = match ann {
                    Some(a) => {
                        let (t, r) = self.cx.resolve(a)?;
                        self.gen_as(value, &t)?;
                        (t, r)
                    }
                    None => {
                        let mut t = self.type_of(value)?;
                        if has_unknown(&t) {
                            // `var xs = []`: the type checker worked out what it will hold
                            if let Some(text) = self.cx.p.inferred.get(&(self.cx.mid, e.line, e.col)).cloned() {
                                if let Some((known, _)) = crate::parser::parse_type_text(&text).ok().and_then(|te| self.cx.resolve_in(&te, self.cx.mid)) {
                                    t = known;
                                }
                            }
                        }
                        if t.has_value() {
                            self.gen_as(value, &t)?;
                        } else {
                            self.gen(value, None)?;
                        }
                        (t, vec![])
                    }
                };
                if !t.has_value() {
                    if matches!(pat.k, P::Wild) {
                        return Ok(Ty::None);
                    }
                    return self.cx.unsupported(e.line, e.col, "a variable holding none");
                }
                let l = self.local(&t);
                self.set(l);
                if !refines.is_empty() {
                    let what = match &pat.k {
                        P::Bind(n) => format!("'{}'", n),
                        _ => "value".into(),
                    };
                    self.check_refines(&refines, l, &t, &what, value.line, value.col)?;
                }
                self.bind_pat(pat, l, &t, *mutable)?;
                Ok(Ty::None)
            }
            E::Assign(target, op, value) => self.assign(e, target, op, value),
            E::While(c, body) => {
                self.begin(0x02, &Ty::None);
                self.begin(0x03, &Ty::None);
                self.gen_as(c, &Ty::Bool)?;
                self.op(0x45);
                self.br_if(1);
                self.scopes.push(HashMap::new());
                self.gen_as(body, &Ty::None)?;
                self.scopes.pop();
                self.br(0);
                self.end();
                self.end();
                Ok(Ty::None)
            }
            E::For(pat, iter, body) => self.gen_for(pat, iter, body),
            E::Return(v) => {
                let Some((depth, result, t)) = self.ret.clone() else { return self.cx.unsupported(e.line, e.col, "`return` here") };
                match (v, result) {
                    (Some(x), Some(r)) => {
                        self.gen_as(x, &t)?;
                        self.set(r);
                    }
                    (Some(x), None) => {
                        let xt = self.gen(x, None)?;
                        if xt.has_value() {
                            self.drop_();
                        }
                    }
                    _ => {}
                }
                let up = self.depth - depth - 1;
                self.br(up);
                Ok(Ty::Never)
            }
            E::Call(f, args, kwargs) => {
                let (n, mut srcs): (String, Vec<&Expr>) = match &f.k {
                    E::Name(n) => (n.clone(), vec![]),
                    // `s.split(",")` is split(s, ",")
                    E::Attr(obj, AttrName::Field(n)) => (n.clone(), vec![obj.as_ref()]),
                    _ => return self.cx.unsupported(e.line, e.col, "this kind of call"),
                };
                srcs.extend(args.iter());
                self.call_named(&n, &srcs, kwargs, want, e)
            }
            E::Pipe(left, f, args) => {
                let E::Name(n) = &f.k else { return self.cx.unsupported(e.line, e.col, "this kind of pipe") };
                let mut srcs: Vec<&Expr> = vec![left.as_ref()];
                srcs.extend(args.iter());
                self.call_named(n, &srcs, &[], want, e)
            }
            E::Attr(obj, AttrName::Field(n)) => {
                let ot = self.type_of(obj)?;
                if let Ty::Named(ti) = &ot {
                    if ot.is_record() {
                        if let Some(fields) = self.cx.fields(ti, &ti.name) {
                            if let Some(i) = fields.iter().position(|(f, _, _)| f == n) {
                                let ft = fields[i].1.clone();
                                self.gen(obj, None)?;
                                self.addr();
                                self.load_slot(&ft, 8 * i as u32);
                                return Ok(ft);
                            }
                        }
                    }
                }
                // `x.f` is f(x)
                let n = n.clone();
                self.call_named(&n, &[obj.as_ref()], &[], want, e)
            }
            E::Attr(obj, AttrName::Index(i)) => {
                let ot = self.type_of(obj)?;
                let Ty::Tuple(ts) = &ot else { return self.cx.unsupported(e.line, e.col, "`.N` on this value") };
                let Some(t) = ts.get(*i as usize).cloned() else { return self.cx.unsupported(e.line, e.col, "this tuple index") };
                self.gen(obj, None)?;
                self.addr();
                self.load_slot(&t, 8 * *i as u32);
                Ok(t)
            }
            E::Index(obj, idx) => self.gen_index(e, obj, idx),
            E::With(obj, updates) => self.gen_with(e, obj, updates),
            E::Match(subject, arms) => self.gen_match(e, subject, arms, want),
            E::Try(x) => self.gen_try(e, x),
            _ => self.cx.unsupported(e.line, e.col, kind(e)),
        }
    }

    fn overflow_msg(&mut self, e: &Expr) -> i64 {
        self.cx.msg(e.line, e.col, "E0703", "integer overflow (result doesn't fit in 64 bits)", None)
    }

    /// Turn the value on the stack into a string (interpolation, str()); `nested` quotes strings.
    fn to_str(&mut self, t: &Ty, nested: bool) -> R<()> {
        match t {
            Ty::Str if !nested => {}
            Ty::Int => self.host("str_of_int"),
            Ty::Float => self.host("str_of_float"),
            Ty::Bool => self.host("str_of_bool"),
            _ => {
                self.to_bits(t);
                let d = self.cx.desc(t);
                self.i32c(d as i32);
                self.i32c(nested as i32);
                self.host("show");
            }
        }
        Ok(())
    }

    /// An object from locals: [tag?, values...]; leaves its address.
    fn new_obj(&mut self, tag: Option<i64>, vals: &[(u32, Ty)]) {
        let base = if tag.is_some() { 8 } else { 0 };
        self.alloc((base + 8 * vals.len()).max(8) as u32);
        let p = self.local(&Ty::Int);
        self.set(p);
        if let Some(tag) = tag {
            self.get(p);
            self.addr();
            self.i64c(tag);
            self.i64_store(0);
        }
        for (i, (l, t)) in vals.iter().enumerate() {
            self.get(p);
            self.addr();
            self.get(*l);
            self.store_slot(t, (base + 8 * i) as u32);
        }
        self.get(p);
    }

    fn gen_list(&mut self, items: &[Expr], want: Option<&Ty>) -> R<Ty> {
        let item = match want {
            Some(Ty::List(t)) if **t != Ty::Never => (**t).clone(),
            _ => {
                let mut t = Ty::Never;
                for x in items {
                    let xt = self.type_of(x)?;
                    t = join(&t, &xt);
                }
                t
            }
        };
        let mut vals = vec![];
        if item.has_value() {
            for x in items {
                vals.push(self.gen_local(x, Some(&item))?.0);
            }
        }
        self.new_list_const(items.len() as u32);
        let p = self.local(&Ty::Int);
        self.set(p);
        for (i, l) in vals.iter().enumerate() {
            self.get(p);
            self.addr();
            self.get(*l);
            self.store_slot(&item, LIST_ITEMS + 8 * i as u32);
        }
        self.get(p);
        Ok(Ty::list(item))
    }

    /// A new list of n items (the items left to fill in); leaves its address.
    fn new_list_const(&mut self, n: u32) {
        self.alloc(LIST_ITEMS + 8 * n);
        let p = self.local(&Ty::Int);
        self.tee(p);
        self.addr();
        self.i64c(n as i64);
        self.i64_store(LIST_LEN);
        self.get(p);
    }

    /// A new list with room for (and length) the i64 in local `n`; leaves its address.
    fn new_list(&mut self, n: u32) {
        self.get(n);
        self.addr();
        self.i32c(8);
        self.op(0x6c);
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.alloc_dyn();
        let p = self.local(&Ty::Int);
        self.tee(p);
        self.addr();
        self.get(n);
        self.i64_store(LIST_LEN);
        self.get(p);
    }

    /// A new list as long as `n`, in a new local.
    fn new_list_local(&mut self, n: u32) -> u32 {
        self.new_list(n);
        let out = self.local(&Ty::Int);
        self.set(out);
        out
    }

    fn list_len(&mut self, list: u32) {
        self.get(list);
        self.addr();
        self.i64_load(LIST_LEN);
    }

    fn len_local(&mut self, list: u32) -> u32 {
        let n = self.local(&Ty::Int);
        self.list_len(list);
        self.set(n);
        n
    }

    /// [] -> item i (local, i64) of list (local)
    fn list_get(&mut self, list: u32, i: u32, item: &Ty) {
        self.item_addr(list, i);
        self.load_slot(item, LIST_ITEMS);
    }

    /// [] -> the i32 address of item i's slot, minus LIST_ITEMS
    fn item_addr(&mut self, list: u32, i: u32) {
        self.get(list);
        self.addr();
        self.get(i);
        self.addr();
        self.i32c(8);
        self.op(0x6c);
        self.op(0x6a);
    }

    /// [value] -> stores it as item i of list
    fn list_set(&mut self, list: u32, i: u32, item: &Ty) {
        let v = self.local(item);
        if item.has_value() {
            self.set(v);
        }
        self.item_addr(list, i);
        if item.has_value() {
            self.get(v);
        }
        self.store_slot(item, LIST_ITEMS);
    }

    /// Set the length of a list (after filling fewer items than it has room for).
    fn set_len(&mut self, list: u32, n: u32) {
        self.get(list);
        self.addr();
        self.get(n);
        self.i64_store(LIST_LEN);
    }

    /// Loop over list's items: `body(self, item local, index local)`. Inside the body, `br 1`
    /// leaves the loop.
    fn each(&mut self, list: u32, item: &Ty, body: &mut dyn FnMut(&mut Self, u32, u32) -> R<()>) -> R<()> {
        let (i, n) = (self.local(&Ty::Int), self.len_local(list));
        self.i64c(0);
        self.set(i);
        self.begin(0x02, &Ty::None);
        self.begin(0x03, &Ty::None);
        self.get(i);
        self.get(n);
        self.op(0x59);
        self.br_if(1);
        let x = self.local(item);
        if item.has_value() {
            self.list_get(list, i, item);
            self.set(x);
        }
        body(self, x, i)?;
        self.incr(i);
        self.br(0);
        self.end();
        self.end();
        Ok(())
    }

    /// Copy items [from, to) of a list (locals, i64) into a new list.
    fn list_slice(&mut self, list: u32, from: u32, to: u32) -> u32 {
        let n = self.local(&Ty::Int);
        self.get(to);
        self.get(from);
        self.op(0x7d);
        self.set(n);
        let out = self.new_list_local(n);
        // memory.copy(out + 16, list + 16 + 8 * from, 8 * n)
        self.get(out);
        self.addr();
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.item_addr(list, from);
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.get(n);
        self.addr();
        self.i32c(8);
        self.op(0x6c);
        self.memcopy();
        out
    }

    /// A list index (local, i64) checked against the length, negative ones counting from the end.
    fn checked_index(&mut self, list: u32, idx: u32, at: &Expr, read: bool) -> u32 {
        let (n, i) = (self.len_local(list), self.local(&Ty::Int));
        self.norm_index(idx, n, i);
        // unsigned: a still-negative index is out of range too
        self.get(i);
        self.get(n);
        self.op(0x5a);
        let fix = read.then(|| "use get(xs, i), which returns none when the index is out of range".to_string());
        let msg = self.cx.msg(at.line, at.col, "E0708", "index \u{1} is out of range (length \u{1})", fix);
        self.fail_if_values(msg, &[(idx, Ty::Int), (n, Ty::Int)]);
        i
    }

    /// i = idx < 0 ? idx + n : idx
    fn norm_index(&mut self, idx: u32, n: u32, i: u32) {
        self.get(idx);
        self.get(n);
        self.op(0x7c);
        self.get(idx);
        self.get(idx);
        self.i64c(0);
        self.op(0x53);
        self.op(0x1b);
        self.set(i);
    }

    fn gen_index(&mut self, e: &Expr, obj: &Expr, idx: &Expr) -> R<Ty> {
        let ot = self.type_of(obj)?;
        match &ot {
            Ty::List(item) => {
                let item = (**item).clone();
                // reading an item doesn't let the list escape: no need to mark it shared
                let l = match &obj.k {
                    E::Name(n) if self.lookup(n).is_some() => self.lookup(n).unwrap().0,
                    _ => self.gen_local(obj, None)?.0,
                };
                let (ix, _) = self.gen_local(idx, Some(&Ty::Int))?;
                let i = self.checked_index(l, ix, e, true);
                if !item.has_value() {
                    return Ok(Ty::Never);
                }
                self.list_get(l, i, &item);
                Ok(item)
            }
            Ty::Str => {
                self.gen(obj, None)?;
                self.gen_as(idx, &Ty::Int)?;
                let msg = self.cx.msg(e.line, e.col, "E0708", "index \u{1} is out of range (length \u{1})", Some("use get(xs, i), which returns none when the index is out of range".into()));
                self.i64c(msg);
                self.host("str_at");
                Ok(Ty::Str)
            }
            Ty::Tuple(ts) => {
                // `pair[1]`: a constant index
                let k = match &idx.k {
                    E::Lit(Lit::Int(k)) => Some(*k as i64),
                    E::Unary(op, x) if op == "-" => match &x.k {
                        E::Lit(Lit::Int(k)) => Some(-(*k as i64)),
                        _ => None,
                    },
                    _ => None,
                };
                let n = ts.len() as i64;
                let Some(k) = k.map(|k| if k < 0 { k + n } else { k }).filter(|k| (0..n).contains(k)) else {
                    return self.cx.unsupported(idx.line, idx.col, "this tuple index");
                };
                let t = ts[k as usize].clone();
                self.gen(obj, None)?;
                self.addr();
                self.load_slot(&t, 8 * k as u32);
                Ok(t)
            }
            _ => self.cx.unsupported(e.line, e.col, "indexing this value"),
        }
    }

    fn assign(&mut self, e: &Expr, target: &Expr, op: &str, value: &Expr) -> R<Ty> {
        // `x += v` is `x = x + v` (kept for the whole compile: the type memo keys on addresses)
        let value: &Expr = if op == "=" {
            value
        } else {
            Box::leak(Box::new(Expr::new(E::Binary(op[..op.len() - 1].to_string(), Box::new(target.clone()), Box::new(value.clone())), e.line, e.col)))
        };
        match &target.k {
            E::Name(n) => {
                let Some((l, t, _)) = self.lookup(n) else { return self.cx.unsupported(target.line, target.col, "this name") };
                self.gen_as(value, &t)?;
                self.set(l);
                Ok(Ty::None)
            }
            E::Attr(obj, AttrName::Field(f)) => {
                let E::Name(n) = &obj.k else { return self.cx.unsupported(target.line, target.col, "assigning into nested fields") };
                let Some((l, t, _)) = self.lookup(n) else { return self.cx.unsupported(target.line, target.col, "this name") };
                let Ty::Named(ti) = &t else { return self.cx.unsupported(target.line, target.col, "assigning into this value") };
                let fields = match t.is_record() {
                    true => self.cx.fields(ti, &ti.name),
                    false => None,
                };
                let Some(fields) = fields else { return self.cx.unsupported(target.line, target.col, "assigning into this value") };
                let Some(i) = fields.iter().position(|(x, _, _)| x == f) else { return self.cx.unsupported(target.line, target.col, "this field") };
                let (ft, refines) = (fields[i].1.clone(), fields[i].2.clone());
                let (v, _) = self.gen_local(value, Some(&ft))?;
                self.check_refines(&refines, v, &ft, &format!("field '{}'", f), e.line, e.col)?;
                // records are values: change a copy
                let size = (8 * fields.len()).max(8) as i32;
                self.i32c(size);
                self.alloc_dyn();
                let p = self.local(&Ty::Int);
                self.tee(p);
                self.addr();
                self.get(l);
                self.addr();
                self.i32c(size);
                self.memcopy();
                self.get(p);
                self.addr();
                self.get(v);
                self.store_slot(&ft, 8 * i as u32);
                self.get(p);
                self.set(l);
                Ok(Ty::None)
            }
            E::Index(obj, idx) => {
                let E::Name(n) = &obj.k else { return self.cx.unsupported(target.line, target.col, "assigning into this") };
                let Some((l, t, _)) = self.lookup(n) else { return self.cx.unsupported(target.line, target.col, "this name") };
                let Ty::List(item) = &t else { return self.cx.unsupported(target.line, target.col, "assigning into this") };
                let item = (**item).clone();
                // the value first (as native code does), then the index
                self.gen_as(value, &item)?;
                let v = self.local(&item);
                self.set(v);
                let (ix, _) = self.gen_local(idx, Some(&Ty::Int))?;
                let i = self.checked_index(l, ix, target, false);
                // copy on write: another name (or object) can see this list
                self.get(l);
                self.addr();
                self.i64_load(LIST_SHARED);
                self.op(0x50);
                self.op(0x45);
                self.begin(0x04, &Ty::None);
                let zero = self.local(&Ty::Int);
                self.i64c(0);
                self.set(zero);
                let n = self.len_local(l);
                let copy = self.list_slice(l, zero, n);
                self.get(copy);
                self.set(l);
                self.end();
                self.get(v);
                self.list_set(l, i, &item);
                Ok(Ty::None)
            }
            _ => self.cx.unsupported(target.line, target.col, "assigning into this"),
        }
    }

    fn binary(&mut self, e: &Expr, op: &str, l: &Expr, r: &Expr) -> R<Ty> {
        if op == "and" || op == "or" {
            self.gen_as(l, &Ty::Bool)?;
            self.begin(0x04, &Ty::Bool);
            if op == "and" {
                self.gen_as(r, &Ty::Bool)?;
                self.else_();
                self.i32c(0);
            } else {
                self.i32c(1);
                self.else_();
                self.gen_as(r, &Ty::Bool)?;
            }
            self.end();
            return Ok(Ty::Bool);
        }
        if op == "in" || op == "not in" {
            // `x in xs` is contains(xs, x)
            let t = self.call_named("contains", &[r, l], &[], None, e)?;
            if op == "not in" {
                self.op(0x45);
            }
            return Ok(t);
        }
        let (lt, rt) = (self.type_of(l)?, self.type_of(r)?);
        if op == "==" || op == "!=" {
            // x == none
            for (a, at, b) in [(l, &lt, r), (r, &rt, l)] {
                if !matches!(b.k, E::Lit(Lit::None)) {
                    continue;
                }
                if matches!(at, Ty::Opt(_)) {
                    self.gen(a, None)?;
                    self.op(0x50);
                } else {
                    // a plain value is never none
                    let t = self.gen(a, None)?;
                    if t.has_value() {
                        self.drop_();
                    }
                    self.i32c(!t.has_value() as i32);
                }
                if op == "!=" {
                    self.op(0x45);
                }
                return Ok(Ty::Bool);
            }
        }
        if lt == Ty::Str && rt == Ty::Str {
            self.gen(l, None)?;
            self.gen(r, None)?;
            return match op {
                "+" => {
                    self.host("str_concat");
                    Ok(Ty::Str)
                }
                "==" | "!=" => {
                    self.host("str_eq");
                    if op == "!=" {
                        self.op(0x45);
                    }
                    Ok(Ty::Bool)
                }
                "<" | ">" | "<=" | ">=" => {
                    self.host("str_cmp");
                    self.i32c(0);
                    self.op(cmp_i32(op));
                    Ok(Ty::Bool)
                }
                _ => self.cx.unsupported(e.line, e.col, &format!("`{}` on strings", op)),
            };
        }
        if lt == Ty::Bool && rt == Ty::Bool && (op == "==" || op == "!=") {
            self.gen(l, None)?;
            self.gen(r, None)?;
            self.op(if op == "==" { 0x46 } else { 0x47 });
            return Ok(Ty::Bool);
        }
        if let (Ty::List(_), Ty::List(_), "+") = (&lt, &rt, op) {
            let t = join(&lt, &rt);
            let (a, _) = self.gen_local(l, Some(&t))?;
            let (b, _) = self.gen_local(r, Some(&t))?;
            self.concat(&[a, b]);
            return Ok(t);
        }
        if !(lt.is_num() && rt.is_num()) {
            let t = join(&lt, &rt);
            if t.has_value() && !t.is_num() && matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=") {
                // structured values: the host compares them
                self.gen_as(l, &t)?;
                self.to_bits(&t);
                self.gen_as(r, &t)?;
                self.to_bits(&t);
                let d = self.cx.desc(&t);
                self.i32c(d as i32);
                if op == "==" || op == "!=" {
                    self.host("eq");
                    if op == "!=" {
                        self.op(0x45);
                    }
                } else {
                    self.host("cmp");
                    self.i32c(0);
                    self.op(cmp_i32(op));
                }
                return Ok(Ty::Bool);
            }
            return self.cx.unsupported(e.line, e.col, &format!("`{}` on these values", op));
        }
        let float = lt == Ty::Float || rt == Ty::Float || op == "/";
        if float {
            self.gen_as(l, &Ty::Float)?;
            self.gen_as(r, &Ty::Float)?;
            return match op {
                "+" => self.f(0xa0, Ty::Float),
                "-" => self.f(0xa1, Ty::Float),
                "*" => self.f(0xa2, Ty::Float),
                "/" | "%" => {
                    let (a, b) = (self.local(&Ty::Float), self.local(&Ty::Float));
                    self.set(b);
                    self.set(a);
                    self.get(b);
                    self.f64c(0.0);
                    self.op(0x61);
                    let msg = self.cx.msg(e.line, e.col, "E0707", if op == "/" { "division by zero" } else { "modulo by zero" }, None);
                    self.fail_if(msg);
                    self.get(a);
                    if op == "/" {
                        self.get(b);
                        self.op(0xa3);
                    } else {
                        // Python's float %: a - b * floor(a / b)
                        self.get(b);
                        self.get(a);
                        self.get(b);
                        self.op(0xa3);
                        self.op(0x9c);
                        self.op(0xa2);
                        self.op(0xa1);
                    }
                    Ok(Ty::Float)
                }
                "==" => self.f(0x61, Ty::Bool),
                "!=" => self.f(0x62, Ty::Bool),
                "<" => self.f(0x63, Ty::Bool),
                ">" => self.f(0x64, Ty::Bool),
                "<=" => self.f(0x65, Ty::Bool),
                ">=" => self.f(0x66, Ty::Bool),
                _ => self.cx.unsupported(e.line, e.col, &format!("`{}`", op)),
            };
        }
        self.gen_as(l, &Ty::Int)?;
        self.gen_as(r, &Ty::Int)?;
        match op {
            "==" => self.f(0x51, Ty::Bool),
            "!=" => self.f(0x52, Ty::Bool),
            "<" => self.f(0x53, Ty::Bool),
            ">" => self.f(0x55, Ty::Bool),
            "<=" => self.f(0x57, Ty::Bool),
            ">=" => self.f(0x59, Ty::Bool),
            "+" | "-" | "*" => {
                let msg = self.overflow_msg(e);
                self.checked(op, msg);
                Ok(Ty::Int)
            }
            "%" => {
                let (a, b, res) = (self.local(&Ty::Int), self.local(&Ty::Int), self.local(&Ty::Int));
                self.set(b);
                self.set(a);
                self.get(b);
                self.op(0x50);
                let msg = self.cx.msg(e.line, e.col, "E0707", "modulo by zero", None);
                self.fail_if(msg);
                // Python's %: the result has the divisor's sign
                self.get(a);
                self.get(b);
                self.op(0x81);
                self.set(res);
                self.get(res);
                self.op(0x50);
                self.op(0x45);
                self.get(res);
                self.get(b);
                self.op(0x85);
                self.i64c(0);
                self.op(0x53);
                self.op(0x71);
                self.begin(0x04, &Ty::None);
                self.get(res);
                self.get(b);
                self.op(0x7c);
                self.set(res);
                self.end();
                self.get(res);
                Ok(Ty::Int)
            }
            _ => self.cx.unsupported(e.line, e.col, &format!("`{}`", op)),
        }
    }

    /// [a, b] (i64) -> a op b, failing with `msg` on overflow (op is +, - or *)
    fn checked(&mut self, op: &str, msg: i64) {
        let (a, b, res) = (self.local(&Ty::Int), self.local(&Ty::Int), self.local(&Ty::Int));
        self.set(b);
        self.set(a);
        self.get(a);
        self.get(b);
        self.op(match op {
            "+" => 0x7c,
            "-" => 0x7d,
            _ => 0x7e,
        });
        self.set(res);
        match op {
            "+" | "-" => {
                // + overflows when a and b have the sign the result lacks; - when a and b
                // differ in sign and the result's sign isn't a's
                self.get(a);
                self.get(res);
                self.op(0x85);
                if op == "+" {
                    self.get(b);
                    self.get(res);
                } else {
                    self.get(a);
                    self.get(b);
                }
                self.op(0x85);
                self.op(0x83);
                self.i64c(0);
                self.op(0x53);
                self.fail_if(msg);
            }
            _ => {
                // a == -1 and b == MIN, or a != 0 and res / a != b
                self.get(a);
                self.i64c(-1);
                self.op(0x51);
                self.get(b);
                self.i64c(i64::MIN);
                self.op(0x51);
                self.op(0x71);
                self.fail_if(msg);
                self.get(a);
                self.op(0x50);
                self.op(0x45);
                self.begin(0x04, &Ty::None);
                self.get(res);
                self.get(a);
                self.op(0x7f);
                self.get(b);
                self.op(0x52);
                self.fail_if(msg);
                self.end();
            }
        }
        self.get(res);
    }

    fn f(&mut self, opcode: u8, t: Ty) -> R<Ty> {
        self.op(opcode);
        Ok(t)
    }

    /// The lists (locals) one after another, as a new list; leaves its address.
    fn concat(&mut self, lists: &[u32]) {
        let n = self.local(&Ty::Int);
        self.i64c(0);
        for l in lists {
            self.list_len(*l);
            self.op(0x7c);
        }
        self.set(n);
        let out = self.new_list_local(n);
        let at = self.local_vt(I32);
        self.get(out);
        self.addr();
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.set(at);
        for l in lists {
            // memory.copy(at, l + 16, 8 * len(l)); at += 8 * len(l)
            let bytes = self.local_vt(I32);
            self.list_len(*l);
            self.addr();
            self.i32c(8);
            self.op(0x6c);
            self.set(bytes);
            self.get(at);
            self.get(*l);
            self.addr();
            self.i32c(LIST_ITEMS as i32);
            self.op(0x6a);
            self.get(bytes);
            self.memcopy();
            self.get(at);
            self.get(bytes);
            self.op(0x6a);
            self.set(at);
        }
        self.get(out);
    }

    fn gen_for(&mut self, pat: &Pat, iter: &Expr, body: &Expr) -> R<Ty> {
        if let E::Call(f, args, _) = &iter.k {
            if matches!(&f.k, E::Name(n) if n == "range" && self.lookup(n).is_none()) && (1..=3).contains(&args.len()) {
                let args: Vec<&Expr> = args.iter().collect();
                return self.for_range(pat, iter, &args, body);
            }
        }
        let it = self.type_of(iter)?;
        let list = match &it {
            Ty::List(_) => self.gen_local(iter, None)?.0,
            Ty::Str => {
                self.gen(iter, None)?;
                self.host("chars");
                let l = self.local(&Ty::Int);
                self.set(l);
                l
            }
            _ => return self.cx.unsupported(iter.line, iter.col, "looping over this"),
        };
        let item = if it == Ty::Str { Ty::Str } else { it.item() };
        self.each(list, &item, &mut |fb, x, _| {
            fb.scopes.push(HashMap::new());
            fb.bind_pat(pat, x, &item, false)?;
            fb.gen_as(body, &Ty::None)?;
            fb.scopes.pop();
            Ok(())
        })?;
        Ok(Ty::None)
    }

    fn for_range(&mut self, pat: &Pat, iter: &Expr, args: &[&Expr], body: &Expr) -> R<Ty> {
        let (i, end, step) = (self.local(&Ty::Int), self.local(&Ty::Int), self.local(&Ty::Int));
        self.range_args(args, i, end, step, iter)?;
        self.begin(0x02, &Ty::None);
        self.begin(0x03, &Ty::None);
        self.range_done(i, end, step);
        self.br_if(1);
        self.scopes.push(HashMap::new());
        let x = self.local(&Ty::Int);
        self.get(i);
        self.set(x);
        self.bind_pat(pat, x, &Ty::Int, false)?;
        self.gen_as(body, &Ty::None)?;
        self.scopes.pop();
        self.get(i);
        self.get(step);
        self.op(0x7c);
        self.set(i);
        self.br(0);
        self.end();
        self.end();
        Ok(Ty::None)
    }

    fn range_args(&mut self, args: &[&Expr], i: u32, end: u32, step: u32, at: &Expr) -> R<()> {
        if args.len() == 1 {
            self.i64c(0);
            self.set(i);
            self.gen_as(args[0], &Ty::Int)?;
            self.set(end);
            self.i64c(1);
            self.set(step);
        } else {
            self.gen_as(args[0], &Ty::Int)?;
            self.set(i);
            self.gen_as(args[1], &Ty::Int)?;
            self.set(end);
            if args.len() == 3 {
                self.gen_as(args[2], &Ty::Int)?;
            } else {
                self.i64c(1);
            }
            self.set(step);
        }
        if args.len() == 3 {
            self.get(step);
            self.op(0x50);
            let msg = self.cx.msg(at.line, at.col, "E0420", "range step can't be 0", None);
            self.fail_if(msg);
        }
        Ok(())
    }

    /// [] -> i32: whether a range loop is over: step > 0 ? i >= end : i <= end
    fn range_done(&mut self, i: u32, end: u32, step: u32) {
        self.get(i);
        self.get(end);
        self.op(0x53);
        self.get(i);
        self.get(end);
        self.op(0x55);
        self.get(step);
        self.i64c(0);
        self.op(0x55);
        self.op(0x1b);
        self.op(0x45);
    }

    /// Bind a pattern's names to a value (local) of type t: `let`, `for` and lambda parameters.
    fn bind_pat(&mut self, pat: &Pat, v: u32, t: &Ty, mutable: bool) -> R<()> {
        match (&pat.k, t) {
            (P::Wild, _) => Ok(()),
            (P::Bind(n), _) => {
                self.bind(n, v, t.clone(), mutable);
                Ok(())
            }
            (P::Tuple(ps), Ty::Tuple(ts)) if ps.len() == ts.len() => {
                for (i, (p, it)) in ps.iter().zip(ts.clone().iter()).enumerate() {
                    let x = self.local(it);
                    self.get(v);
                    self.addr();
                    self.load_slot(it, 8 * i as u32);
                    if it.has_value() {
                        self.set(x);
                    }
                    self.bind_pat(p, x, it, mutable)?;
                }
                Ok(())
            }
            _ => self.cx.unsupported(pat.line, pat.col, "this pattern"),
        }
    }

    fn check_refines(&mut self, refines: &[Refine], v: u32, t: &Ty, what: &str, line: usize, col: usize) -> R<()> {
        for r in refines {
            self.scopes.push(HashMap::new());
            self.bind("it", v, t.clone(), false);
            self.gen_as(&r.expr, &Ty::Bool)?;
            self.scopes.pop();
            self.op(0x45);
            let msg = self.cx.msg(
                line,
                col,
                "E0303",
                &format!("{}: \u{1} is not a valid {} (needs `{}`)", what, r.alias, r.text),
                Some(format!("{} is defined as `{} where {}`", r.alias, r.base, r.text)),
            );
            self.fail_if_values(msg, &[(v, t.clone())]);
        }
        Ok(())
    }

    /// Build a record or a variant from arguments (positional or named).
    fn construct(&mut self, ti: &Rc<TypeInfo>, variant: &str, args: &[&Expr], kwargs: &[(String, Expr)], e: &Expr) -> R<Ty> {
        let Some(fields) = self.cx.fields(ti, variant) else {
            return self.cx.unsupported(e.line, e.col, &format!("the type {} (its field types)", ti.name));
        };
        let mut srcs: Vec<Option<&Expr>> = vec![None; fields.len()];
        for (i, a) in args.iter().enumerate() {
            if i < srcs.len() {
                srcs[i] = Some(a);
            }
        }
        for (k, v) in kwargs {
            if let Some(i) = fields.iter().position(|(n, _, _)| n == k) {
                srcs[i] = Some(v);
            }
        }
        let mut vals = vec![];
        for ((fname, ft, refines), src) in fields.iter().zip(srcs) {
            let Some(src) = src else { return self.cx.unsupported(e.line, e.col, "this constructor call") };
            let (l, _) = self.gen_local(src, Some(ft))?;
            if !refines.is_empty() {
                let what = format!("field '{}' of {}", fname, ti.name);
                self.check_refines(refines, l, ft, &what, e.line, e.col)?;
            }
            vals.push((l, ft.clone()));
        }
        let t = Ty::Named(ti.clone());
        let tag = if t.is_record() { None } else { Cx::variant_index(ti, variant).map(|i| i as i64) };
        self.new_obj(tag, &vals);
        Ok(t)
    }

    fn gen_with(&mut self, e: &Expr, obj: &Expr, updates: &[(String, Expr)]) -> R<Ty> {
        let t = self.type_of(obj)?;
        let Ty::Named(ti) = &t else { return self.cx.unsupported(e.line, e.col, "`with` on this value") };
        if !t.is_record() {
            return self.cx.unsupported(e.line, e.col, "`with` on this value");
        }
        let Some(fields) = self.cx.fields(ti, &ti.name) else { return self.cx.unsupported(e.line, e.col, "this type") };
        let (o, _) = self.gen_local(obj, None)?;
        let mut vals = vec![];
        for (n, x) in updates {
            let Some(i) = fields.iter().position(|(f, _, _)| f == n) else { return self.cx.unsupported(x.line, x.col, "this field") };
            let (ft, refines) = (fields[i].1.clone(), fields[i].2.clone());
            let (l, _) = self.gen_local(x, Some(&ft))?;
            if !refines.is_empty() {
                let what = format!("field '{}' of {}", n, ti.name);
                self.check_refines(&refines, l, &ft, &what, x.line, x.col)?;
            }
            vals.push((i, l, ft));
        }
        // a copy of the object with the new fields
        let size = (8 * fields.len()).max(8) as i32;
        self.i32c(size);
        self.alloc_dyn();
        let p = self.local(&Ty::Int);
        self.tee(p);
        self.addr();
        self.get(o);
        self.addr();
        self.i32c(size);
        self.memcopy();
        for (i, l, ft) in vals {
            self.get(p);
            self.addr();
            self.get(l);
            self.store_slot(&ft, 8 * i as u32);
        }
        // lists in the copy are now shared with the original
        for (i, (_, ft, _)) in fields.iter().enumerate() {
            if matches!(ft, Ty::List(_)) {
                self.get(p);
                self.addr();
                self.load_slot(ft, 8 * i as u32);
                self.drop_();
            }
        }
        self.get(p);
        Ok(t)
    }

    fn gen_try(&mut self, e: &Expr, x: &Expr) -> R<Ty> {
        let Some((depth, result, ret)) = self.ret.clone() else { return self.cx.unsupported(e.line, e.col, "`?` outside a function") };
        let xt = self.type_of(x)?;
        let (v, _) = self.gen_local(x, None)?;
        match (&xt, &ret) {
            (Ty::Res(ok, _), Ty::Res(..)) => {
                let ok = (**ok).clone();
                // an error: return it as it is (the layout doesn't depend on the Ok type)
                self.get(v);
                self.addr();
                self.i64_load(0);
                self.op(0x50);
                self.op(0x45);
                self.begin(0x04, &Ty::None);
                if let Some(r) = result {
                    self.get(v);
                    self.set(r);
                }
                self.br(self.depth - depth - 1);
                self.end();
                if !ok.has_value() {
                    return Ok(Ty::None);
                }
                self.get(v);
                self.addr();
                self.load_slot(&ok, 8);
                Ok(ok)
            }
            (Ty::Opt(inner), Ty::Opt(_)) => {
                let inner = (**inner).clone();
                self.get(v);
                self.op(0x50);
                self.begin(0x04, &Ty::None);
                if let Some(r) = result {
                    self.i64c(0);
                    self.set(r);
                }
                self.br(self.depth - depth - 1);
                self.end();
                self.get(v);
                self.addr();
                self.load_slot(&inner, 0);
                Ok(inner)
            }
            _ => self.cx.unsupported(e.line, e.col, "`?` here"),
        }
    }

    // ----- match -----

    fn gen_match(&mut self, e: &Expr, subject: &Expr, arms: &[(Pat, Expr)], want: Option<&Ty>) -> R<Ty> {
        let st = self.type_of(subject)?;
        if !st.has_value() {
            return self.cx.unsupported(subject.line, subject.col, "matching on none");
        }
        let t = match want {
            Some(w) => w.clone(),
            None => {
                let mut t = Ty::Never;
                for (i, (pat, body)) in arms.iter().enumerate() {
                    self.scopes.push(HashMap::new());
                    let at = arm_type(&st, arms, i);
                    let pv = self.local(&at);
                    let saved = std::mem::take(&mut self.code);
                    let saved_depth = self.depth;
                    let r = self.test_pat(pat, pv, &at);
                    self.code = saved;
                    self.depth = saved_depth;
                    r?;
                    let bt = self.type_of(body)?;
                    self.scopes.pop();
                    t = join(&t, &bt);
                }
                t
            }
        };
        let (v, _) = self.gen_local(subject, Some(&st))?;
        self.begin(0x02, &t);
        let done = self.depth;
        for (i, (pat, body)) in arms.iter().enumerate() {
            self.begin(0x02, &Ty::None);
            self.scopes.push(HashMap::new());
            // after a `none ->` arm the value is known to be there: match the value itself
            let at = arm_type(&st, arms, i);
            let pv = if at != st {
                let pv = self.local(&at);
                self.get(v);
                self.addr();
                self.load_slot(&at, 0);
                self.set(pv);
                pv
            } else {
                v
            };
            self.test_pat(pat, pv, &at)?;
            self.op(0x45);
            self.br_if(0);
            if let P::Guard(_, cond) = &pat.k {
                self.gen_as(cond, &Ty::Bool)?;
                self.op(0x45);
                self.br_if(0);
            }
            self.gen_as(body, &t)?;
            self.br(self.depth - done);
            self.scopes.pop();
            self.end();
        }
        let msg = self.cx.msg(e.line, e.col, "E0705", "no match arm handles \u{1}", Some("add an arm for this case, or `_ -> ...` as the last arm".into()));
        self.fail_now(msg, &[(v, st.clone())]);
        self.end();
        Ok(t)
    }

    /// [] -> i32: whether local v (type t) matches pat; binds the pattern's names as it goes.
    fn test_pat(&mut self, pat: &Pat, v: u32, t: &Ty) -> R<()> {
        match &pat.k {
            P::Wild => self.i32c(1),
            P::Bind(n) => {
                self.bind(n, v, t.clone(), false);
                self.i32c(1);
            }
            P::Guard(inner, _) => self.test_pat(inner, v, t)?,
            P::Lit(l) => match (l, t) {
                (Lit::Int(x), Ty::Int) => {
                    self.get(v);
                    self.i64c(*x as i64);
                    self.op(0x51);
                }
                (Lit::Int(x), Ty::Float) => {
                    self.get(v);
                    self.f64c(*x as f64);
                    self.op(0x61);
                }
                (Lit::Float(x), Ty::Float) => {
                    self.get(v);
                    self.f64c(*x);
                    self.op(0x61);
                }
                (Lit::Bool(x), Ty::Bool) => {
                    self.get(v);
                    self.i32c(*x as i32);
                    self.op(0x46);
                }
                (Lit::Str(x), Ty::Str) => {
                    self.get(v);
                    let s = self.cx.string(x);
                    self.i64c(s);
                    self.host("str_eq");
                }
                (Lit::None, Ty::Opt(_)) => {
                    self.get(v);
                    self.op(0x50);
                }
                _ => return self.cx.unsupported(pat.line, pat.col, "this pattern"),
            },
            P::Tuple(items) => {
                let Ty::Tuple(ts) = t else { return self.cx.unsupported(pat.line, pat.col, "this pattern") };
                let parts: Vec<(u32, Ty)> = ts.iter().enumerate().map(|(i, it)| (i as u32, it.clone())).collect();
                self.test_fields(items, v, &parts)?;
            }
            P::List(items, rest) => {
                let Ty::List(item) = t else { return self.cx.unsupported(pat.line, pat.col, "this pattern") };
                let item = (**item).clone();
                let n = items.len() as i64;
                self.list_len(v);
                self.i64c(n);
                self.op(if rest.is_none() { 0x51 } else { 0x59 });
                self.begin_vt(0x04, I32);
                let mut parts = vec![];
                for (i, p) in items.iter().enumerate() {
                    let x = self.local(&item);
                    let idx = self.local(&Ty::Int);
                    self.i64c(i as i64);
                    self.set(idx);
                    if item.has_value() {
                        self.list_get(v, idx, &item);
                        self.set(x);
                    }
                    parts.push((p, x));
                }
                if let Some(r) = rest {
                    if r != "_" {
                        let from = self.local(&Ty::Int);
                        self.i64c(n);
                        self.set(from);
                        let to = self.len_local(v);
                        let tail = self.list_slice(v, from, to);
                        self.bind(r, tail, t.clone(), false);
                    }
                }
                let mut open = 0;
                for (i, (p, x)) in parts.iter().enumerate() {
                    self.test_pat(p, *x, &item)?;
                    if i + 1 < parts.len() {
                        self.begin_vt(0x04, I32);
                        open += 1;
                    }
                }
                if parts.is_empty() {
                    self.i32c(1);
                }
                for _ in 0..open {
                    self.else_();
                    self.i32c(0);
                    self.end();
                }
                self.else_();
                self.i32c(0);
                self.end();
            }
            P::Ctor(name, args) if (name == "Ok" || name == "Err") && matches!(t, Ty::Res(..)) => {
                let Ty::Res(ok, er) = t else { unreachable!() };
                let ft = if name == "Ok" { (**ok).clone() } else { (**er).clone() };
                self.get(v);
                self.addr();
                self.i64_load(0);
                self.i64c((name == "Err") as i64);
                self.op(0x51);
                self.begin_vt(0x04, I32);
                match args.first() {
                    Some(p) if ft.has_value() => {
                        let x = self.local(&ft);
                        self.get(v);
                        self.addr();
                        self.load_slot(&ft, 8);
                        self.set(x);
                        self.test_pat(p, x, &ft)?;
                    }
                    _ => self.i32c(1),
                }
                self.else_();
                self.i32c(0);
                self.end();
            }
            P::Ctor(name, args) => {
                let Some((ti, variant)) = self.cx.ctor(name) else { return self.cx.unsupported(pat.line, pat.col, &format!("the pattern {}", name)) };
                let Some(fields) = self.cx.fields(&ti, &variant) else { return self.cx.unsupported(pat.line, pat.col, "this pattern") };
                let rec = Ty::Named(ti.clone()).is_record();
                let base = if rec { 0 } else { 1 };
                let parts: Vec<(u32, Ty)> = fields.iter().enumerate().map(|(i, (_, ft, _))| (i as u32 + base, ft.clone())).collect();
                if rec {
                    self.test_fields(args, v, &parts)?;
                } else {
                    let idx = Cx::variant_index(&ti, &variant).unwrap_or(0) as i64;
                    self.get(v);
                    self.addr();
                    self.i64_load(0);
                    self.i64c(idx);
                    self.op(0x51);
                    self.begin_vt(0x04, I32);
                    self.test_fields(args, v, &parts)?;
                    self.else_();
                    self.i32c(0);
                    self.end();
                }
            }
        }
        Ok(())
    }

    /// [] -> i32: whether the object v's fields (slot, type) match the patterns.
    fn test_fields(&mut self, pats: &[Pat], v: u32, parts: &[(u32, Ty)]) -> R<()> {
        let mut locals = vec![];
        for (p, (slot, ft)) in pats.iter().zip(parts) {
            let x = self.local(ft);
            if ft.has_value() {
                self.get(v);
                self.addr();
                self.load_slot(ft, 8 * slot);
                self.set(x);
            }
            locals.push((p, x, ft.clone()));
        }
        let mut open = 0;
        for (i, (p, x, ft)) in locals.iter().enumerate() {
            self.test_pat(p, *x, ft)?;
            if i + 1 < locals.len() {
                self.begin_vt(0x04, I32);
                open += 1;
            }
        }
        if locals.is_empty() {
            self.i32c(1);
        }
        for _ in 0..open {
            self.else_();
            self.i32c(0);
            self.end();
        }
        Ok(())
    }

    // ----- calls -----

    /// Apply a lambda (or a named function) to values (locals): an inlined call.
    fn apply(&mut self, f: &Expr, args: &[(u32, Ty)], want: Option<&Ty>) -> R<Ty> {
        match &f.k {
            E::Lambda(params, body) => {
                self.scopes.push(HashMap::new());
                if params.len() == args.len() {
                    for (p, (l, t)) in params.iter().zip(args) {
                        self.bind(p, *l, t.clone(), false);
                    }
                } else if args.len() == 1 && matches!(&args[0].1, Ty::Tuple(ts) if ts.len() == params.len()) {
                    // a lambda with several parameters takes a tuple apart
                    let pat = Pat { k: P::Tuple(params.iter().map(|n| Pat { k: P::Bind(n.clone()), line: f.line, col: f.col }).collect()), line: f.line, col: f.col };
                    let (l, t) = args[0].clone();
                    self.bind_pat(&pat, l, &t, false)?;
                } else {
                    self.scopes.pop();
                    return self.cx.unsupported(f.line, f.col, "this lambda");
                }
                self.in_lambda += 1;
                let r = match want {
                    Some(w) => self.gen_as(body, w),
                    None => self.gen(body, None),
                };
                self.in_lambda -= 1;
                self.scopes.pop();
                r
            }
            E::Name(n) if self.lookup(n).is_none() && self.cx.fns.contains_key(n) => {
                let sig = self.cx.fns[n].clone();
                if sig.params.len() != args.len() {
                    return self.cx.unsupported(f.line, f.col, "this function here");
                }
                let r = self.call_sig(&sig, args.to_vec(), f)?;
                match want {
                    Some(w) => {
                        self.coerce(&r, w, f)?;
                        Ok(w.clone())
                    }
                    None => Ok(r),
                }
            }
            E::Name(n) if self.lookup(n).is_none() && self.cx.ctor(n).is_none() && args.len() == 1 => {
                // a builtin: call it on the value, bound to a name only it can see
                self.scopes.push(HashMap::new());
                self.bind("\u{0}arg", args[0].0, args[0].1.clone(), false);
                let (line, col) = self.sites.last().copied().unwrap_or((f.line, f.col));
                let arg: &Expr = Box::leak(Box::new(Expr::new(E::Name("\u{0}arg".into()), line, col)));
                let at = Expr::new(E::Name(n.clone()), line, col);
                self.in_lambda += 1;
                let r = self.builtin(n, &[arg], want, &at);
                self.in_lambda -= 1;
                self.scopes.pop();
                let t = r?;
                match want {
                    Some(w) => {
                        self.coerce(&t, w, f)?;
                        Ok(w.clone())
                    }
                    None => Ok(t),
                }
            }
            _ => self.cx.unsupported(f.line, f.col, "this function value"),
        }
    }

    /// The type a lambda gives for arguments of these types.
    fn apply_type(&mut self, f: &Expr, args: &[Ty]) -> R<Ty> {
        let saved_code = std::mem::take(&mut self.code);
        let saved_locals = self.locals.len();
        let saved_depth = self.depth;
        let saved_errors = self.cx.errors.len();
        let ls: Vec<(u32, Ty)> = args.iter().map(|t| (self.local(t), t.clone())).collect();
        let r = self.apply(f, &ls, None);
        self.code = saved_code;
        self.locals.truncate(saved_locals);
        self.depth = saved_depth;
        if r.is_ok() {
            self.cx.errors.truncate(saved_errors);
        }
        r
    }

    fn call_named(&mut self, n: &str, args: &[&Expr], kwargs: &[(String, Expr)], want: Option<&Ty>, e: &Expr) -> R<Ty> {
        if self.lookup(n).is_some() {
            return self.cx.unsupported(e.line, e.col, "calling a variable");
        }
        if let Some(sig) = self.cx.fns.get(n).cloned() {
            return self.call_user(&sig, args, kwargs, e);
        }
        if n != "Ok" && n != "Err" {
            if let Some((ti, variant)) = self.cx.ctor(n) {
                return self.construct(&ti, &variant, args, kwargs, e);
            }
        }
        if !kwargs.is_empty() {
            return self.cx.unsupported(e.line, e.col, "named arguments here");
        }
        self.builtin(n, args, want, e)
    }

    fn call_user(&mut self, sig: &Rc<FnSig>, args: &[&Expr], kwargs: &[(String, Expr)], e: &Expr) -> R<Ty> {
        let mut srcs: Vec<Option<&Expr>> = vec![None; sig.params.len()];
        for (i, a) in args.iter().enumerate() {
            if i >= srcs.len() {
                return self.cx.unsupported(e.line, e.col, "this call");
            }
            srcs[i] = Some(a);
        }
        for (k, v) in kwargs {
            match sig.params.iter().position(|(n, _, _)| n == k) {
                Some(i) => srcs[i] = Some(v),
                None => return self.cx.unsupported(v.line, v.col, "this argument"),
            }
        }
        let mut vals = vec![];
        for (src, (pname, t, refines)) in srcs.iter().zip(sig.params.iter()) {
            let Some(src) = src else { return self.cx.unsupported(e.line, e.col, "this call") };
            let (l, _) = self.gen_local(src, Some(t))?;
            if !refines.is_empty() {
                let what = format!("argument '{}' of {}", pname, sig.def.name);
                self.check_refines(refines, l, t, &what, e.line, e.col)?;
            }
            vals.push((l, t.clone()));
        }
        self.call_sig(sig, vals, e)
    }

    /// Call a user function with arguments in locals (already of the parameter types).
    fn call_sig(&mut self, sig: &Rc<FnSig>, vals: Vec<(u32, Ty)>, e: &Expr) -> R<Ty> {
        let def = sig.def.clone();
        // `requires`, checked at the call (as native code does)
        if !def.requires.is_empty() {
            self.scopes.push(sig.params.iter().zip(&vals).map(|((pn, _, _), (l, t))| (pn.clone(), (*l, t.clone(), false))).collect());
            let names: Vec<String> = sig.params.iter().map(|(pn, _, _)| pn.clone()).collect();
            for (expr, text) in &def.requires {
                self.gen_as(expr, &Ty::Bool)?;
                self.op(0x45);
                // the trace begins with the fn being called, as in the other toolchains
                let msg = self.cx.msg_with(
                    e.line,
                    e.col,
                    "E0301",
                    &format!("requires failed for fn {}: {}", def.name, text),
                    Some(format!("the caller must pass values where `{}` is true", text)),
                    &names,
                    Some(&def.name),
                );
                self.fail_if_values(msg, &vals);
            }
            self.scopes.pop();
        }
        for (l, _) in &vals {
            self.get(*l);
        }
        // count the depth (global 1): too many nested calls is an error here, at the call
        self.ops(&[0x23, 0x01]);
        self.i32c(1);
        self.op(0x6a);
        self.ops(&[0x24, 0x01, 0x23, 0x01]);
        self.i32c(MAX_DEPTH);
        self.op(0x4a);
        let msg = self.cx.msg(
            e.line,
            e.col,
            "E0711",
            &format!("stack overflow: more than {} nested calls (in fn {})", MAX_DEPTH, def.name),
            Some("check that the recursion reaches its base case".into()),
        );
        self.fail_if(msg);
        self.call(sig.index);
        self.ops(&[0x23, 0x01]);
        self.i32c(1);
        self.op(0x6b);
        self.ops(&[0x24, 0x01]);
        Ok(sig.ret.clone())
    }

    /// A list argument, compiled into a local; returns it and the item type.
    fn list_arg(&mut self, a: &Expr, name: &str) -> R<(u32, Ty)> {
        let t = self.type_of(a)?;
        let Ty::List(item) = &t else { return self.cx.unsupported(a.line, a.col, &format!("{} on this value", name)) };
        let item = (**item).clone();
        let (l, _) = self.gen_local(a, Some(&t))?;
        Ok((l, item))
    }

    fn builtin(&mut self, n: &str, args: &[&Expr], want: Option<&Ty>, e: &Expr) -> R<Ty> {
        self.sites.push((e.line, e.col));
        let r = self.builtin_call(n, args, want, e);
        self.sites.pop();
        r
    }

    fn builtin_call(&mut self, n: &str, args: &[&Expr], want: Option<&Ty>, e: &Expr) -> R<Ty> {
        if matches!(n, "count_by" | "group_by" | "to_map" | "keys" | "values" | "items" | "put" | "remove") {
            return self.cx.unsupported(e.line, e.col, &format!("maps (`{}`)", n));
        }
        let types: Vec<Ty> = match n {
            // lambdas can't be typed on their own: only the plain arguments
            "map" | "where" | "sort_by" | "sort_desc_by" | "count" | "any" | "all" | "find" | "reduce" => vec![],
            _ => args.iter().map(|a| self.type_of(a)).collect::<R<Vec<_>>>()?,
        };
        let t0 = types.first().cloned().unwrap_or(Ty::Never);
        match (n, args.len()) {
            ("print", _) => {
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.host("print_sep");
                    }
                    let t = self.gen(a, None)?;
                    match t {
                        Ty::Str => self.host("print_str"),
                        Ty::Int => self.host("print_int"),
                        Ty::Float => self.host("print_float"),
                        Ty::Bool => self.host("print_bool"),
                        _ => {
                            self.to_str(&t, false)?;
                            self.host("print_str");
                        }
                    }
                }
                self.host("print_end");
                Ok(Ty::None)
            }
            ("str", 1) => {
                let t = self.gen(args[0], None)?;
                self.to_str(&t, false)?;
                Ok(Ty::Str)
            }
            ("len" | "is_empty", 1) => {
                match t0 {
                    Ty::Str => {
                        self.gen(args[0], None)?;
                        self.host("str_len");
                    }
                    Ty::List(_) => {
                        let (l, _) = self.list_arg(args[0], n)?;
                        self.list_len(l);
                    }
                    _ => return self.cx.unsupported(e.line, e.col, &format!("{} of this value", n)),
                }
                if n == "is_empty" {
                    self.op(0x50);
                    return Ok(Ty::Bool);
                }
                Ok(Ty::Int)
            }
            ("float", 1) => match t0 {
                Ty::Str => {
                    self.gen(args[0], None)?;
                    let msg = self.cx.msg(e.line, e.col, "E0709", "can't convert \u{1} to float", None);
                    self.i64c(msg);
                    self.host("str_to_float");
                    Ok(Ty::Float)
                }
                _ => self.gen_as(args[0], &Ty::Float),
            },
            ("int", 1) => {
                match t0 {
                    Ty::Float => {
                        self.gen(args[0], None)?;
                        self.ops(&[0xfc, 6]);
                    }
                    Ty::Str => {
                        self.gen(args[0], None)?;
                        let msg = self.cx.msg(e.line, e.col, "E0709", "can't convert \u{1} to int", Some("check the text is a whole number first".into()));
                        self.i64c(msg);
                        self.host("str_to_int");
                    }
                    Ty::Bool => {
                        self.gen(args[0], None)?;
                        self.op(0xad);
                    }
                    _ => {
                        self.gen_as(args[0], &Ty::Int)?;
                    }
                }
                Ok(Ty::Int)
            }
            ("abs", 1) => match t0 {
                Ty::Float => {
                    self.gen(args[0], None)?;
                    self.op(0x99);
                    Ok(Ty::Float)
                }
                Ty::Int => {
                    self.gen(args[0], None)?;
                    let v = self.local(&Ty::Int);
                    self.set(v);
                    self.get(v);
                    self.i64c(0);
                    self.op(0x53);
                    self.begin(0x04, &Ty::Int);
                    self.get(v);
                    self.i64c(i64::MIN);
                    self.op(0x51);
                    let msg = self.overflow_msg(e);
                    self.fail_if(msg);
                    self.i64c(0);
                    self.get(v);
                    self.op(0x7d);
                    self.else_();
                    self.get(v);
                    self.end();
                    Ok(Ty::Int)
                }
                _ => self.cx.unsupported(e.line, e.col, "abs on this value"),
            },
            ("min" | "max", 2) => {
                let t = join(&types[0], &types[1]);
                if !t.is_num() {
                    return self.cx.unsupported(e.line, e.col, &format!("{} of these values", n));
                }
                let (x, _) = self.gen_local(args[0], Some(&t))?;
                let (y, _) = self.gen_local(args[1], Some(&t))?;
                self.get(x);
                self.get(y);
                self.get(x);
                self.get(y);
                let less = if t == Ty::Float { 0x65 } else { 0x57 };
                let more = if t == Ty::Float { 0x66 } else { 0x59 };
                self.op(if n == "min" { less } else { more });
                self.op(0x1b);
                Ok(t)
            }
            ("min" | "max", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                self.check_sortable(l, &item, n, e);
                self.list_len(l);
                self.op(0x50);
                let msg = self.cx.msg(e.line, e.col, "E0420", &format!("{} of an empty list", n), Some(format!("check `xs.is_empty` before calling {}", n)));
                self.fail_if(msg);
                let best = self.local(&item);
                let zero = self.local(&Ty::Int);
                self.i64c(0);
                self.set(zero);
                self.list_get(l, zero, &item);
                self.set(best);
                let want_less = n == "min";
                self.each(l, &item, &mut |fb, x, _| {
                    fb.get(x);
                    fb.get(best);
                    fb.compare_lt(&item, want_less);
                    fb.begin(0x04, &Ty::None);
                    fb.get(x);
                    fb.set(best);
                    fb.end();
                    Ok(())
                })?;
                self.get(best);
                Ok(item)
            }
            ("div", 2) => {
                let (a, b, q) = (self.local(&Ty::Int), self.local(&Ty::Int), self.local(&Ty::Int));
                self.gen_as(args[0], &Ty::Int)?;
                self.set(a);
                self.gen_as(args[1], &Ty::Int)?;
                self.set(b);
                self.get(b);
                self.op(0x50);
                let msg = self.cx.msg(e.line, e.col, "E0707", "division by zero", None);
                self.fail_if(msg);
                self.get(a);
                self.i64c(i64::MIN);
                self.op(0x51);
                self.get(b);
                self.i64c(-1);
                self.op(0x51);
                self.op(0x71);
                let msg = self.overflow_msg(e);
                self.fail_if(msg);
                // floor division: truncate, then step down when the signs differ and it wasn't exact
                self.get(a);
                self.get(b);
                self.op(0x7f);
                self.set(q);
                self.get(a);
                self.get(b);
                self.op(0x81);
                self.op(0x50);
                self.op(0x45);
                self.get(a);
                self.get(b);
                self.op(0x85);
                self.i64c(0);
                self.op(0x53);
                self.op(0x71);
                self.begin(0x04, &Ty::None);
                self.get(q);
                self.i64c(1);
                self.op(0x7d);
                self.set(q);
                self.end();
                self.get(q);
                Ok(Ty::Int)
            }
            ("now", 0) => {
                self.host("now");
                Ok(Ty::Float)
            }
            ("sqrt", 1) => {
                self.gen_as(args[0], &Ty::Float)?;
                let v = self.local(&Ty::Float);
                self.tee(v);
                self.f64c(0.0);
                self.op(0x63);
                let msg = self.cx.msg(e.line, e.col, "E0420", "sqrt of a negative number", None);
                self.fail_if(msg);
                self.get(v);
                self.op(0x9f);
                Ok(Ty::Float)
            }
            ("floor" | "ceil" | "round", 1) => {
                if t0 == Ty::Int {
                    return self.gen(args[0], None);
                }
                self.gen_as(args[0], &Ty::Float)?;
                self.op(match n {
                    "floor" => 0x9c,
                    "ceil" => 0x9b,
                    _ => 0x9e,
                });
                self.ops(&[0xfc, 6]); // i64.trunc_sat_f64_s, as native code
                Ok(Ty::Int)
            }
            ("round", 2) => {
                self.gen_as(args[0], &Ty::Float)?;
                self.gen_as(args[1], &Ty::Int)?;
                self.host("round_to");
                Ok(Ty::Float)
            }
            ("pow", 2) => {
                if join(&types[0], &types[1]) == Ty::Int {
                    self.gen_as(args[0], &Ty::Int)?;
                    self.gen_as(args[1], &Ty::Int)?;
                    let msg = self.overflow_msg(e);
                    self.i64c(msg);
                    self.host("pow_int");
                    Ok(Ty::Int)
                } else {
                    self.gen_as(args[0], &Ty::Float)?;
                    self.gen_as(args[1], &Ty::Float)?;
                    self.host("pow_float");
                    Ok(Ty::Float)
                }
            }
            ("range", 1..=3) => {
                let (i, end, step) = (self.local(&Ty::Int), self.local(&Ty::Int), self.local(&Ty::Int));
                self.range_args(args, i, end, step, e)?;
                // the length: (end - start + step -/+ 1) / step, at least 0
                let n = self.local(&Ty::Int);
                self.get(end);
                self.get(i);
                self.op(0x7d);
                self.get(step);
                self.op(0x7c);
                self.get(step);
                self.i64c(0);
                self.op(0x55);
                self.begin(0x04, &Ty::Int);
                self.i64c(1);
                self.else_();
                self.i64c(-1);
                self.end();
                self.op(0x7d);
                self.get(step);
                self.op(0x7f);
                self.set(n);
                self.get(n);
                self.i64c(0);
                self.get(n);
                self.i64c(0);
                self.op(0x55);
                self.op(0x1b);
                self.set(n);
                let out = self.new_list_local(n);
                let k = self.local(&Ty::Int);
                self.i64c(0);
                self.set(k);
                self.begin(0x02, &Ty::None);
                self.begin(0x03, &Ty::None);
                self.get(k);
                self.get(n);
                self.op(0x59);
                self.br_if(1);
                self.get(i);
                self.list_set(out, k, &Ty::Int);
                self.get(i);
                self.get(step);
                self.op(0x7c);
                self.set(i);
                self.incr(k);
                self.br(0);
                self.end();
                self.end();
                self.get(out);
                Ok(Ty::list(Ty::Int))
            }
            ("sum", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let t = if item == Ty::Never { Ty::Int } else { item.clone() };
                if !t.is_num() {
                    return self.cx.unsupported(e.line, e.col, "sum of these values");
                }
                let acc = self.local(&t);
                if t == Ty::Float {
                    self.f64c(0.0);
                } else {
                    self.i64c(0);
                }
                self.set(acc);
                let msg = self.overflow_msg(e);
                self.each(l, &item, &mut |fb, x, _| {
                    fb.get(acc);
                    fb.get(x);
                    if t == Ty::Float {
                        fb.op(0xa0);
                    } else {
                        fb.checked("+", msg);
                    }
                    fb.set(acc);
                    Ok(())
                })?;
                self.get(acc);
                Ok(t)
            }
            ("count", 1) => {
                let (l, _) = self.list_arg(args[0], n)?;
                self.list_len(l);
                Ok(Ty::Int)
            }
            ("count" | "any" | "all" | "find" | "where", 2) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let f = args[1];
                let acc = self.local(&Ty::Int);
                let found = self.local(&Ty::Int);
                let out = if n == "where" {
                    let len = self.len_local(l);
                    self.new_list_local(len)
                } else {
                    0
                };
                self.i64c(if n == "all" { 1 } else { 0 });
                self.set(acc);
                self.i64c(0);
                self.set(found);
                let name = n.to_string();
                self.each(l, &item, &mut |fb, x, _| {
                    fb.apply(f, &[(x, item.clone())], Some(&Ty::Bool))?;
                    match name.as_str() {
                        "count" => {
                            fb.op(0xad);
                            fb.get(acc);
                            fb.op(0x7c);
                            fb.set(acc);
                        }
                        "where" => {
                            fb.begin(0x04, &Ty::None);
                            fb.get(x);
                            fb.list_set(out, acc, &item);
                            fb.incr(acc);
                            fb.end();
                        }
                        "any" | "find" => {
                            fb.begin(0x04, &Ty::None);
                            fb.i64c(1);
                            fb.set(acc);
                            if name == "find" {
                                fb.boxed(x, &item);
                                fb.set(found);
                            }
                            fb.br(2); // out of the loop
                            fb.end();
                        }
                        _ => {
                            fb.op(0x45);
                            fb.begin(0x04, &Ty::None);
                            fb.i64c(0);
                            fb.set(acc);
                            fb.br(2);
                            fb.end();
                        }
                    }
                    Ok(())
                })?;
                match n {
                    "count" => {
                        self.get(acc);
                        Ok(Ty::Int)
                    }
                    "where" => {
                        self.set_len(out, acc);
                        self.get(out);
                        Ok(Ty::list(item))
                    }
                    "find" => {
                        self.get(found);
                        Ok(Ty::opt(item))
                    }
                    _ => {
                        self.get(acc);
                        self.op(0xa7);
                        Ok(Ty::Bool)
                    }
                }
            }
            ("map", 2) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let f = args[1];
                let out_item = match want {
                    Some(Ty::List(w)) if **w != Ty::Never => (**w).clone(),
                    _ => self.apply_type(f, &[item.clone()])?,
                };
                if !out_item.has_value() {
                    return self.cx.unsupported(f.line, f.col, "map with a function that gives none");
                }
                let len = self.len_local(l);
                let out = self.new_list_local(len);
                self.each(l, &item, &mut |fb, x, i| {
                    fb.apply(f, &[(x, item.clone())], Some(&out_item))?;
                    fb.list_set(out, i, &out_item);
                    Ok(())
                })?;
                self.get(out);
                Ok(Ty::list(out_item))
            }
            ("reduce", 3) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let init_t = self.type_of(args[1])?;
                let f = args[2];
                let t = match want {
                    Some(w) if w.has_value() => w.clone(),
                    _ => {
                        let step = self.apply_type(f, &[init_t.clone(), item.clone()])?;
                        join(&init_t, &step)
                    }
                };
                let (acc, _) = self.gen_local(args[1], Some(&t))?;
                self.each(l, &item, &mut |fb, x, _| {
                    fb.apply(f, &[(acc, t.clone()), (x, item.clone())], Some(&t))?;
                    fb.set(acc);
                    Ok(())
                })?;
                self.get(acc);
                Ok(t)
            }
            ("sort" | "sort_desc", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                self.check_sortable(l, &item, n, e);
                self.get(l);
                let d = self.cx.desc(&item);
                self.i32c(d as i32);
                self.i32c((n == "sort_desc") as i32);
                self.host("sort");
                Ok(Ty::list(item))
            }
            ("sort_by" | "sort_desc_by", 2) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let f = args[1];
                let kt = self.apply_type(f, &[item.clone()])?;
                if !kt.has_value() {
                    return self.cx.unsupported(f.line, f.col, "this sort key");
                }
                let len = self.len_local(l);
                let keys = self.new_list_local(len);
                self.each(l, &item, &mut |fb, x, i| {
                    fb.apply(f, &[(x, item.clone())], Some(&kt))?;
                    fb.list_set(keys, i, &kt);
                    Ok(())
                })?;
                self.check_sortable(keys, &kt, n, e);
                self.get(l);
                self.get(keys);
                let d = self.cx.desc(&kt);
                self.i32c(d as i32);
                self.i32c((n == "sort_desc_by") as i32);
                self.host("sort_by");
                Ok(Ty::list(item))
            }
            ("unique", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                self.get(l);
                let d = self.cx.desc(&item);
                self.i32c(d as i32);
                self.host("unique");
                Ok(Ty::list(item))
            }
            ("take" | "skip", 2) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let (k, _) = self.gen_local(args[1], Some(&Ty::Int))?;
                self.get(k);
                self.i64c(0);
                self.op(0x53);
                let msg = self.cx.msg(e.line, e.col, "E0420", &format!("{} needs a count of 0 or more", n), None);
                self.fail_if(msg);
                // k = min(k, len)
                let len = self.len_local(l);
                self.get(k);
                self.get(len);
                self.get(k);
                self.get(len);
                self.op(0x57);
                self.op(0x1b);
                self.set(k);
                let zero = self.local(&Ty::Int);
                self.i64c(0);
                self.set(zero);
                let out = if n == "take" { self.list_slice(l, zero, k) } else { self.list_slice(l, k, len) };
                self.get(out);
                Ok(Ty::list(item))
            }
            ("first" | "last" | "get", _) if matches!(&t0, Ty::List(x) if **x == Ty::Never) => {
                for a in args {
                    let t = self.gen(a, None)?;
                    if t.has_value() {
                        self.drop_();
                    }
                }
                self.i64c(0);
                Ok(Ty::opt(Ty::Never))
            }
            ("first" | "last", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                self.list_len(l);
                self.op(0x50);
                self.begin(0x04, &Ty::Int);
                self.i64c(0);
                self.else_();
                let i = self.local(&Ty::Int);
                if n == "first" {
                    self.i64c(0);
                } else {
                    self.list_len(l);
                    self.i64c(1);
                    self.op(0x7d);
                }
                self.set(i);
                let x = self.local(&item);
                self.list_get(l, i, &item);
                self.set(x);
                self.boxed(x, &item);
                self.end();
                Ok(Ty::opt(item))
            }
            ("get", 2) => match t0 {
                Ty::List(_) => {
                    let (l, item) = self.list_arg(args[0], n)?;
                    let (ix, _) = self.gen_local(args[1], Some(&Ty::Int))?;
                    let (len, i) = (self.len_local(l), self.local(&Ty::Int));
                    self.norm_index(ix, len, i);
                    self.get(i);
                    self.get(len);
                    self.op(0x54);
                    self.begin(0x04, &Ty::Int);
                    let x = self.local(&item);
                    self.list_get(l, i, &item);
                    self.set(x);
                    self.boxed(x, &item);
                    self.else_();
                    self.i64c(0);
                    self.end();
                    Ok(Ty::opt(item))
                }
                Ty::Str => {
                    self.gen(args[0], None)?;
                    self.gen_as(args[1], &Ty::Int)?;
                    self.host("str_get");
                    Ok(Ty::opt(Ty::Str))
                }
                _ => self.cx.unsupported(e.line, e.col, "get on this value"),
            },
            ("reverse", 1) => match t0 {
                Ty::Str => {
                    self.gen(args[0], None)?;
                    self.host("str_reverse");
                    Ok(Ty::Str)
                }
                Ty::List(_) => {
                    let (l, item) = self.list_arg(args[0], n)?;
                    let len = self.len_local(l);
                    let out = self.new_list_local(len);
                    let j = self.local(&Ty::Int);
                    self.each(l, &item, &mut |fb, x, i| {
                        fb.get(len);
                        fb.i64c(1);
                        fb.op(0x7d);
                        fb.get(i);
                        fb.op(0x7d);
                        fb.set(j);
                        fb.get(x);
                        fb.list_set(out, j, &item);
                        Ok(())
                    })?;
                    self.get(out);
                    Ok(Ty::list(item))
                }
                _ => self.cx.unsupported(e.line, e.col, "reverse of this value"),
            },
            ("enumerate", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let pair = Ty::Tuple(vec![Ty::Int, item.clone()]);
                let len = self.len_local(l);
                let out = self.new_list_local(len);
                self.each(l, &item, &mut |fb, x, i| {
                    fb.new_obj(None, &[(i, Ty::Int), (x, item.clone())]);
                    fb.list_set(out, i, &pair);
                    Ok(())
                })?;
                self.get(out);
                Ok(Ty::list(pair))
            }
            ("zip", 2) => {
                let (a, at) = self.list_arg(args[0], n)?;
                let (b, bt) = self.list_arg(args[1], n)?;
                let pair = Ty::Tuple(vec![at.clone(), bt.clone()]);
                let len = self.local(&Ty::Int);
                self.list_len(a);
                self.list_len(b);
                self.list_len(a);
                self.list_len(b);
                self.op(0x53);
                self.op(0x1b);
                self.set(len);
                let out = self.new_list_local(len);
                let y = self.local(&bt);
                self.each(a, &at, &mut |fb, x, i| {
                    fb.get(i);
                    fb.get(len);
                    fb.op(0x59);
                    fb.br_if(1); // out of the loop
                    fb.list_get(b, i, &bt);
                    fb.set(y);
                    fb.new_obj(None, &[(x, at.clone()), (y, bt.clone())]);
                    fb.list_set(out, i, &pair);
                    Ok(())
                })?;
                self.get(out);
                Ok(Ty::list(pair))
            }
            ("flat", 1) => {
                let (l, inner) = self.list_arg(args[0], n)?;
                let Ty::List(item) = &inner else { return self.cx.unsupported(e.line, e.col, "flat of this value") };
                let item = (**item).clone();
                let total = self.local(&Ty::Int);
                self.i64c(0);
                self.set(total);
                self.each(l, &inner, &mut |fb, x, _| {
                    fb.get(total);
                    fb.list_len(x);
                    fb.op(0x7c);
                    fb.set(total);
                    Ok(())
                })?;
                let out = self.new_list_local(total);
                let k = self.local(&Ty::Int);
                self.i64c(0);
                self.set(k);
                self.each(l, &inner, &mut |fb, xs, _| {
                    fb.each(xs, &item, &mut |fb2, x, _| {
                        fb2.get(x);
                        fb2.list_set(out, k, &item);
                        fb2.incr(k);
                        Ok(())
                    })
                })?;
                self.get(out);
                Ok(Ty::list(item))
            }
            ("somes", 1) => {
                let (l, ot) = self.list_arg(args[0], n)?;
                let Ty::Opt(item) = &ot else { return self.cx.unsupported(e.line, e.col, "somes of this value") };
                let item = (**item).clone();
                let len = self.len_local(l);
                let out = self.new_list_local(len);
                let k = self.local(&Ty::Int);
                self.i64c(0);
                self.set(k);
                self.each(l, &ot, &mut |fb, x, _| {
                    fb.get(x);
                    fb.op(0x50);
                    fb.op(0x45);
                    fb.begin(0x04, &Ty::None);
                    fb.get(x);
                    fb.addr();
                    fb.load_slot(&item, 0);
                    fb.list_set(out, k, &item);
                    fb.incr(k);
                    fb.end();
                    Ok(())
                })?;
                self.set_len(out, k);
                self.get(out);
                Ok(Ty::list(item))
            }
            ("contains", 2) => match t0 {
                Ty::Str => {
                    self.gen(args[0], None)?;
                    self.gen_as(args[1], &Ty::Str)?;
                    self.host("str_contains");
                    Ok(Ty::Bool)
                }
                Ty::List(_) => {
                    let (l, item) = self.list_arg(args[0], n)?;
                    let (y, _) = self.gen_local(args[1], Some(&item))?;
                    let acc = self.local_vt(I32);
                    self.i32c(0);
                    self.set(acc);
                    self.each(l, &item, &mut |fb, x, _| {
                        fb.get(x);
                        fb.get(y);
                        fb.equal(&item);
                        fb.begin(0x04, &Ty::None);
                        fb.i32c(1);
                        fb.set(acc);
                        fb.br(2);
                        fb.end();
                        Ok(())
                    })?;
                    self.get(acc);
                    Ok(Ty::Bool)
                }
                _ => self.cx.unsupported(e.line, e.col, "contains on this value"),
            },
            ("join", 1 | 2) => {
                let (l, item) = self.list_arg(args[0], n)?;
                if item != Ty::Str && item != Ty::Never {
                    return self.cx.unsupported(e.line, e.col, "join of these values");
                }
                self.get(l);
                if args.len() == 2 {
                    self.gen_as(args[1], &Ty::Str)?;
                } else {
                    self.i64c(0);
                }
                self.host("join");
                Ok(Ty::Str)
            }
            ("lower" | "upper" | "trim" | "chars" | "lines" | "is_digits" | "is_letters", 1) if t0 == Ty::Str => {
                self.gen(args[0], None)?;
                self.host(n);
                Ok(match n {
                    "chars" | "lines" => Ty::list(Ty::Str),
                    "is_digits" | "is_letters" => Ty::Bool,
                    _ => Ty::Str,
                })
            }
            ("split", 1) => {
                self.gen_as(args[0], &Ty::Str)?;
                self.host("split_ws");
                Ok(Ty::list(Ty::Str))
            }
            ("split", 2) => {
                self.gen_as(args[0], &Ty::Str)?;
                self.gen_as(args[1], &Ty::Str)?;
                let msg = self.cx.msg(e.line, e.col, "E0420", "split separator can't be empty", Some("use `s.chars` to get single characters".into()));
                self.i64c(msg);
                self.host("split");
                Ok(Ty::list(Ty::Str))
            }
            ("replace", 3) => {
                for a in args {
                    self.gen_as(a, &Ty::Str)?;
                }
                self.host("replace");
                Ok(Ty::Str)
            }
            ("starts_with" | "ends_with", 2) => {
                self.gen_as(args[0], &Ty::Str)?;
                self.gen_as(args[1], &Ty::Str)?;
                self.host(n);
                Ok(Ty::Bool)
            }
            ("unwrap_or", 2) => {
                let (v, xt) = self.gen_local(args[0], None)?;
                let (inner, is_opt): (Ty, bool) = match &xt {
                    Ty::Opt(inner) => ((**inner).clone(), true),
                    Ty::Res(ok, _) => ((**ok).clone(), false),
                    _ => return self.cx.unsupported(e.line, e.col, "unwrap_or on this value"),
                };
                let t = join(&inner, &types[1]);
                if !t.has_value() {
                    return self.cx.unsupported(e.line, e.col, "unwrap_or with none");
                }
                // missing: none, or an error
                self.get(v);
                if is_opt {
                    self.op(0x50);
                } else {
                    self.addr();
                    self.i64_load(0);
                    self.op(0x50);
                    self.op(0x45);
                }
                self.begin(0x04, &t);
                self.gen_as(args[1], &t)?;
                self.else_();
                self.get(v);
                self.addr();
                self.load_slot(&inner, if is_opt { 0 } else { 8 });
                self.coerce(&inner, &t, e)?;
                self.end();
                Ok(t)
            }
            ("unwrap", 1) => {
                let (v, xt) = self.gen_local(args[0], None)?;
                match &xt {
                    Ty::Opt(inner) => {
                        let inner = (**inner).clone();
                        self.get(v);
                        self.op(0x50);
                        let msg = self.cx.msg(e.line, e.col, "E0710", "unwrap on none", Some("handle none with `match`, or use unwrap_or".into()));
                        self.fail_if(msg);
                        self.get(v);
                        self.addr();
                        self.load_slot(&inner, 0);
                        Ok(inner)
                    }
                    Ty::Res(ok, _) => {
                        let ok = (**ok).clone();
                        self.get(v);
                        self.addr();
                        self.i64_load(0);
                        self.op(0x50);
                        self.op(0x45);
                        let msg = self.cx.msg(e.line, e.col, "E0710", "unwrap on \u{1}", Some("handle the error with `match`, or use unwrap_or".into()));
                        self.fail_if_values(msg, &[(v, xt.clone())]);
                        self.get(v);
                        self.addr();
                        self.load_slot(&ok, 8);
                        Ok(ok)
                    }
                    t => {
                        self.get(v);
                        Ok(t.clone())
                    }
                }
            }
            ("Ok" | "Err", 1) => {
                let (ok, err) = match want {
                    Some(Ty::Res(a, b)) => ((**a).clone(), (**b).clone()),
                    _ if n == "Ok" => (t0.clone(), Ty::Never),
                    _ => (Ty::Never, t0.clone()),
                };
                let t = if n == "Ok" { ok.clone() } else { err.clone() };
                let v = if t.has_value() {
                    self.gen_local(args[0], Some(&t))?.0
                } else {
                    let at = self.gen(args[0], None)?;
                    if at.has_value() {
                        self.drop_();
                    }
                    self.local(&Ty::Int)
                };
                self.alloc(16);
                let p = self.local(&Ty::Int);
                self.tee(p);
                self.addr();
                self.i64c((n == "Err") as i64);
                self.i64_store(0);
                self.get(p);
                self.addr();
                if t.has_value() {
                    self.get(v);
                }
                self.store_slot(&t, 8);
                self.get(p);
                Ok(Ty::Res(Box::new(ok), Box::new(err)))
            }
            ("assert", 1 | 2) => {
                let text = match args.get(1) {
                    None => "assertion failed".to_string(),
                    Some(Expr { k: E::Lit(Lit::Str(s)), .. }) => s.clone(),
                    Some(_) => return self.cx.unsupported(e.line, e.col, "a non-literal assert message"),
                };
                self.gen_as(args[0], &Ty::Bool)?;
                self.op(0x45);
                let msg = self.cx.msg(e.line, e.col, "E0706", &text, None);
                self.fail_if(msg);
                Ok(Ty::None)
            }
            ("panic", 1) => {
                let Some(Expr { k: E::Lit(Lit::Str(text)), .. }) = args.first().copied() else {
                    return self.cx.unsupported(e.line, e.col, "a non-literal panic message");
                };
                let msg = self.cx.msg(e.line, e.col, "E0710", text, None);
                self.fail_now(msg, &[]);
                Ok(Ty::Never)
            }
            _ => self.cx.unsupported(e.line, e.col, &format!("calling '{}'", n)),
        }
    }

    /// sort, min and max order only numbers, strings and tuples, as the interpreter does:
    /// a non-empty list of anything else is an error (E0402).
    fn check_sortable(&mut self, list: u32, item: &Ty, fname: &str, e: &Expr) {
        let kind = match item {
            Ty::Bool => "bool",
            Ty::List(_) => "list",
            _ => return,
        };
        let text = format!("{} can only sort numbers, strings or tuples (all of one kind); got {}", fname, kind);
        let msg = self.cx.msg(e.line, e.col, "E0402", &text, None);
        self.list_len(list);
        self.op(0x50);
        self.op(0x45);
        self.fail_if(msg);
    }

    /// [a, b] (type t) -> i32: a < b (or a > b when !less)
    fn compare_lt(&mut self, t: &Ty, less: bool) {
        match t {
            Ty::Int => self.op(if less { 0x53 } else { 0x55 }),
            Ty::Float => self.op(if less { 0x63 } else { 0x64 }),
            Ty::Str => {
                self.host("str_cmp");
                self.i32c(0);
                self.op(if less { 0x48 } else { 0x4a });
            }
            _ => {
                let (b, a) = (self.local(t), self.local(t));
                self.set(b);
                self.set(a);
                self.get(a);
                self.to_bits(t);
                self.get(b);
                self.to_bits(t);
                let d = self.cx.desc(t);
                self.i32c(d as i32);
                self.host("cmp");
                self.i32c(0);
                self.op(if less { 0x48 } else { 0x4a });
            }
        }
    }

    /// [a, b] (type t) -> i32: a == b
    fn equal(&mut self, t: &Ty) {
        match t {
            Ty::Int => self.op(0x51),
            Ty::Float => self.op(0x61),
            Ty::Bool => self.op(0x46),
            Ty::Str => self.host("str_eq"),
            _ => {
                let (b, a) = (self.local(t), self.local(t));
                self.set(b);
                self.set(a);
                self.get(a);
                self.to_bits(t);
                self.get(b);
                self.to_bits(t);
                let d = self.cx.desc(t);
                self.i32c(d as i32);
                self.host("eq");
            }
        }
    }
}

/// The i32 comparison of a cmp result with 0, for an operator.
fn cmp_i32(op: &str) -> u8 {
    match op {
        "<" => 0x48,
        ">" => 0x4a,
        "<=" => 0x4c,
        _ => 0x4e,
    }
}

/// Whether a value of type a can stand for a b with no conversion (a may know less: `[]`).
fn same_repr(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Never, _) => true,
        (Ty::List(x), Ty::List(y)) | (Ty::Opt(x), Ty::Opt(y)) => same_repr(x, y),
        (Ty::Tuple(x), Ty::Tuple(y)) => x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same_repr(a, b)),
        (Ty::Res(a, b), Ty::Res(c, d)) => same_repr(a, c) && same_repr(b, d),
        _ => a == b,
    }
}

/// Whether a value of type a can become a b (by coerce).
fn fits(a: &Ty, b: &Ty) -> bool {
    same_repr(a, b) || matches!((a, b), (Ty::Int, Ty::Float) | (Ty::None, Ty::Opt(_))) || matches!(b, Ty::Opt(inner) if fits(a, inner))
}

/// Whether a type still has a part that isn't known (`[]`, none).
fn has_unknown(t: &Ty) -> bool {
    match t {
        Ty::Never | Ty::None => true,
        Ty::List(x) | Ty::Opt(x) => has_unknown(x),
        Ty::Tuple(ts) => ts.iter().any(has_unknown),
        Ty::Res(a, b) => has_unknown(a) || has_unknown(b),
        _ => false,
    }
}

/// The type a match arm sees: after a `none ->` arm, an optional's value itself.
fn arm_type(st: &Ty, arms: &[(Pat, Expr)], i: usize) -> Ty {
    let Ty::Opt(inner) = st else { return st.clone() };
    if matches!(arms[i].0.k, P::Lit(Lit::None)) {
        return st.clone();
    }
    if arms[..i].iter().any(|(p, _)| matches!(p.k, P::Lit(Lit::None))) {
        return (**inner).clone();
    }
    st.clone()
}

/// Whether control can't reach the end of e (it ends in `return` on every path).
fn always_returns(e: &Expr) -> bool {
    match &e.k {
        E::Return(_) => true,
        E::Block(items) => items.last().is_some_and(always_returns),
        E::If(_, t, Some(f)) => always_returns(t) && always_returns(f),
        _ => false,
    }
}

fn kind(e: &Expr) -> &'static str {
    match &e.k {
        E::Map(_) => "maps",
        E::Lambda(..) => "lambdas outside pipelines",
        _ => "this expression",
    }
}

/// Compile the main module to a WebAssembly binary.
pub fn compile(p: &Program, mid: usize) -> Result<Vec<u8>, Vec<JabrError>> {
    let m = &p.modules[mid];
    let mut cx = Cx {
        p,
        mid,
        fns: HashMap::new(),
        data: vec![],
        strings: HashMap::new(),
        errors: vec![],
        rules: Default::default(),
        descs: vec![],
        desc_index: HashMap::new(),
    };
    for item in &m.items {
        if let Item::Use(u) = item {
            let _ = cx.unsupported::<()>(u.line, u.col, "modules (`use`)");
        }
    }
    let defs: Vec<Rc<FnDef>> = m.items.iter().filter_map(|i| if let Item::Fn(d) = i { Some(d.clone()) } else { None }).collect();
    for (k, d) in defs.iter().enumerate() {
        let mut params = vec![];
        for prm in &d.params {
            if let Ok((t, r)) = cx.resolve(&prm.ty) {
                params.push((prm.name.clone(), t, r));
            }
        }
        let (ret, ret_refines) = match &d.ret {
            None => (Ty::None, vec![]),
            Some(r) => cx.resolve(r).unwrap_or((Ty::None, vec![])),
        };
        cx.fns.insert(d.name.clone(), Rc::new(FnSig { index: FIRST_USER + k as u32, params, ret, ret_refines, def: d.clone() }));
    }
    if !cx.errors.is_empty() {
        return Err(cx.errors);
    }
    let mut bodies: Vec<(Vec<u8>, Vec<u8>, u32)> = vec![]; // (locals, code, type index)
    let mut types: Vec<(Vec<u8>, Option<u8>)> = IMPORTS.iter().map(|(_, ps, r)| (ps.to_vec(), *r)).collect();
    let type_of_sig = |ps: Vec<u8>, r: Option<u8>, types: &mut Vec<(Vec<u8>, Option<u8>)>| -> u32 {
        if let Some(i) = types.iter().position(|t| t.0 == ps && t.1 == r) {
            return i as u32;
        }
        types.push((ps, r));
        (types.len() - 1) as u32
    };
    for d in &defs {
        let sig = cx.fns[&d.name].clone();
        let ti = type_of_sig(sig.params.iter().map(|(_, t, _)| t.vt().unwrap_or(I32)).collect(), sig.ret.vt(), &mut types);
        let mut fb = Fb::new(&mut cx, sig.params.len() as u32);
        for (i, (pn, t, _)) in sig.params.iter().enumerate() {
            fb.bind(pn, i as u32, t.clone(), false);
        }
        let ret = sig.ret.clone();
        let result = if ret.has_value() { Some(fb.local(&ret)) } else { None };
        // the body runs in a block, so `return` can jump to the end, where `ensures` is checked
        fb.begin(0x02, &Ty::None);
        fb.ret = Some((0, result, ret.clone()));
        let ok = match result {
            None => fb.gen_as(&d.body, &Ty::None).map(|_| ()),
            Some(r) => fb.gen_as(&d.body, &ret).map(|_| fb.set(r)),
        };
        fb.end();
        if ok.is_err() && fb.cx.errors.is_empty() {
            let _ = fb.cx.unsupported::<()>(d.line, d.col, &format!("something in fn {}", d.name));
        }
        if ok.is_ok() {
            if let Some(r) = result {
                if !sig.ret_refines.is_empty() {
                    let what = format!("return value of fn {}", d.name);
                    let _ = fb.check_refines(&sig.ret_refines, r, &ret, &what, d.body.line, d.body.col);
                }
            }
        }
        if ok.is_ok() && !d.ensures.is_empty() {
            let mut sc: HashMap<String, (u32, Ty, bool)> = sig.params.iter().enumerate().map(|(i, (pn, t, _))| (pn.clone(), (i as u32, t.clone(), false))).collect();
            let mut names: Vec<String> = sig.params.iter().map(|(pn, _, _)| pn.clone()).collect();
            let mut vals: Vec<(u32, Ty)> = sig.params.iter().enumerate().map(|(i, (_, t, _))| (i as u32, t.clone())).collect();
            if let Some(r) = result {
                sc.insert("result".into(), (r, ret.clone(), false));
                names.push("result".into());
                vals.push((r, ret.clone()));
            }
            fb.scopes.push(sc);
            for (expr, text) in &d.ensures {
                if fb.gen_as(expr, &Ty::Bool).is_err() {
                    break;
                }
                fb.op(0x45);
                let msg = fb.cx.msg_with(
                    expr.line,
                    expr.col,
                    "E0302",
                    &format!("ensures failed for fn {}: {}", d.name, text),
                    Some(format!("fn {} returned a value that breaks `{}`; fix the body or the contract", d.name, text)),
                    &names,
                    None,
                );
                fb.fail_if_values(msg, &vals);
            }
        }
        if let Some(r) = result {
            fb.get(r);
        }
        fb.op(0x0b);
        let (locals, code) = (fb.locals, fb.code);
        bodies.push((locals, code, ti));
    }
    // main: the top-level statements, then main() if there is one
    let main_ti = type_of_sig(vec![], None, &mut types);
    {
        let mut fb = Fb::new(&mut cx, 0);
        for s in &m.stmts {
            match fb.gen(s, Some(&Ty::None)) {
                Ok(t) if t.has_value() => fb.drop_(),
                Ok(_) => {}
                Err(()) => {
                    if fb.cx.errors.is_empty() {
                        let _ = fb.cx.unsupported::<()>(s.line, s.col, "this statement");
                    }
                    break; // later statements would only report errors that follow from this one
                }
            }
        }
        let main = fb.cx.fns.get("main").map(|sig| (sig.params.is_empty(), sig.index, sig.ret.clone()));
        if let Some((true, i, ret)) = main {
            fb.call(i);
            if ret.has_value() {
                fb.drop_();
            }
        }
        fb.op(0x0b);
        let (locals, code) = (fb.locals, fb.code);
        bodies.push((locals, code, main_ti));
    }
    if !cx.errors.is_empty() {
        return Err(cx.errors);
    }
    // the descriptor table, for the host
    let descs = format!("[{}]", cx.descs.join(", "));
    let descs_str = cx.string(&descs);

    // alloc(n: i32) -> i32: a bump allocator (8-byte aligned; new memory is zeroed)
    let alloc_ti = type_of_sig(vec![I32], Some(I32), &mut types);
    let alloc_code: Vec<u8> = {
        let mut c = vec![];
        c.extend([0x23, 0x00, 0x21, 0x01]); // ptr = heap
        c.extend([0x23, 0x00, 0x20, 0x00, 0x6a, 0x41, 0x07, 0x6a, 0x41, 0x78, 0x71, 0x24, 0x00]); // heap = (heap + n + 7) & ~7
        // while heap > memory.size << 16: memory.grow(memory.size), trapping when out of memory
        c.extend([0x02, 0x40, 0x03, 0x40]);
        c.extend([0x23, 0x00, 0x3f, 0x00, 0x41, 0x10, 0x74, 0x4d, 0x0d, 0x01]);
        c.extend([0x3f, 0x00, 0x40, 0x00, 0x41, 0x7f, 0x46, 0x04, 0x40, 0x00, 0x0b, 0x0c, 0x00, 0x0b, 0x0b]);
        c.extend([0x20, 0x01, 0x0b]);
        c
    };
    let descs_ti = type_of_sig(vec![], Some(I64), &mut types);
    let mut descs_code = vec![0x42];
    sleb(&mut descs_code, descs_str);
    descs_code.push(0x0b);
    // the helpers come first, after the imports
    bodies.insert(0, (vec![], descs_code, descs_ti));
    bodies.insert(0, (vec![I32], alloc_code, alloc_ti));

    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let mut b = vec![];
    uleb(&mut b, types.len() as u64);
    for (ps, r) in &types {
        b.push(0x60);
        uleb(&mut b, ps.len() as u64);
        b.extend(ps);
        match r {
            Some(t) => b.extend([0x01, *t]),
            None => b.push(0x00),
        }
    }
    section(&mut out, 1, b);
    let mut b = vec![];
    uleb(&mut b, IMPORTS.len() as u64);
    for (i, (n, _, _)) in IMPORTS.iter().enumerate() {
        name(&mut b, "env");
        name(&mut b, n);
        b.push(0x00);
        uleb(&mut b, i as u64);
    }
    section(&mut out, 2, b);
    let mut b = vec![];
    uleb(&mut b, bodies.len() as u64);
    for (_, _, ti) in &bodies {
        uleb(&mut b, *ti as u64);
    }
    section(&mut out, 3, b);
    // memory: the data, then the heap
    let heap_start = ((16 + cx.data.len() + 7) / 8 * 8) as i64;
    let pages = heap_start as u64 / 65536 + 1;
    let mut b = vec![0x01, 0x00];
    uleb(&mut b, pages);
    section(&mut out, 5, b);
    let mut b = vec![0x02, 0x7f, 0x01, 0x41];
    sleb(&mut b, heap_start);
    b.push(0x0b);
    b.extend([0x7f, 0x01, 0x41, 0x00, 0x0b]); // global 1: the call depth
    section(&mut out, 6, b);
    let nfn = IMPORTS.len() + bodies.len();
    let mut b = vec![];
    uleb(&mut b, 4);
    name(&mut b, "memory");
    b.extend([0x02, 0x00]);
    name(&mut b, "main");
    b.push(0x00);
    uleb(&mut b, (nfn - 1) as u64);
    name(&mut b, "alloc");
    b.push(0x00);
    uleb(&mut b, ALLOC as u64);
    name(&mut b, "descs");
    b.push(0x00);
    uleb(&mut b, DESCS as u64);
    section(&mut out, 7, b);
    let mut b = vec![];
    uleb(&mut b, bodies.len() as u64);
    for (locals, code, _) in &bodies {
        let mut f = vec![];
        uleb(&mut f, locals.len() as u64);
        for t in locals {
            f.extend([0x01, *t]);
        }
        f.extend(code);
        uleb(&mut b, f.len() as u64);
        b.extend(f);
    }
    section(&mut out, 10, b);
    let mut b = vec![0x01, 0x00, 0x41, 0x10, 0x0b];
    uleb(&mut b, cx.data.len() as u64);
    b.extend(&cx.data);
    section(&mut out, 11, b);
    // names, so the host can read "in fn" lines from the engine's stack trace
    let mut names = vec![];
    uleb(&mut names, (defs.len() + 3) as u64);
    uleb(&mut names, ALLOC as u64);
    name(&mut names, "alloc");
    uleb(&mut names, DESCS as u64);
    name(&mut names, "descs");
    for (k, d) in defs.iter().enumerate() {
        uleb(&mut names, (FIRST_USER as usize + k) as u64);
        name(&mut names, &format!("jabr:{}", d.name));
    }
    uleb(&mut names, (nfn - 1) as u64);
    name(&mut names, "main");
    let mut b = vec![];
    name(&mut b, "name");
    b.push(0x01);
    uleb(&mut b, names.len() as u64);
    b.extend(names);
    section(&mut out, 0, b);
    Ok(out)
}
