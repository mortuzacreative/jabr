//! `jabr build FILE --wasm`: compile a program to WebAssembly (a .wasm binary, no dependencies).
//!
//! A first slice of the language: int, float, bool and str values; functions and recursion; `if`,
//! `let` / `var`, assignment, `while`, `for` over `range(...)`, `return`; `requires` / `ensures`;
//! string interpolation; print, str, len, abs, min, max, float, int, div. Overflow, division by
//! zero and contract failures are errors, as in the other toolchains. Anything else (lists,
//! records, match, modules...) is reported as not supported yet.
//!
//! The module imports a few host functions from `env` (printing, number-to-text, string helpers,
//! errors); jabrc/wasm/run.mjs provides them for Node. Strings live in the module's memory: a
//! string value is an i64 holding (address << 32) | byte length.

use std::collections::HashMap;

use crate::ast::*;
use crate::error::JabrError;
use crate::program::Program;

#[derive(Clone, Copy, PartialEq, Debug)]
enum WT {
    Int,
    Float,
    Bool,
    Str,
    None,
}

impl WT {
    fn val(self) -> Option<u8> {
        match self {
            WT::Int | WT::Str => Some(0x7e),
            WT::Float => Some(0x7c),
            WT::Bool => Some(0x7f),
            WT::None => None,
        }
    }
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

// host functions, in import order: (name, params, result)
const IMPORTS: &[(&str, &[u8], Option<u8>)] = &[
    ("print_str", &[0x7e], None),
    ("print_int", &[0x7e], None),
    ("print_float", &[0x7c], None),
    ("print_bool", &[0x7f], None),
    ("print_sep", &[], None),
    ("print_end", &[], None),
    ("fail", &[0x7e], None),
    ("str_of_int", &[0x7e], Some(0x7e)),
    ("str_of_float", &[0x7c], Some(0x7e)),
    ("str_of_bool", &[0x7f], Some(0x7e)),
    ("str_concat", &[0x7e, 0x7e], Some(0x7e)),
    ("str_eq", &[0x7e, 0x7e], Some(0x7f)),
    ("str_len", &[0x7e], Some(0x7e)),
    ("val_int", &[0x7e], None),
    ("val_float", &[0x7c], None),
    ("val_bool", &[0x7f], None),
    ("val_str", &[0x7e], None),
];

/// Nested calls allowed before a stack overflow error (E0711), as in native code.
const MAX_DEPTH: i32 = 100_000;

fn import(n: &str) -> u32 {
    IMPORTS.iter().position(|(m, _, _)| *m == n).unwrap() as u32
}

// ---------- compiling ----------

type R<T> = Result<T, ()>;

struct FnSig {
    index: u32,
    params: Vec<(String, WT)>,
    ret: WT,
    def: std::rc::Rc<FnDef>,
}

struct Cx<'p> {
    p: &'p Program,
    mid: usize,
    fns: HashMap<String, FnSig>,
    data: Vec<u8>,
    strings: HashMap<String, i64>,
    errors: Vec<JabrError>,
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

    /// An error message (formatted as the other toolchains print it), as a string value.
    fn msg(&mut self, line: usize, col: usize, code: &str, text: &str, fix: Option<String>) -> i64 {
        self.msg_with(line, col, code, text, fix, &[], None)
    }

    /// An error message with a `values:` line for `names` (each "\u{1}" is filled in by the host
    /// when the error happens) and, optionally, a first "in fn" trace line.
    #[allow(clippy::too_many_arguments)]
    fn msg_with(&mut self, line: usize, col: usize, code: &str, text: &str, fix: Option<String>, names: &[String], first_fn: Option<&str>) -> i64 {
        let file = self.p.modules[self.mid].file.clone();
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
        let file = self.p.modules[self.mid].file.clone();
        let mut e = JabrError::new(format!("the WebAssembly backend doesn't support {} yet", what), line, col, "E0801")
            .with_fix(Some("run the program with `jabr run`, which supports the whole language".into()));
        e.file = Some(file);
        self.errors.push(e);
        Err(())
    }

