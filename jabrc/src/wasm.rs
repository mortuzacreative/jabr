//! `jabr build FILE --wasm`: compile a program to WebAssembly (a .wasm binary, no dependencies).
//!
//! Covered: everything but files, JSON, HTTP and the environment: numbers, strings, lists,
//! tuples, records, sum types, maps, optionals and results; functions, recursion, lambdas and
//! function values (closures); modules; `if`, `match`, `with`, loops, assignment; pipelines;
//! contracts and refinement types. Errors are the same as the other toolchains'. Anything else
//! is reported as not supported yet (E0801).
//!
//! The module imports host functions from `env` (printing, strings, maps, showing and comparing
//! values, errors, collecting garbage); jabrc/wasm/host.mjs provides them, for Node (run.mjs)
//! and the browser playground. Values:
//!   int i64 · float f64 · bool i32 · str i64 = (address << 32) | byte length
//!   list: address of [len i64, shared i32, info i32, items...]; info is 2 * capacity, plus 1
//!     when an item takes one byte (bools) and not 8
//!   map: address of [len i64, shared i32, _, keys i64, values i64, capacity i64]: two arrays of
//!     slots in insertion order (the host keeps the index from keys to positions)
//!   record / tuple: address of [fields...]   sum type: address of [tag, fields...]
//!   T?: 0 for none, else address of [value]   T ! E: address of [tag (0 = Ok, 1 = Err), value]
//!   function: address of [table index, name str, captured values...]
//! Fields and slots are 8 bytes. The host reads values through a table of type descriptors
//! (JSON) that the module exports as `descs()`.
//!
//! Memory is reclaimed by the host's mark-and-sweep collector (see host.mjs), which runs only
//! at safe points: when a function starts and at the end of a loop's body, if enough memory was
//! allocated since the last time. It finds what's in use from the shadow stack: every variable
//! that can hold an address and lives across a safe point is also written to its function's
//! frame in memory (`local` with a pointer type, or `ptr`; `temp` for the others). Values never
//! stay on WebAssembly's own stack while other code that could reach a safe point runs.

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::*;
use crate::error::JabrError;
use crate::lower::{self, called_names, pat_binds, AT_SITE};
use crate::program::{builtin_effects, effect_bits, Program, TiKind, TypeInfo, Val};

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
    Map(Box<Ty>, Box<Ty>),
    /// a function value: parameter types and result
    Fn(Vec<Ty>, Box<Ty>),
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
    /// `T?`; there's no `T??`: an optional that may be missing is still just `T?`.
    fn opt(t: Ty) -> Ty {
        match t {
            Ty::Opt(_) => t,
            t => Ty::Opt(Box::new(t)),
        }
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
    /// Whether values can hold an address (what the collector must see).
    fn is_ptr(&self) -> bool {
        !matches!(self, Ty::Int | Ty::Float | Ty::Bool | Ty::None | Ty::Never)
    }
    /// Lists and maps can be changed in place through a `var`, so they copy on write.
    fn is_container(&self) -> bool {
        matches!(self, Ty::List(_) | Ty::Map(..))
    }
    /// The size of one list item.
    fn width(&self) -> i32 {
        if *self == Ty::Bool {
            1
        } else {
            8
        }
    }
    fn is_num(&self) -> bool {
        matches!(self, Ty::Int | Ty::Float)
    }
    fn is_record(&self) -> bool {
        matches!(self, Ty::Named(ti) if matches!(ti.kind, TiKind::Record(_)))
    }
    /// A text that is the same only for the same type (`show` with each type's module).
    fn key(&self) -> String {
        let mut modules = String::new();
        self.modules(&mut modules);
        self.show() + &modules
    }
    fn modules(&self, out: &mut String) {
        match self {
            Ty::Named(ti) => out.push_str(&format!("#{}", ti.module)),
            Ty::List(x) | Ty::Opt(x) => x.modules(out),
            Ty::Map(a, b) | Ty::Res(a, b) => {
                a.modules(out);
                b.modules(out);
            }
            Ty::Tuple(ts) => ts.iter().for_each(|t| t.modules(out)),
            _ => {}
        }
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
            Ty::Map(k, v) => format!("{{{}: {}}}", k.show(), v.show()),
            Ty::Fn(ps, r) => format!("({}) -> {}", ps.iter().map(|t| t.show()).collect::<Vec<_>>().join(", "), r.show()),
            Ty::None => "none".into(),
            Ty::Never => "nothing".into(),
        }
    }
}

/// The type of a value that's kept: `none` alone is an optional that's always empty.
fn held(t: Ty) -> Ty {
    if t == Ty::None {
        Ty::opt(Ty::Never)
    } else {
        t
    }
}

/// Always none?
fn only_none(t: &Ty) -> bool {
    matches!(t, Ty::None) || matches!(t, Ty::Opt(x) if **x == Ty::Never)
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
        (Ty::Map(a, b), Ty::Map(c, d)) => Ty::Map(Box::new(join(a, c)), Box::new(join(b, d))),
        _ => Ty::None,
    }
}

