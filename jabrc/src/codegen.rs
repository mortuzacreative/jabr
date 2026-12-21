//! Native code generation with Cranelift (JIT): Jabr compiled to machine code in memory.
//!
//! Milestone 1 covers the numeric core of the language: int, float and bool values,
//! arithmetic (with the same 64-bit overflow checks as the interpreter), comparisons,
//! functions and recursion, let/var, if/else, while, `for` over range(...), `print`
//! (including string interpolation), and contracts (`requires`, `ensures`, refinement
//! types) checked at runtime. Anything else is reported as "not supported natively yet"
//! (E0801) instead of being compiled wrongly; the interpreter still runs those programs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, BlockArg, FuncRef, InstBuilder, MemFlags, Signature, TrapCode, Type, Value};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, DataDescription, DataId, FuncId, Linkage, Module};

use crate::ast::*;
use crate::error::JabrError;
use crate::program::{Program, TiKind, Val};
use crate::rt;

/// Nested calls allowed before reporting a stack overflow (E0711).
pub const MAX_DEPTH: i64 = 100_000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum NT {
    Int,
    Float,
    Bool,
    None,
    /// The expression never finishes normally (`return`, `panic`): fits any type.
    Never,
}

fn clif(t: NT) -> Type {
    match t {
        NT::Int => types::I64,
        NT::Float => types::F64,
        NT::Bool => types::I8,
        _ => unreachable!("no machine type for {:?}", t),
    }
}

fn has_value(t: NT) -> bool {
    matches!(t, NT::Int | NT::Float | NT::Bool)
}

fn join(a: NT, b: NT) -> NT {
    match (a, b) {
        (NT::Never, x) | (x, NT::Never) => x,
        (x, y) if x == y => x,
        (NT::Int, NT::Float) | (NT::Float, NT::Int) => NT::Float,
        _ => NT::None,
    }
}

/// A refinement rule on a parameter or return type: (expression, text, alias name, base type text).
#[derive(Clone)]
struct Refine {
    expr: Expr,
    text: String,
    alias: String,
    base: String,
}

struct FnInfo {
    id: FuncId,
    params: Vec<NT>,
    names: Vec<String>,
    refines: Vec<Vec<Refine>>,
    ret: NT,
    ret_refines: Vec<Refine>,
    def: Rc<FnDef>,
}

struct Cx<'p> {
    p: &'p Program,
    mid: usize,
    module: JITModule,
    fns: HashMap<String, Rc<FnInfo>>,
    rt: HashMap<&'static str, FuncId>,
    depth: DataId,
    strings: HashMap<String, DataId>,
    messages: Vec<String>,
    errors: Vec<JabrError>,
    file: String,
}

impl<'p> Cx<'p> {
    /// Register a runtime error message; returns its id.
    fn msg(&mut self, line: usize, col: usize, code: &str, text: String, fix: Option<String>) -> i64 {
        let mut e = JabrError::new(text, line, col, code).with_fix(fix);
        e.file = Some(self.file.clone());
        let src = self.p.sources.get(&self.file).map(|s| s.as_str());
        self.messages.push(e.format(src));
        (self.messages.len() - 1) as i64
    }

    fn string_data(&mut self, s: &str) -> DataId {
        if let Some(id) = self.strings.get(s) {
            return *id;
        }
        let name = format!("jabr_str_{}", self.strings.len());
        let id = self.module.declare_data(&name, Linkage::Local, false, false).expect("declare string");
        let mut desc = DataDescription::new();
        desc.define(s.as_bytes().to_vec().into_boxed_slice());
        self.module.define_data(id, &desc).expect("define string");
        self.strings.insert(s.to_string(), id);
        id
    }

    /// Resolve a written type to a native type plus its refinement rules.
    fn resolve(&self, te: &TypeExpr) -> Option<(NT, Vec<Refine>)> {
        let mut refines = vec![];
        let mut te = te.clone();
        loop {
            let T::Name(n) = &te.k else { return None };
            let nt = match n.as_str() {
                "int" => Some(NT::Int),
                "float" => Some(NT::Float),
                "bool" => Some(NT::Bool),
                "none" => Some(NT::None),
                _ => None,
            };
            if let Some(nt) = nt {
                return Some((nt, refines));
            }
            let ti = self.p.modules[self.mid].types.get(n).or_else(|| self.p.prelude_types.get(n))?;
            let TiKind::Alias(base, refine) = &ti.kind else { return None };
            if let Some((expr, text)) = refine {
                let base_text = if let T::Name(b) = &base.k { b.clone() } else { "?".into() };
                refines.push(Refine { expr: expr.clone(), text: text.clone(), alias: ti.name.clone(), base: base_text });
            }
            te = base.clone();
        }
    }
}

/// Where an argument comes from: an expression still to generate, or a value already computed.
enum Src<'e> {
    E(&'e Expr),
    V(Value, NT),
}

type R<T> = Result<T, ()>;

struct Gen<'a, 'p> {
    cx: &'a mut Cx<'p>,
    b: FunctionBuilder<'a>,
    scopes: Vec<HashMap<String, (Variable, NT, bool)>>,
    info: Option<Rc<FnInfo>>,
    frefs: HashMap<FuncId, FuncRef>,
    toplevel_names: HashSet<String>,
}

impl<'a, 'p> Gen<'a, 'p> {
    fn unsupported<T>(&mut self, line: usize, col: usize, what: &str) -> R<T> {
        self.cx.errors.push(
            JabrError::new(format!("the native backend doesn't support {} yet", what), line, col, "E0801")
                .with_fix(Some("run this program with the interpreter: python -m jabr run FILE".into())),
        );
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
        let id = self.cx.rt[name];
        let f = self.fref(id);
        let call = self.b.ins().call(f, args);
        self.b.inst_results(call).first().copied()
    }