    fn ty(&mut self, te: &TypeExpr) -> R<WT> {
        match &te.k {
            T::Name(n) => match n.as_str() {
                "int" => Ok(WT::Int),
                "float" => Ok(WT::Float),
                "bool" => Ok(WT::Bool),
                "str" => Ok(WT::Str),
                "none" => Ok(WT::None),
                _ => self.unsupported(te.line, te.col, &format!("the type {}", n)),
            },
            _ => self.unsupported(te.line, te.col, "this type"),
        }
    }
}

/// One function's code being built.
struct Fb<'a, 'p> {
    cx: &'a mut Cx<'p>,
    code: Vec<u8>,
    locals: Vec<u8>,
    nparams: u32,
    scopes: Vec<HashMap<String, (u32, WT)>>,
    /// open blocks/loops/ifs, for `br` depths
    depth: u32,
    /// for `return`: the depth of the function's own block, and the result local
    ret: Option<(u32, Option<u32>, WT)>,
}

impl<'a, 'p> Fb<'a, 'p> {
    fn op(&mut self, b: u8) {
        self.code.push(b);
    }
    fn local(&mut self, t: WT) -> u32 {
        self.locals.push(t.val().unwrap_or(0x7f));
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
    fn begin(&mut self, kind: u8, t: WT) {
        self.op(kind);
        self.op(t.val().unwrap_or(0x40));
        self.depth += 1;
    }
    fn end(&mut self) {
        self.op(0x0b);
        self.depth -= 1;
    }
    fn lookup(&self, n: &str) -> Option<(u32, WT)> {
        self.scopes.iter().rev().find_map(|s| s.get(n).copied())
    }

    /// If the i32 on the stack is true, stop with error message `msg`.
    fn fail_if(&mut self, msg: i64) {
        self.fail_if_values(msg, &[]);
    }

    /// The same, first handing the host the values (locals) its `values:` line shows.
    fn fail_if_values(&mut self, msg: i64, values: &[(u32, WT)]) {
        self.begin(0x04, WT::None);
        for (l, t) in values {
            self.get(*l);
            self.call(import(match t {
                WT::Int => "val_int",
                WT::Float => "val_float",
                WT::Bool => "val_bool",
                _ => "val_str",
            }));
        }
        self.i64c(msg);
        self.call(import("fail"));
        self.op(0x00); // unreachable
        self.end();
    }

    /// The type an expression gives, by compiling it into a scratch buffer.
    fn type_of(&mut self, e: &Expr) -> R<WT> {
        let saved_code = std::mem::take(&mut self.code);
        let saved_locals = self.locals.len();
        let saved_errors = self.cx.errors.len();
        let (saved_scopes, saved_depth) = (self.scopes.clone(), self.depth);
        let r = self.gen(e, None);
        self.code = saved_code;
        self.locals.truncate(saved_locals);
        self.cx.errors.truncate(saved_errors);
        self.scopes = saved_scopes;
        self.depth = saved_depth;
        r
    }

    /// Compile e, leaving its value on the stack; `want` converts an int to a float.
    fn gen_as(&mut self, e: &Expr, want: WT) -> R<WT> {
        let t = self.gen(e, Some(want))?;
        if t == WT::None && want != WT::None && always_returns(e) {
            self.op(0x00); // control never gets here
            return Ok(want);
        }
        if t == WT::Int && want == WT::Float {
            self.op(0xb9);
            return Ok(WT::Float);
        }
        if t != want && want != WT::None {
            return self.cx.unsupported(e.line, e.col, &format!("a {:?} here where a {:?} is expected", t, want).to_lowercase());
        }
        if want == WT::None && t != WT::None {
            self.op(0x1a);
        }
        Ok(want)
    }

    fn gen(&mut self, e: &Expr, want: Option<WT>) -> R<WT> {
        match &e.k {
            E::Lit(Lit::Int(v)) => {
                self.i64c(*v as i64);
                Ok(WT::Int)
            }
            E::Lit(Lit::Float(v)) => {
                self.f64c(*v);
                Ok(WT::Float)
            }
            E::Lit(Lit::Bool(b)) => {
                self.i32c(*b as i32);
                Ok(WT::Bool)
            }
            E::Lit(Lit::Str(s)) => {
                let v = self.cx.string(s);
                self.i64c(v);
                Ok(WT::Str)
            }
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
                            self.to_str(t, x)?;
                        }
                    }
                    self.call(import("str_concat"));
                }
                Ok(WT::Str)
            }
            E::Name(n) => match self.lookup(n) {
                Some((l, t)) => {
                    self.get(l);
                    Ok(t)
                }
                None => self.cx.unsupported(e.line, e.col, &format!("the name '{}' here", n)),
            },
            E::Unary(op, x) if op == "not" => {
                self.gen_as(x, WT::Bool)?;
                self.op(0x45);
                Ok(WT::Bool)
            }
            E::Unary(op, x) if op == "-" => {
                let t = self.gen(x, None)?;
                match t {
                    WT::Float => {
                        self.op(0x9a);
                        Ok(WT::Float)
                    }
                    WT::Int => {
                        let v = self.local(WT::Int);
                        self.set(v);
                        self.get(v);
                        self.i64c(i64::MIN);
                        self.op(0x51);
                        let msg = self.overflow_msg(e);
                        self.fail_if(msg);
                        self.i64c(0);
                        self.get(v);
                        self.op(0x7d);
                        Ok(WT::Int)
                    }
                    _ => self.cx.unsupported(e.line, e.col, "`-` on this value"),
                }
            }
            E::Binary(op, l, r) => self.binary(e, op, l, r),
            E::If(c, t, f) => {
                let result = match (f, want) {
                    (None, _) => WT::None,
                    (_, Some(WT::None)) => WT::None,
                    (Some(f), _) => {
                        let (a, b) = (self.type_of(t)?, self.type_of(f)?);
                        match (a, b) {
                            (WT::Int, WT::Float) | (WT::Float, WT::Int) => WT::Float,
                            (x, _) => x,
                        }
                    }
                };
                self.gen_as(c, WT::Bool)?;
                self.begin(0x04, result);
                self.scopes.push(HashMap::new());
                self.gen_as(t, result)?;
                self.scopes.pop();
                if let Some(f) = f {
                    self.op(0x05);
                    self.scopes.push(HashMap::new());
                    self.gen_as(f, result)?;
                    self.scopes.pop();
                }
                self.end();
                Ok(result)
            }
            E::Block(items) => {
                self.scopes.push(HashMap::new());
                let mut t = WT::None;
                for (i, s) in items.iter().enumerate() {
                    let last = i + 1 == items.len();
                    if last && !s.is_statement() && want != Some(WT::None) {
                        t = self.gen(s, want)?;
                    } else {
                        self.gen_as(s, WT::None)?;
                    }
                }
                self.scopes.pop();
                Ok(t)
            }
            E::Let(pat, _, ann, value) => {
                let P::Bind(n) = &pat.k else { return self.cx.unsupported(pat.line, pat.col, "this pattern") };
                let t = match ann {
                    Some(a) => {
                        let t = self.cx.ty(a)?;
                        self.gen_as(value, t)?
                    }
                    None => self.gen(value, None)?,
                };
                if t == WT::None {
                    return self.cx.unsupported(e.line, e.col, "a variable holding none");
                }
                let l = self.local(t);
                self.set(l);
                self.scopes.last_mut().unwrap().insert(n.clone(), (l, t));
                Ok(WT::None)
            }
            E::Assign(target, op, value) => {
                let E::Name(n) = &target.k else { return self.cx.unsupported(target.line, target.col, "assigning into this") };
                let Some((l, t)) = self.lookup(n) else { return self.cx.unsupported(target.line, target.col, "this name") };
                if op == "=" {
                    self.gen_as(value, t)?;
                } else {
                    let bin = Expr::new(E::Binary(op[..1].to_string(), target.clone(), value.clone()), e.line, e.col);
                    self.gen_as(&bin, t)?;
                }
                self.set(l);
                Ok(WT::None)
            }
            E::While(c, body) => {
                self.begin(0x02, WT::None);
                self.begin(0x03, WT::None);
                self.gen_as(c, WT::Bool)?;
                self.op(0x45);
                self.op(0x0d);
                uleb(&mut self.code, 1);
                self.gen_as(body, WT::None)?;
                self.op(0x0c);
                uleb(&mut self.code, 0);
                self.end();
                self.end();
                Ok(WT::None)
            }
            E::For(pat, iter, body) => self.gen_for(pat, iter, body),
            E::Return(v) => {
                let Some((depth, result, t)) = self.ret else { return self.cx.unsupported(e.line, e.col, "`return` here") };
                if let (Some(x), Some(r)) = (v, result) {
                    self.gen_as(x, t)?;
                    self.set(r);
                }
                let up = self.depth - depth - 1;
                self.op(0x0c);
                uleb(&mut self.code, up as u64);
                Ok(WT::None)
            }
            E::Call(f, args, kwargs) => {
                if !kwargs.is_empty() {
                    return self.cx.unsupported(e.line, e.col, "named arguments");
                }
                let E::Name(n) = &f.k else { return self.cx.unsupported(e.line, e.col, "this kind of call") };
                let n = n.clone();
                let args: Vec<&Expr> = args.iter().collect();
                self.call_named(&n, &args, e)
            }
            E::Attr(obj, AttrName::Field(n)) => {
                // `x.f` is f(x)
                let n = n.clone();
                self.call_named(&n, &[obj.as_ref()], e)
            }
            _ => self.cx.unsupported(e.line, e.col, kind(e)),
        }
    }

    fn overflow_msg(&mut self, e: &Expr) -> i64 {
        self.cx.msg(e.line, e.col, "E0703", "integer overflow (result doesn't fit in 64 bits)", None)
    }

    /// Turn the value on the stack into a string (for interpolation and str()).
    fn to_str(&mut self, t: WT, e: &Expr) -> R<()> {
        match t {
            WT::Str => {}
            WT::Int => self.call(import("str_of_int")),
            WT::Float => self.call(import("str_of_float")),
            WT::Bool => self.call(import("str_of_bool")),
            WT::None => return self.cx.unsupported(e.line, e.col, "none here"),
        }
        Ok(())
    }

    fn binary(&mut self, e: &Expr, op: &str, l: &Expr, r: &Expr) -> R<WT> {
        if op == "and" || op == "or" {
            self.gen_as(l, WT::Bool)?;
            self.begin(0x04, WT::Bool);
            if op == "and" {
                self.gen_as(r, WT::Bool)?;
                self.op(0x05);
                self.i32c(0);
            } else {
                self.i32c(1);
                self.op(0x05);
                self.gen_as(r, WT::Bool)?;
            }
            self.end();
            return Ok(WT::Bool);
        }
        let (lt, rt) = (self.type_of(l)?, self.type_of(r)?);
        if lt == WT::Str && rt == WT::Str {
            self.gen(l, None)?;
            self.gen(r, None)?;
            return match op {
                "+" => {
                    self.call(import("str_concat"));
                    Ok(WT::Str)
                }
                "==" | "!=" => {
                    self.call(import("str_eq"));
                    if op == "!=" {
                        self.op(0x45);
                    }
                    Ok(WT::Bool)
                }
                _ => self.cx.unsupported(e.line, e.col, &format!("`{}` on strings", op)),
            };
        }
        if lt == WT::Bool && rt == WT::Bool && (op == "==" || op == "!=") {
            self.gen(l, None)?;
            self.gen(r, None)?;
            self.op(if op == "==" { 0x46 } else { 0x47 });
            return Ok(WT::Bool);
        }
        let num = |t: WT| matches!(t, WT::Int | WT::Float);
        if !num(lt) || !num(rt) {
            return self.cx.unsupported(e.line, e.col, &format!("`{}` on these values", op));
        }
        let float = lt == WT::Float || rt == WT::Float || op == "/";
        if float {
            self.gen_as(l, WT::Float)?;
            self.gen_as(r, WT::Float)?;
            return match op {
                "+" => self.f(0xa0, WT::Float),
                "-" => self.f(0xa1, WT::Float),
                "*" => self.f(0xa2, WT::Float),
                "/" | "%" => {
                    let (a, b) = (self.local(WT::Float), self.local(WT::Float));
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
                    Ok(WT::Float)
                }
                "==" => self.f(0x61, WT::Bool),
                "!=" => self.f(0x62, WT::Bool),
                "<" => self.f(0x63, WT::Bool),
                ">" => self.f(0x64, WT::Bool),
                "<=" => self.f(0x65, WT::Bool),
                ">=" => self.f(0x66, WT::Bool),
                _ => self.cx.unsupported(e.line, e.col, &format!("`{}`", op)),
            };
        }
        self.gen_as(l, WT::Int)?;
        self.gen_as(r, WT::Int)?;
        match op {
            "==" => self.f(0x51, WT::Bool),
            "!=" => self.f(0x52, WT::Bool),
            "<" => self.f(0x53, WT::Bool),
            ">" => self.f(0x55, WT::Bool),
            "<=" => self.f(0x57, WT::Bool),
            ">=" => self.f(0x59, WT::Bool),
            "+" | "-" | "*" => {
                let (a, b, res) = (self.local(WT::Int), self.local(WT::Int), self.local(WT::Int));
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
                let msg = self.overflow_msg(e);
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
                        self.begin(0x04, WT::None);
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
                Ok(WT::Int)
            }
            "%" => {
                let (a, b, res) = (self.local(WT::Int), self.local(WT::Int), self.local(WT::Int));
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
                self.begin(0x04, WT::None);
                self.get(res);
                self.get(b);
                self.op(0x7c);
                self.set(res);
                self.end();
                self.get(res);
                Ok(WT::Int)
            }
            _ => self.cx.unsupported(e.line, e.col, &format!("`{}`", op)),
        }
    }

    fn f(&mut self, opcode: u8, t: WT) -> R<WT> {
        self.op(opcode);
        Ok(t)
    }

    fn gen_for(&mut self, pat: &Pat, iter: &Expr, body: &Expr) -> R<WT> {
        let E::Call(f, args, _) = &iter.k else { return self.cx.unsupported(iter.line, iter.col, "looping over this") };
        if !matches!(&f.k, E::Name(n) if n == "range") || args.is_empty() || args.len() > 3 {
            return self.cx.unsupported(iter.line, iter.col, "looping over this");
        }
        let (i, end, step) = (self.local(WT::Int), self.local(WT::Int), self.local(WT::Int));
        match args.len() {
            1 => {
                self.i64c(0);
                self.set(i);
                self.gen_as(&args[0], WT::Int)?;
                self.set(end);
                self.i64c(1);
                self.set(step);
            }
            _ => {
                self.gen_as(&args[0], WT::Int)?;
                self.set(i);
                self.gen_as(&args[1], WT::Int)?;
                self.set(end);
                if args.len() == 3 {
                    self.gen_as(&args[2], WT::Int)?;
                } else {
                    self.i64c(1);
                }
                self.set(step);
            }
        }
        if args.len() == 3 {
            self.get(step);
            self.op(0x50);
            let msg = self.cx.msg(iter.line, iter.col, "E0420", "range step can't be 0", None);
            self.fail_if(msg);
        }
        self.begin(0x02, WT::None);
        self.begin(0x03, WT::None);
        // go on while (step > 0 ? i < end : i > end)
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
        self.op(0x0d);
        uleb(&mut self.code, 1);
        self.scopes.push(HashMap::new());
        match &pat.k {
            P::Bind(n) => {
                self.scopes.last_mut().unwrap().insert(n.clone(), (i, WT::Int));
            }
            P::Wild => {}
            _ => return self.cx.unsupported(pat.line, pat.col, "this loop pattern"),
        }
        self.gen_as(body, WT::None)?;
        self.scopes.pop();
        self.get(i);
        self.get(step);
        self.op(0x7c);
        self.set(i);
        self.op(0x0c);
        uleb(&mut self.code, 0);
        self.end();
        self.end();
        Ok(WT::None)
    }

    fn call_named(&mut self, n: &str, args: &[&Expr], e: &Expr) -> R<WT> {
        if self.lookup(n).is_some() {
            return self.cx.unsupported(e.line, e.col, "calling a variable");
        }
        if self.cx.fns.contains_key(n) {
            return self.call_user(n, args, e);
        }
        match (n, args.len()) {
            ("print", _) => {
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.call(import("print_sep"));
                    }
                    let t = self.gen(a, None)?;
                    match t {
                        WT::Str => self.call(import("print_str")),
                        WT::Int => self.call(import("print_int")),
                        WT::Float => self.call(import("print_float")),
                        WT::Bool => self.call(import("print_bool")),
                        WT::None => return self.cx.unsupported(a.line, a.col, "printing none"),
                    }
                }
                self.call(import("print_end"));
                Ok(WT::None)
            }
            ("str", 1) => {
                let t = self.gen(args[0], None)?;
                self.to_str(t, e)?;
                Ok(WT::Str)
            }
            ("len", 1) => {
                self.gen_as(args[0], WT::Str)?;
                self.call(import("str_len"));
                Ok(WT::Int)
            }
            ("float", 1) => self.gen_as(args[0], WT::Float),
            ("int", 1) => {
                let t = self.gen(args[0], None)?;
                if t == WT::Float {
                    self.op(0xb0);
                }
                Ok(WT::Int)
            }
            ("abs", 1) => {
                let t = self.gen(args[0], None)?;
                match t {
                    WT::Float => {
                        self.op(0x99);
                        Ok(WT::Float)
                    }
                    WT::Int => {
                        let v = self.local(WT::Int);
                        self.set(v);
                        self.get(v);
                        self.i64c(0);
                        self.op(0x53);
                        self.begin(0x04, WT::Int);
                        self.get(v);
                        self.i64c(i64::MIN);
                        self.op(0x51);
                        let msg = self.overflow_msg(e);
                        self.fail_if(msg);
                        self.i64c(0);
                        self.get(v);
                        self.op(0x7d);
                        self.op(0x05);
                        self.get(v);
                        self.end();
                        Ok(WT::Int)
                    }
                    _ => self.cx.unsupported(e.line, e.col, "abs on this value"),
                }
            }
            ("min" | "max", 2) => {
                let (a, b) = (self.type_of(args[0])?, self.type_of(args[1])?);
                let t = if a == WT::Float || b == WT::Float { WT::Float } else { WT::Int };
                let (x, y) = (self.local(t), self.local(t));
                self.gen_as(args[0], t)?;
                self.set(x);
                self.gen_as(args[1], t)?;
                self.set(y);
                self.get(x);
                self.get(y);
                self.get(x);
                self.get(y);
                let less = if t == WT::Float { 0x65 } else { 0x57 };
                let more = if t == WT::Float { 0x66 } else { 0x59 };
                self.op(if n == "min" { less } else { more });
                self.op(0x1b);
                Ok(t)
            }
            ("div", 2) => {
                let (a, b, q) = (self.local(WT::Int), self.local(WT::Int), self.local(WT::Int));
                self.gen_as(args[0], WT::Int)?;
                self.set(a);
                self.gen_as(args[1], WT::Int)?;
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
                self.begin(0x04, WT::None);
                self.get(q);
                self.i64c(1);
                self.op(0x7d);
                self.set(q);
                self.end();
                self.get(q);
                Ok(WT::Int)
            }
            _ => self.cx.unsupported(e.line, e.col, &format!("calling '{}'", n)),
        }
    }

    fn call_user(&mut self, n: &str, args: &[&Expr], e: &Expr) -> R<WT> {
        let (index, params, ret, def) = {
            let s = &self.cx.fns[n];
            (s.index, s.params.clone(), s.ret, s.def.clone())
        };
        if args.len() != params.len() {
            return self.cx.unsupported(e.line, e.col, "this call");
        }
        let mut temps = vec![];
        for (a, (_, t)) in args.iter().zip(&params) {
            self.gen_as(a, *t)?;
            let l = self.local(*t);
            self.set(l);
            temps.push(l);
        }
        // `requires`, checked at the call (as native code does)
        if !def.requires.is_empty() {
            self.scopes.push(params.iter().zip(&temps).map(|((pn, t), l)| (pn.clone(), (*l, *t))).collect());
            let names: Vec<String> = params.iter().map(|(pn, _)| pn.clone()).collect();
            let vals: Vec<(u32, WT)> = temps.iter().zip(&params).map(|(l, (_, t))| (*l, *t)).collect();
            for (expr, text) in &def.requires {
                self.gen_as(expr, WT::Bool)?;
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
        for l in temps {
            self.get(l);
        }
        // count the depth (global 1): too many nested calls is an error here, at the call
        self.op(0x23);
        self.op(0x01);
        self.i32c(1);
        self.op(0x6a);
        self.op(0x24);
        self.op(0x01);
        self.op(0x23);
        self.op(0x01);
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
        self.call(index);
        self.op(0x23);
        self.op(0x01);
        self.i32c(1);
        self.op(0x6b);
        self.op(0x24);
        self.op(0x01);
        Ok(ret)
    }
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
        E::List(_) => "lists",
        E::Map(_) => "maps",
        E::Tuple(_) => "tuples",
        E::Lambda(..) => "lambdas",
        E::Match(..) => "`match`",
        E::Pipe(..) => "pipelines",
        E::Index(..) => "indexing",
        E::With(..) => "`with`",
        E::Try(_) => "`?`",
        _ => "this expression",
    }
}