/// t with its unknown parts (the items of `[]`) as they are in x, a value used with it.
/// Nothing else changes, so a value of type t already is one of the new type.
fn filled(t: &Ty, x: &Ty) -> Ty {
    match (t, x) {
        (Ty::Never, x) => held(x.clone()),
        (Ty::List(a), Ty::List(b)) => Ty::list(filled(a, b)),
        (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() => Ty::Tuple(a.iter().zip(b).map(|(a, b)| filled(a, b)).collect()),
        (Ty::Map(a, b), Ty::Map(c, d)) => Ty::Map(Box::new(filled(a, c)), Box::new(filled(b, d))),
        (Ty::Opt(a), Ty::Opt(b)) => Ty::opt(filled(a, b)),
        (Ty::Opt(a), b) if *b != Ty::None => Ty::opt(filled(a, b)),
        (Ty::Res(a, b), Ty::Res(c, d)) => Ty::Res(Box::new(filled(a, c)), Box::new(filled(b, d))),
        _ => t.clone(),
    }
}

/// A refinement rule (`type Pos = int where it > 0`) on a parameter, field or result.
#[derive(Clone)]
struct Refine {
    expr: Rc<Expr>,
    text: String,
    alias: String,
    base: String,
    /// the module of the type: names in the rule mean what they mean there
    module: usize,
    /// where the refined value is inside the checked one (empty: it's the value itself)
    path: Vec<Step>,
}

/// One step from a value to a part of it (as in codegen.rs).
#[derive(Clone, Copy)]
enum Step {
    Item,
    Key,
    Val,
    Some,
    Tag(i64),
    Field(usize),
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
    // (message, the function running, the effects needed)
    ("fail_effects", &[I64, I64, I32], None),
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
    // as Python: the result has the divisor's sign
    ("fmod", &[F64, F64], Some(F64)),
    ("now", &[], Some(F64)),
    ("random", &[], Some(F64)),
    // (bytes, kind) -> a block when the module's own free list for the size is empty
    ("alloc_slow", &[I32, I32], Some(I32)),
    // (top of the shadow stack) -> how much to allocate before the next collection
    ("gc", &[I32], Some(I32)),
    // (full list, kind) -> a copy with room for more
    ("list_grow", &[I64, I32], Some(I64)),
    ("map_new", &[], Some(I64)),
    ("map_copy", &[I64], Some(I64)),
    // (map, key bits, value bits, key descriptor): in place
    ("map_put", &[I64, I64, I64, I32], None),
    ("map_find", &[I64, I64, I32], Some(I32)),
    ("map_val", &[I64, I32], Some(I64)),
    ("map_get", &[I64, I64, I32, I64], Some(I64)),
    ("map_remove", &[I64, I64, I32], None),
    // (map, item width) -> list
    ("map_keys", &[I64, I32], Some(I64)),
    ("map_values", &[I64, I32], Some(I64)),
    ("map_items", &[I64], Some(I64)),
    ("to_map", &[I64, I32], Some(I64)),
    // (keys, key descriptor) and (items, keys, key descriptor)
    ("count_by", &[I64, I32], Some(I64)),
    ("group_by", &[I64, I64, I32], Some(I64)),
];

fn import(n: &str) -> u32 {
    IMPORTS.iter().position(|(m, _, _)| *m == n).unwrap_or_else(|| panic!("no import {}", n)) as u32
}

/// The module's own helper functions, right after the imports.
const ALLOC: u32 = IMPORTS.len() as u32;
const DESCS: u32 = ALLOC + 1;
const COLLECT: u32 = ALLOC + 2;
const FIRST_USER: u32 = ALLOC + 3;

// the module's globals
const SP: u8 = 0; // top of the shadow stack (i32)
const DEPTH: u8 = 1; // nested calls (i32)
const ALLOCATED: u8 = 2; // bytes since the last collection (i32)
const LIMIT: u8 = 3; // when to collect (i32)
/// The function running, for the effects a function value may use: its name (a str) with the
/// effects as bits 28 to 31 of the length; 0 at the top level. Kept only if `track_effects`.
const RUNNING: u8 = 5;
const SITE: u8 = 4; // the place of the last indirect call, as a message (i64 str)

/// Free-list heads: 2 kinds x sizes of 0 to 32 granules of 16 bytes, one i32 each.
const HEADS: u32 = 16;
const SMALL: u32 = 32;
const DATA: u32 = HEADS + 2 * (SMALL + 1) * 4;
/// The kinds of block: whether the collector looks for addresses inside.
const SCAN: i32 = 0;
const ATOMIC: i32 = 1;

/// The call graph node standing for every lambda and function value.
const ANY_CLOSURE: u32 = u32::MAX;

/// Nested calls allowed before a stack overflow error (E0711), as in native code.
const MAX_DEPTH: i32 = 100_000;

// list layout
const LIST_LEN: u32 = 0;
/// (at the same place in a map)
const LIST_SHARED: u32 = 8;
/// i32: 2 * capacity + (1 if an item takes one byte, 0 if 8)
const LIST_INFO: u32 = 12;
const LIST_ITEMS: u32 = 16;

// ---------- compiling ----------

type R<T> = Result<T, ()>;

struct FnSig {
    index: u32,
    module: usize,
    params: Vec<(String, Ty, Vec<Refine>)>,
    ret: Ty,
    ret_refines: Vec<Refine>,
    def: Rc<FnDef>,
}

/// Code for a function value, compiled after the function that makes it.
struct Pending {
    module: usize,
    params: Vec<(String, Ty)>,
    ret: Ty,
    /// captured names and types, stored in the closure from slot 2 on
    caps: Vec<(String, Ty, Cap)>,
    /// the lambda's body, or the user function this wrapper calls
    body: Result<Rc<Expr>, Rc<FnSig>>,
}

struct Cx<'p> {
    p: &'p Program,
    mid: usize,
    /// compiled functions by (module, name)
    fns: HashMap<(usize, String), Rc<FnSig>>,
    /// function types of the module being written
    types: Vec<(Vec<u8>, Option<u8>)>,
    /// function values, by table index
    pending: Vec<Rc<Pending>>,
    /// the table index of the wrapper that makes a user function a value
    wrappers: HashMap<(usize, String), u32>,
    /// expressions made while compiling: kept, since the type memo knows them by address
    keep: Vec<Rc<Expr>>,
    /// who calls whom, to size the shadow stack
    calls: std::collections::HashSet<(u32, u32)>,
    /// top-level variables that functions use: their slot in memory, type (once known) and
    /// whether they're `var`s
    globals: HashMap<(usize, String), (u32, Option<Ty>, bool)>,
    /// the ones that functions change
    assigned: std::collections::HashSet<(usize, String)>,
    track_effects: bool,
    /// where strings start in memory (after the globals)
    data_base: u32,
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
        let at = self.data_base as i64 + self.data.len() as i64;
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
        let mut s = lower::message(self.p, self.mid, line, col, code, text, fix);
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
        lower::env_get(self.p, self.mid, name)
    }

    /// The compiled user function a name means here.
    fn user_fn(&self, name: &str) -> Option<Rc<FnSig>> {
        match self.env_get(name)? {
            Val::UserFn(d, id) => self.fns.get(&(id, d.name.clone() + name.find('<').map_or("", |i| &name[i..]))).cloned(),
            _ => None,
        }
    }

    fn keep(&mut self, e: Expr) -> Rc<Expr> {
        let e = Rc::new(e);
        self.keep.push(e.clone());
        e
    }

    /// The index of a function type.
    fn type_idx(&mut self, params: Vec<u8>, ret: Option<u8>) -> u32 {
        if let Some(i) = self.types.iter().position(|t| t.0 == params && t.1 == ret) {
            return i as u32;
        }
        self.types.push((params, ret));
        self.types.len() as u32 - 1
    }

    /// The type of a function value's code: the closure itself, then the arguments.
    fn closure_type(&mut self, params: &[Ty], ret: &Ty) -> u32 {
        let ps = std::iter::once(I64).chain(params.iter().map(|t| t.vt().unwrap_or(I32))).collect();
        self.type_idx(ps, ret.vt())
    }

    fn type_info(&self, name: &str, module: usize) -> Option<Rc<TypeInfo>> {
        self.p.find_type(name, module)
    }

    /// A type written in the source (in module `module`), with its refinement rules, also those
    /// of the types inside it.
    fn resolve_in(&self, te: &TypeExpr, module: usize) -> Option<(Ty, Vec<Refine>)> {
        let one = |x: &TypeExpr, step: Step| -> Option<(Ty, Vec<Refine>)> {
            let (t, mut rs) = self.resolve_in(x, module)?;
            rs.iter_mut().for_each(|r| r.path.insert(0, step));
            Some((t, rs))
        };
        Some(match &te.k {
            T::Name(n) => match n.as_str() {
                "int" => (Ty::Int, vec![]),
                "float" => (Ty::Float, vec![]),
                "bool" => (Ty::Bool, vec![]),
                "str" => (Ty::Str, vec![]),
                "none" => (held(Ty::None), vec![]),
                _ => {
                    let ti = self.type_info(n, module)?;
                    let TiKind::Alias(base, rule) = &ti.kind else { return Some((Ty::Named(ti), vec![])) };
                    let (t, mut refines) = self.resolve_in(base, ti.module)?;
                    if let Some((expr, text)) = rule {
                        let key = format!("{}#{}", ti.name, ti.module);
                        let expr = self.rules.borrow_mut().entry(key).or_insert_with(|| Rc::new(lower::qualify(self.p, ti.module, expr))).clone();
                        refines.push(Refine { expr, text: text.clone(), alias: ti.name.clone(), base: lower::fmt_type(base), module: ti.module, path: vec![] });
                    }
                    (t, refines)
                }
            },
            T::List(x) => {
                let (t, r) = one(x, Step::Item)?;
                (Ty::list(t), r)
            }
            T::Opt(x) => {
                let (t, mut r) = self.resolve_in(x, module)?;
                if matches!(t, Ty::Opt(_)) {
                    return Some((t, r));
                }
                r.iter_mut().for_each(|r| r.path.insert(0, Step::Some));
                (Ty::opt(t), r)
            }
            T::Res(a, b) => {
                let ((ta, mut r), (tb, rb)) = (one(a, Step::Tag(0))?, one(b, Step::Tag(1))?);
                r.extend(rb);
                (Ty::Res(Box::new(ta), Box::new(tb)), r)
            }
            T::Map(k, v) => {
                let ((tk, mut r), (tv, rv)) = (one(k, Step::Key)?, one(v, Step::Val)?);
                r.extend(rv);
                (Ty::Map(Box::new(tk), Box::new(tv)), r)
            }
            T::Tuple(ts) => {
                let (mut types, mut rs) = (vec![], vec![]);
                for (i, x) in ts.iter().enumerate() {
                    let (t, r) = one(x, Step::Field(i))?;
                    types.push(t);
                    rs.extend(r);
                }
                (Ty::Tuple(types), rs)
            }
            T::Fn(ps, ret) => {
                // (refinement types in a function type aren't checked: not supported)
                let plain = |x: &TypeExpr| self.resolve_in(x, module).filter(|r| r.1.is_empty()).map(|r| r.0);
                let params = ps.iter().map(|x| plain(x).filter(|t| t.has_value())).collect::<Option<Vec<_>>>()?;
                (Ty::Fn(params, Box::new(plain(ret)?)), vec![])
            }
        })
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
            Val::Variant(ti) => Some((ti, name.rsplit('.').next().unwrap_or(name).to_string())),
            _ => None,
        }
    }

    /// The descriptor of a type, for the host (see host.mjs).
    fn desc(&mut self, t: &Ty) -> u32 {
        let key = match t {
            Ty::Named(ti) => format!("{}#{}", ti.name, ti.module),
            _ => t.key(),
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
            Ty::Map(k, v) => format!("[\"map\", {}, {}]", self.desc(k), self.desc(v)),
            Ty::Fn(..) => "[\"fn\"]".to_string(),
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

/// Collect garbage if enough was allocated since the last time.
const SAFE_POINT: [u8; 10] = [0x23, ALLOCATED, 0x23, LIMIT, 0x4b, 0x04, 0x40, 0x10, COLLECT as u8, 0x0b];

/// How a closure holds a variable from around it.
#[derive(Clone, Copy, PartialEq)]
enum Cap {
    Copy,
    /// the address of its cell (see lower::cells); true if a closure changes it
    Cell(bool),
}

/// Where a variable that a local has a copy of lives in memory.
#[derive(Clone, Copy)]
enum Place {
    /// a top-level variable's address
    Fixed(u32),
    /// the local with the address of its cell, and whether a closure changes it
    Cell(u32, bool),
}

/// One function's code being built.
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

struct Fb<'a, 'p> {
    cx: &'a mut Cx<'p>,
    code: Vec<u8>,
    locals: Vec<u8>,
    /// for each local (not parameters): its slot in the shadow stack frame, if it has one
    roots: Vec<Option<u32>>,
    /// frame slots used so far (the first ones are the parameters')
    slots: u32,
    param_slots: Vec<Option<u32>>,
    /// the local holding this function's frame address
    frame: u32,
    /// whether the code so far (in this function, or this loop) can allocate
    allocs: bool,
    /// this function in the call graph
    node: u32,
    /// locals that functions (top level only) or closures also use, and their place in memory
    mirror: HashMap<u32, (Place, Ty)>,
    cell_names: Option<Rc<lower::Cells>>,
    top: bool,
    /// lists a loop only indexes: their length, read once before the loop
    hoisted: HashMap<u32, u32>,
    /// compiling only to find a type: nothing is kept
    scratch: u32,
    /// the statements being compiled (see lower::var_copy_ok)
    root: Rc<Vec<Expr>>,
    nparams: u32,
    scopes: Vec<HashMap<String, (u32, Ty, bool)>>,
    /// open blocks/loops/ifs, for `br` depths
    depth: u32,
    /// for `return`: the depth of the function's own block, the result local and type
    ret: Option<(u32, Option<u32>, Ty)>,
    who: Who,
    /// the loops around the code: the depths `break` and `continue` leave
    loops: Vec<(u32, u32)>,
    /// inside an inlined lambda (types of its expressions depend on where it's used)
    in_lambda: u32,
    memo: HashMap<usize, Ty>,
    /// the builtin calls being compiled: errors in a builtin passed as a function (`map int`)
    /// are reported where it's called
    sites: Vec<(usize, usize)>,
}

impl<'a, 'p> Fb<'a, 'p> {
    fn new(cx: &'a mut Cx<'p>, params: &[&Ty], node: u32, root: Rc<Vec<Expr>>) -> Self {
        let mut slots = 0;
        let param_slots = params
            .iter()
            .map(|t| {
                t.is_ptr().then(|| {
                    slots += 1;
                    slots - 1
                })
            })
            .collect();
        Fb {
            cx,
            code: vec![],
            locals: vec![I32],
            roots: vec![None],
            slots,
            param_slots,
            frame: params.len() as u32,
            allocs: false,
            node,
            mirror: HashMap::new(),
            cell_names: None,
            top: false,
            hoisted: HashMap::new(),
            scratch: 0,
            root,
            nparams: params.len() as u32,
            scopes: vec![HashMap::new()],
            depth: 0,
            loops: vec![],
            who: Who::Any,
            ret: None,
            in_lambda: 0,
            memo: HashMap::new(),
            sites: vec![],
        }
    }

    /// The finished function: (locals, code, frame slots). The code gets its frame around it.
    fn finish(self) -> (Vec<u8>, Vec<u8>, u32) {
        let mut c = vec![];
        if self.top {
            c.push(0x10); // the first call sets when to collect
            uleb(&mut c, COLLECT as u64);
        }
        if self.slots > 0 {
            c.extend([0x23, SP, 0x22]);
            uleb(&mut c, self.frame as u64);
            c.push(0x41);
            sleb(&mut c, 8 * self.slots as i64);
            c.extend([0x6a, 0x24, SP]);
            for (i, slot) in self.param_slots.iter().enumerate() {
                let Some(slot) = slot else { continue };
                c.push(0x20);
                uleb(&mut c, self.frame as u64);
                c.push(0x20);
                uleb(&mut c, i as u64);
                c.extend([0x37, 0x03]);
                uleb(&mut c, 8 * *slot as u64);
            }
        }
        if self.allocs && !self.top {
            c.extend(SAFE_POINT);
        }
        c.extend(self.code);
        if self.slots > 0 {
            c.push(0x20);
            uleb(&mut c, self.frame as u64);
            c.extend([0x24, SP]);
        }
        c.push(0x0b);
        (self.locals, c, self.slots)
    }

    // ----- instructions -----

    fn op(&mut self, b: u8) {
        self.code.push(b);
    }
    fn ops(&mut self, bs: &[u8]) {
        self.code.extend_from_slice(bs);
    }
    /// A variable. One that can hold an address is also kept in the frame, for the collector.
    fn local(&mut self, t: &Ty) -> u32 {
        let l = self.temp(t);
        if t.is_ptr() {
            *self.roots.last_mut().unwrap() = Some(self.slots);
            self.slots += 1;
        }
        l
    }
    /// A variable the collector doesn't need to know about: no safe point runs while it's in
    /// use, or its value is part of one that is known.
    fn temp(&mut self, t: &Ty) -> u32 {
        self.local_vt(t.vt().unwrap_or(I32))
    }
    /// A variable for an address of any kind.
    fn ptr(&mut self) -> u32 {
        self.local(&Ty::Str)
    }
    fn local_vt(&mut self, vt: u8) -> u32 {
        self.locals.push(vt);
        self.roots.push(None);
        self.nparams + self.locals.len() as u32 - 1
    }
    /// After setting a variable: update its copies in memory.
    fn stored(&mut self, l: u32) {
        let root = if l >= self.nparams { self.roots[(l - self.nparams) as usize] } else { None };
        if let Some(slot) = root {
            self.get(self.frame);
            self.get(l);
            self.i64_store(8 * slot);
        }
        if let Some((place, t)) = self.mirror.get(&l).cloned() {
            match place {
                Place::Fixed(addr) => self.i32c(addr as i32),
                Place::Cell(p, _) => {
                    self.get(p);
                    self.addr();
                }
            }
            self.get(l);
            self.store_slot(&t, 0);
        }
    }
    /// Stop unless the function running may use the effects `needed` (bits).
    fn check_effects(&mut self, needed: u8, via: &str, e: &Expr) {
        let (text, fix) = lower::effect_error(via);
        let def = match self.who.clone() {
            Who::Any => return,
            Who::Caller if needed == 0 => return,
            Who::Caller => {
                let msg = self.cx.msg(e.line, e.col, "E0501", &text, fix);
                // RUNNING != 0 && (needed << 28) & ~RUNNING != 0
                self.global_get(RUNNING);
                self.i64c(0);
                self.op(0x52);
                self.i64c((needed as i64) << 28);
                self.global_get(RUNNING);
                self.i64c(-1);
                self.op(0x85);
                self.op(0x83);
                self.i64c(0);
                self.op(0x52);
                self.op(0x71);
                self.begin(0x04, &Ty::None);
                self.i64c(msg);
                self.global_get(RUNNING);
                self.i32c(needed as i32);
                self.host("fail_effects");
                self.op(0x00);
                self.end();
                return;
            }
            Who::Fn(d) => d,
        };
        let has = effect_bits(&def.effects);
        if needed & !has == 0 {
            return;
        }
        let (mut text, mut fix) = (text, fix.unwrap());
        for (i, part) in lower::effect_parts(&def.name, has, needed).iter().enumerate() {
            let s = if i < 2 { &mut text } else { &mut fix };
            *s = s.replacen('\u{1}', part, 1);
        }
        let msg = self.cx.msg_with(e.line, e.col, "E0501", &text, Some(fix), &[], None);
        self.i32c(1);
        self.fail_if(msg);
    }

    /// Set RUNNING to function `d`; gives the local that holds what it was.
    fn set_running(&mut self, d: &FnDef) -> u32 {
        let l = self.local(&Ty::Int);
        self.global_get(RUNNING);
        self.set(l);
        let now = self.cx.string(&d.name) | (effect_bits(&d.effects) as i64) << 28;
        self.i64c(now);
        self.global_set(RUNNING);
        l
    }

    fn global_get(&mut self, g: u8) {
        self.ops(&[0x23, g]);
    }
    fn global_set(&mut self, g: u8) {
        self.ops(&[0x24, g]);
    }
    fn get(&mut self, l: u32) {
        self.op(0x20);
        uleb(&mut self.code, l as u64);
    }
    fn set(&mut self, l: u32) {
        self.op(0x21);
        uleb(&mut self.code, l as u64);
        self.stored(l);
    }
    fn tee(&mut self, l: u32) {
        self.op(0x22);
        uleb(&mut self.code, l as u64);
        self.stored(l);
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
        let i = import(n);
        self.allocs |= n == "map_put" || (IMPORTS[i as usize].2 == Some(I64) && !matches!(n, "str_len" | "str_to_int" | "pow_int" | "map_val" | "map_get"));
        self.call(i);
    }
    /// Start a loop body; give the result to `loop_end`.
    fn loop_start(&mut self) -> bool {
        std::mem::replace(&mut self.allocs, false)
    }
    /// End of a loop's body: a safe point, if the body can allocate.
    fn loop_end(&mut self, before: bool) {
        if self.allocs {
            self.ops(&SAFE_POINT);
        }
        self.allocs |= before;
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
        self.loaded(t);
    }
    /// [value just read from memory]: a list or map now reachable from two places, so changing
    /// it must copy it first.
    fn loaded(&mut self, t: &Ty) {
        if t.is_container() {
            let l = self.temp(t);
            self.tee(l);
            self.mark_shared();
            self.get(l);
        }
    }
    /// [i64 bits, as the host gives them] -> the value of type t
    fn from_bits(&mut self, t: &Ty) {
        match t {
            Ty::Float => self.op(0xbf),
            Ty::Bool => self.op(0xa7),
            Ty::None | Ty::Never => self.drop_(),
            _ => self.loaded(t),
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
        self.i32c(1);
        self.i32_store(LIST_SHARED);
    }
    fn i32_store(&mut self, offset: u32) {
        self.ops(&[0x36, 0x02]);
        uleb(&mut self.code, offset as u64);
    }
    /// Before changing the list or map in variable l: copy it if anything else can see it.
    fn unshare(&mut self, l: u32, t: &Ty) {
        self.get(l);
        self.addr();
        self.ops(&[0x28, 0x02, LIST_SHARED as u8]);
        self.begin(0x04, &Ty::None);
        if let Ty::List(item) = t {
            let zero = self.zero();
            let n = self.len_local(l);
            let copy = self.list_slice(l, zero, n, item);
            self.get(copy);
        } else {
            self.get(l);
            self.host("map_copy");
        }
        self.set(l);
        self.end();
    }
    fn zero(&mut self) -> u32 {
        let z = self.temp(&Ty::Int);
        self.i64c(0);
        self.set(z);
        z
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
    /// [i32 bytes] -> i64 address of a new block (its contents are garbage)
    fn alloc_dyn(&mut self, kind: i32) {
        self.i32c(kind);
        self.call(ALLOC);
        self.op(0xad);
        self.allocs = true;
    }
    fn alloc(&mut self, bytes: u32) {
        self.i32c(bytes as i32);
        self.alloc_dyn(SCAN);
    }
    /// Is this a variable that some function or closure changes?
    fn changeable(&self, n: &str) -> bool {
        match self.lookup(n).map(|(l, _, _)| self.mirror.get(&l)) {
            Some(None) => false,
            Some(Some((Place::Cell(_, changed), _))) => *changed,
            _ => self.cx.assigned.contains(&(self.cx.mid, n.to_string())),
        }
    }

    /// Move the `var` called n, just made, to a cell if a closure shares it.
    fn make_cell(&mut self, n: &str) {
        if self.cell_names.is_none() {
            self.cell_names = Some(Rc::new(lower::cells(&self.root)));
        }
        let names = self.cell_names.clone().unwrap();
        let Some((l, t, _)) = self.lookup(n) else { return };
        if !names.names.contains(n) || self.mirror.contains_key(&l) {
            return;
        }
        let p = self.ptr();
        self.alloc(8);
        self.set(p);
        self.mirror.insert(l, (Place::Cell(p, names.changed.contains(n)), t));
        self.stored(l);
    }

    /// The variable called n, to read: a function's copy of a top-level one is made here.
    /// (None if something evaluated later, `rest`, could change it: then it's read as a value.)
    fn named(&mut self, n: &str, rest: &[&Expr]) -> Option<(u32, Ty)> {
        if self.changeable(n) && !rest.iter().all(|e| lower::quiet(e)) {
            return None;
        }
        if let Some((l, t, _)) = self.lookup(n) {
            return Some((l, t));
        }
        let (addr, t, _) = self.cx.globals.get(&(self.cx.mid, n.to_string())).cloned()?;
        let t = t?;
        let l = self.local(&t);
        self.load_global(addr, &t);
        self.set(l);
        Some((l, t))
    }
    /// [] -> a top-level variable's value, for something that doesn't keep it
    fn load_global(&mut self, addr: u32, t: &Ty) {
        self.i32c(addr as i32);
        match t {
            Ty::Float => self.mem(0x2b, 0),
            Ty::Bool => {
                self.mem(0x29, 0);
                self.op(0xa7);
            }
            _ => self.mem(0x29, 0),
        }
    }
    /// After a call: copies of variables that functions and closures change.
    fn reload(&mut self) {
        let mut out: Vec<(u32, Place, Ty)> = vec![];
        for (l, (place, t)) in &self.mirror {
            let again = match place {
                Place::Fixed(addr) => self.top && self.cx.globals.iter().any(|(k, (a, _, _))| a == addr && self.cx.assigned.contains(k)),
                // (only one in scope: another may not have been made on the way here)
                Place::Cell(_, changed) => *changed && self.scopes.iter().any(|s| s.values().any(|v| v.0 == *l)),
            };
            if again {
                out.push((*l, *place, t.clone()));
            }
        }
        out.sort_by_key(|x| x.0);
        for (l, place, t) in out {
            match place {
                Place::Fixed(addr) => self.load_global(addr, &t),
                Place::Cell(p, _) => {
                    self.get(p);
                    self.addr();
                    self.load_slot(&t, 0);
                }
            }
            self.set(l);
        }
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
        let r = self.dry_run(|fb| fb.gen(e, None)).map(held);
        if let Ok(t) = &r {
            if self.in_lambda == 0 {
                self.memo.insert(key, t.clone());
            }
        }
        r
    }

    /// Compile something only to see what type it gives; nothing it wrote is kept.
    fn dry_run(&mut self, f: impl FnOnce(&mut Self) -> R<Ty>) -> R<Ty> {
        let code = std::mem::take(&mut self.code);
        let (locals, slots, errors) = (self.locals.len(), self.slots, self.cx.errors.len());
        let (scopes, depth, allocs, hoisted) = (self.scopes.clone(), self.depth, self.allocs, self.hoisted.clone());
        let (mirror, loops) = (self.mirror.clone(), self.loops.clone());
        self.scratch += 1;
        let r = f(self);
        self.scratch -= 1;
        self.code = code;
        self.locals.truncate(locals);
        self.roots.truncate(locals);
        self.slots = slots;
        if r.is_ok() {
            self.cx.errors.truncate(errors);
        }
        self.scopes = scopes;
        self.mirror = mirror;
        self.loops = loops;
        self.depth = depth;
        self.allocs = allocs;
        self.hoisted = hoisted;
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
                let v = self.temp(inner);
                self.set(v);
                self.boxed(v, inner);
            }
            (Ty::List(a), Ty::List(b)) if same_repr(a, b) => {}
            (Ty::Map(a, b), Ty::Map(c, d)) if same_repr(a, c) && same_repr(b, d) => {}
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
                let v = self.temp(&t);
                if t.has_value() {
                    self.set(v);
                }
                self.alloc(16);
                let p = self.temp(&Ty::Int);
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
            // the parts need converting ([int] where a [float] is expected): a new value
            (Ty::List(a), Ty::List(b)) => {
                let v = self.local(from);
                self.set(v);
                let n = self.len_local(v);
                let out = self.new_list_local(n, b);
                self.each(v, a, &mut |fb, x, i| {
                    fb.get(x);
                    fb.coerce(a, b, e)?;
                    fb.list_set(out, i, b);
                    Ok(())
                })?;
                self.get(out);
            }
            (Ty::Tuple(a), Ty::Tuple(b)) if a.len() == b.len() => {
                let v = self.local(from);
                self.set(v);
                let mut parts = vec![];
                for (i, (f, t)) in a.iter().zip(b).enumerate() {
                    self.get(v);
                    self.addr();
                    self.load_slot(f, 8 * i as u32);
                    self.coerce(f, t, e)?;
                    let y = self.local(t);
                    self.set(y);
                    parts.push((y, t.clone()));
                }
                self.new_obj(None, &parts);
            }
            (Ty::Opt(a), Ty::Opt(b)) => {
                let v = self.local(from);
                self.tee(v);
                self.op(0x50);
                self.begin(0x04, to);
                self.i64c(0);
                self.else_();
                self.get(v);
                self.addr();
                self.load_slot(a, 0);
                self.coerce(a, b, e)?;
                let y = self.temp(b);
                self.set(y);
                self.boxed(y, b);
                self.end();
            }
            (Ty::Res(a, b), Ty::Res(c, d)) => {
                let v = self.local(from);
                self.tee(v);
                self.addr();
                self.i64_load(0);
                self.op(0x50);
                self.begin(0x04, to);
                for (tag, from, to) in [(0, a, c), (1, b, d)] {
                    if tag == 1 {
                        self.else_();
                    }
                    self.get(v);
                    if !same_repr(from, to) {
                        self.addr();
                        self.load_slot(from, 8);
                        self.coerce(from, to, e)?;
                        let y = self.temp(to);
                        self.set(y);
                        self.new_obj(Some(tag), &[(y, (**to).clone())]);
                    }
                }
                self.end();
            }
            (Ty::Map(a, b), Ty::Map(c, d)) => {
                let pairs = |k: &Ty, x: &Ty| Ty::list(Ty::Tuple(vec![k.clone(), x.clone()]));
                self.host("map_items");
                self.coerce(&pairs(a, b), &pairs(c, d), e)?;
                let kd = self.cx.desc(c);
                self.i32c(kd as i32);
                self.host("to_map");
            }
            _ => return self.cx.unsupported(e.line, e.col, &format!("a {} here where a {} is expected", from.show(), to.show())),
        }
        Ok(())
    }

    /// A one-slot box holding local v: an optional's value.
    fn boxed(&mut self, v: u32, t: &Ty) {
        self.alloc(8);
        let p = self.temp(&Ty::Int);
        self.tee(p);
        self.addr();
        self.get(v);
        self.store_slot(t, 0);
        self.get(p);
    }

    /// An optional holding local v, which is of type t (and may be an optional itself, or none).
    fn some(&mut self, v: u32, t: &Ty) {
        match t {
            Ty::Opt(_) => self.get(v),
            Ty::None => self.i64c(0),
            _ => self.boxed(v, t),
        }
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
        if t == Ty::None {
            self.i64c(0);
        }
        let t = held(t);
        let l = self.local(&t);
        self.set(l);
        Ok((l, t))
    }

    /// Compile two values, leaving both on the stack.
    fn pair(&mut self, l: &Expr, lt: &Ty, r: &Expr, rt: &Ty) -> R<()> {
        self.gen_as(l, lt)?;
        if lt.is_ptr() && !matches!(r.k, E::Lit(_) | E::Name(_)) {
            // r may reach a safe point: keep l in a variable meanwhile
            let a = self.local(lt);
            self.set(a);
            self.gen_as(r, rt)?;
            let b = self.temp(rt);
            self.set(b);
            self.get(a);
            self.get(b);
            return Ok(());
        }
        self.gen_as(r, rt)?;
        Ok(())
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
            E::Lit(Lit::None) => {
                self.i64c(0);
                Ok(held(Ty::None))
            }
            E::Str(parts) => {
                // every piece first, then join them
                let mut pieces = vec![];
                for part in parts {
                    let l = self.local(&Ty::Str);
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
                    self.set(l);
                    pieces.push(l);
                }
                self.i64c(0);
                for (i, l) in pieces.into_iter().enumerate() {
                    self.get(l);
                    if i == 0 {
                        self.op(0x84); // "" + the first piece
                    } else {
                        self.host("str_concat");
                    }
                }
                Ok(Ty::Str)
            }
            E::Name(n) => {
                if let Some((l, t, _)) = self.lookup(n) {
                    if t == Ty::Never {
                        self.op(0x00); // an item of `[]`: this code never runs
                        return Ok(t);
                    }
                    self.get(l);
                    if t.is_container() {
                        // another name can see this list now: changing it must copy it first
                        self.get(l);
                        self.mark_shared();
                    }
                    return Ok(t);
                }
                if let Some((addr, t, _)) = self.cx.globals.get(&(self.cx.mid, n.clone())).cloned() {
                    // a top-level variable, from inside a function
                    let Some(t) = t else { return self.cx.unsupported(e.line, e.col, &format!("the top-level variable '{}' here", n)) };
                    self.i32c(addr as i32);
                    self.load_slot(&t, 0);
                    return Ok(t);
                }
                if let Some((ti, v)) = self.cx.ctor(n) {
                    if self.cx.fields(&ti, &v).is_some_and(|f| f.is_empty()) {
                        return self.construct(&ti, &v, &[], &[], e);
                    }
                    return self.cx.unsupported(e.line, e.col, "using a constructor as a value");
                }
                if let Some(sig) = self.cx.user_fn(n) {
                    return self.fn_value(&sig, e);
                }
                self.cx.unsupported(e.line, e.col, &format!("the name '{}' here", n))
            }
            E::Map(pairs) => {
                let (kt, vt) = match want {
                    Some(Ty::Map(k, v)) if **k != Ty::Never && **v != Ty::Never => ((**k).clone(), (**v).clone()),
                    _ => {
                        let (mut kt, mut vt) = (Ty::Never, Ty::Never);
                        for (k, v) in pairs {
                            let (a, b) = (self.type_of(k)?, self.type_of(v)?);
                            kt = join(&kt, &a);
                            vt = join(&vt, &b);
                        }
                        (kt, vt)
                    }
                };
                if !pairs.is_empty() && (kt == Ty::Never || vt == Ty::Never) {
                    return self.never(&pairs.iter().flat_map(|(k, v)| [k, v]).collect::<Vec<_>>());
                }
                self.host("map_new");
                let m = self.ptr();
                self.set(m);
                for (k, v) in pairs {
                    let (k, _) = self.gen_local(k, Some(&kt))?;
                    let (v, _) = self.gen_local(v, Some(&vt))?;
                    self.map_put(m, k, &kt, v, &vt);
                }
                self.get(m);
                Ok(Ty::Map(Box::new(kt), Box::new(vt)))
            }
            E::Lambda(params, body) => match want {
                Some(Ty::Fn(ps, ret)) => {
                    let (ps, ret) = (ps.clone(), (**ret).clone());
                    self.make_lambda(params, body, &ps, &ret, e)
                }
                _ => {
                    let mut err = JabrError::new("the WebAssembly backend needs the parameter types of this lambda", e.line, e.col, "E0801")
                        .with_fix(Some("use it in a pipeline, pass it to a function, or give it a type: `let f: int -> int = x -> x * 2`".into()));
                    err.file = Some(self.cx.file());
                    self.cx.errors.push(err);
                    Err(())
                }
            },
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
                    Ty::Never => Ok(t),
                    _ => self.cx.unsupported(e.line, e.col, "`-` on this value"),
                }
            }
            E::Binary(op, l, r) => self.binary(e, op, l, r),
            E::If(c, t, f) => {
                let result = match (f, want) {
                    (_, Some(w)) => w.clone(),
                    (None, None) => join(&self.type_of(t)?, &Ty::None),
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
                } else if result.has_value() {
                    self.else_();
                    self.coerce(&Ty::None, &result, e)?;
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
                        let is_lambda = matches!(value.k, E::Lambda(..));
                        let mut t = if is_lambda { Ty::Never } else { self.type_of(value)? };
                        if has_unknown(&t) {
                            // `var xs = []`: the type checker worked out what it will hold
                            if let Some(text) = self.cx.p.inferred.get(&(self.cx.mid, e.line, e.col)).cloned() {
                                if let Some((known, _)) = crate::parser::parse_type_text(&text).ok().and_then(|te| self.cx.resolve_in(&te, self.cx.mid)) {
                                    t = held(known);
                                }
                            }
                        }
                        if t.has_value() {
                            self.gen_as(value, &t)?;
                        } else {
                            t = self.gen(value, None)?;
                        }
                        (t, vec![])
                    }
                };
                if !t.has_value() && matches!(pat.k, P::Wild) {
                    return Ok(Ty::None);
                }
                if t == Ty::None {
                    self.i64c(0);
                }
                let t = held(t);
                let l = self.local(&t);
                self.set(l);
                if !refines.is_empty() {
                    self.check_refines(&refines, l, &t, &format!("let {}", lower::let_name(pat)), e.line, e.col)?;
                }
                self.bind_pat(pat, l, &t, *mutable)?;
                if self.top && self.scopes.len() == 2 {
                    // module level: functions may use these
                    for n in pat_binds(pat) {
                        let key = (self.cx.mid, n.clone());
                        if let (Some((addr, _, m)), Some((l, t, _))) = (self.cx.globals.get(&key).cloned(), self.lookup(&n)) {
                            self.cx.globals.insert(key, (addr, Some(t.clone()), m));
                            self.mirror.insert(l, (Place::Fixed(addr), t));
                            self.get(l);
                            self.set(l);
                        }
                    }
                }
                if *mutable {
                    for n in pat_binds(pat) {
                        self.make_cell(&n);
                    }
                }
                Ok(Ty::None)
            }
            E::Assign(target, op, value) => self.assign(e, target, op, value),
            E::While(c, body) => {
                let hoisted = self.hoist(&[c, body], &[]);
                self.begin(0x02, &Ty::None);
                self.begin(0x03, &Ty::None);
                let before = self.loop_start();
                self.gen_as(c, &Ty::Bool)?;
                self.op(0x45);
                self.br_if(1);
                self.scopes.push(HashMap::new());
                self.loop_body(body, self.depth - 2)?;
                self.scopes.pop();
                self.loop_end(before);
                self.br(0);
                self.end();
                self.end();
                self.unhoist(hoisted);
                Ok(Ty::None)
            }
            E::For(pat, iter, body) => self.gen_for(pat, iter, body),
            E::Break | E::Continue => {
                let Some(&(exit, next)) = self.loops.last() else { return self.cx.unsupported(e.line, e.col, "`break` or `continue` here") };
                let to = if matches!(e.k, E::Break) { exit } else { next };
                self.br(self.depth - to - 1);
                Ok(Ty::Never)
            }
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
                    _ => {
                        // calling a function value: fs[0](x), make_adder(1)(2)
                        let Ty::Fn(ps, ret) = self.type_of(f)? else { return self.cx.unsupported(e.line, e.col, "this kind of call") };
                        let (fl, _) = self.gen_local(f, None)?;
                        return self.call_closure(fl, &ps, &ret, &args.iter().collect::<Vec<_>>(), e);
                    }
                };
                if let (E::Attr(obj, _), true) = (&f.k, srcs.len() == 1) {
                    // a record field holding a function: op.run(x)
                    let ot = self.type_of(obj)?;
                    if let Some((_, Ty::Fn(ps, ret))) = self.field(&ot, &n) {
                        let (fl, _) = self.gen_local(f, None)?;
                        return self.call_closure(fl, &ps, &ret, &args.iter().collect::<Vec<_>>(), e);
                    }
                }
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
                if let Some((offset, ft)) = self.field(&ot, n) {
                    self.gen(obj, None)?;
                    self.addr();
                    self.load_slot(&ft, offset);
                    return Ok(ft);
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

    /// Where field `n` of a value of type t is, and its type. A sum type has the field if every
    /// variant has it, at the same place.
    fn field(&self, t: &Ty, n: &str) -> Option<(u32, Ty)> {
        let Ty::Named(ti) = t else { return None };
        let at = |variant: &str, base: u32| {
            let fields = self.cx.fields(ti, variant)?;
            let i = fields.iter().position(|(f, _, _)| f == n)?;
            Some((base + 8 * i as u32, fields[i].1.clone()))
        };
        match &ti.kind {
            TiKind::Record(_) => at(&ti.name, 0),
            TiKind::Sum(vs) => {
                let first = at(&vs.first()?.0, 8)?;
                vs.iter().all(|(v, _)| at(v, 8).as_ref() == Some(&first)).then_some(first)
            }
            TiKind::Alias(..) => None,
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
        let p = self.temp(&Ty::Int);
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
            if t.has_value() {
                self.get(*l);
            }
            self.store_slot(t, (base + 8 * i) as u32);
        }
        self.get(p);
    }

    fn gen_list(&mut self, items: &[Expr], want: Option<&Ty>) -> R<Ty> {
        let item = match want {
            Some(Ty::List(t)) if **t != Ty::Never => (**t).clone(),
            _ => {
                let mut t = Ty::Never;
                for x in lower::typed(items) {
                    let xt = self.type_of(x)?;
                    t = join(&t, &xt);
                }
                t
            }
        };
        let mut vals = vec![];
        if item == Ty::Never && !items.is_empty() {
            return self.never(&items.iter().collect::<Vec<_>>());
        }
        if item.has_value() {
            for x in items {
                vals.push(self.gen_local(x, Some(&item))?.0);
            }
        }
        let n = self.temp(&Ty::Int);
        self.i64c(items.len() as i64);
        self.set(n);
        self.new_list(n, &item);
        let p = self.temp(&Ty::Int);
        self.set(p);
        for (i, l) in vals.iter().enumerate() {
            self.get(p);
            self.addr();
            self.get(*l);
            self.store_item(&item, i as u32 * item.width() as u32);
        }
        self.get(p);
        Ok(Ty::list(item))
    }

    /// A new list with room for (and length) the i64 in local `n`; leaves its address.
    fn new_list(&mut self, n: u32, item: &Ty) {
        self.get(n);
        self.addr();
        self.scale(item);
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.alloc_dyn(if item.is_ptr() { SCAN } else { ATOMIC });
        let p = self.temp(&Ty::Int);
        self.tee(p);
        self.addr();
        self.get(n);
        self.i64_store(LIST_LEN);
        self.get(p);
        self.addr();
        // shared: no; capacity: n, and the item width (LIST_INFO, the upper half)
        self.get(n);
        self.i64c(33);
        self.op(0x86);
        self.i64c(((item.width() == 1) as i64) << 32);
        self.op(0x84);
        self.i64_store(LIST_SHARED);
        self.get(p);
    }

    /// [i32 count] -> [i32 bytes] for list items
    fn scale(&mut self, item: &Ty) {
        if item.width() != 1 {
            self.i32c(3);
            self.op(0x74);
        }
    }

    /// [i32 address, value] -> stores a list item `offset` bytes into the items
    fn store_item(&mut self, item: &Ty, offset: u32) {
        if *item == Ty::Bool {
            self.ops(&[0x3a, 0x00]);
            uleb(&mut self.code, (LIST_ITEMS + offset) as u64);
        } else {
            self.store_slot(item, LIST_ITEMS + offset);
        }
    }

    /// A new list as long as `n`, in a new local.
    fn new_list_local(&mut self, n: u32, item: &Ty) -> u32 {
        self.new_list(n, item);
        let out = self.ptr();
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
        self.item_addr(list, i, item);
        if *item == Ty::Bool {
            self.ops(&[0x2d, 0x00, LIST_ITEMS as u8]);
        } else {
            self.load_slot(item, LIST_ITEMS);
        }
    }

    /// [] -> the i32 address of item i, minus LIST_ITEMS
    fn item_addr(&mut self, list: u32, i: u32, item: &Ty) {
        self.get(list);
        self.addr();
        self.get(i);
        self.addr();
        self.scale(item);
        self.op(0x6a);
    }

    /// [value] -> stores it as item i of list
    fn list_set(&mut self, list: u32, i: u32, item: &Ty) {
        let v = self.temp(item);
        if item.has_value() {
            self.set(v);
        }
        self.item_addr(list, i, item);
        if item.has_value() {
            self.get(v);
        }
        self.store_item(item, 0);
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
        if *item == Ty::Never {
            return Ok(()); // the list is `[]`, always
        }
        let (i, n) = (self.temp(&Ty::Int), self.len_local(list));
        self.i64c(0);
        self.set(i);
        self.begin(0x02, &Ty::None);
        self.begin(0x03, &Ty::None);
        let before = self.loop_start();
        self.get(i);
        self.get(n);
        self.op(0x59);
        self.br_if(1);
        let x = self.temp(item); // (still in the list)
        if item.has_value() {
            self.list_get(list, i, item);
            self.set(x);
        }
        body(self, x, i)?;
        self.incr(i);
        self.loop_end(before);
        self.br(0);
        self.end();
        self.end();
        Ok(())
    }

    /// Copy items [from, to) of a list (locals, i64) into a new list.
    fn list_slice(&mut self, list: u32, from: u32, to: u32, item: &Ty) -> u32 {
        let n = self.temp(&Ty::Int);
        self.get(to);
        self.get(from);
        self.op(0x7d);
        self.set(n);
        let out = self.new_list_local(n, item);
        // memory.copy(out + 16, list + 16 + width * from, width * n)
        self.get(out);
        self.addr();
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.item_addr(list, from, item);
        self.i32c(LIST_ITEMS as i32);
        self.op(0x6a);
        self.get(n);
        self.addr();
        self.scale(item);
        self.memcopy();
        out
    }

    /// Before a loop: lists its code only indexes (or asks the length of) are copied once here
    /// if they'd be changed and something else can see them, and their length is read once.
    fn hoist(&mut self, parts: &[&Expr], shadowed: &[String]) -> Vec<u32> {
        let mut names: Vec<String> = vec![];
        for p in parts {
            p.walk(&mut |n: &Expr| {
                if let E::Index(o, _) = &n.k {
                    if let E::Name(x) = &o.k {
                        if !names.contains(x) && !shadowed.contains(x) {
                            names.push(x.clone());
                        }
                    }
                }
            });
        }
        let mut done = vec![];
        for x in names {
            let Some((l, t @ Ty::List(_), _)) = self.lookup(&x) else { continue };
            // (a function the loop calls could read a mirrored one)
            if self.hoisted.contains_key(&l) || self.mirror.contains_key(&l) {
                continue;
            }
            let mut writes = false;
            if !parts.iter().all(|p| indexed_only(p, &x, &mut writes)) {
                continue;
            }
            if writes {
                self.unshare(l, &t);
            }
            let n = self.len_local(l);
            self.hoisted.insert(l, n);
            done.push(l);
        }
        done
    }

    fn unhoist(&mut self, lists: Vec<u32>) {
        for l in lists {
            self.hoisted.remove(&l);
        }
    }

    /// A list index (local, i64) checked against the length, negative ones counting from the end.
    fn checked_index(&mut self, list: u32, idx: u32, at: &Expr, read: bool) -> u32 {
        let n = match self.hoisted.get(&list) {
            Some(n) => *n,
            None => self.len_local(list),
        };
        let i = self.temp(&Ty::Int);
        self.get(idx);
        self.tee(i);
        self.get(n);
        self.op(0x5a); // unsigned: a negative index is a big one
        self.begin(0x04, &Ty::None);
        self.get(idx);
        self.get(n);
        self.op(0x7c);
        self.tee(i);
        self.get(n);
        self.op(0x5a);
        self.get(idx);
        self.i64c(0);
        self.op(0x59);
        self.op(0x72);
        let fix = read.then(|| "use get(xs, i), which returns none when the index is out of range".to_string());
        let msg = self.cx.msg(at.line, at.col, "E0708", "index \u{1} is out of range (length \u{1})", fix);
        self.fail_if_values(msg, &[(idx, Ty::Int), (n, Ty::Int)]);
        self.end();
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

    // ----- maps -----

    /// map[k] = v, in place (all in locals)
    fn map_put(&mut self, m: u32, k: u32, kt: &Ty, v: u32, vt: &Ty) {
        self.get(m);
        self.get(k);
        self.to_bits(kt);
        self.get(v);
        self.to_bits(vt);
        let d = self.cx.desc(kt);
        self.i32c(d as i32);
        self.host("map_put");
    }

    /// [] -> the value for key k (a local), or the error that it's missing
    fn map_get(&mut self, m: u32, k: u32, kt: &Ty, vt: &Ty, at: &Expr) {
        self.get(m);
        self.get(k);
        self.to_bits(kt);
        let d = self.cx.desc(kt);
        self.i32c(d as i32);
        let msg = self.cx.msg(at.line, at.col, "E0708", "key \u{1} is not in the map", Some("use get(m, key), which returns none for a missing key".into()));
        self.i64c(msg);
        self.host("map_get");
        self.from_bits(vt);
    }

    /// [] -> i32: the position of key k, or -1
    fn map_find(&mut self, m: u32, k: u32, kt: &Ty) {
        self.get(m);
        self.get(k);
        self.to_bits(kt);
        let d = self.cx.desc(kt);
        self.i32c(d as i32);
        self.host("map_find");
    }

    fn gen_index(&mut self, e: &Expr, obj: &Expr, idx: &Expr) -> R<Ty> {
        let ot = self.type_of(obj)?;
        match &ot {
            Ty::List(item) => {
                let item = (**item).clone();
                // reading an item doesn't let the list escape: no need to mark it shared
                let l = match &obj.k {
                    E::Name(n) => match self.named(n, &[idx]) {
                        Some((l, _)) => l,
                        None => self.gen_local(obj, None)?.0,
                    },
                    _ => self.gen_local(obj, None)?.0,
                };
                let (ix, _) = self.gen_local(idx, Some(&Ty::Int))?;
                let i = self.checked_index(l, ix, e, true);
                if item == Ty::Never {
                    self.op(0x00); // the list is `[]`, always: the check above has failed
                }
                if !item.has_value() {
                    return Ok(Ty::Never);
                }
                self.list_get(l, i, &item);
                Ok(item)
            }
            Ty::Map(kt, vt) => {
                let (mut kt, vt) = ((**kt).clone(), (**vt).clone());
                kt = filled(&kt, &self.type_of(idx)?); // always empty: the error shows the key
                let m = match &obj.k {
                    E::Name(n) => match self.named(n, &[idx]) {
                        Some((l, _)) => l,
                        None => self.gen_local(obj, None)?.0,
                    },
                    _ => self.gen_local(obj, None)?.0,
                };
                let (k, _) = self.gen_local(idx, Some(&kt))?;
                self.map_get(m, k, &kt, &vt, e);
                Ok(vt)
            }
            Ty::Str => {
                self.pair(obj, &Ty::Str, idx, &Ty::Int)?;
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

    /// The value first, then the place, then (for `x += v`) what's there now.
    fn assign(&mut self, e: &Expr, target: &Expr, op: &str, value: &Expr) -> R<Ty> {
        let mut root = target;
        while let E::Index(o, _) | E::Attr(o, _) = &root.k {
            root = o;
        }
        if let E::Index(obj, idx) = &target.k {
            if !lower::quiet(idx) {
                // the index may change what it's an index of: evaluate it (after the value) before that's read
                let t = self.type_of_place(target)?;
                let (v, vt) = self.gen_local(value, if op == "=" { Some(&t) } else { None })?;
                let kt = match self.type_of_place(obj)? {
                    Ty::Map(k, _) => *k,
                    _ => Ty::Int,
                };
                let (i, _) = self.gen_local(idx, Some(&kt))?;
                let name = |n: &str, at: &Expr| Expr::new(E::Name(n.into()), at.line, at.col);
                let place = Expr::new(E::Index(obj.clone(), Box::new(name("\u{0}index", idx))), target.line, target.col);
                let (place, ready) = (self.cx.keep(place), self.cx.keep(name("\u{0}value", value)));
                self.scopes.push(HashMap::new());
                self.bind("\u{0}value", v, vt, false);
                self.bind("\u{0}index", i, kt, false);
                let r = self.assign_to(e, root, &place, op, &ready);
                self.scopes.pop();
                return r;
            }
        }
        if lower::quiet(value) || matches!(&value.k, E::Name(n) if n == "\u{0}value") {
            return self.assign_to(e, root, target, op, value);
        }
        if let (E::Name(n), "+=") = (&target.k, op) {
            if lower::appended(n, op, value).is_some() && self.lookup(n).is_some() {
                return self.assign_to(e, root, target, op, value);
            }
        }
        if let (E::Name(n), "=") = (&target.k, op) {
            // (`xs + [f()]` uses xs as it was before f changed it)
            if lower::appended(n, op, value).is_some() && self.lookup(n).is_some() && !self.changeable(n) {
                return self.assign_to(e, root, target, op, value);
            }
        }
        let (l, t) = if op == "=" {
            let t = self.type_of_place(target)?;
            self.gen_local(value, Some(&t))?
        } else {
            self.gen_local(value, None)?
        };
        let ready = self.cx.keep(Expr::new(E::Name("\u{0}value".into()), value.line, value.col));
        self.scopes.push(HashMap::new());
        self.bind("\u{0}value", l, t, false);
        let r = self.assign_to(e, root, target, op, &ready);
        self.scopes.pop();
        r
    }

    /// The type a variable, item or field can hold.
    fn type_of_place(&mut self, target: &Expr) -> R<Ty> {
        match &target.k {
            // (reading a map's value could fail: its type can't)
            E::Index(obj, _) => match self.type_of_place(obj)? {
                Ty::List(t) => Ok(*t),
                Ty::Map(_, v) => Ok(*v),
                _ => self.cx.unsupported(target.line, target.col, "assigning into this"),
            },
            _ => self.type_of(target),
        }
    }

    fn assign_to(&mut self, e: &Expr, root: &Expr, target: &Expr, op: &str, value: &Expr) -> R<Ty> {
        if let E::Name(n) = &root.k {
            if self.lookup(n).is_none() {
                if let Some((addr, Some(t), _)) = self.cx.globals.get(&(self.cx.mid, n.clone())).cloned() {
                    // a function changes a top-level variable: work on a copy of it, then store it
                    let (l, _) = self.named(n, &[]).unwrap();
                    self.mirror.insert(l, (Place::Fixed(addr), t.clone()));
                    self.scopes.push(HashMap::new());
                    self.bind(n, l, t, true);
                    let r = self.assign_to(e, root, target, op, value);
                    self.scopes.pop();
                    self.mirror.remove(&l);
                    return r;
                }
            }
        }
        // `x += v` is `x = x + v`
        let plain = op == "=";
        let combined = |cx: &mut Cx, cur: &Expr| -> Rc<Expr> {
            cx.keep(Expr::new(E::Binary(op[..op.len() - 1].to_string(), Box::new(cur.clone()), Box::new(value.clone())), e.line, e.col))
        };
        let whole = if plain { self.cx.keep(value.clone()) } else { combined(self.cx, target) };
        match &target.k {
            E::Name(n) => {
                let Some((l, t, _)) = self.lookup(n) else { return self.cx.unsupported(target.line, target.col, "this name") };
                if let (Ty::List(item), Some(new)) = (&t, lower::appended(n, op, value)) {
                    if item.has_value() {
                        self.append(l, &t, item, new)?;
                        return Ok(Ty::None);
                    }
                }
                self.gen_as(&whole, &t)?;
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
                let (v, _) = self.gen_local(&whole, Some(&ft))?;
                self.check_refines(&refines, v, &ft, &format!("field '{}'", f), e.line, e.col)?;
                // records are values: change a copy
                let size = (8 * fields.len()).max(8) as i32;
                self.alloc(size as u32);
                let p = self.temp(&Ty::Int);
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
                // the item now there, for `xs[i] += v`: a name only the combined value uses
                let current = Expr::new(E::Name("\u{0}item".into()), target.line, target.col);
                match &t {
                    Ty::List(item) => {
                        let item = (**item).clone();
                        let (i, v);
                        if plain {
                            // the value first (as native code does), then the index
                            v = self.gen_local(value, Some(&item))?.0;
                            let (ix, _) = self.gen_local(idx, Some(&Ty::Int))?;
                            i = self.checked_index(l, ix, target, false);
                        } else {
                            let (ix, _) = self.gen_local(idx, Some(&Ty::Int))?;
                            i = self.checked_index(l, ix, target, true);
                            let cur = self.local(&item);
                            self.list_get(l, i, &item);
                            self.set(cur);
                            let whole = combined(self.cx, &current);
                            v = self.with_item(cur, &item, &whole)?;
                        }
                        if !self.hoisted.contains_key(&l) {
                            self.unshare(l, &t);
                        }
                        self.get(v);
                        self.list_set(l, i, &item);
                        Ok(Ty::None)
                    }
                    Ty::Map(kt, vt) => {
                        let (kt, vt) = ((**kt).clone(), (**vt).clone());
                        let (k, _) = self.gen_local(idx, Some(&kt))?;
                        let v = if plain {
                            self.gen_local(value, Some(&vt))?.0
                        } else {
                            let cur = self.local(&vt);
                            self.map_get(l, k, &kt, &vt, target);
                            self.set(cur);
                            let whole = combined(self.cx, &current);
                            self.with_item(cur, &vt, &whole)?
                        };
                        self.unshare(l, &t);
                        self.map_put(l, k, &kt, v, &vt);
                        Ok(Ty::None)
                    }
                    _ => self.cx.unsupported(target.line, target.col, "assigning into this"),
                }
            }
            _ => self.cx.unsupported(target.line, target.col, "assigning into this"),
        }
    }

    /// `xs = xs + [a, ...]`: add to the list in variable l itself, unless something else can see
    /// it. A full one is replaced by one twice as big.
    fn append(&mut self, l: u32, t: &Ty, item: &Ty, new: &[Expr]) -> R<()> {
        let mut vals = vec![];
        for x in new {
            vals.push(self.gen_local(x, Some(item))?.0);
        }
        self.unshare(l, t);
        let n = self.temp(&Ty::Int);
        for v in vals {
            self.list_len(l);
            self.tee(n);
            // the capacity: the second word holds 2 * capacity + (1 for one-byte items)
            self.get(l);
            self.addr();
            self.ops(&[0x28, 0x02, LIST_INFO as u8, 0x41, 1, 0x76, 0xad]);
            self.op(0x59);
            self.begin(0x04, &Ty::None);
            self.get(l);
            self.i32c(if item.is_ptr() { SCAN } else { ATOMIC });
            self.host("list_grow");
            self.set(l);
            self.end();
            self.get(v);
            self.list_set(l, n, item);
            self.get(l);
            self.addr();
            self.get(n);
            self.i64c(1);
            self.op(0x7c);
            self.i64_store(LIST_LEN);
        }
        Ok(())
    }

    /// Compile `value`, in which the name "\0item" is local cur, into a new local.
    fn with_item(&mut self, cur: u32, t: &Ty, value: &Expr) -> R<u32> {
        self.scopes.push(HashMap::new());
        self.bind("\u{0}item", cur, t.clone(), false);
        let v = self.gen_local(value, Some(t))?.0;
        self.scopes.pop();
        Ok(v)
    }

    /// Compile these, one of which never gives a value (reading an item of `[]` fails).
    fn never(&mut self, args: &[&Expr]) -> R<Ty> {
        for a in args {
            let t = self.gen(a, None)?;
            if t.has_value() {
                self.drop_();
            }
        }
        self.op(0x00);
        Ok(Ty::Never)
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
        if lt == Ty::Never || rt == Ty::Never {
            // an item of `[]`: reading it fails
            self.never(&[l, r])?;
            return Ok(if matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=") { Ty::Bool } else { Ty::Never });
        }
        if (op == "==" || op == "!=") && (only_none(&lt) || only_none(&rt)) {
            // x == none
            let (tested, both) = (only_none(&lt) as usize, only_none(&lt) && only_none(&rt));
            for (i, a) in [l, r].into_iter().enumerate() {
                let t = self.gen(a, None)?;
                if i == tested && !both && matches!(t, Ty::Opt(_)) {
                    self.op(0x50);
                    continue;
                }
                if t.has_value() {
                    self.drop_();
                }
                if i == tested {
                    self.i32c(both as i32); // a plain value is never none
                }
            }
            if op == "!=" {
                self.op(0x45);
            }
            return Ok(Ty::Bool);
        }
        if lt == Ty::Str && rt == Ty::Str {
            self.pair(l, &lt, r, &rt)?;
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
            self.concat(&[a, b], &t.item());
            return Ok(t);
        }
        if !(lt.is_num() && rt.is_num()) {
            let t = join(&lt, &rt);
            if t.has_value() && !t.is_num() && matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=") {
                // structured values: the host compares them
                self.pair(l, &t, r, &t)?; // (their bits as they are: only numbers and bools need converting)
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
                        self.get(b);
                        self.host("fmod");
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
            "+" | "-" if matches!(r.k, E::Lit(Lit::Int(_))) => {
                // adding a constant (>= 0) overflows when the result is on its other side
                let E::Lit(Lit::Int(k)) = r.k else { unreachable!() };
                let (a, res) = (self.temp(&Ty::Int), self.temp(&Ty::Int));
                self.drop_();
                self.tee(a);
                self.i64c(k as i64);
                self.op(if op == "+" { 0x7c } else { 0x7d });
                self.tee(res);
                self.get(a);
                self.op(if op == "+" { 0x53 } else { 0x55 });
                let msg = self.overflow_msg(e);
                self.fail_if(msg);
                self.get(res);
                Ok(Ty::Int)
            }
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
                // both fit in 32 bits: it can't overflow. Otherwise, it did when
                // a == -1 and b == MIN, or a != 0 and res / a != b
                self.get(a);
                self.i64c(1 << 31);
                self.op(0x7c);
                self.get(b);
                self.i64c(1 << 31);
                self.op(0x7c);
                self.op(0x84);
                self.i64c(32);
                self.op(0x88);
                self.op(0x50);
                self.op(0x45);
                self.begin(0x04, &Ty::None);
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
    fn concat(&mut self, lists: &[u32], item: &Ty) {
        let n = self.local(&Ty::Int);
        self.i64c(0);
        for l in lists {
            self.list_len(*l);
            self.op(0x7c);
        }
        self.set(n);
        let out = self.new_list_local(n, item);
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
            self.scale(item);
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
        let (list, item) = match &it {
            Ty::List(item) => (self.gen_local(iter, None)?.0, (**item).clone()),
            Ty::Str | Ty::Map(..) => {
                self.gen(iter, None)?;
                self.host(if it == Ty::Str { "chars" } else { "map_items" });
                let l = self.ptr();
                self.set(l);
                match &it {
                    Ty::Map(k, v) => (l, Ty::Tuple(vec![(**k).clone(), (**v).clone()])),
                    _ => (l, Ty::Str),
                }
            }
            _ => return self.cx.unsupported(iter.line, iter.col, "looping over this"),
        };
        let hoisted = self.hoist(&[body], &pat_binds(pat));
        self.each(list, &item, &mut |fb, x, _| {
            fb.scopes.push(HashMap::new());
            fb.bind_pat(pat, x, &item, false)?;
            fb.loop_body(body, fb.depth - 2)?;
            fb.scopes.pop();
            Ok(())
        })?;
        self.unhoist(hoisted);
        Ok(Ty::None)
    }

    /// A loop's body, in a block of its own that `continue` leaves. `exit` is the depth of the
    /// block around the loop, for `break`.
    fn loop_body(&mut self, body: &Expr, exit: u32) -> R<()> {
        let next = self.depth;
        self.begin(0x02, &Ty::None);
        self.loops.push((exit, next));
        self.gen_as(body, &Ty::None)?;
        self.loops.pop();
        self.end();
        Ok(())
    }

    fn for_range(&mut self, pat: &Pat, iter: &Expr, args: &[&Expr], body: &Expr) -> R<Ty> {
        let (i, end, step) = (self.local(&Ty::Int), self.local(&Ty::Int), self.local(&Ty::Int));
        self.range_args(args, i, end, step, iter)?;
        let up = args.len() < 3; // the step is 1
        let hoisted = self.hoist(&[body], &pat_binds(pat));
        self.begin(0x02, &Ty::None);
        self.begin(0x03, &Ty::None);
        let before = self.loop_start();
        if up {
            self.get(i);
            self.get(end);
            self.op(0x59);
        } else {
            self.range_done(i, end, step);
        }
        self.br_if(1);
        self.scopes.push(HashMap::new());
        let x = self.temp(&Ty::Int);
        self.get(i);
        self.set(x);
        self.bind_pat(pat, x, &Ty::Int, false)?;
        self.loop_body(body, self.depth - 2)?;
        self.scopes.pop();
        self.get(i);
        self.get(step);
        self.op(0x7c);
        self.set(i);
        self.loop_end(before);
        self.br(0);
        self.end();
        self.end();
        self.unhoist(hoisted);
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
                    // a `var` can get another value; a `let` stays part of the tuple
                    let x = if mutable { self.local(it) } else { self.temp(it) };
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
            (_, Ty::Never) => {
                // an item of `[]`: this never runs
                for n in pat_binds(pat) {
                    self.bind(&n, v, Ty::Never, mutable);
                }
                Ok(())
            }
            _ => self.cx.unsupported(pat.line, pat.col, "this pattern"),
        }
    }

    fn check_refines(&mut self, refines: &[Refine], v: u32, t: &Ty, what: &str, line: usize, col: usize) -> R<()> {
        for r in refines {
            self.check_refine(r, &r.path, v, t, what, line, col)?;
        }
        Ok(())
    }

    /// Check one rule on the parts of v (a local) that `path` leads to.
    #[allow(clippy::too_many_arguments)]
    fn check_refine(&mut self, r: &Refine, path: &[Step], v: u32, t: &Ty, what: &str, line: usize, col: usize) -> R<()> {
        let Some((step, rest)) = path.split_first() else {
            let msg = self.cx.msg(
                line,
                col,
                "E0303",
                &format!("{}: \u{1} is not a valid {} (needs `{}`)", what, r.alias, r.text),
                Some(format!("{} is defined as `{} where {}`", r.alias, r.base, r.text)),
            );
            self.elsewhere(r.module, vec![("it".to_string(), v, t.clone())], |fb| fb.gen_as(&r.expr, &Ty::Bool).map(|_| ()))?;
            self.op(0x45);
            self.fail_if_values(msg, &[(v, t.clone())]);
            return Ok(());
        };
        // (offset of the part, its type, the condition it's there)
        let (offset, part) = match (step, t) {
            (Step::Item, Ty::List(x)) => {
                return self.each(v, &x.clone(), &mut |fb, y, _| fb.check_refine(r, rest, y, x, what, line, col));
            }
            (Step::Key, Ty::Map(x, _)) | (Step::Val, Ty::Map(_, x)) => {
                self.get(v);
                self.i32c(x.width());
                self.host(if matches!(step, Step::Key) { "map_keys" } else { "map_values" });
                let l = self.ptr();
                self.set(l);
                return self.each(l, &x.clone(), &mut |fb, y, _| fb.check_refine(r, rest, y, x, what, line, col));
            }
            (Step::Some, Ty::Opt(x)) => (0, x),
            (Step::Tag(0), Ty::Res(x, _)) | (Step::Tag(_), Ty::Res(_, x)) => (8, x),
            (Step::Field(i), Ty::Tuple(ts)) => (8 * *i as u32, &Box::new(ts[*i].clone())),
            _ => return self.cx.unsupported(line, col, "a refinement type here"),
        };
        match step {
            Step::Some => {
                self.get(v);
                self.i64c(0);
                self.op(0x52);
            }
            Step::Tag(k) => {
                self.get(v);
                self.addr();
                self.i64_load(0);
                self.i64c(*k);
                self.op(0x51);
            }
            _ => self.i32c(1),
        }
        self.begin(0x04, &Ty::None);
        let y = self.temp(part);
        self.get(v);
        self.addr();
        self.load_slot(part, offset);
        self.set(y);
        self.check_refine(r, rest, y, part, what, line, col)?;
        self.end();
        Ok(())
    }

    /// Compile code of another module (a contract, a refinement rule), which sees only these
    /// names besides that module's.
    fn elsewhere<X>(&mut self, module: usize, names: Vec<(String, u32, Ty)>, f: impl FnOnce(&mut Self) -> R<X>) -> R<X> {
        let scope = names.into_iter().map(|(n, l, t)| (n, (l, t, false))).collect();
        let scopes = std::mem::replace(&mut self.scopes, vec![scope]);
        let mid = std::mem::replace(&mut self.cx.mid, module);
        let r = f(self);
        self.scopes = scopes;
        self.cx.mid = mid;
        r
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
        self.alloc(size as u32);
        let p = self.temp(&Ty::Int);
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
            if ft.is_container() {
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
        if st == Ty::Never {
            return self.never(&[subject]);
        }
        let t = match want {
            Some(w) => w.clone(),
            None => {
                let mut t = Ty::Never;
                for (i, (pat, body)) in arms.iter().enumerate() {
                    let at = arm_type(&st, arms, i);
                    let bt = self.dry_run(|fb| {
                        fb.scopes.push(HashMap::new());
                        let pv = fb.temp(&at);
                        fb.test_pat(pat, pv, &at)?;
                        fb.type_of(body)
                    })?;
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
                let pv = self.temp(&at);
                if at != Ty::Never {
                    self.get(v);
                    self.addr();
                    self.load_slot(&at, 0);
                    self.set(pv);
                }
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
        if *t == Ty::Never {
            self.bind_pat(pat, v, t, false)?;
            self.i32c(1);
            return Ok(());
        }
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
                    let x = self.temp(&item);
                    let idx = self.temp(&Ty::Int);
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
                        let tail = self.list_slice(v, from, to, &item);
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
                        let x = self.temp(&ft);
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
            let x = self.temp(ft);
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
                if leaves(body) {
                    self.scopes.pop();
                    return self.cx.unsupported(f.line, f.col, "`return` or `?` inside a lambda");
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
            E::Name(n) => {
                // a function by name: call it on the values, under names only this call uses,
                // with errors reported at the pipeline
                let (line, col) = self.sites.last().copied().unwrap_or((f.line, f.col));
                let at = self.cx.keep(Expr::new(E::Name(n.clone()), line, col));
                self.scopes.push(HashMap::new());
                let mut names = vec![];
                for (i, (l, t)) in args.iter().enumerate() {
                    let name = format!("\u{0}arg{}", i);
                    self.bind(&name, *l, t.clone(), false);
                    names.push(self.cx.keep(Expr::new(E::Name(name), line, col)));
                }
                let srcs: Vec<&Expr> = names.iter().map(|e| e.as_ref()).collect();
                self.in_lambda += 1;
                let r = self.call_named(n, &srcs, &[], want, &at);
                self.in_lambda -= 1;
                self.scopes.pop();
                self.wanted(r?, want, f)
            }
            _ => {
                // a function computed by an expression: `xs | map adder(1)`
                let Ty::Fn(ps, ret) = self.type_of(f)? else { return self.cx.unsupported(f.line, f.col, "this function value") };
                let (fl, _) = self.gen_local(f, None)?;
                let (line, col) = self.sites.last().copied().unwrap_or((f.line, f.col));
                let r = self.call_value(fl, &ps, &ret, args, line, col, f)?;
                self.wanted(r, want, f)
            }
        }
    }

    fn wanted(&mut self, t: Ty, want: Option<&Ty>, e: &Expr) -> R<Ty> {
        match want {
            Some(w) => {
                self.coerce(&t, w, e)?;
                Ok(w.clone())
            }
            None => Ok(t),
        }
    }

    /// The type a lambda gives for arguments of these types.
    fn apply_type(&mut self, f: &Expr, args: &[Ty]) -> R<Ty> {
        let errors = self.cx.errors.len();
        let r = self.dry_run(|fb| {
            let ls: Vec<(u32, Ty)> = args.iter().map(|t| (fb.local(t), t.clone())).collect();
            fb.apply(f, &ls, None)
        });
        if r.is_err() && args.contains(&Ty::Never) {
            // for the items of `[]`: this code never runs
            self.cx.errors.truncate(errors);
            return Ok(Ty::Never);
        }
        r.map(held)
    }

    // ----- function values -----

    /// A new closure for the function at table index `slot`, holding `caps`; leaves its address.
    fn closure(&mut self, slot: u32, name: &str, caps: &[(u32, Ty)]) {
        let (code, label) = (self.temp(&Ty::Int), self.temp(&Ty::Int));
        self.i64c(slot as i64);
        self.set(code);
        let s = self.cx.string(name);
        self.i64c(s);
        self.set(label);
        let mut vals = vec![(code, Ty::Int), (label, Ty::Str)];
        vals.extend(caps.iter().cloned());
        self.new_obj(None, &vals);
    }

    fn pend(&mut self, p: Pending) -> u32 {
        if self.scratch > 0 {
            return 0; // only looking for a type
        }
        self.cx.pending.push(Rc::new(p));
        self.cx.pending.len() as u32 - 1
    }

    /// A lambda as a value of type `(ps) -> ret`. Its body is compiled later as a function of
    /// its own; the variables it uses from around it are copied into the closure.
    fn make_lambda(&mut self, params: &[String], body: &Expr, ps: &[Ty], ret: &Ty, e: &Expr) -> R<Ty> {
        if let [Ty::Tuple(ts)] = ps {
            if params.len() > 1 && ts.len() == params.len() {
                // `(a, b) -> body` for a function of one tuple: `t -> match t (a, b) -> body`
                let (l, c) = (e.line, e.col);
                let pat = Pat { k: P::Tuple(params.iter().map(|n| Pat { k: P::Bind(n.clone()), line: l, col: c }).collect()), line: l, col: c };
                let subject = Box::new(Expr::new(E::Name("%tuple".into()), l, c));
                let unpacked = self.cx.keep(Expr::new(E::Match(subject, vec![(pat, body.clone())]), l, c));
                return self.make_lambda(&["%tuple".to_string()], &unpacked, ps, ret, e);
            }
        }
        if params.len() != ps.len() {
            return self.cx.unsupported(e.line, e.col, "a lambda with this many parameters here");
        }
        if leaves(body) {
            return self.cx.unsupported(e.line, e.col, "`return` or `?` inside a lambda");
        }
        let mut used: Vec<String> = vec![];
        body.walk(&mut |n: &Expr| match &n.k {
            E::Name(x) if !params.contains(x) && !used.contains(x) => used.push(x.clone()),
            _ => {}
        });
        let mut caps: Vec<(String, u32, Ty, Cap)> = vec![];
        for x in used {
            let Some((l, t, mutable)) = self.lookup(&x) else { continue };
            match self.mirror.get(&l) {
                Some((Place::Fixed(_), _)) => continue, // it reads the shared variable itself
                Some((Place::Cell(p, changed), _)) => {
                    caps.push((x, *p, t, Cap::Cell(*changed)));
                    continue;
                }
                None => {}
            }
            if mutable && !lower::var_copy_ok(&self.root, &x, e, body) {
                let mut err = JabrError::new(
                    format!("the WebAssembly backend doesn't support a lambda that uses `var {}` when the variable changes after the lambda is made (or the lambda changes it) yet", x),
                    e.line,
                    e.col,
                    "E0801",
                )
                .with_fix(Some(format!("copy it first: `let {0}_now = {0}`, and use that in the lambda", x)));
                err.file = Some(self.cx.file());
                self.cx.errors.push(err);
                return Err(());
            }
            if t.is_container() {
                self.get(l);
                self.mark_shared(); // now two names see it
            }
            caps.push((x, l, t, Cap::Copy));
        }
        let body = self.cx.keep(body.clone());
        let slot = self.pend(Pending {
            module: self.cx.mid,
            params: params.iter().cloned().zip(ps.iter().cloned()).collect(),
            ret: ret.clone(),
            caps: caps.iter().map(|(n, _, t, how)| (n.clone(), t.clone(), *how)).collect(),
            body: Ok(body),
        });
        let vals: Vec<(u32, Ty)> = caps.into_iter().map(|(_, l, t, how)| (l, if how == Cap::Copy { t } else { Ty::Str })).collect();
        self.closure(slot, "lambda", &vals);
        Ok(Ty::Fn(ps.to_vec(), Box::new(ret.clone())))
    }

    /// A user function as a value, through a wrapper with the calling convention of closures.
    fn fn_value(&mut self, sig: &Rc<FnSig>, e: &Expr) -> R<Ty> {
        let key = (sig.module, format!("{}{}", sig.def.name, sig.def.inst));
        let slot = match self.cx.wrappers.get(&key) {
            Some(s) => *s,
            None => {
                let params = sig.params.iter().map(|(n, t, _)| (n.clone(), t.clone())).collect();
                let slot = self.pend(Pending { module: sig.module, params, ret: sig.ret.clone(), caps: vec![], body: Err(sig.clone()) });
                if self.scratch == 0 {
                    self.cx.wrappers.insert(key, slot);
                }
                slot
            }
        };
        if sig.params.iter().any(|(_, t, _)| !t.has_value()) {
            return self.cx.unsupported(e.line, e.col, "this function as a value");
        }
        self.closure(slot, &sig.def.name, &[]);
        Ok(Ty::Fn(sig.params.iter().map(|(_, t, _)| t.clone()).collect(), Box::new(sig.ret.clone())))
    }

    fn call_closure(&mut self, f: u32, ps: &[Ty], ret: &Ty, args: &[&Expr], e: &Expr) -> R<Ty> {
        if args.len() != ps.len() {
            return self.cx.unsupported(e.line, e.col, "calling a function value with this many arguments");
        }
        let mut vals = vec![];
        for (a, t) in args.iter().zip(ps) {
            vals.push(self.gen_local(a, Some(t))?);
        }
        self.call_value(f, ps, ret, &vals, e.line, e.col, e)
    }

    /// Call the function value in local f of type `(ps) -> ret` with values in locals.
    #[allow(clippy::too_many_arguments)]
    fn call_value(&mut self, f: u32, ps: &[Ty], ret: &Ty, args: &[(u32, Ty)], line: usize, col: usize, e: &Expr) -> R<Ty> {
        if args.len() != ps.len() {
            return self.cx.unsupported(e.line, e.col, "calling a function value with this many arguments");
        }
        // where the call is, for errors in the contract of the function called
        let site = lower::site_message(self.cx.p, self.cx.mid, line, col);
        let site = self.cx.string(&site);
        self.i64c(site);
        self.global_set(SITE);
        self.get(f);
        for ((l, t), want) in args.iter().zip(ps) {
            self.get(*l);
            self.coerce(t, want, e)?;
        }
        self.get(f);
        self.addr();
        self.i64_load(0);
        self.addr();
        let ti = self.cx.closure_type(ps, ret);
        self.op(0x11);
        uleb(&mut self.code, ti as u64);
        self.op(0x00);
        self.cx.calls.insert((self.node, ANY_CLOSURE));
        self.reload();
        Ok(ret.clone())
    }

    fn call_named(&mut self, n: &str, args: &[&Expr], kwargs: &[(String, Expr)], want: Option<&Ty>, e: &Expr) -> R<Ty> {
        let var = self.lookup(n).map(|(l, t, _)| (Some(l), t));
        let var = var.or_else(|| self.cx.globals.get(&(self.cx.mid, n.to_string())).and_then(|(_, t, _)| Some((None, t.clone()?))));
        if let Some((l, t)) = var {
            let Ty::Fn(ps, ret) = t else { return self.cx.unsupported(e.line, e.col, "calling a variable") };
            let f = match l {
                Some(l) => l,
                None => {
                    let name = self.cx.keep(Expr::new(E::Name(n.to_string()), e.line, e.col));
                    self.gen_local(&name, None)?.0
                }
            };
            return self.call_closure(f, &ps, &ret, args, e);
        }
        if let Some(sig) = self.cx.user_fn(n) {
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
        let mut given = vec![];
        for (src, (_, t, _)) in srcs.iter().zip(sig.params.iter()) {
            given.push(match src {
                Some(src) => Some(self.gen_local(src, Some(t))?.0),
                None => None,
            });
        }
        self.check_effects(effect_bits(&sig.def.effects), &sig.def.name, e);
        let mut vals: Vec<(u32, Ty)> = vec![];
        for (i, l) in given.into_iter().enumerate() {
            let t = sig.params[i].1.clone();
            let l = match (l, &sig.def.params[i].default) {
                (Some(l), _) => l,
                (None, None) => return self.cx.unsupported(e.line, e.col, "this call"),
                (None, Some((x, _))) if lower::constant(x) => self.elsewhere(sig.module, vec![], |fb| fb.gen_local(x, Some(&t)))?.0,
                (None, Some(_)) => {
                    let f = self.part(sig, lower::default_part(i));
                    self.call_code(&f, &vals, e);
                    let l = self.local(&t);
                    self.set(l);
                    l
                }
            };
            vals.push((l, t));
            self.check_arg(sig, i, l, e)?;
        }
        self.call_sig(sig, vals, e)
    }

    /// Call a user function with arguments in locals (already of the parameter types).
    fn call_sig(&mut self, sig: &Rc<FnSig>, vals: Vec<(u32, Ty)>, e: &Expr) -> R<Ty> {
        let def = sig.def.clone();
        // `requires`, checked at the call (as native code does)
        let names: Vec<String> = sig.params.iter().map(|(pn, _, _)| pn.clone()).collect();
        for (k, (expr, text)) in def.requires.iter().enumerate() {
            if lower::plain(self.cx.p, sig.module, expr) {
                let scope = names.iter().zip(&vals).map(|(n, (l, t))| (n.clone(), *l, t.clone())).collect();
                self.elsewhere(sig.module, scope, |fb| fb.gen_as(expr, &Ty::Bool).map(|_| ()))?;
            } else {
                let f = self.part(sig, lower::requires_part(k));
                self.call_code(&f, &vals, e);
            }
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
        self.call_code(sig, &vals, e);
        Ok(sig.ret.clone())
    }

    /// A part of a function that is compiled on its own.
    fn part(&self, sig: &FnSig, part: String) -> Rc<FnSig> {
        self.cx.fns[&(sig.module, format!("{}{}{}", sig.def.name, sig.def.inst, part))].clone()
    }

    /// Run a function's code: everything else a call checks is done.
    fn call_code(&mut self, sig: &FnSig, vals: &[(u32, Ty)], e: &Expr) {
        let def = sig.def.clone();
        for (l, _) in vals {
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
        self.cx.calls.insert((self.node, sig.index));
        let before = self.cx.track_effects.then(|| self.set_running(&def));
        self.call(sig.index);
        if let Some(l) = before {
            self.get(l);
            self.global_set(RUNNING);
        }
        self.ops(&[0x23, 0x01]);
        self.i32c(1);
        self.op(0x6b);
        self.ops(&[0x24, 0x01]);
        self.reload();
    }

    /// A list argument, compiled into a local; returns it and the item type.
    fn list_arg(&mut self, a: &Expr, name: &str) -> R<(u32, Ty)> {
        let t = self.type_of(a)?;
        let Ty::List(item) = &t else { return self.cx.unsupported(a.line, a.col, &format!("{} on this value", name)) };
        let item = (**item).clone();
        if let (E::Name(n), true) = (&a.k, !lower::TAKES_FN.contains(&name)) {
            // these only read the list: nothing else gets to see it
            // (the other arguments aren't known here: they could change it)
            let named = if self.changeable(n) { None } else { self.named(n, &[]) };
            if let Some((l, _)) = named {
                return Ok((l, item));
            }
        }
        let (l, _) = self.gen_local(a, Some(&t))?;
        Ok((l, item))
    }

    /// Compile a function's keys for the items of a list, into a new list (in a local).
    fn keys_by(&mut self, l: u32, item: &Ty, f: &Expr) -> R<(u32, Ty)> {
        let kt = self.apply_type(f, &[item.clone()])?;
        if !kt.has_value() {
            return self.cx.unsupported(f.line, f.col, "a key that is none");
        }
        let len = self.len_local(l);
        let keys = self.new_list_local(len, &kt);
        self.each(l, item, &mut |fb, x, i| {
            fb.apply(f, &[(x, item.clone())], Some(&kt))?;
            fb.list_set(keys, i, &kt);
            Ok(())
        })?;
        Ok((keys, kt))
    }

    /// The builtins on maps, when the first argument is one.
    fn map_builtin(&mut self, n: &str, args: &[&Expr], kt: &Ty, vt: &Ty, e: &Expr) -> R<Ty> {
        // `{}`: what it will hold is what it's asked about
        let (mut k, mut v) = (kt.clone(), vt.clone());
        if args.len() > 1 {
            k = filled(&k, &self.type_of(args[1])?);
        }
        if args.len() > 2 {
            v = filled(&v, &self.type_of(args[2])?);
        }
        let (kt, vt) = (&k, &v);
        let mt = Ty::Map(Box::new(kt.clone()), Box::new(vt.clone()));
        let m = match &args[0].k {
            E::Name(x) => match self.named(x, &args[1..]) {
                Some((l, _)) => l,
                None => self.gen_local(args[0], Some(&mt))?.0,
            },
            _ => self.gen_local(args[0], Some(&mt))?.0,
        };
        match (n, args.len()) {
            ("len" | "is_empty", 1) => {
                self.list_len(m); // (at the same place as a list's)
                if n == "len" {
                    return Ok(Ty::Int);
                }
                self.op(0x50);
                Ok(Ty::Bool)
            }
            ("keys" | "values", 1) => {
                let t = if n == "keys" { kt } else { vt };
                self.get(m);
                self.i32c(t.width());
                self.host(if n == "keys" { "map_keys" } else { "map_values" });
                Ok(Ty::list(t.clone()))
            }
            ("items", 1) => {
                self.get(m);
                self.host("map_items");
                Ok(Ty::list(Ty::Tuple(vec![kt.clone(), vt.clone()])))
            }
            ("contains", 2) => {
                let (k, _) = self.gen_local(args[1], Some(kt))?;
                self.map_find(m, k, kt);
                self.i32c(0);
                self.op(0x4e);
                Ok(Ty::Bool)
            }
            ("get", 2) => {
                let (k, _) = self.gen_local(args[1], Some(kt))?;
                let i = self.local_vt(I32);
                self.map_find(m, k, kt);
                self.tee(i);
                self.i32c(0);
                self.op(0x48);
                self.begin(0x04, &Ty::Int);
                self.i64c(0);
                self.else_();
                self.get(m);
                self.get(i);
                self.host("map_val");
                self.from_bits(vt);
                if vt.has_value() {
                    let v = self.temp(vt);
                    self.set(v);
                    self.some(v, vt);
                } else {
                    self.op(0x00); // there's never a value
                }
                self.end();
                Ok(Ty::opt(vt.clone()))
            }
            ("put", 3) | ("remove", 2) => {
                // these give a new map; the original is unchanged
                let (k, _) = self.gen_local(args[1], Some(kt))?;
                let v = if n == "put" { self.gen_local(args[2], Some(vt))?.0 } else { 0 };
                self.get(m);
                self.host("map_copy");
                let copy = self.ptr();
                self.set(copy);
                if n == "put" {
                    self.map_put(copy, k, kt, v, vt);
                } else {
                    self.get(copy);
                    self.get(k);
                    self.to_bits(kt);
                    let d = self.cx.desc(kt);
                    self.i32c(d as i32);
                    self.host("map_remove");
                }
                self.get(copy);
                Ok(mt)
            }
            _ => self.cx.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", n)),
        }
    }

    fn builtin(&mut self, n: &str, args: &[&Expr], want: Option<&Ty>, e: &Expr) -> R<Ty> {
        self.sites.push((e.line, e.col));
        let r = self.builtin_call(n, args, want, e);
        self.sites.pop();
        r
    }

    fn builtin_call(&mut self, n: &str, args: &[&Expr], want: Option<&Ty>, e: &Expr) -> R<Ty> {
        if matches!(n, "keys" | "values" | "items" | "len" | "is_empty" | "contains" | "get" | "put" | "remove") && !args.is_empty() {
            if let Ty::Map(kt, vt) = self.type_of(args[0])? {
                return self.map_builtin(n, args, &kt, &vt, e);
            }
        }
        if matches!(n, "sum" | "max" | "min" | "flat" | "somes" | "contains" | "where" | "find" | "sort_by" | "sort_desc_by" | "unique" | "sort" | "sort_desc" | "reverse" | "group_by" | "count_by") && !args.is_empty() && self.type_of(args[0])? == Ty::list(Ty::Never) {
            // `[]`, whose item type is never known
            for a in args.iter().take(if lower::TAKES_FN.contains(&n) { 1 } else { 2 }) {
                let t = self.gen(a, None)?;
                if t.has_value() {
                    self.drop_();
                }
            }
            return match n {
                "sum" => {
                    self.i64c(0);
                    Ok(Ty::Int)
                }
                "contains" => {
                    self.i32c(0);
                    Ok(Ty::Bool)
                }
                "find" => {
                    self.i64c(0);
                    Ok(Ty::opt(Ty::Never))
                }
                "group_by" | "count_by" => {
                    let kt = match args.get(1) {
                        Some(f) => self.apply_type(f, &[Ty::Never])?,
                        None => Ty::Never,
                    };
                    self.host("map_new");
                    Ok(Ty::Map(Box::new(kt), Box::new(if n == "count_by" { Ty::Int } else { Ty::list(Ty::Never) })))
                }
                "max" | "min" => {
                    let msg = self.cx.msg(e.line, e.col, "E0420", &format!("{} of an empty list", n), Some(format!("check `xs.is_empty` before calling {}", n)));
                    self.fail_now(msg, &[]);
                    Ok(Ty::Never)
                }
                _ => self.gen_list(&[], None),
            };
        }
        let types: Vec<Ty> = match n {
            // lambdas can't be typed on their own: only the plain arguments
            _ if lower::TAKES_FN.contains(&n) => vec![],
            _ => args.iter().map(|a| self.type_of(a)).collect::<R<Vec<_>>>()?,
        };
        if types.contains(&Ty::Never) && !matches!(n, "print" | "panic" | "assert") {
            return self.never(args);
        }
        if lower::TAKES_FN.contains(&n) && !args.is_empty() && self.type_of(args[0])? == Ty::Never {
            return self.never(&args[..1]);
        }
        let t0 = types.first().cloned().unwrap_or(Ty::Never);
        match (n, args.len()) {
            ("count_by", 1 | 2) | ("group_by", 2) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let (keys, kt) = if args.len() == 2 { self.keys_by(l, &item, args[1])? } else { (l, item.clone()) };
                if n == "group_by" {
                    self.get(l);
                }
                self.get(keys);
                let d = self.cx.desc(&kt);
                self.i32c(d as i32);
                self.host(n);
                Ok(Ty::Map(Box::new(kt), Box::new(if n == "count_by" { Ty::Int } else { Ty::list(item) })))
            }
            ("to_map", 1) => {
                let (l, item) = self.list_arg(args[0], n)?;
                let (kt, vt) = match &item {
                    Ty::Tuple(ts) if ts.len() == 2 => (ts[0].clone(), ts[1].clone()),
                    Ty::Never => (Ty::Never, Ty::Never),
                    _ => return self.cx.unsupported(e.line, e.col, "to_map on this value"),
                };
                self.get(l);
                let d = self.cx.desc(&kt);
                self.i32c(d as i32);
                self.host("to_map");
                Ok(Ty::Map(Box::new(kt), Box::new(vt)))
            }
            ("print", _) => {
                // everything is evaluated before anything is printed
                let mut vals = vec![];
                for a in args {
                    let t = self.gen(a, None)?;
                    let l = self.local(&t);
                    if t.has_value() {
                        self.set(l);
                    }
                    vals.push((l, t));
                }
                self.check_effects(effect_bits(builtin_effects(n)), n, e);
                for (i, (l, t)) in vals.into_iter().enumerate() {
                    if i > 0 {
                        self.host("print_sep");
                    }
                    if t.has_value() {
                        self.get(l);
                    }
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
                        self.drop_();
                        let msg = self.cx.msg(e.line, e.col, "E0709", "can't convert a bool to int", None);
                        self.fail_now(msg, &[]);
                        return Ok(Ty::Never);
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
            ("type_of", 1) => {
                fn kind(t: &Ty) -> String {
                    match t {
                        Ty::List(_) => "list".into(),
                        Ty::Map(..) => "map".into(),
                        Ty::Tuple(_) => "tuple".into(),
                        Ty::Fn(..) => "fn".into(),
                        Ty::Res(..) => "result".into(),
                        Ty::Opt(x) => kind(x),
                        Ty::None | Ty::Never => "none".into(),
                        _ => t.show(),
                    }
                }
                let t = self.gen(args[0], None)?;
                let v = self.temp(&t);
                if t.has_value() {
                    self.set(v);
                }
                let text = self.cx.string(&kind(&t));
                self.i64c(text);
                if matches!(t, Ty::Opt(_)) {
                    let none = self.cx.string("none");
                    self.i64c(none);
                    self.get(v);
                    self.i64c(0);
                    self.op(0x52);
                    self.op(0x1b);
                }
                Ok(Ty::Str)
            }
            ("now" | "random", 0) => {
                self.check_effects(effect_bits(builtin_effects(n)), n, e);
                self.host(n);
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
                    let v = self.local(&Ty::Int);
                    self.tee(v);
                    self.i64c(0);
                    self.op(0x53);
                    let fix = Some("use a float for a fraction: pow(float(b), e)".into());
                    let msg = self.cx.msg(e.line, e.col, "E0420", "pow of whole numbers needs an exponent of 0 or more", fix);
                    self.fail_if(msg);
                    self.get(v);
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
                let out = self.new_list_local(n, &Ty::Int);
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
                let found = self.ptr();
                let out = if n == "where" {
                    let len = self.len_local(l);
                    self.new_list_local(len, &item)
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
                                fb.some(x, &item);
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
                let len = self.len_local(l);
                let out = self.new_list_local(len, &out_item);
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
                let mut t = init_t.clone();
                for _ in 0..2 {
                    let step = self.apply_type(f, &[t.clone(), item.clone()])?;
                    t = join(&t, &step);
                }
                if let (Some(w), true) = (want, has_unknown(&t) || !t.has_value()) {
                    if w.has_value() {
                        t = w.clone(); // `reduce [] ...`
                    }
                }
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
                let (keys, kt) = self.keys_by(l, &item, args[1])?;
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
                let out = if n == "take" { self.list_slice(l, zero, k, &item) } else { self.list_slice(l, k, len, &item) };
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
                if item.has_value() {
                    self.set(x);
                }
                self.some(x, &item);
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
                    if item.has_value() {
                        self.set(x);
                    }
                    self.some(x, &item);
                    self.else_();
                    self.i64c(0);
                    self.end();
                    Ok(Ty::opt(item))
                }
                Ty::Str => {
                    self.pair(args[0], &Ty::Str, args[1], &Ty::Int)?;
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
                    let out = self.new_list_local(len, &item);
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
                let out = self.new_list_local(len, &pair);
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
                let out = self.new_list_local(len, &pair);
                let y = self.temp(&bt);
                self.each(a, &at, &mut |fb, x, i| {
                    fb.get(i);
                    fb.get(len);
                    fb.op(0x59);
                    fb.br_if(1); // out of the loop
                    if bt.has_value() {
                        fb.list_get(b, i, &bt);
                        fb.set(y);
                    }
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
                let out = self.new_list_local(total, &item);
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
                let out = self.new_list_local(len, &item);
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
                    self.pair(args[0], &Ty::Str, args[1], &Ty::Str)?;
                    self.host("str_contains");
                    Ok(Ty::Bool)
                }
                Ty::List(_) => {
                    let (l, item) = self.list_arg(args[0], n)?;
                    // the type that fits the items and the value
                    let t = join(&item, &types[1]);
                    let (l, item) = if t.has_value() && t != item {
                        self.get(l);
                        self.coerce(&Ty::list(item), &Ty::list(t.clone()), e)?;
                        let l = self.ptr();
                        self.set(l);
                        (l, t)
                    } else {
                        (l, item)
                    };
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
                let sep = self.local(&Ty::Str);
                if args.len() == 2 {
                    self.gen_as(args[1], &Ty::Str)?;
                } else {
                    self.i64c(0);
                }
                self.set(sep);
                self.get(l);
                self.get(sep);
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
                self.pair(args[0], &Ty::Str, args[1], &Ty::Str)?;
                let msg = self.cx.msg(e.line, e.col, "E0420", "split separator can't be empty", Some("use `s.chars` to get single characters".into()));
                self.i64c(msg);
                self.host("split");
                Ok(Ty::list(Ty::Str))
            }
            ("replace", 3) => {
                let mut parts = vec![];
                for a in args {
                    parts.push(self.gen_local(a, Some(&Ty::Str))?.0);
                }
                parts.into_iter().for_each(|l| self.get(l));
                self.host("replace");
                Ok(Ty::Str)
            }
            ("starts_with" | "ends_with", 2) => {
                self.pair(args[0], &Ty::Str, args[1], &Ty::Str)?;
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
                // (both arguments are evaluated, as in any call)
                let d = self.local(&t);
                self.gen_as(args[1], &t)?;
                self.set(d);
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
                self.get(d);
                self.else_();
                self.get(v);
                self.addr();
                self.load_slot(&inner, if is_opt { 0 } else { 8 });
                if !inner.has_value() {
                    self.op(0x00); // there's never a value: control doesn't get here
                }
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
            Ty::Map(..) => "map",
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
                let (b, a) = (self.temp(t), self.temp(t));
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
                let (b, a) = (self.temp(t), self.temp(t));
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
        (Ty::Res(a, b), Ty::Res(c, d)) | (Ty::Map(a, b), Ty::Map(c, d)) => same_repr(a, c) && same_repr(b, d),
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
        Ty::Res(a, b) | Ty::Map(a, b) => has_unknown(a) || has_unknown(b),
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

/// Whether control can't reach the end of e (it ends in `return`, `break` or `continue` on every path).
fn always_returns(e: &Expr) -> bool {
    match &e.k {
        E::Return(_) | E::Break | E::Continue => true,
        E::Block(items) => items.last().is_some_and(always_returns),
        E::If(_, t, Some(f)) => always_returns(t) && always_returns(f),
        _ => false,
    }
}

/// Builtins that call a function: compiled as loops with it inlined.

/// Whether code has a `return` or `?`, which would leave the function around a lambda.
fn leaves(e: &Expr) -> bool {
    let mut found = false;
    e.walk(&mut |n: &Expr| found |= matches!(n.k, E::Return(_) | E::Try(_)));
    found
}

/// Does `e` use the list `name` only as `name[i]` or `len(name)`, never as a whole value, in a
/// lambda, or for another variable? `writes` is set if it changes an item.
fn indexed_only(e: &Expr, name: &str, writes: &mut bool) -> bool {
    let is_name = |x: &Expr| matches!(&x.k, E::Name(n) if n == name);
    let mentions = |x: &Expr| {
        let mut found = false;
        x.walk(&mut |n: &Expr| found |= is_name(n));
        found
    };
    match &e.k {
        E::Name(n) => n != name,
        E::Index(o, i) if is_name(o) => indexed_only(i, name, writes),
        E::Call(f, args, _) if args.len() == 1 && is_name(&args[0]) => matches!(&f.k, E::Name(n) if n == "len"),
        E::Attr(o, AttrName::Field(f)) if is_name(o) => f == "len",
        E::Assign(t, _, v) if matches!(&t.k, E::Index(o, _) if is_name(o)) => {
            *writes = true;
            let E::Index(_, i) = &t.k else { unreachable!() };
            indexed_only(i, name, writes) && indexed_only(v, name, writes)
        }
        E::Let(p, ..) | E::For(p, ..) if pat_binds(p).iter().any(|n| n == name) => false,
        E::Lambda(..) if mentions(e) => false,
        E::Match(_, arms) if arms.iter().any(|(p, _)| pat_binds(p).iter().any(|n| n == name)) => false,
        _ => e.children().iter().all(|c| indexed_only(c, name, writes)),
    }
}

fn kind(_: &Expr) -> &'static str {
    "this expression"
}

/// How much shadow stack the program can need: each function once if it can't call itself,
/// `MAX_DEPTH` times the largest frame of those that can.
fn stack_size(calls: &std::collections::HashSet<(u32, u32)>, frames: &[(u32, u32)]) -> u64 {
    let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
    for (a, b) in calls {
        next.entry(*a).or_default().push(*b);
    }
    let recursive = |f: u32| {
        let (mut seen, mut todo) = (std::collections::HashSet::new(), next.get(&f).cloned().unwrap_or_default());
        while let Some(g) = todo.pop() {
            if g == f {
                return true;
            }
            if seen.insert(g) {
                todo.extend(next.get(&g).cloned().unwrap_or_default());
            }
        }
        false
    };
    let once: u64 = frames.iter().map(|(_, slots)| 8 * *slots as u64).sum();
    // (a function value's code calls a function, so twice the depth)
    let deepest = frames.iter().filter(|(f, _)| recursive(*f)).map(|(_, slots)| 8 * *slots as u64).max().unwrap_or(0);
    once + 2 * (MAX_DEPTH as u64 + 2) * deepest + 1024
}

/// Compile the main module (and what it uses from others) to a WebAssembly binary.
pub fn compile(p: &Program, mid: usize) -> Result<Vec<u8>, Vec<JabrError>> {
    build(p, mid, None)
}

/// Compile the main module as a library: as when it's imported, only its `let`s run. The host
/// can call these functions of it: the table has their parameters and results (`fns`), and
/// "fn:NAME" is exported for each (see `Fb::entry`).
pub fn compile_library(p: &Program, mid: usize, fns: &[Rc<FnDef>]) -> Result<Vec<u8>, Vec<JabrError>> {
    build(p, mid, Some(fns))
}

fn build(p: &Program, mid: usize, library: Option<&[Rc<FnDef>]>) -> Result<Vec<u8>, Vec<JabrError>> {
    let m = &p.modules[mid];
    let mut stmts = lower::imported_lets(p, mid);
    let runs = |s: &&Rc<Expr>| library.is_none() || matches!(s.k, E::Let(..));
    stmts.push((mid, m.stmts.iter().filter(runs).map(|s| lower::qualify(p, mid, s)).collect()));
    let has_main = library.is_none() && matches!(m.env.get("main"), Some(Val::UserFn(d, id)) if *id == mid && d.required() == 0);
    let mut seeds = lower::rule_uses(p);
    for (id, ss) in &stmts {
        for s in ss {
            // any name can be a function used as a value
            s.walk(&mut |n: &Expr| {
                if let E::Name(x) = &n.k {
                    seeds.push((*id, x.clone()));
                }
            });
            let mut names = vec![];
            called_names(p, *id, s, &mut names);
            seeds.extend(names.into_iter().map(|n| (*id, n)));
        }
    }
    if has_main {
        seeds.push((mid, "main".into()));
    }
    seeds.extend(library.unwrap_or_default().iter().map(|d| (mid, d.name.clone())));
    let defs = lower::reachable(p, seeds);
    if let Some(e) = lower::endless_copies(p) {
        return Err(vec![e]);
    }
    let globals = lower::shared_globals(p, &stmts, &defs);
    let code: Vec<&Expr> = stmts.iter().flat_map(|(_, ss)| ss).chain(defs.iter().flat_map(|(_, d)| std::iter::once(&d.body).chain(d.requires.iter().chain(&d.ensures).map(|(e, _)| e)))).collect();
    let track_effects = lower::effects_in_values(p, &code);
    let assigned = lower::assigned_globals(&globals, &stmts, &defs);

    let mut cx = Cx {
        p,
        mid,
        fns: HashMap::new(),
        types: IMPORTS.iter().map(|(_, ps, r)| (ps.to_vec(), *r)).collect(),
        pending: vec![],
        wrappers: HashMap::new(),
        keep: vec![],
        calls: Default::default(),
        globals: globals.iter().enumerate().map(|(i, (k, mutable))| (k.clone(), (DATA + 8 * i as u32, None, *mutable))).collect(),
        assigned,
        data_base: DATA + 8 * globals.len() as u32,
        data: vec![],
        strings: HashMap::new(),
        errors: vec![],
        rules: Default::default(),
        descs: vec![],
        desc_index: HashMap::new(),
        track_effects,
    };
    for (k, ((home, name), d)) in defs.iter().enumerate() {
        cx.mid = *home; // types are written in the function's module
        let mut params = vec![];
        let known_errors = cx.errors.len();
        for prm in &d.params {
            if let Ok((t, r)) = cx.resolve(&prm.ty) {
                params.push((prm.name.clone(), t, r));
            }
        }
        let (ret, mut ret_refines) = match &d.ret {
            None => (Ty::None, vec![]),
            Some(r) => cx.resolve(r).unwrap_or((Ty::None, vec![])),
        };
        if lower::is_part(d) {
            ret_refines.clear(); // (the call checks the argument)
            cx.errors.truncate(known_errors); // (the function itself has them)
        }
        cx.fns.insert((*home, name.clone()), Rc::new(FnSig { index: FIRST_USER + k as u32, module: *home, params, ret, ret_refines, def: d.clone() }));
    }
    if !cx.errors.is_empty() {
        return Err(cx.errors);
    }

    // The top level first: it finds the types of the variables functions share.
    let mut frames: Vec<(u32, u32)> = vec![]; // (call graph node, frame slots)
    let root = Rc::new(stmts.iter().flat_map(|(_, ss)| ss.iter().cloned()).collect::<Vec<_>>());
    let top_ti = cx.type_idx(vec![], None);
    let top = {
        let mut fb = Fb::new(&mut cx, &[], ANY_CLOSURE - 1, root.clone());
        fb.top = true;
        let mut at = 0;
        'all: for (id, ss) in &stmts {
            fb.cx.mid = *id;
            fb.scopes.push(HashMap::new()); // each module's top-level names are its own
            for s in &root[at..at + ss.len()] {
                match fb.gen(s, Some(&Ty::None)) {
                    Ok(t) if t.has_value() => fb.drop_(),
                    Ok(_) => {}
                    Err(()) => {
                        if fb.cx.errors.is_empty() {
                            let _ = fb.cx.unsupported::<()>(s.line, s.col, "this statement");
                        }
                        break 'all; // later statements would only report errors that follow from this one
                    }
                }
            }
            at += ss.len();
            fb.scopes.pop();
        }
        fb.cx.mid = mid;
        if has_main {
            let sig = fb.cx.fns[&(mid, "main".to_string())].clone();
            let at = Expr::new(E::Lit(Lit::None), sig.def.line, sig.def.col);
            if fb.call_user(&sig, &[], &[], &at).is_ok_and(|t| t.has_value()) {
                fb.drop_();
            }
        }
        fb.finish()
    };
    frames.push((ANY_CLOSURE - 1, top.2));

    let mut bodies: Vec<(Vec<u8>, Vec<u8>, u32)> = vec![]; // (locals, code, type index)
    for ((home, name), d) in &defs {
        let sig = cx.fns[&(*home, name.clone())].clone();
        cx.mid = *home;
        let ti = cx.type_idx(sig.params.iter().map(|(_, t, _)| t.vt().unwrap_or(I32)).collect(), sig.ret.vt());
        let types: Vec<&Ty> = sig.params.iter().map(|(_, t, _)| t).collect();
        let mut fb = Fb::new(&mut cx, &types, sig.index, Rc::new(vec![d.body.clone()]));
        for (i, (pn, t, _)) in sig.params.iter().enumerate() {
            fb.bind(pn, i as u32, t.clone(), false);
        }
        fb.who = Who::Fn(d.clone());
        if fb.function(&sig).is_err() && fb.cx.errors.is_empty() {
            let _ = fb.cx.unsupported::<()>(d.line, d.col, &format!("something in fn {}", d.name));
        }
        let (locals, code, slots) = fb.finish();
        frames.push((sig.index, slots));
        bodies.push((locals, code, ti));
    }

    // A library's functions, as the host calls them, and checks of the fields it fills in.
    let mut entries: Vec<(String, (Vec<u8>, Vec<u8>, u32))> = vec![];
    let mut table = vec![];
    let mut taken = vec![];
    for d in library.unwrap_or_default() {
        let sig = cx.fns[&(mid, d.name.clone())].clone();
        cx.mid = mid;
        let node = ANY_CLOSURE - 2 - entries.len() as u32;
        let ti = cx.type_idx(std::iter::once(I32).chain(sig.params.iter().map(|(_, t, _)| t.vt().unwrap_or(I32))).collect(), sig.ret.vt());
        let types: Vec<&Ty> = std::iter::once(&Ty::Bool).chain(sig.params.iter().map(|(_, t, _)| t)).collect();
        let mut fb = Fb::new(&mut cx, &types, node, Rc::new(vec![]));
        if fb.entry(&sig).is_err() && fb.cx.errors.is_empty() {
            let _ = fb.cx.unsupported::<()>(d.line, d.col, &format!("calling fn {} from outside", d.name));
        }
        let (locals, code, slots) = fb.finish();
        frames.push((node, slots));
        entries.push((format!("fn:{}", d.name), (locals, code, ti)));
        let params: Vec<String> = sig
            .params
            .iter()
            .zip(&d.params)
            .map(|((n, t, _), prm)| format!("[{}, {}, {}]", crate::error::json_str(n), cx.desc(t), prm.default.is_none() as u8))
            .collect();
        table.push(format!("[{}, [{}], {}]", crate::error::json_str(&d.name), params.join(", "), cx.desc(&sig.ret)));
        taken.extend(sig.params.iter().map(|(_, t, _)| t.clone()));
    }
    let mut seen: Vec<Rc<TypeInfo>> = vec![];
    while let Some(t) = taken.pop() {
        let ti = match t {
            Ty::List(x) | Ty::Opt(x) => {
                taken.push(*x);
                continue;
            }
            Ty::Res(a, b) | Ty::Map(a, b) => {
                taken.extend([*a, *b]);
                continue;
            }
            Ty::Tuple(ts) => {
                taken.extend(ts);
                continue;
            }
            Ty::Named(ti) if !seen.iter().any(|s| Rc::ptr_eq(s, &ti)) => ti,
            _ => continue,
        };
        seen.push(ti.clone());
        let variants: Vec<String> = match &ti.kind {
            TiKind::Sum(vs) => vs.iter().map(|(n, _)| n.clone()).collect(),
            _ => vec![ti.name.clone()],
        };
        // errors are reported where the type is defined
        let line = p.modules[ti.module].items.iter().find_map(|i| match i {
            crate::ast::Item::Type(d) if d.name == ti.name => Some((d.line, d.col)),
            _ => None,
        });
        let (line, col) = line.unwrap_or((1, 1));
        for (k, v) in variants.iter().enumerate() {
            let fields = cx.fields(&ti, v).unwrap_or_default();
            taken.extend(fields.iter().map(|(_, t, _)| t.clone()));
            if fields.iter().all(|(_, _, r)| r.is_empty()) {
                continue;
            }
            cx.mid = ti.module;
            let node = ANY_CLOSURE - 2 - entries.len() as u32;
            let index = cx.type_idx(fields.iter().map(|(_, t, _)| t.vt().unwrap_or(I32)).collect(), None);
            let types: Vec<&Ty> = fields.iter().map(|(_, t, _)| t).collect();
            let mut fb = Fb::new(&mut cx, &types, node, Rc::new(vec![]));
            for (i, (n, t, rules)) in fields.iter().enumerate() {
                let _ = fb.check_refines(rules, i as u32, t, &format!("field '{}' of {}", n, v), line, col);
            }
            let (locals, code, slots) = fb.finish();
            frames.push((node, slots));
            let name = format!("check:{}:{}", cx.desc(&Ty::Named(ti.clone())), k);
            entries.push((name, (locals, code, index)));
        }
    }

    // Lambda bodies and function wrappers (they can make more of them while compiling).
    let mut k = 0;
    while k < cx.pending.len() {
        let pd = cx.pending[k].clone();
        k += 1;
        cx.mid = pd.module;
        let types: Vec<Ty> = pd.params.iter().map(|(_, t)| t.clone()).collect();
        let ti = cx.closure_type(&types, &pd.ret);
        let me = Ty::Fn(vec![], Box::new(Ty::None)); // the closure itself: an address
        let params: Vec<&Ty> = std::iter::once(&me).chain(&types).collect();
        let body = match &pd.body {
            Ok(b) => vec![(**b).clone()],
            Err(_) => vec![],
        };
        let mut fb = Fb::new(&mut cx, &params, ANY_CLOSURE, Rc::new(body));
        fb.who = Who::Caller;
        let res = match &pd.body {
            Err(sig) => {
                // a user function as a value: its contract is checked here, and reported where
                // the value was called
                let at = Expr::new(E::Lit(Lit::None), AT_SITE, 0);
                let args: Vec<(u32, Ty)> = types.iter().enumerate().map(|(i, t)| (i as u32 + 1, t.clone())).collect();
                fb.check_effects(effect_bits(&sig.def.effects), &sig.def.name, &at);
                fb.check_args(sig, &args, &at).and_then(|_| fb.call_sig(sig, args, &at)).map(|_| ())
            }
            Ok(body) => {
                for (i, (n, t, how)) in pd.caps.iter().enumerate() {
                    if let Cap::Cell(changed) = how {
                        let (p, l) = (fb.temp(&Ty::Str), fb.local(t));
                        fb.get(0);
                        fb.addr();
                        fb.load_slot(&Ty::Str, 8 * (i as u32 + 2));
                        fb.set(p);
                        fb.get(p);
                        fb.addr();
                        fb.load_slot(t, 0);
                        fb.set(l);
                        fb.bind(n, l, t.clone(), true);
                        fb.mirror.insert(l, (Place::Cell(p, *changed), t.clone()));
                        continue;
                    }
                    let l = fb.temp(t); // (still in the closure)
                    fb.get(0);
                    fb.addr();
                    fb.load_slot(t, 8 * (i as u32 + 2));
                    fb.set(l);
                    fb.bind(n, l, t.clone(), false);
                }
                for (i, (n, t)) in pd.params.iter().enumerate() {
                    fb.bind(n, i as u32 + 1, t.clone(), false);
                }
                fb.gen_as(body, &pd.ret).map(|_| ())
            }
        };
        if res.is_err() && fb.cx.errors.is_empty() {
            let (l, c) = pd.body.as_ref().map(|b| (b.line, b.col)).unwrap_or((0, 0));
            let _ = fb.cx.unsupported::<()>(l, c, "something in this lambda");
        }
        // (the result is on the stack while the frame is released)
        let (locals, code, slots) = fb.finish();
        frames.push((ANY_CLOSURE, slots));
        bodies.push((locals, code, ti));
    }
    cx.mid = mid;
    if !cx.errors.is_empty() {
        return Err(cx.errors);
    }
    let first_entry = (FIRST_USER as usize + bodies.len()) as u32;
    let (entry_names, entry_bodies): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
    bodies.extend(entry_bodies);
    bodies.push((top.0, top.1, top_ti));

    // the host's table: type descriptors, and where to look for addresses
    let stack_after = |cx: &Cx| (cx.data_base as usize + cx.data.len() + 15) as u64 / 16 * 16;
    let descs = format!("{{\"types\": [{}], \"globals\": [{}, {}], \"heads\": {}, \"fns\": [{}], \"stack\": STACK}}", cx.descs.join(", "), DATA, globals.len(), HEADS, table.join(", "));
    // (its own length moves the stack: write the number padded)
    let start = (stack_after(&cx) + descs.len() as u64 + 32) / 16 * 16;
    let descs_str = cx.string(&descs.replace("STACK", &start.to_string()));
    let stack_bytes = stack_size(&cx.calls, &frames);
    let pages = (start + stack_bytes).div_ceil(65536);
    if pages > 32768 {
        let _ = cx.unsupported::<()>(1, 1, "a recursive function with this many variables");
        return Err(cx.errors);
    }

    // alloc(bytes, kind) -> address: from the free list for the size, or the host
    let alloc_ti = cx.type_idx(vec![I32, I32], Some(I32));
    let mut alloc_code: Vec<u8> = vec![0x23, ALLOCATED, 0x20, 0, 0x6a, 0x24, ALLOCATED]; // allocated += bytes
    alloc_code.extend([0x20, 0, 0x41, 15, 0x6a, 0x41, 4, 0x76, 0x22, 2, 0x41, SMALL as u8, 0x4d, 0x04, 0x40]); // if (c = (bytes + 15) >> 4) <= SMALL
    alloc_code.extend([0x20, 1, 0x41, SMALL as u8 + 1, 0x6c, 0x20, 2, 0x6a, 0x41, 2, 0x74, 0x41, HEADS as u8, 0x6a, 0x22, 3]); // head = HEADS + 4 * (kind * 33 + c)
    alloc_code.extend([0x28, 2, 0, 0x22, 4, 0x04, 0x40]); // if (p = *head)
    alloc_code.extend([0x20, 3, 0x20, 4, 0x28, 2, 0, 0x36, 2, 0, 0x20, 4, 0x0f, 0x0b, 0x0b]); // *head = *p; return p
    alloc_code.extend([0x20, 0, 0x20, 1, 0x10]);
    uleb(&mut alloc_code, import("alloc_slow") as u64);
    alloc_code.push(0x0b);
    let descs_ti = cx.type_idx(vec![], Some(I64));
    let mut descs_code = vec![0x42];
    sleb(&mut descs_code, descs_str);
    descs_code.push(0x0b);
    // collect(): limit = gc(sp); allocated = 0
    let mut collect_code = vec![0x23, SP, 0x10];
    uleb(&mut collect_code, import("gc") as u64);
    collect_code.extend([0x24, LIMIT, 0x41, 0, 0x24, ALLOCATED, 0x0b]);
    // the helpers come first, after the imports
    bodies.insert(0, (vec![], collect_code, top_ti));
    bodies.insert(0, (vec![], descs_code, descs_ti));
    bodies.insert(0, (vec![I32, I32, I32], alloc_code, alloc_ti));

    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    let mut b = vec![];
    uleb(&mut b, cx.types.len() as u64);
    for (ps, r) in &cx.types {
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
    // the table of function values' code
    let closures = cx.pending.len();
    let mut b = vec![0x01, 0x70, 0x00];
    uleb(&mut b, closures as u64);
    section(&mut out, 4, b);
    // memory: the free lists, the shared variables, the strings, the shadow stack, then the
    // host's heap
    let mut b = vec![0x01, 0x00];
    uleb(&mut b, pages);
    section(&mut out, 5, b);
    let mut b = vec![0x06];
    b.extend([I32, 0x01, 0x41]); // SP
    sleb(&mut b, start as i64);
    b.push(0x0b);
    for _ in [DEPTH, ALLOCATED, LIMIT] {
        b.extend([I32, 0x01, 0x41, 0x00, 0x0b]);
    }
    b.extend([I64, 0x01, 0x42, 0x00, 0x0b]); // SITE
    b.extend([I64, 0x01, 0x42, 0x00, 0x0b]); // RUNNING
    section(&mut out, 6, b);
    let nfn = IMPORTS.len() + bodies.len();
    let mut b = vec![];
    // (what a library's host resets after an error)
    let state: &[(&str, u8)] = if library.is_some() { &[("sp", SP), ("depth", DEPTH), ("running", RUNNING)] } else { &[] };
    uleb(&mut b, (5 + state.len() + entry_names.len()) as u64);
    name(&mut b, "memory");
    b.extend([0x02, 0x00]);
    name(&mut b, "site");
    b.extend([0x03, SITE]);
    for (n, f) in [("main", nfn as u32 - 1), ("alloc", ALLOC), ("descs", DESCS)] {
        name(&mut b, n);
        b.push(0x00);
        uleb(&mut b, f as u64);
    }
    for (n, g) in state {
        name(&mut b, n);
        b.extend([0x03, *g]);
    }
    for (i, n) in entry_names.iter().enumerate() {
        name(&mut b, n);
        b.push(0x00);
        uleb(&mut b, (first_entry as usize + i) as u64);
    }
    section(&mut out, 7, b);
    if closures > 0 {
        let mut b = vec![0x01, 0x00, 0x41, 0x00, 0x0b];
        uleb(&mut b, closures as u64);
        for i in 0..closures {
            uleb(&mut b, (FIRST_USER as usize + defs.len() + i) as u64);
        }
        section(&mut out, 9, b);
    }
    let mut b = vec![];
    uleb(&mut b, bodies.len() as u64);
    for (locals, code, _) in &bodies {
        let mut f = vec![];
        // runs of the same type
        let mut runs: Vec<(u64, u8)> = vec![];
        for t in locals {
            match runs.last_mut() {
                Some((n, u)) if u == t => *n += 1,
                _ => runs.push((1, *t)),
            }
        }
        uleb(&mut f, runs.len() as u64);
        for (n, t) in runs {
            uleb(&mut f, n);
            f.push(t);
        }
        f.extend(code);
        uleb(&mut b, f.len() as u64);
        b.extend(f);
    }
    section(&mut out, 10, b);
    let mut b = vec![0x01, 0x00, 0x41];
    sleb(&mut b, cx.data_base as i64);
    b.push(0x0b);
    uleb(&mut b, cx.data.len() as u64);
    b.extend(&cx.data);
    section(&mut out, 11, b);
    // names, so the host can read "in fn" lines from the engine's stack trace
    let mut names = vec![];
    uleb(&mut names, (defs.len() + 4) as u64);
    for (i, n) in [(ALLOC, "alloc"), (DESCS, "descs"), (COLLECT, "collect")] {
        uleb(&mut names, i as u64);
        name(&mut names, n);
    }
    for (k, (_, d)) in defs.iter().enumerate() {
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

impl Fb<'_, '_> {
    /// A user function's code: the body, then the checks on its result.
    fn function(&mut self, sig: &FnSig) -> R<()> {
        let d = &sig.def;
        let root = self.root.clone();
        let body = &root[0];
        let result = if sig.ret.has_value() { Some(self.local(&sig.ret)) } else { None };
        // the body runs in a block, so `return` can jump to the end, where the checks are
        self.begin(0x02, &Ty::None);
        self.ret = Some((0, result, sig.ret.clone()));
        self.gen_as(body, &sig.ret)?;
        if let Some(r) = result {
            self.set(r);
        }
        self.end();
        if let Some(r) = result {
            self.check_refines(&sig.ret_refines, r, &sig.ret, &format!("return value of fn {}", d.name), d.line, d.col)?;
        }
        if !d.ensures.is_empty() {
            let mut names: Vec<(String, u32, Ty)> = sig.params.iter().enumerate().map(|(i, (n, t, _))| (n.clone(), i as u32, t.clone())).collect();
            match (result, &sig.ret) {
                (Some(r), Ty::Res(ok, _)) => {
                    // `ensures` applies to an Ok result, not to an error
                    self.get(r);
                    self.addr();
                    self.i64_load(0);
                    self.op(0x50);
                    self.begin(0x04, &Ty::None);
                    if ok.has_value() {
                        let x = self.temp(ok);
                        self.get(r);
                        self.addr();
                        self.load_slot(ok, 8);
                        self.set(x);
                        names.push(("result".into(), x, (**ok).clone()));
                    }
                    self.check_ensures(sig, names)?;
                    self.end();
                }
                (r, _) => {
                    names.extend(r.map(|r| ("result".to_string(), r, sig.ret.clone())));
                    self.check_ensures(sig, names)?;
                }
            }
        }
        if let Some(r) = result {
            self.get(r);
        }
        Ok(())
    }

    fn check_ensures(&mut self, sig: &FnSig, names: Vec<(String, u32, Ty)>) -> R<()> {
        let shown: Vec<String> = names.iter().map(|(n, _, _)| n.clone()).collect();
        let vals: Vec<(u32, Ty)> = names.iter().map(|(_, l, t)| (*l, t.clone())).collect();
        for (expr, text) in &sig.def.ensures {
            self.elsewhere(sig.module, names.clone(), |fb| fb.gen_as(expr, &Ty::Bool).map(|_| ()))?;
            self.op(0x45);
            let msg = self.cx.msg_with(
                expr.line,
                expr.col,
                "E0302",
                &format!("ensures failed for fn {}: {}", sig.def.name, text),
                Some(format!("fn {} returned a value that breaks `{}`; fix the body or the contract", sig.def.name, text)),
                &shown,
                None,
            );
            self.fail_if_values(msg, &vals);
        }
        Ok(())
    }

    /// The code of "fn:NAME": a call from the host. The first parameter has a bit for each
    /// argument that was given; the others get their defaults. Everything a call in Jabr
    /// checks is checked, and reported at the function.
    fn entry(&mut self, sig: &Rc<FnSig>) -> R<()> {
        self.allocs = true; // always a safe point: the host allocates the arguments
        let at = Expr::new(E::Lit(Lit::None), sig.def.line, sig.def.col);
        let mut vals: Vec<(u32, Ty)> = vec![];
        for (i, (_, t, _)) in sig.params.iter().enumerate() {
            let mut l = i as u32 + 1;
            if let Some((x, _)) = &sig.def.params[i].default {
                if i > 31 {
                    return self.cx.unsupported(sig.def.line, sig.def.col, "a default value after the 32nd parameter");
                }
                l = self.local(t);
                self.get(0);
                self.i32c((1u32 << i) as i32);
                self.op(0x71);
                self.begin(0x04, &Ty::None);
                self.get(i as u32 + 1);
                self.set(l);
                self.else_();
                if lower::constant(x) {
                    self.elsewhere(sig.module, vec![], |fb| fb.gen_as(x, t).map(|_| ()))?;
                } else {
                    let f = self.part(sig, lower::default_part(i));
                    self.call_code(&f, &vals, &at);
                }
                self.set(l);
                self.end();
            }
            vals.push((l, t.clone()));
            self.check_arg(sig, i, l, &at)?;
        }
        self.call_sig(sig, vals, &at).map(|_| ())
    }

    /// The refinement types of a call's arguments.
    fn check_args(&mut self, sig: &FnSig, vals: &[(u32, Ty)], e: &Expr) -> R<()> {
        for (i, (l, _)) in vals.iter().enumerate() {
            self.check_arg(sig, i, *l, e)?;
        }
        Ok(())
    }

    fn check_arg(&mut self, sig: &FnSig, i: usize, l: u32, e: &Expr) -> R<()> {
        let (pname, t, refines) = &sig.params[i];
        self.check_refines(refines, l, t, &format!("argument '{}' of {}", pname, sig.def.name), e.line, e.col)
    }
}