    fn lookup(&self, name: &str) -> Option<(Variable, NT, bool)> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }

    fn bind(&mut self, name: &str, v: Value, t: NT, mutable: bool) {
        let var = self.b.declare_var(clif(t));
        self.b.def_var(var, v);
        self.scopes.last_mut().unwrap().insert(name.to_string(), (var, t, mutable));
    }

    fn dummy(&mut self, t: NT) -> Value {
        match t {
            NT::Float => self.b.ins().f64const(0.0),
            NT::Bool => self.b.ins().iconst(types::I8, 0),
            _ => self.b.ins().iconst(types::I64, 0),
        }
    }

    /// Branch to a runtime error when `cond` is true. `value` is shown in the message.
    fn fail_if(&mut self, cond: Value, msg: i64, value: Option<(Value, NT)>) {
        let fail = self.b.create_block();
        let cont = self.b.create_block();
        self.b.set_cold_block(fail);
        self.b.ins().brif(cond, fail, &[], cont, &[]);
        self.b.switch_to_block(fail);
        let id = self.b.ins().iconst(types::I64, msg);
        match value {
            Some((v, NT::Int)) => self.rt("jabr_fail_int", &[id, v]),
            Some((v, NT::Float)) => self.rt("jabr_fail_float", &[id, v]),
            Some((v, NT::Bool)) => self.rt("jabr_fail_bool", &[id, v]),
            _ => self.rt("jabr_fail", &[id]),
        };
        self.b.ins().trap(TrapCode::unwrap_user(1));
        self.b.switch_to_block(cont);
    }

    fn fail_now(&mut self, msg: i64) {
        let id = self.b.ins().iconst(types::I64, msg);
        self.rt("jabr_fail", &[id]);
        self.b.ins().trap(TrapCode::unwrap_user(1));
        let dead = self.b.create_block();
        self.b.switch_to_block(dead);
    }

    fn coerce(&mut self, v: Option<Value>, from: NT, to: NT, e: &Expr) -> R<Option<Value>> {
        if from == NT::Never {
            return Ok(if has_value(to) { Some(self.dummy(to)) } else { None });
        }
        if !has_value(to) {
            return Ok(None);
        }
        let Some(v) = v else { return self.unsupported(e.line, e.col, "a value of type none here") };
        match (from, to) {
            (a, b) if a == b => Ok(Some(v)),
            (NT::Int, NT::Float) => Ok(Some(self.b.ins().fcvt_from_sint(types::F64, v))),
            _ => self.unsupported(e.line, e.col, &format!("converting {:?} to {:?}", from, to)),
        }
    }

    fn gen_as(&mut self, e: &Expr, t: NT) -> R<Option<Value>> {
        let (v, vt) = self.gen(e, Some(t))?;
        self.coerce(v, vt, t, e)
    }

    fn gen_val(&mut self, e: &Expr, t: NT) -> R<Value> {
        match self.gen_as(e, t)? {
            Some(v) => Ok(v),
            None => self.unsupported(e.line, e.col, "a value of type none here"),
        }
    }

    // ---------- static types of expressions (to size branch results) ----------

    fn ty_of(&mut self, e: &Expr, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        Ok(match &e.k {
            E::Lit(Lit::Int(_)) => NT::Int,
            E::Lit(Lit::Float(_)) => NT::Float,
            E::Lit(Lit::Bool(_)) => NT::Bool,
            E::Lit(Lit::None) => NT::None,
            E::Name(n) => {
                if let Some(t) = extra.iter().rev().find_map(|s| s.get(n).copied()) {
                    t
                } else if let Some((_, t, _)) = self.lookup(n) {
                    t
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
                    if a == NT::Float || b == NT::Float {
                        NT::Float
                    } else {
                        NT::Int
                    }
                }
            },
            E::If(_, t, el) => match el {
                None => NT::None,
                Some(el) => {
                    let a = self.ty_of(t, extra)?;
                    let b = self.ty_of(el, extra)?;
                    join(a, b)
                }
            },
            E::Block(stmts) => {
                extra.push(HashMap::new());
                let mut t = NT::None;
                for s in stmts {
                    t = match &s.k {
                        E::Let(pat, _, ann, value) => {
                            let vt = match ann {
                                Some(a) => self.cx.resolve(a).map(|r| r.0).unwrap_or(NT::None),
                                None => self.ty_of(value, extra)?,
                            };
                            if let P::Bind(n) = &pat.k {
                                extra.last_mut().unwrap().insert(n.clone(), vt);
                            }
                            NT::None
                        }
                        E::Assign(..) | E::For(..) | E::While(..) => NT::None,
                        _ => self.ty_of(s, extra)?,
                    };
                }
                extra.pop();
                t
            }
            E::Return(_) => NT::Never,
            E::Call(f, args, _) => match &f.k {
                E::Name(n) => self.call_type(n, args.iter().collect(), None, e, extra)?,
                E::Attr(obj, AttrName::Field(n)) => {
                    let ot = self.ty_of(obj, extra)?;
                    self.call_type(n, args.iter().collect(), Some(ot), e, extra)?
                }
                _ => return self.unsupported(e.line, e.col, "this kind of call"),
            },
            E::Pipe(left, f, args) => {
                let E::Name(n) = &f.k else { return self.unsupported(e.line, e.col, "this kind of pipe") };
                let lt = self.ty_of(left, extra)?;
                self.call_type(n, args.iter().collect(), Some(lt), e, extra)?
            }
            E::Attr(obj, AttrName::Field(n)) => {
                let ot = self.ty_of(obj, extra)?;
                self.call_type(n, vec![], Some(ot), e, extra)?
            }
            E::Let(..) | E::Assign(..) | E::For(..) | E::While(..) => NT::None,
            _ => return self.unsupported(e.line, e.col, kind_name(e)),
        })
    }

    fn call_type(&mut self, name: &str, args: Vec<&Expr>, first: Option<NT>, e: &Expr, extra: &mut Vec<HashMap<String, NT>>) -> R<NT> {
        if let Some(info) = self.cx.fns.get(name) {
            return Ok(info.ret);
        }
        let mut ts: Vec<NT> = first.into_iter().collect();
        for a in args {
            ts.push(self.ty_of(a, extra)?);
        }
        let num = |ts: &[NT]| if ts.iter().any(|t| *t == NT::Float) { NT::Float } else { NT::Int };
        Ok(match name {
            "print" | "assert" => NT::None,
            "panic" => NT::Never,
            "abs" => num(&ts),
            "min" | "max" | "pow" => num(&ts),
            "div" | "floor" | "ceil" | "int" => NT::Int,
            "round" if ts.len() == 1 => NT::Int,
            "sqrt" | "float" | "now" => NT::Float,
            _ => return self.unsupported(e.line, e.col, &format!("calling '{}'", name)),
        })
    }

    // ---------- code generation ----------

    fn gen(&mut self, e: &Expr, want: Option<NT>) -> R<(Option<Value>, NT)> {
        match &e.k {
            E::Lit(Lit::Int(v)) => Ok((Some(self.b.ins().iconst(types::I64, *v as i64)), NT::Int)),
            E::Lit(Lit::Float(v)) => Ok((Some(self.b.ins().f64const(*v)), NT::Float)),
            E::Lit(Lit::Bool(v)) => Ok((Some(self.b.ins().iconst(types::I8, *v as i64)), NT::Bool)),
            E::Lit(Lit::None) => Ok((None, NT::None)),
            E::Lit(Lit::Str(_)) | E::Str(_) => self.unsupported(e.line, e.col, "strings outside print(...)"),
            E::Name(n) => match self.lookup(n) {
                Some((var, t, _)) => Ok((Some(self.b.use_var(var)), t)),
                None if self.cx.fns.contains_key(n) => self.unsupported(e.line, e.col, "using a function as a value"),
                None if self.toplevel_names.contains(n) => {
                    self.unsupported(e.line, e.col, "top-level variables used inside functions")
                }
                None => self.unsupported(e.line, e.col, &format!("the name '{}' here", n)),
            },
            E::Unary(op, x) => {
                if op == "not" {
                    let v = self.gen_val(x, NT::Bool)?;
                    return Ok((Some(self.b.ins().bxor_imm(v, 1)), NT::Bool));
                }
                let t = self.ty_of(x, &mut vec![])?;
                let v = self.gen_val(x, t)?;
                if t == NT::Float {
                    return Ok((Some(self.b.ins().fneg(v)), NT::Float));
                }
                let zero = self.b.ins().iconst(types::I64, 0);
                let (r, of) = self.b.ins().ssub_overflow(zero, v);
                let msg = self.overflow_msg(e);
                self.fail_if(of, msg, None);
                Ok((Some(r), NT::Int))
            }
            E::Binary(op, l, r) => self.binary(e, op, l, r),
            E::If(cond, then, else_) => {
                let t = match want {
                    Some(t) => t,
                    None => self.ty_of(e, &mut vec![])?,
                };
                let c = self.gen_val(cond, NT::Bool)?;
                let then_b = self.b.create_block();
                let else_b = self.b.create_block();
                let merge = self.b.create_block();
                if has_value(t) {
                    self.b.append_block_param(merge, clif(t));
                }
                self.b.ins().brif(c, then_b, &[], else_b, &[]);
                for (block, branch) in [(then_b, Some(then.as_ref())), (else_b, else_.as_deref())] {
                    self.b.switch_to_block(block);
                    self.scopes.push(HashMap::new());
                    let v = match branch {
                        Some(x) if has_value(t) => self.gen_as(x, t)?,
                        Some(x) => {
                            self.gen(x, None)?;
                            None
                        }
                        None => None,
                    };
                    self.scopes.pop();
                    let args: Vec<BlockArg> = v.into_iter().map(BlockArg::Value).collect();
                    self.b.ins().jump(merge, &args);
                }
                self.b.switch_to_block(merge);
                let v = if has_value(t) { Some(self.b.block_params(merge)[0]) } else { None };
                Ok((v, t))
            }
            E::Block(stmts) => {
                self.scopes.push(HashMap::new());
                let mut last = (None, NT::None);
                for (i, s) in stmts.iter().enumerate() {
                    let is_last = i + 1 == stmts.len();
                    last = self.gen(s, if is_last { want } else { None })?;
                }
                self.scopes.pop();
                Ok(last)
            }
            E::Let(pat, mutable, ann, value) => {
                let t = match ann {
                    Some(a) => match self.cx.resolve(a) {
                        Some((t, _)) => t,
                        None => return self.unsupported(a.line, a.col, "this type"),
                    },
                    None => self.ty_of(value, &mut vec![])?,
                };
                match &pat.k {
                    P::Bind(n) if has_value(t) => {
                        let v = self.gen_val(value, t)?;
                        self.bind(n, v, t, *mutable);
                    }
                    P::Wild => {
                        self.gen(value, None)?;
                    }
                    _ => return self.unsupported(pat.line, pat.col, "this kind of `let`"),
                }
                Ok((None, NT::None))
            }
            E::Assign(target, op, value) => {
                let E::Name(n) = &target.k else {
                    return self.unsupported(target.line, target.col, "assigning into lists or fields");
                };
                let Some((var, t, _)) = self.lookup(n) else {
                    return self.unsupported(target.line, target.col, &format!("the name '{}' here", n));
                };
                let v = if op == "=" {
                    self.gen_val(value, t)?
                } else {
                    let cur = self.b.use_var(var);
                    let vt = self.ty_of(value, &mut vec![])?;
                    let rv = self.gen_val(value, vt)?;
                    let (res, rt) = self.arith(&op[..1], cur, t, rv, vt, e)?;
                    self.coerce(Some(res), rt, t, e)?.unwrap()
                };
                self.b.def_var(var, v);
                Ok((None, NT::None))
            }
            E::While(cond, body) => {
                let head = self.b.create_block();
                let body_b = self.b.create_block();
                let exit = self.b.create_block();
                self.b.ins().jump(head, &[]);
                self.b.switch_to_block(head);
                let c = self.gen_val(cond, NT::Bool)?;
                self.b.ins().brif(c, body_b, &[], exit, &[]);
                self.b.switch_to_block(body_b);
                self.gen(body, None)?;
                self.b.ins().jump(head, &[]);
                self.b.switch_to_block(exit);
                Ok((None, NT::None))
            }
            E::For(pat, iter, body) => self.gen_for(pat, iter, body),
            E::Return(value) => {
                let ret = self.info.as_ref().map(|i| i.ret);
                let Some(ret) = ret else { return self.unsupported(e.line, e.col, "`return` outside a function") };
                let v = match value {
                    Some(x) if has_value(ret) => self.gen_as(x, ret)?,
                    Some(x) => {
                        self.gen(x, None)?;
                        None
                    }
                    None => None,
                };
                self.emit_return(v)?;
                Ok((None, NT::Never))
            }
            E::Call(f, args, kwargs) => {
                let mut srcs: Vec<Src> = vec![];
                let name = match &f.k {
                    E::Name(n) => n.clone(),
                    E::Attr(obj, AttrName::Field(n)) => {
                        srcs.push(Src::E(obj));
                        n.clone()
                    }
                    _ => return self.unsupported(e.line, e.col, "this kind of call"),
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
            E::Attr(obj, AttrName::Field(n)) => self.call(n, vec![Src::E(obj)], &[], e),
            _ => self.unsupported(e.line, e.col, kind_name(e)),
        }
    }

    fn overflow_msg(&mut self, e: &Expr) -> i64 {
        self.cx.msg(e.line, e.col, "E0703", "integer overflow (result doesn't fit in 64 bits)".into(), None)
    }

    fn arith(&mut self, op: &str, a: Value, ta: NT, b: Value, tb: NT, e: &Expr) -> R<(Value, NT)> {
        if op == "/" || ta == NT::Float || tb == NT::Float {
            let fa = self.coerce(Some(a), ta, NT::Float, e)?.unwrap();
            let fb = self.coerce(Some(b), tb, NT::Float, e)?.unwrap();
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
                        self.rt("jabr_fmod", &[fa, fb]).unwrap()
                    }
                }
                _ => return self.unsupported(e.line, e.col, &format!("`{}` on numbers", op)),
            };
            return Ok((v, NT::Float));
        }
        if ta != NT::Int || tb != NT::Int {
            return self.unsupported(e.line, e.col, &format!("`{}` on these values", op));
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
            "%" => {
                let is_zero = self.b.ins().icmp_imm(IntCC::Equal, b, 0);
                let msg = self.cx.msg(e.line, e.col, "E0707", "modulo by zero".into(), None);
                self.fail_if(is_zero, msg, None);
                // MIN % -1 would trap in hardware; its result is 0
                let minus_one = self.b.ins().icmp_imm(IntCC::Equal, b, -1);
                let one = self.b.ins().iconst(types::I64, 1);
                let safe_b = self.b.ins().select(minus_one, one, b);
                let r = self.b.ins().srem(a, safe_b);
                // Python semantics: the result has the sign of the divisor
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

    fn binary(&mut self, e: &Expr, op: &str, l: &Expr, r: &Expr) -> R<(Option<Value>, NT)> {
        if op == "and" || op == "or" {
            let lv = self.gen_val(l, NT::Bool)?;
            let rb = self.b.create_block();
            let merge = self.b.create_block();
            self.b.append_block_param(merge, types::I8);
            if op == "and" {
                self.b.ins().brif(lv, rb, &[], merge, &[BlockArg::Value(lv)]);
            } else {
                self.b.ins().brif(lv, merge, &[BlockArg::Value(lv)], rb, &[]);
            }
            self.b.switch_to_block(rb);
            let rv = self.gen_val(r, NT::Bool)?;
            self.b.ins().jump(merge, &[BlockArg::Value(rv)]);
            self.b.switch_to_block(merge);
            return Ok((Some(self.b.block_params(merge)[0]), NT::Bool));
        }
        if op == "in" {
            return self.unsupported(e.line, e.col, "`in`");
        }
        let lt = self.ty_of(l, &mut vec![])?;
        let rt = self.ty_of(r, &mut vec![])?;
        if !has_value(lt) || !has_value(rt) {
            return self.unsupported(e.line, e.col, "comparing with none");
        }
        let a = self.gen_val(l, lt)?;
        let b = self.gen_val(r, rt)?;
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
            let v = if lt == NT::Float || rt == NT::Float {
                let fa = self.coerce(Some(a), lt, NT::Float, e)?.unwrap();
                let fb = self.coerce(Some(b), rt, NT::Float, e)?.unwrap();
                self.b.ins().fcmp(fcc, fa, fb)
            } else {
                self.b.ins().icmp(icc, a, b)
            };
            return Ok((Some(v), NT::Bool));
        }
        let (v, t) = self.arith(op, a, lt, b, rt, e)?;
        Ok((Some(v), t))
    }

    fn gen_for(&mut self, pat: &Pat, iter: &Expr, body: &Expr) -> R<(Option<Value>, NT)> {
        let E::Call(f, args, kw) = &iter.k else {
            return self.unsupported(iter.line, iter.col, "loops over lists (only `for x in range(...)` is native)");
        };
        if !matches!(&f.k, E::Name(n) if n == "range") || !kw.is_empty() || args.is_empty() || args.len() > 3 {
            return self.unsupported(iter.line, iter.col, "loops over lists (only `for x in range(...)` is native)");
        }
        let vals: Vec<Value> = args.iter().map(|a| self.gen_val(a, NT::Int)).collect::<R<_>>()?;
        let (start, end, step) = match vals.len() {
            1 => (self.b.ins().iconst(types::I64, 0), vals[0], self.b.ins().iconst(types::I64, 1)),
            2 => (vals[0], vals[1], self.b.ins().iconst(types::I64, 1)),
            _ => (vals[0], vals[1], vals[2]),
        };
        if vals.len() == 3 {
            let zero_step = self.b.ins().icmp_imm(IntCC::Equal, step, 0);
            let msg = self.cx.msg(iter.line, iter.col, "E0420", "range step can't be 0".into(), None);
            self.fail_if(zero_step, msg, None);
        }
        let counter = self.b.declare_var(types::I64);
        self.b.def_var(counter, start);
        let head = self.b.create_block();
        let body_b = self.b.create_block();
        let exit = self.b.create_block();
        self.b.ins().jump(head, &[]);
        self.b.switch_to_block(head);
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
        self.gen(body, None)?;
        self.scopes.pop();
        let cur = self.b.use_var(counter);
        let next = self.b.ins().iadd(cur, step);
        self.b.def_var(counter, next);
        self.b.ins().jump(head, &[]);
        self.b.switch_to_block(exit);
        Ok((None, NT::None))
    }

    // ---------- calls ----------

    fn arg_type(&mut self, s: &Src) -> R<NT> {
        match s {
            Src::E(e) => self.ty_of(e, &mut vec![]),
            Src::V(_, t) => Ok(*t),
        }
    }

    fn arg_val(&mut self, s: Src, t: NT, node: &Expr) -> R<Value> {
        match s {
            Src::E(e) => self.gen_val(e, t),
            Src::V(v, vt) => Ok(self.coerce(Some(v), vt, t, node)?.unwrap()),
        }
    }

    fn call(&mut self, name: &str, srcs: Vec<Src>, kwargs: &[(String, Expr)], e: &Expr) -> R<(Option<Value>, NT)> {
        if self.lookup(name).is_some() {
            return self.unsupported(e.line, e.col, "calling a local variable");
        }
        if let Some(info) = self.cx.fns.get(name).cloned() {
            return self.call_user(&info, srcs, kwargs, e);
        }
        if !kwargs.is_empty() {
            return self.unsupported(e.line, e.col, "named arguments to builtins");
        }
        self.call_builtin(name, srcs, e)
    }

    fn check_refines(&mut self, refines: &[Refine], v: Value, t: NT, what: &str, line: usize, col: usize) -> R<()> {
        for r in refines {
            self.scopes.push(HashMap::new());
            self.bind("it", v, t, false);
            let ok = self.gen_val(&r.expr, NT::Bool)?;
            self.scopes.pop();
            let bad = self.b.ins().bxor_imm(ok, 1);
            let msg = self.cx.msg(
                line,
                col,
                "E0303",
                format!("{}: \u{1} is not a valid {} (needs `{}`)", what, r.alias, r.text),
                Some(format!("{} is defined as `{} where {}`", r.alias, r.base, r.text)),
            );
            self.fail_if(bad, msg, Some((v, t)));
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
        let mut args = vec![];
        for (i, s) in slots.into_iter().enumerate() {
            let Some(s) = s else { return self.unsupported(e.line, e.col, "this call") };
            let v = self.arg_val(s, info.params[i], e)?;
            args.push(v);
        }
        for i in 0..n {
            let what = format!("argument '{}' of {}", info.names[i], info.def.name);
            self.check_refines(&info.refines[i].clone(), args[i], info.params[i], &what, e.line, e.col)?;
        }
        if !info.def.requires.is_empty() {
            self.scopes.push(HashMap::new());
            for i in 0..n {
                self.bind(&info.names[i], args[i], info.params[i], false);
            }
            for (expr, text) in &info.def.requires {
                let ok = self.gen_val(expr, NT::Bool)?;
                let bad = self.b.ins().bxor_imm(ok, 1);
                let msg = self.cx.msg(
                    e.line,
                    e.col,
                    "E0301",
                    format!("requires failed for fn {}: {}", info.def.name, text),
                    Some(format!("the caller must pass values where `{}` is true", text)),
                );
                self.fail_if(bad, msg, None);
            }
            self.scopes.pop();
        }
        self.enter(&info.def.name, e.line, e.col);
        let f = self.fref(info.id);
        let call = self.b.ins().call(f, &args);
        let v = self.b.inst_results(call).first().copied();
        self.leave();
        Ok((v, info.ret))
    }

    fn call_builtin(&mut self, name: &str, srcs: Vec<Src>, e: &Expr) -> R<(Option<Value>, NT)> {
        if name == "print" {
            return self.gen_print(srcs, e);
        }
        let n = srcs.len();
        let fail_code = |s: &mut Self, code: &str, text: &str| s.cx.msg(e.line, e.col, code, text.into(), None);
        match (name, n) {
            ("assert", 1) | ("assert", 2) => {
                let mut it = srcs.into_iter();
                let cond = self.arg_val(it.next().unwrap(), NT::Bool, e)?;
                let text = match it.next() {
                    None => "assertion failed".to_string(),
                    Some(Src::E(Expr { k: E::Lit(Lit::Str(s)), .. })) => s.clone(),
                    Some(_) => return self.unsupported(e.line, e.col, "a non-literal assert message"),
                };
                let bad = self.b.ins().bxor_imm(cond, 1);
                let msg = fail_code(self, "E0706", &text);
                self.fail_if(bad, msg, None);
                return Ok((None, NT::None));
            }
            ("panic", 1) => {
                let text = match srcs.into_iter().next().unwrap() {
                    Src::E(Expr { k: E::Lit(Lit::Str(s)), .. }) => s.clone(),
                    _ => return self.unsupported(e.line, e.col, "a non-literal panic message"),
                };
                let msg = fail_code(self, "E0710", &text);
                self.fail_now(msg);
                return Ok((None, NT::Never));
            }
            ("now", 0) => return Ok((self.rt("jabr_now", &[]), NT::Float)),
            _ => {}
        }
        let ts: Vec<NT> = srcs.iter().map(|s| self.arg_type(s)).collect::<R<_>>()?;
        let numeric = |t: &NT| matches!(t, NT::Int | NT::Float);
        let any_float = ts.iter().any(|t| *t == NT::Float);
        let mut vals = vec![];
        if !ts.iter().all(numeric) || n == 0 {
            return self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name));
        }
        let want = if any_float { NT::Float } else { NT::Int };
        for (s, t) in srcs.into_iter().zip(ts.iter()) {
            let target = match name {
                "abs" | "min" | "max" | "pow" => want,
                _ => *t,
            };
            vals.push(self.arg_val(s, target, e)?);
        }
        let to_int = |s: &mut Self, v: Value| -> Value { s.b.ins().fcvt_to_sint_sat(types::I64, v) };
        let r = match (name, n) {
            ("abs", 1) => {
                if want == NT::Float {
                    (self.b.ins().fabs(vals[0]), NT::Float)
                } else {
                    (self.b.ins().iabs(vals[0]), NT::Int)
                }
            }
            ("min", 2) | ("max", 2) => {
                let v = match (name, want) {
                    ("min", NT::Float) => self.b.ins().fmin(vals[0], vals[1]),
                    ("max", NT::Float) => self.b.ins().fmax(vals[0], vals[1]),
                    ("min", _) => self.b.ins().smin(vals[0], vals[1]),
                    _ => self.b.ins().smax(vals[0], vals[1]),
                };
                (v, want)
            }
            ("div", 2) if !any_float => {
                let is_zero = self.b.ins().icmp_imm(IntCC::Equal, vals[1], 0);
                let msg = fail_code(self, "E0707", "division by zero");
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
                let f = self.coerce(Some(vals[0]), ts[0], NT::Float, e)?.unwrap();
                let zero = self.b.ins().f64const(0.0);
                let neg = self.b.ins().fcmp(FloatCC::LessThan, f, zero);
                let msg = fail_code(self, "E0420", "sqrt of a negative number");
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
                    (to_int(self, f), NT::Int)
                }
            }
            ("float", 1) => (self.coerce(Some(vals[0]), ts[0], NT::Float, e)?.unwrap(), NT::Float),
            ("pow", 2) => {
                if want == NT::Float {
                    (self.rt("jabr_pow_float", &[vals[0], vals[1]]).unwrap(), NT::Float)
                } else {
                    let neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, vals[1], 0);
                    let ib = self.b.create_block();
                    let fb = self.b.create_block();
                    let merge = self.b.create_block();
                    self.b.append_block_param(merge, types::I64);
                    self.b.ins().brif(neg, fb, &[], ib, &[]);
                    self.b.switch_to_block(fb);
                    let msg = self.cx.msg(
                        e.line,
                        e.col,
                        "E0801",
                        "the native backend doesn't support pow with a negative int exponent yet".into(),
                        Some("write pow(float(b), e) to get a float result".into()),
                    );
                    let id = self.b.ins().iconst(types::I64, msg);
                    self.rt("jabr_fail", &[id]);
                    self.b.ins().trap(TrapCode::unwrap_user(1));
                    self.b.switch_to_block(ib);
                    let msg = self.overflow_msg(e);
                    let id = self.b.ins().iconst(types::I64, msg);
                    let r = self.rt("jabr_pow_int", &[vals[0], vals[1], id]).unwrap();
                    self.b.ins().jump(merge, &[BlockArg::Value(r)]);
                    self.b.switch_to_block(merge);
                    (self.b.block_params(merge)[0], NT::Int)
                }
            }
            _ => return self.unsupported(e.line, e.col, &format!("calling '{}' with these arguments", name)),
        };
        Ok((Some(r.0), r.1))
    }

    fn print_value(&mut self, v: Option<Value>, t: NT) {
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
        let n = self.b.ins().iconst(types::I64, s.len() as i64);
        self.rt("jabr_print_str", &[p, n]);
    }

    fn gen_print(&mut self, srcs: Vec<Src>, _e: &Expr) -> R<(Option<Value>, NT)> {
        for (i, s) in srcs.into_iter().enumerate() {
            if i > 0 {
                self.rt("jabr_print_sep", &[]);
            }
            match s {
                Src::E(Expr { k: E::Lit(Lit::Str(text)), .. }) => self.print_text(text),
                Src::E(Expr { k: E::Str(parts), .. }) => {
                    for part in parts {
                        match part {
                            StrPart::Text(t) => self.print_text(t),
                            StrPart::Code(x) => {
                                let (v, t) = self.gen(x, None)?;
                                self.print_value(v, t);
                            }
                        }
                    }
                }
                Src::E(x) => {
                    let (v, t) = self.gen(x, None)?;
                    self.print_value(v, t);
                }
                Src::V(v, t) => self.print_value(Some(v), t),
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

    fn enter(&mut self, name: &str, line: usize, col: usize) {
        let addr = self.depth_addr();
        let d = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let d1 = self.b.ins().iadd_imm(d, 1);
        self.b.ins().store(MemFlags::trusted(), d1, addr, 0);
        let too_deep = self.b.ins().icmp_imm(IntCC::SignedGreaterThan, d1, MAX_DEPTH);
        let msg = self.cx.msg(
            line,
            col,
            "E0711",
            format!("stack overflow: more than {} nested calls (in fn {})", MAX_DEPTH, name),
            Some("check that the recursion reaches its base case".into()),
        );
        self.fail_if(too_deep, msg, None);
    }

    fn leave(&mut self) {
        let addr = self.depth_addr();
        let d = self.b.ins().load(types::I64, MemFlags::trusted(), addr, 0);
        let d1 = self.b.ins().iadd_imm(d, -1);
        self.b.ins().store(MemFlags::trusted(), d1, addr, 0);
    }

    fn emit_return(&mut self, v: Option<Value>) -> R<()> {
        if let Some(info) = self.info.clone() {
            if let Some(v) = v {
                let what = format!("return value of fn {}", info.def.name);
                self.check_refines(&info.ret_refines, v, info.ret, &what, info.def.line, info.def.col)?;
                if !info.def.ensures.is_empty() {
                    self.scopes.push(HashMap::new());
                    self.bind("result", v, info.ret, false);
                    for (expr, text) in &info.def.ensures {
                        let ok = self.gen_val(expr, NT::Bool)?;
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
                        self.fail_if(bad, msg, None);
                    }
                    self.scopes.pop();
                }
            }
        }
        let rets: Vec<Value> = v.into_iter().collect();
        self.b.ins().return_(&rets);
        let dead = self.b.create_block();
        self.b.switch_to_block(dead);
        Ok(())
    }
}

fn kind_name(e: &Expr) -> &'static str {
    match &e.k {
        E::List(_) => "lists",
        E::Map(_) => "maps",
        E::Tuple(_) => "tuples",
        E::Lambda(..) => "lambdas",
        E::Index(..) => "indexing",
        E::With(..) => "`with`",
        E::Match(..) => "`match`",
        E::Try(_) => "`?`",
        E::Attr(..) => "this field access",
        E::Str(_) | E::Lit(Lit::Str(_)) => "strings outside print(...)",
        _ => "this expression",
    }
}

/// Names of user functions an expression may call.
fn called_names(e: &Expr, out: &mut Vec<String>) {
    e.walk(&mut |n: &Expr| match &n.k {
        E::Call(f, _, _) | E::Pipe(_, f, _) => {
            if let E::Name(x) | E::Attr(_, AttrName::Field(x)) = &f.k {
                out.push(x.clone());
            }
        }
        E::Attr(_, AttrName::Field(x)) => out.push(x.clone()),
        _ => {}
    });
}

pub struct Native {
    module: JITModule,
    main: FuncId,
    messages: Vec<String>,
}

fn signature(module: &JITModule, params: &[NT], ret: NT) -> Signature {
    let mut sig = module.make_signature();
    for p in params {
        sig.params.push(AbiParam::new(clif(*p)));
    }
    if has_value(ret) {
        sig.returns.push(AbiParam::new(clif(ret)));
    }
    sig
}

/// Compile the main module to machine code. Returns every reason it can't be compiled natively.
pub fn compile(p: &Program, mid: usize) -> Result<Native, Vec<JabrError>> {
    let m = &p.modules[mid];
    let mut flags = settings::builder();
    flags.set("use_colocated_libcalls", "false").unwrap();
    flags.set("is_pic", "false").unwrap();
    flags.set("opt_level", "speed").unwrap();
    let isa = cranelift_native::builder()
        .expect("this CPU is supported by Cranelift")
        .finish(settings::Flags::new(flags))
        .expect("valid Cranelift settings");
    let mut jb = JITBuilder::with_isa(isa, default_libcall_names());
    for (name, ptr) in rt::symbols() {
        jb.symbol(name, ptr);
    }
    let mut module = JITModule::new(jb);

    let rt_sigs: &[(&'static str, &[Type], &[Type])] = &[
        ("jabr_print_int", &[types::I64], &[]),
        ("jabr_print_float", &[types::F64], &[]),
        ("jabr_print_bool", &[types::I8], &[]),
        ("jabr_print_none", &[], &[]),
        ("jabr_print_str", &[types::I64, types::I64], &[]),
        ("jabr_print_sep", &[], &[]),
        ("jabr_print_end", &[], &[]),
        ("jabr_fail", &[types::I64], &[]),
        ("jabr_fail_int", &[types::I64, types::I64], &[]),
        ("jabr_fail_float", &[types::I64, types::F64], &[]),
        ("jabr_fail_bool", &[types::I64, types::I8], &[]),
        ("jabr_now", &[], &[types::F64]),
        ("jabr_fmod", &[types::F64, types::F64], &[types::F64]),
        ("jabr_pow_float", &[types::F64, types::F64], &[types::F64]),
        ("jabr_pow_int", &[types::I64, types::I64, types::I64], &[types::I64]),
    ];
    let mut rt_ids = HashMap::new();
    for (name, params, rets) in rt_sigs {
        let mut sig = module.make_signature();
        sig.params.extend(params.iter().map(|t| AbiParam::new(*t)));
        sig.returns.extend(rets.iter().map(|t| AbiParam::new(*t)));
        rt_ids.insert(*name, module.declare_function(name, Linkage::Import, &sig).expect("declare runtime fn"));
    }
    let depth = module.declare_data("jabr_depth", Linkage::Local, true, false).expect("declare depth");
    let mut desc = DataDescription::new();
    desc.define_zeroinit(8);
    module.define_data(depth, &desc).expect("define depth");

    let mut cx = Cx {
        p,
        mid,
        module,
        fns: HashMap::new(),
        rt: rt_ids,
        depth,
        strings: HashMap::new(),
        messages: vec![],
        errors: vec![],
        file: m.file.clone(),
    };

    for item in &m.items {
        if let Item::Use(u) = item {
            cx.errors.push(
                JabrError::new("the native backend doesn't support `use` (modules) yet", u.line, u.col, "E0801")
                    .with_fix(Some("run this program with the interpreter: python -m jabr run FILE".into())),
            );
        }
    }

    // Only functions reachable from the top level (and main) are compiled.
    let user_fns: HashMap<String, Rc<FnDef>> = m
        .env
        .iter()
        .filter_map(|(k, v)| if let Val::UserFn(d, id) = v { (*id == mid).then(|| (k.clone(), d.clone())) } else { None })
        .collect();
    let mut queue: Vec<String> = vec![];
    for s in &m.stmts {
        called_names(s, &mut queue);
    }
    if user_fns.get("main").map_or(false, |d| d.params.is_empty()) {
        queue.push("main".into());
    }
    let mut reachable: Vec<String> = vec![];
    while let Some(n) = queue.pop() {
        if reachable.contains(&n) {
            continue;
        }
        if let Some(d) = user_fns.get(&n) {
            reachable.push(n.clone());
            called_names(&d.body, &mut queue);
            for (e, _) in d.requires.iter().chain(d.ensures.iter()) {
                called_names(e, &mut queue);
            }
        }
    }
    reachable.sort();

    let mut ok_sigs = true;
    for name in &reachable {
        let d = user_fns[name].clone();
        let mut params = vec![];
        let mut refines = vec![];
        for prm in &d.params {
            match cx.resolve(&prm.ty) {
                Some((t, r)) if has_value(t) => {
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
                        .with_fix(Some("native code supports int, float and bool parameters for now".into())),
                    );
                    ok_sigs = false;
                }
            }
        }
        let (ret, ret_refines) = match &d.ret {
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
                        .with_fix(Some("native code supports int, float, bool and none results for now".into())),
                    );
                    ok_sigs = false;
                    (NT::None, vec![])
                }
            },
        };
        if !ok_sigs {
            continue;
        }
        let sig = signature(&cx.module, &params, ret);
        let id = cx.module.declare_function(&format!("jabr_fn_{}", name), Linkage::Local, &sig).expect("declare fn");
        let names = d.params.iter().map(|p| p.name.clone()).collect();
        cx.fns.insert(name.clone(), Rc::new(FnInfo { id, params, names, refines, ret, ret_refines, def: d }));
    }
    if !ok_sigs || !cx.errors.is_empty() {
        let file = cx.file.clone();
        return Err(cx.errors.into_iter().map(|mut e| { e.file = Some(file.clone()); e }).collect());
    }

    let toplevel_names: HashSet<String> = m
        .stmts
        .iter()
        .filter_map(|s| if let E::Let(pat, ..) = &s.k { if let P::Bind(n) = &pat.k { Some(n.clone()) } else { None } } else { None })
        .collect();

    let mut ctx = cx.module.make_context();
    let mut fctx = FunctionBuilderContext::new();
    for name in &reachable {
        let info = cx.fns[name].clone();
        ctx.func.signature = signature(&cx.module, &info.params, info.ret);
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
                toplevel_names: toplevel_names.clone(),
            };
            for (i, v) in params.into_iter().enumerate() {
                g.bind(&info.names[i], v, info.params[i], false);
            }
            let res = if has_value(info.ret) {
                g.gen_as(&info.def.body, info.ret).and_then(|v| g.emit_return(v))
            } else {
                g.gen(&info.def.body, None).and_then(|_| g.emit_return(None))
            };
            // the block after the final return is unreachable but still needs an ending
            if has_value(info.ret) {
                let d = g.dummy(info.ret);
                g.b.ins().return_(&[d]);
            } else {
                g.b.ins().return_(&[]);
            }
            g.b.seal_all_blocks();
            g.b.finalize();
            res.is_ok()
        };
        if body_ok {
            if let Err(e) = cx.module.define_function(info.id, &mut ctx) {
                cx.errors.push(JabrError::new(format!("internal code generation error in fn {}: {:?}", name, e), info.def.line, info.def.col, "E0802"));
            }
        }
        cx.module.clear_context(&mut ctx);
    }

    // The top-level statements become one function, which then calls main() if it exists.
    let main_sig = cx.module.make_signature();
    let main_id = cx.module.declare_function("jabr_toplevel", Linkage::Local, &main_sig).expect("declare toplevel");
    ctx.func.signature = main_sig;
    let main_ok = {
        let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
        let entry = b.create_block();
        b.switch_to_block(entry);
        let mut g = Gen { cx: &mut cx, b, scopes: vec![HashMap::new()], info: None, frefs: HashMap::new(), toplevel_names: HashSet::new() };
        let mut ok = true;
        for s in &m.stmts {
            if g.gen(s, None).is_err() {
                ok = false;
            }
        }
        if ok {
            if let Some(info) = g.cx.fns.get("main").cloned() {
                if info.params.is_empty() {
                    let f = g.fref(info.id);
                    g.b.ins().call(f, &[]);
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

    if !cx.errors.is_empty() {
        let file = cx.file.clone();
        return Err(cx.errors.into_iter().map(|mut e| { e.file = Some(file.clone()); e }).collect());
    }
    cx.module.finalize_definitions().expect("finalize native code");
    Ok(Native { module: cx.module, main: main_id, messages: cx.messages })
}

impl Native {
    /// Run the compiled program on a thread with a large stack (for deep recursion).
    pub fn run(self) {
        let _ = rt::MESSAGES.set(self.messages.clone());
        let code = self.module.get_finalized_function(self.main) as usize;
        let handle = std::thread::Builder::new()
            .stack_size(1 << 30)
            .spawn(move || {
                let f: extern "C" fn() = unsafe { std::mem::transmute(code as *const u8) };
                f();
            })
            .expect("start program thread");
        let _ = handle.join();
        use std::io::Write;
        let _ = std::io::stdout().flush();
        drop(self.module);
    }
}