/// Compile the main module to a WebAssembly binary.
pub fn compile(p: &Program, mid: usize) -> Result<Vec<u8>, Vec<JabrError>> {
    let m = &p.modules[mid];
    let mut cx = Cx { p, mid, fns: HashMap::new(), data: vec![], strings: HashMap::new(), errors: vec![] };
    for item in &m.items {
        if let Item::Use(u) = item {
            let _ = cx.unsupported::<()>(u.line, u.col, "modules (`use`)");
        }
    }
    // functions: index after the imports; main (the top level) comes last
    let defs: Vec<std::rc::Rc<FnDef>> = m.items.iter().filter_map(|i| if let Item::Fn(d) = i { Some(d.clone()) } else { None }).collect();
    for (k, d) in defs.iter().enumerate() {
        let mut params = vec![];
        for prm in &d.params {
            if let Ok(t) = cx.ty(&prm.ty) {
                params.push((prm.name.clone(), t));
            }
        }
        let ret = match &d.ret {
            None => WT::None,
            Some(r) => cx.ty(r).unwrap_or(WT::None),
        };
        cx.fns.insert(d.name.clone(), FnSig { index: (IMPORTS.len() + k) as u32, params, ret, def: d.clone() });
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
        let sig = &cx.fns[&d.name];
        let (params, ret) = (sig.params.clone(), sig.ret);
        let ti = type_of_sig(params.iter().map(|(_, t)| t.val().unwrap()).collect(), ret.val(), &mut types);
        let mut fb = Fb { cx: &mut cx, code: vec![], locals: vec![], nparams: params.len() as u32, scopes: vec![HashMap::new()], depth: 0, ret: None };
        for (i, (pn, t)) in params.iter().enumerate() {
            fb.scopes[0].insert(pn.clone(), (i as u32, *t));
        }
        let result = if ret == WT::None { None } else { Some(fb.local(ret)) };
        // the body runs in a block, so `return` can jump to the end, where `ensures` is checked
        fb.begin(0x02, WT::None);
        fb.ret = Some((0, result, ret));
        let ok = (|| -> R<()> {
            if ret == WT::None {
                fb.gen_as(&d.body, WT::None)?;
            } else {
                fb.gen_as(&d.body, ret)?;
                fb.set(result.unwrap());
            }
            Ok(())
        })();
        fb.end();
        if ok.is_ok() && !d.ensures.is_empty() {
            let mut sc: HashMap<String, (u32, WT)> = params.iter().enumerate().map(|(i, (pn, t))| (pn.clone(), (i as u32, *t))).collect();
            if let Some(r) = result {
                sc.insert("result".into(), (r, ret));
            }
            fb.scopes.push(sc);
            let mut names: Vec<String> = params.iter().map(|(pn, _)| pn.clone()).collect();
            let mut vals: Vec<(u32, WT)> = params.iter().enumerate().map(|(i, (_, t))| (i as u32, *t)).collect();
            if let Some(r) = result {
                names.push("result".into());
                vals.push((r, ret));
            }
            for (expr, text) in &d.ensures {
                if fb.gen_as(expr, WT::Bool).is_err() {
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
        bodies.push((fb.locals, fb.code, ti));
    }
    // main: the top-level statements, then main() if there is one
    let main_ti = type_of_sig(vec![], None, &mut types);
    {
        let mut fb = Fb { cx: &mut cx, code: vec![], locals: vec![], nparams: 0, scopes: vec![HashMap::new()], depth: 0, ret: None };
        for s in &m.stmts {
            if fb.gen_as(s, WT::None).is_err() {
                break; // later statements would only report errors that follow from this one
            }
        }
        let main = fb.cx.fns.get("main").map(|sig| (sig.params.is_empty(), sig.index, sig.ret));
        if let Some((true, i, ret)) = main {
            fb.call(i);
            if ret != WT::None {
                fb.op(0x1a);
            }
        }
        fb.op(0x0b);
        bodies.push((fb.locals, fb.code, main_ti));
    }
    // alloc(n: i32) -> i32: a bump allocator for strings the host makes
    let alloc_ti = type_of_sig(vec![0x7f], Some(0x7f), &mut types);
    let alloc_code: Vec<u8> = {
        let mut c = vec![];
        // ptr = heap; heap = (heap + n + 7) & ~7; grow memory if needed; return ptr
        c.extend([0x23, 0x00, 0x21, 0x01]); // global.get 0; local.set 1
        c.extend([0x23, 0x00, 0x20, 0x00, 0x6a, 0x41, 0x07, 0x6a, 0x41, 0x78, 0x71, 0x24, 0x00]);
        // while heap > memory.size * 65536: memory.grow 1
        c.extend([0x02, 0x40, 0x03, 0x40]);
        c.extend([0x23, 0x00, 0x3f, 0x00, 0x41, 0x10, 0x74, 0x4d, 0x0d, 0x01]); // heap <= size<<16 -> break
        c.extend([0x41, 0x01, 0x40, 0x00, 0x1a, 0x0c, 0x00, 0x0b, 0x0b]);
        c.extend([0x20, 0x01, 0x0b]);
        c
    };
    bodies.push((vec![0x7f], alloc_code, alloc_ti));
    if !cx.errors.is_empty() {
        return Err(cx.errors);
    }

    let mut out = vec![0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00];
    // types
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
    // imports
    let mut b = vec![];
    uleb(&mut b, IMPORTS.len() as u64);
    for (i, (n, _, _)) in IMPORTS.iter().enumerate() {
        name(&mut b, "env");
        name(&mut b, n);
        b.push(0x00);
        uleb(&mut b, i as u64);
    }
    section(&mut out, 2, b);
    // functions
    let mut b = vec![];
    uleb(&mut b, bodies.len() as u64);
    for (_, _, ti) in &bodies {
        uleb(&mut b, *ti as u64);
    }
    section(&mut out, 3, b);
    // memory: 1 page to start
    section(&mut out, 5, vec![0x01, 0x00, 0x01]);
    // global 0: the heap pointer, after the data
    let heap_start = ((16 + cx.data.len() + 7) / 8 * 8) as i64;
    let mut b = vec![0x02, 0x7f, 0x01, 0x41];
    sleb(&mut b, heap_start);
    b.push(0x0b);
    b.extend([0x7f, 0x01, 0x41, 0x00, 0x0b]); // global 1: the call depth
    section(&mut out, 6, b);
    // exports: memory, main, alloc
    let nfn = IMPORTS.len() + bodies.len();
    let mut b = vec![];
    uleb(&mut b, 3);
    name(&mut b, "memory");
    b.extend([0x02, 0x00]);
    name(&mut b, "main");
    b.push(0x00);
    uleb(&mut b, (nfn - 2) as u64);
    name(&mut b, "alloc");
    b.push(0x00);
    uleb(&mut b, (nfn - 1) as u64);
    section(&mut out, 7, b);
    // code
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
    // data: the strings, from address 16
    let mut b = vec![0x01, 0x00, 0x41, 0x10, 0x0b];
    uleb(&mut b, cx.data.len() as u64);
    b.extend(&cx.data);
    section(&mut out, 11, b);
    // names, so the host can read "in fn" lines from the engine's stack trace
    let mut names = vec![];
    uleb(&mut names, (defs.len() + 2) as u64);
    for (k, d) in defs.iter().enumerate() {
        uleb(&mut names, (IMPORTS.len() + k) as u64);
        name(&mut names, &format!("jabr:{}", d.name));
    }
    uleb(&mut names, (nfn - 2) as u64);
    name(&mut names, "main");
    uleb(&mut names, (nfn - 1) as u64);
    name(&mut names, "alloc");
    let mut b = vec![];
    name(&mut b, "name");
    b.push(0x01);
    uleb(&mut b, names.len() as u64);
    b.extend(names);
    section(&mut out, 0, b);
    Ok(out)
}
