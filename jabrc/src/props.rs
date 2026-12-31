//! Contract tests with random inputs, natively: the same rules as the interpreter's
//! jabr/props.py, step for step, so both make the same inputs, shrink them the same way and
//! report the same failures. (The random numbers come from Python's own generator, MT19937,
//! rebuilt here with Python's seeding and its `random`, `randint`, `choice` and `uniform`.)
//!
//! Each call runs on a thread of its own (rt::prop_call): a runtime error ends only that call,
//! and a call that takes too long is stopped at its next safe point.

use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::ast::*;
use crate::codegen::{PropNative, PropSpec};
use crate::error::{Extra, JabrError};
use crate::program::{Program, TiKind, TypeInfo, Val};

const CASES: usize = 100;
const MAX_TRIES: usize = 1000;
const CALL_LIMIT: Duration = Duration::from_millis(100);
const FN_BUDGET: Duration = Duration::from_secs(5);
const SHRINK_STEPS: usize = 400;
const ALPHABET: &str = "abcxyzABZ019 _-.@";

// ---------- Python's random numbers ----------

struct PyRandom {
    mt: [u32; 624],
    index: usize,
}

impl PyRandom {
    /// random.Random(seed) for a seed below 2**32.
    fn new(seed: u32) -> PyRandom {
        let mut r = PyRandom { mt: [0; 624], index: 624 };
        r.init_genrand(19650218);
        // init_by_array with the key [seed]
        let key = [seed];
        let (mut i, mut j) = (1usize, 0usize);
        for _ in 0..624 {
            let prev = r.mt[i - 1] ^ (r.mt[i - 1] >> 30);
            r.mt[i] = (r.mt[i] ^ prev.wrapping_mul(1664525)).wrapping_add(key[j]).wrapping_add(j as u32);
            i += 1;
            j += 1;
            if i >= 624 {
                r.mt[0] = r.mt[623];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..623 {
            let prev = r.mt[i - 1] ^ (r.mt[i - 1] >> 30);
            r.mt[i] = (r.mt[i] ^ prev.wrapping_mul(1566083941)).wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                r.mt[0] = r.mt[623];
                i = 1;
            }
        }
        r.mt[0] = 0x8000_0000;
        r.index = 624;
        r
    }

    fn init_genrand(&mut self, s: u32) {
        self.mt[0] = s;
        for i in 1..624 {
            self.mt[i] = 1812433253u32.wrapping_mul(self.mt[i - 1] ^ (self.mt[i - 1] >> 30)).wrapping_add(i as u32);
        }
    }

    fn next_u32(&mut self) -> u32 {
        if self.index >= 624 {
            for k in 0..624 {
                let y = (self.mt[k] & 0x8000_0000) | (self.mt[(k + 1) % 624] & 0x7fff_ffff);
                let mut v = self.mt[(k + 397) % 624] ^ (y >> 1);
                if y & 1 != 0 {
                    v ^= 0x9908_b0df;
                }
                self.mt[k] = v;
            }
            self.index = 0;
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    fn random(&mut self) -> f64 {
        let a = (self.next_u32() >> 5) as f64;
        let b = (self.next_u32() >> 6) as f64;
        (a * 67108864.0 + b) / 9007199254740992.0
    }

    fn getrandbits(&mut self, k: u32) -> u64 {
        if k <= 32 {
            return (self.next_u32() >> (32 - k)) as u64;
        }
        // more than 32 bits: 32-bit words, least significant first
        let mut out = 0u64;
        let mut shift = 0;
        let mut left = k;
        while left > 0 {
            let take = left.min(32);
            let mut w = self.next_u32() as u64;
            if take < 32 {
                w >>= 32 - take;
            }
            out |= w << shift;
            shift += 32;
            left -= take;
        }
        out
    }

    /// random._randbelow(n): uniform in 0..n.
    fn below(&mut self, n: u64) -> u64 {
        let k = 64 - n.leading_zeros();
        loop {
            let r = self.getrandbits(k);
            if r < n {
                return r;
            }
        }
    }

    fn randint(&mut self, a: i64, b: i64) -> i64 {
        a + self.below((b - a + 1) as u64) as i64
    }

    fn choice<T: Clone>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len() as u64) as usize].clone()
    }

    fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

// ---------- values ----------

/// A generated value, shaped like the interpreter's: an optional is the value or None, a
/// result is the Struct "Result" with Ok(value) / Err(error).
#[derive(Clone, Debug, PartialEq)]
enum PV {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<PV>),
    Tuple(Vec<PV>),
    Map(Vec<(PV, PV)>),
    Struct { tname: String, ctor: String, fields: Vec<(String, PV)> },
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"))
}

/// As the interpreter's show(v, True).
fn show(v: &PV) -> String {
    match v {
        PV::None => "none".into(),
        PV::Bool(b) => if *b { "true" } else { "false" }.into(),
        PV::Int(i) => i.to_string(),
        PV::Float(f) => {
            if f.is_nan() {
                "nan".into()
            } else if f.is_infinite() {
                if *f > 0.0 { "inf" } else { "-inf" }.into()
            } else {
                crate::rt::py_repr(*f)
            }
        }
        PV::Str(s) => quote(s),
        PV::List(xs) => format!("[{}]", xs.iter().map(show).collect::<Vec<_>>().join(", ")),
        PV::Tuple(xs) => format!("({}{})", xs.iter().map(show).collect::<Vec<_>>().join(", "), if xs.len() == 1 { "," } else { "" }),
        PV::Map(kv) => format!("{{{}}}", kv.iter().map(|(k, v)| format!("{}: {}", show(k), show(v))).collect::<Vec<_>>().join(", ")),
        PV::Struct { tname, ctor, fields } => {
            if tname == "Result" {
                format!("{}({})", ctor, show(&fields[0].1))
            } else if fields.is_empty() {
                ctor.clone()
            } else {
                format!("{}({})", ctor, fields.iter().map(|(k, x)| format!("{}: {}", k, show(x))).collect::<Vec<_>>().join(", "))
            }
        }
    }
}

/// Python's equality for dict.fromkeys (0.0 == -0.0).
fn same(a: &PV, b: &PV) -> bool {
    a == b
}

fn dedupe(xs: Vec<PV>) -> Vec<PV> {
    let mut out: Vec<PV> = vec![];
    for x in xs {
        if !out.iter().any(|y| same(y, &x)) {
            out.push(x);
        }
    }
    out
}

/// Simpler values to try in place of v, simplest first (props.py's smaller()).
fn smaller(v: &PV) -> Vec<PV> {
    match v {
        PV::Bool(b) => {
            if *b {
                vec![PV::Bool(false)]
            } else {
                vec![]
            }
        }
        PV::Int(v) => {
            let v = *v;
            let mut out = vec![];
            if v != 0 {
                out.push(0);
            }
            if v.abs() > 2 {
                out.push(if v > 0 { v / 2 } else { -((-v) / 2) });
            }
            if v < 0 {
                out.push(-v);
            }
            if v != 0 {
                out.push(if v > 0 { v - 1 } else { v + 1 });
            }
            dedupe(out.into_iter().map(PV::Int).collect()).into_iter().filter(|x| *x != PV::Int(v)).collect()
        }
        PV::Float(f) => {
            let f = *f;
            let mut out = vec![0.0, if f > 0.0 { 1.0 } else { -1.0 }, f.trunc()];
            if f.abs() > 2.0 {
                out.push((f / 2.0).round_ties_even());
            }
            if f < 0.0 {
                out.push(-f);
            }
            dedupe(out.into_iter().map(PV::Float).collect())
                .into_iter()
                .filter(|x| matches!(x, PV::Float(y) if *y != f && y.abs() <= f.abs()))
                .collect()
        }
        PV::Str(s) => {
            if s.is_empty() {
                return vec![];
            }
            let c: Vec<char> = s.chars().collect();
            let half: String = c[..c.len() / 2].iter().collect();
            let rest: String = c[1..].iter().collect();
            let init: String = c[..c.len() - 1].iter().collect();
            dedupe(vec![PV::Str(String::new()), PV::Str(half), PV::Str(rest), PV::Str(init)])
        }
        PV::List(xs) => {
            if xs.is_empty() {
                return vec![];
            }
            let mut out = vec![PV::List(vec![]), PV::List(xs[..xs.len() / 2].to_vec())];
            for i in 0..xs.len() {
                let mut w = xs.clone();
                w.remove(i);
                out.push(PV::List(w));
            }
            for (i, x) in xs.iter().enumerate() {
                for y in smaller(x) {
                    let mut w = xs.clone();
                    w[i] = y;
                    out.push(PV::List(w));
                }
            }
            out
        }
        PV::Tuple(xs) => {
            let mut out = vec![];
            for (i, x) in xs.iter().enumerate() {
                for y in smaller(x) {
                    let mut w = xs.clone();
                    w[i] = y;
                    out.push(PV::Tuple(w));
                }
            }
            out
        }
        PV::Map(kv) => {
            if kv.is_empty() {
                return vec![];
            }
            let mut out = vec![PV::Map(vec![])];
            for (drop, _) in kv {
                out.push(PV::Map(kv.iter().filter(|(k, _)| k != drop).cloned().collect()));
            }
            for (i, (_, x)) in kv.iter().enumerate() {
                for y in smaller(x) {
                    let mut w = kv.clone();
                    w[i].1 = y;
                    out.push(PV::Map(w));
                }
            }
            out
        }
        PV::Struct { tname, ctor, fields } => {
            let mut out = vec![];
            for (i, (_, x)) in fields.iter().enumerate() {
                for y in smaller(x) {
                    let mut w = fields.clone();
                    w[i].1 = y;
                    out.push(PV::Struct { tname: tname.clone(), ctor: ctor.clone(), fields: w });
                }
            }
            out
        }
        PV::None => vec![],
    }
}

// ---------- types ----------

const PRIMS: [&str; 7] = ["int", "float", "bool", "str", "bytes", "none", "any"];

fn find_type(p: &Program, name: &str, m: usize) -> Option<Rc<TypeInfo>> {
    p.find_type(name, m)
}

/// props.py's has_refinement: does checking a value of type T run a `where` rule somewhere?
fn has_refinement(p: &Program, t: &TypeExpr, m: usize, seen: &mut Vec<String>) -> bool {
    match &t.k {
        T::Name(n) => {
            if PRIMS.contains(&n.as_str()) || seen.contains(n) {
                return false;
            }
            let Some(ti) = find_type(p, n, m) else { return false };
            seen.push(n.clone());
            let r = match &ti.kind {
                TiKind::Alias(base, refine) => refine.is_some() || has_refinement(p, base, ti.module, seen),
                TiKind::Record(fields) => fields.iter().any(|(_, ft)| has_refinement(p, ft, ti.module, seen)),
                TiKind::Sum(vs) => vs.iter().any(|(_, fs)| fs.iter().any(|(_, ft)| has_refinement(p, ft, ti.module, seen))),
            };
            seen.pop();
            r
        }
        T::List(e) | T::Opt(e) => has_refinement(p, e, m, seen),
        T::Map(k, v) | T::Res(k, v) => has_refinement(p, k, m, seen) || has_refinement(p, v, m, seen),
        T::Tuple(items) => items.iter().any(|x| has_refinement(p, x, m, seen)),
        T::Fn(..) => false,
    }
}

/// The refinement types (alias, module) a value of type T can meet, for compiled checkers.
fn aliases_in(p: &Program, t: &TypeExpr, m: usize, out: &mut Vec<(String, usize)>, seen: &mut Vec<String>) {
    match &t.k {
        T::Name(n) => {
            if PRIMS.contains(&n.as_str()) || seen.contains(n) {
                return;
            }
            let Some(ti) = find_type(p, n, m) else { return };
            seen.push(n.clone());
            match &ti.kind {
                TiKind::Alias(base, _) => {
                    if !out.contains(&(n.clone(), ti.module)) {
                        out.push((n.clone(), ti.module));
                    }
                    aliases_in(p, base, ti.module, out, seen);
                }
                TiKind::Record(fields) => fields.iter().for_each(|(_, ft)| aliases_in(p, ft, ti.module, out, seen)),
                TiKind::Sum(vs) => vs.iter().for_each(|(_, fs)| fs.iter().for_each(|(_, ft)| aliases_in(p, ft, ti.module, out, seen))),
            }
        }
        T::List(e) | T::Opt(e) => aliases_in(p, e, m, out, seen),
        T::Map(k, v) | T::Res(k, v) => {
            aliases_in(p, k, m, out, seen);
            aliases_in(p, v, m, out, seen)
        }
        T::Tuple(items) => items.iter().for_each(|x| aliases_in(p, x, m, out, seen)),
        T::Fn(..) => {}
    }
}

enum Gen {
    Unsupported,
    Reject,
}

struct Ctx<'a> {
    p: &'a Program,
    rng: PyRandom,
    native: &'a PropNative,
    aliases: &'a [(String, usize)],
}

impl<'a> Ctx<'a> {
    /// props.py's Gen.value: a random value of type T.
    fn value(&mut self, t: &TypeExpr, m: usize, size: i64, depth: i64) -> Result<PV, Gen> {
        match &t.k {
            T::Name(n) => match n.as_str() {
                "int" => Ok(PV::Int(self.int_(size))),
                "float" => {
                    let pick = self.rng.random();
                    if pick < 0.2 {
                        return Ok(PV::Float(self.rng.choice(&[0.0, 1.0, -1.0, 0.5, -0.5, 2.0])));
                    }
                    if pick < 0.5 {
                        return Ok(PV::Float(self.int_(size) as f64));
                    }
                    let x = self.rng.uniform((-size * 10) as f64, (size * 10) as f64);
                    Ok(PV::Float(format!("{:.2}", x).parse().unwrap()))
                }
                "bool" => Ok(PV::Bool(self.rng.random() < 0.5)),
                "str" => {
                    let k = self.rng.randint(0, (2 + size.div_euclid(10)).min(12));
                    let chars: Vec<char> = ALPHABET.chars().collect();
                    Ok(PV::Str((0..k).map(|_| self.rng.choice(&chars)).collect()))
                }
                "none" => Ok(PV::None),
                "any" | "bytes" => Err(Gen::Unsupported),
                _ => {
                    let ti = find_type(self.p, n, m).ok_or(Gen::Unsupported)?;
                    match &ti.kind {
                        TiKind::Alias(base, _) => {
                            for _ in 0..50 {
                                let v = self.value(base, ti.module, size, depth)?;
                                if self.fits(&v, t, m) {
                                    return Ok(v);
                                }
                            }
                            Err(Gen::Reject)
                        }
                        TiKind::Record(fields) => {
                            let mut vals = vec![];
                            for (fname, ft) in fields {
                                vals.push((fname.clone(), self.value(ft, ti.module, size, depth - 1)?));
                            }
                            self.construct(&ti, &ti.name, fields, vals)
                        }
                        TiKind::Sum(vs) => {
                            let mut variants: Vec<(String, Vec<(String, TypeExpr)>)> = vs.clone();
                            if depth <= 0 {
                                let fewest = variants.iter().map(|(_, f)| f.len()).min().unwrap_or(0);
                                variants.retain(|(_, f)| f.len() == fewest);
                            }
                            let (vname, fields) = self.rng.choice(&variants);
                            let mut vals = vec![];
                            for (fname, ft) in &fields {
                                vals.push((fname.clone(), self.value(ft, ti.module, size, depth - 1)?));
                            }
                            if fields.is_empty() {
                                return Ok(PV::Struct { tname: ti.name.clone(), ctor: vname, fields: vec![] });
                            }
                            self.construct(&ti, &vname, &fields, vals)
                        }
                    }
                }
            },
            T::List(e) => {
                let k = if depth <= 0 { 0 } else { self.rng.randint(0, (1 + size.div_euclid(8)).min(8)) };
                let mut out = vec![];
                for _ in 0..k {
                    out.push(self.value(e, m, size, depth - 1)?);
                }
                Ok(PV::List(out))
            }
            T::Opt(inner) => {
                if depth <= 0 || self.rng.random() < 0.25 {
                    return Ok(PV::None);
                }
                self.value(inner, m, size, depth)
            }
            T::Map(k, v) => {
                if matches!(k.k, T::List(_) | T::Map(..)) || key_desc(self.p, k, m).is_none() {
                    return Err(Gen::Unsupported);
                }
                let n = if depth <= 0 { 0 } else { self.rng.randint(0, (1 + size.div_euclid(10)).min(5)) };
                let mut out: Vec<(PV, PV)> = vec![];
                for _ in 0..n {
                    // `out[key()] = value()`: Python makes the value first
                    let val = self.value(v, m, size, depth - 1)?;
                    let key = self.value(k, m, size, depth - 1)?;
                    match out.iter_mut().find(|(x, _)| *x == key) {
                        Some(slot) => slot.1 = val,
                        None => out.push((key, val)),
                    }
                }
                Ok(PV::Map(out))
            }
            T::Tuple(items) => {
                let mut out = vec![];
                for x in items {
                    out.push(self.value(x, m, size, depth)?);
                }
                Ok(PV::Tuple(out))
            }
            T::Res(ok, er) => {
                if self.rng.random() < 0.5 {
                    let v = self.value(ok, m, size, depth)?;
                    Ok(PV::Struct { tname: "Result".into(), ctor: "Ok".into(), fields: vec![("value".into(), v)] })
                } else {
                    let v = self.value(er, m, size, depth)?;
                    Ok(PV::Struct { tname: "Result".into(), ctor: "Err".into(), fields: vec![("error".into(), v)] })
                }
            }
            T::Fn(..) => Err(Gen::Unsupported),
        }
    }

    fn int_(&mut self, size: i64) -> i64 {
        let pick = self.rng.random();
        if pick < 0.15 {
            return self.rng.choice(&[0, 1, -1, 2, -2]);
        }
        if pick < 0.95 || size < 100 {
            let limit = (size * size).max(2);
            return self.rng.randint(-limit, limit);
        }
        self.rng.randint(-1_000_000, 1_000_000)
    }

    /// A record or variant from field values; Reject when a field's refinement type says no.
    fn construct(&mut self, ti: &Rc<TypeInfo>, ctor: &str, fields: &[(String, TypeExpr)], vals: Vec<(String, PV)>) -> Result<PV, Gen> {
        for ((_, ft), (_, v)) in fields.iter().zip(&vals) {
            if !self.fits(v, ft, ti.module) {
                return Err(Gen::Reject);
            }
        }
        Ok(PV::Struct { tname: ti.name.clone(), ctor: ctor.into(), fields: vals })
    }

    /// The interpreter's check(): does v fit type T (refinement rules included)?
    fn fits(&mut self, v: &PV, t: &TypeExpr, m: usize) -> bool {
        match (&t.k, v) {
            (T::Name(n), _) if PRIMS.contains(&n.as_str()) => true,
            (T::Name(n), _) => {
                let Some(ti) = find_type(self.p, n, m) else { return true };
                match &ti.kind {
                    TiKind::Alias(base, refine) => {
                        if !self.fits(v, base, ti.module) {
                            return false;
                        }
                        if refine.is_none() {
                            return true;
                        }
                        let Some(j) = self.aliases.iter().position(|(a, am)| a == n && *am == ti.module) else { return true };
                        let bits = to_bits(self.p, v, base, ti.module);
                        (self.native.validators[j])(bits as i64) != 0
                    }
                    _ => true, // a record or variant was checked when it was made
                }
            }
            (T::List(e), PV::List(xs)) => xs.iter().all(|x| self.fits(x, e, m)),
            (T::Opt(_), PV::None) => true,
            (T::Opt(inner), _) => self.fits(v, inner, m),
            (T::Map(k, val), PV::Map(kv)) => kv.iter().all(|(a, b)| self.fits(a, k, m) && self.fits(b, val, m)),
            (T::Tuple(ts), PV::Tuple(xs)) => ts.iter().zip(xs).all(|(t, x)| self.fits(x, t, m)),
            (T::Res(ok, er), PV::Struct { ctor, fields, .. }) => {
                let t = if ctor == "Ok" { ok } else { er };
                self.fits(&fields[0].1, t, m)
            }
            _ => true,
        }
    }
}

fn key_desc(p: &Program, t: &TypeExpr, m: usize) -> Option<i64> {
    match &t.k {
        T::Name(n) => match n.as_str() {
            "int" => Some(1),
            "float" => Some(2),
            "bool" => Some(3),
            "str" => Some(4),
            _ => match &find_type(p, n, m)?.kind {
                TiKind::Alias(base, _) => key_desc(p, base, m),
                _ => None,
            },
        },
        _ => None,
    }
}

fn is_bool(p: &Program, t: &TypeExpr, m: usize) -> bool {
    match &t.k {
        T::Name(n) if n == "bool" => true,
        T::Name(n) => matches!(find_type(p, n, m).map(|ti| (ti.kind.clone_alias(), ti.module)), Some((Some(base), am)) if is_bool(p, &base, am)),
        _ => false,
    }
}

trait AliasBase {
    fn clone_alias(&self) -> Option<TypeExpr>;
}

impl AliasBase for TiKind {
    fn clone_alias(&self) -> Option<TypeExpr> {
        match self {
            TiKind::Alias(b, _) => Some(b.clone()),
            _ => None,
        }
    }
}

fn obj(tag: i64, fields: Vec<u64>) -> u64 {
    let o = crate::rt::jabr_obj_new(tag, fields.len() as i64);
    for (i, f) in fields.into_iter().enumerate() {
        unsafe { *(o as *mut u64).add(2 + i) = f };
    }
    o as u64
}

/// A generated value in native code's representation for type T.
fn to_bits(p: &Program, v: &PV, t: &TypeExpr, m: usize) -> u64 {
    match (&t.k, v) {
        (T::Opt(_), PV::None) => 0,
        (T::Opt(inner), _) => obj(0, vec![to_bits(p, v, inner, m)]),
        (_, PV::None) => 0,
        (_, PV::Bool(b)) => *b as u64,
        (_, PV::Int(i)) => *i as u64,
        (T::Name(n), PV::Float(f)) if n == "int" => *f as i64 as u64,
        (_, PV::Float(f)) => f.to_bits(),
        (_, PV::Str(s)) => crate::rt::prop_str(s) as u64,
        (T::List(e), PV::List(xs)) => {
            let w = if is_bool(p, e, m) { 1 } else { 8 };
            let l = crate::rt::jabr_list_new(xs.len() as i64, w);
            for x in xs {
                crate::rt::jabr_list_push(l, to_bits(p, x, e, m), w);
            }
            l as u64
        }
        (T::Tuple(ts), PV::Tuple(xs)) => obj(0, ts.iter().zip(xs).map(|(t, x)| to_bits(p, x, t, m)).collect()),
        (T::Map(kt, vt), PV::Map(kv)) => {
            let map = crate::rt::jabr_map_new();
            let kd = key_desc(p, kt, m).unwrap_or(4);
            for (k, x) in kv {
                crate::rt::jabr_map_put(map, to_bits(p, k, kt, m), to_bits(p, x, vt, m), kd);
            }
            map as u64
        }
        (T::Res(ok, er), PV::Struct { ctor, fields, .. }) => {
            let (tag, t) = if ctor == "Ok" { (0, ok) } else { (1, er) };
            obj(tag, vec![to_bits(p, &fields[0].1, t, m)])
        }
        (T::Name(n), PV::Struct { ctor, fields, .. }) => {
            let Some(ti) = find_type(p, n, m) else { return 0 };
            match &ti.kind {
                TiKind::Alias(base, _) => to_bits(p, v, base, ti.module),
                TiKind::Record(decl) => obj(0, decl.iter().zip(fields).map(|((_, ft), (_, x))| to_bits(p, x, ft, ti.module)).collect()),
                TiKind::Sum(vs) => {
                    let tag = vs.iter().position(|(vn, _)| vn == ctor).unwrap_or(0);
                    let slots = vs.iter().map(|(_, f)| f.len()).max().unwrap_or(0);
                    let mut bits: Vec<u64> = vs[tag].1.iter().zip(fields).map(|((_, ft), (_, x))| to_bits(p, x, ft, ti.module)).collect();
                    bits.resize(slots, 0);
                    obj(tag as i64, bits)
                }
            }
        }
        (T::Name(n), _) => match find_type(p, n, m).map(|ti| (ti.kind.clone_alias(), ti.module)) {
            Some((Some(base), am)) => to_bits(p, v, &base, am),
            _ => 0,
        },
        _ => 0,
    }
}

// ---------- running ----------

/// One property test's result: (name shown, line, error) as `jabr test` reports it.
pub type PropResult = (String, usize, Result<(), JabrError>);

/// A runtime error from a call, read back from its printed form.
struct Failure {
    file: String,
    line: usize,
    col: usize,
    code: String,
    msg: String,
    fix: Option<String>,
    result: Option<String>,
    trace: Vec<String>,
}

fn parse_failure(text: &str) -> Option<Failure> {
    let first = text.lines().next()?;
    let at = first.find(": error[")?;
    let (loc, rest) = (&first[..at], &first[at + 8..]);
    let close = rest.find("]: ")?;
    let code = rest[..close].to_string();
    let msg = rest[close + 3..].to_string();
    let mut parts = loc.rsplitn(3, ':');
    let col = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    let file = parts.next()?.to_string();
    let mut f = Failure { file, line, col, code, msg, fix: None, result: None, trace: vec![] };
    for l in text.lines().skip(1) {
        if let Some(x) = l.strip_prefix("  fix: ") {
            f.fix = Some(x.to_string());
        } else if let Some(x) = l.strip_prefix("  in ") {
            f.trace.push(x.to_string());
        } else if let Some(x) = l.strip_prefix("  values: ") {
            if let Some(i) = x.rfind("result = ") {
                f.result = Some(x[i + 9..].to_string());
            }
        }
    }
    Some(f)
}

enum Outcome {
    Ok,
    Invalid,
    Skip,
    Fail(Failure),
}

fn attempt(native: &PropNative, k: usize, p: &Program, d: &FnDef, m: usize, args: &[PV]) -> Option<Outcome> {
    let fields: Vec<u64> = d.params.iter().zip(args).map(|(prm, a)| to_bits(p, a, &prm.ty, m)).collect();
    let tuple = obj(0, fields);
    let out = crate::rt::prop_call(native.wrappers[k], tuple as i64, CALL_LIMIT)?;
    Some(match out {
        crate::rt::PropOutcome::Returned => Outcome::Ok,
        crate::rt::PropOutcome::Slow => Outcome::Skip,
        crate::rt::PropOutcome::Failed(text) => {
            let Some(f) = parse_failure(&text) else { return Some(Outcome::Skip) };
            let own = f.trace.len() <= 1;
            if f.code == "E0301" && own && f.msg.starts_with(&format!("requires failed for fn {}:", d.name)) {
                Outcome::Invalid
            } else if (f.code == "E0303" || f.code == "E0401") && f.trace.is_empty() && f.msg.starts_with("argument '") {
                Outcome::Invalid
            } else if f.code == "E0711" {
                Outcome::Skip
            } else {
                Outcome::Fail(f)
            }
        }
    })
}

fn same_failure(a: &Failure, b: &Failure) -> bool {
    a.code == b.code && a.msg.split(':').next() == b.msg.split(':').next()
}

/// A function to test, as code generation names it.
fn target(d: &Rc<FnDef>) -> String {
    format!("{}{}", d.name, d.inst)
}

/// The functions to test, as the interpreter picks them.
fn targets(p: &Program, mid: usize, proven: &[String]) -> Vec<Rc<FnDef>> {
    let m = &p.modules[mid];
    let mut out = vec![];
    for item in &m.items {
        let Item::Fn(d) = item else { continue };
        if !d.effects.is_empty() {
            continue;
        }
        if !matches!(m.env.get(&d.name), Some(Val::UserFn(f, id)) if Rc::ptr_eq(f, d) && *id == mid) {
            continue;
        }
        let checks_ensures = !d.ensures.is_empty() && !proven.contains(&d.name);
        let refined = d.ret.as_ref().map_or(false, |r| has_refinement(p, r, mid, &mut vec![]));
        if checks_ensures || refined {
            let n = d.letters().len();
            if n == 0 {
                out.push(d.clone());
            } else {
                // a generic function is tested with ints
                let int = TypeExpr { k: T::Name("int".into()), line: 0, col: 0 };
                let inst = crate::lower::inst_name(p, vec![int; n]);
                out.extend(crate::lower::copy_of(p, mid, d, &inst).map(Rc::new));
            }
        }
    }
    out
}

/// Run the property tests of the main module (after its `test` blocks).
pub fn run(p: &Program, mid: usize) -> Vec<PropResult> {
    let proven = match crate::prove::Z3::load() {
        Ok(z3) => crate::prove::proven_functions(p, mid, &z3),
        Err(_) => vec![],
    };
    let mut candidates = targets(p, mid, &proven);
    // only what native code can compile (each alone first, so one doesn't stop the others)
    let aliases_for = |ds: &[Rc<FnDef>]| -> Vec<(String, usize)> {
        let mut out = vec![];
        for d in ds {
            for prm in &d.params {
                aliases_in(p, &prm.ty, mid, &mut out, &mut vec![]);
            }
        }
        out
    };
    candidates.retain(|d| {
        let one = std::slice::from_ref(d);
        crate::codegen::props_compile(p, mid, &PropSpec { targets: vec![target(d)], aliases: aliases_for(one) })
    });
    if candidates.is_empty() {
        return vec![];
    }
    let aliases = aliases_for(&candidates);
    let spec = PropSpec { targets: candidates.iter().map(target).collect(), aliases: aliases.clone() };
    let Ok(native) = crate::codegen::compile_props(p, mid, &spec) else { return vec![] };
    if let Some(setup) = native.setup {
        // the module's `let`s, for the functions that use them
        match crate::rt::prop_call(setup, 0, Duration::from_secs(10)) {
            Some(crate::rt::PropOutcome::Returned) => {}
            _ => return vec![],
        }
    }
    let mut results = vec![];
    for (k, d) in candidates.iter().enumerate() {
        match check_fn(p, mid, &native, &aliases, k, d) {
            Some(r) => results.push(r),
            None => continue,
        }
    }
    results
}

fn check_fn(p: &Program, mid: usize, native: &PropNative, aliases: &[(String, usize)], k: usize, d: &Rc<FnDef>) -> Option<PropResult> {
    let mut cx = Ctx { p, rng: PyRandom::new(crc32(d.name.as_bytes())), native, aliases };
    let start = Instant::now();
    let (mut passed, mut skipped, mut tries) = (0usize, 0usize, 0usize);
    let mut cap: i64 = 100;
    while passed < CASES && tries < MAX_TRIES && start.elapsed() < FN_BUDGET {
        tries += 1;
        let size = (1 + (passed * 99 / CASES) as i64).min(cap);
        let mut args = vec![];
        let mut rejected = false;
        for prm in &d.params {
            match cx.value(&prm.ty, mid, size, 3) {
                Ok(v) => args.push(v),
                Err(Gen::Unsupported) => return None, // parameters of this type can't be generated
                Err(Gen::Reject) => {
                    rejected = true;
                    break;
                }
            }
        }
        if rejected {
            continue;
        }
        match attempt(native, k, p, d, mid, &args)? {
            Outcome::Ok => passed += 1,
            Outcome::Skip => {
                skipped += 1;
                cap = (size / 2).max(1);
            }
            Outcome::Invalid => {}
            Outcome::Fail(f) => {
                let (args, f) = shrink(native, k, p, d, mid, args, f);
                return Some((format!("contracts of fn {}", d.name), d.line, Err(report(p, d, &args, f))));
            }
        }
    }
    let mut name = format!("contracts of fn {} ({} random inputs", d.name, passed);
    if skipped > 0 {
        name.push_str(&format!("; {} skipped as too slow or too deep", skipped));
    }
    if passed < CASES / 10 {
        name.push_str("; few inputs satisfied `requires`");
    }
    Some((name + ")", d.line, Ok(())))
}

fn shrink(native: &PropNative, k: usize, p: &Program, d: &FnDef, mid: usize, mut args: Vec<PV>, mut f: Failure) -> (Vec<PV>, Failure) {
    let mut steps = 0;
    let mut improved = true;
    while improved && steps < SHRINK_STEPS {
        improved = false;
        'args: for i in 0..args.len() {
            for cand in smaller(&args[i]) {
                steps += 1;
                let mut trial = args.clone();
                trial[i] = cand;
                if let Some(Outcome::Fail(g)) = attempt(native, k, p, d, mid, &trial) {
                    if same_failure(&g, &f) {
                        args = trial;
                        f = g;
                        improved = true;
                        break 'args;
                    }
                }
                if steps >= SHRINK_STEPS {
                    break 'args;
                }
            }
        }
    }
    (args, f)
}

fn report(_p: &Program, d: &FnDef, args: &[PV], f: Failure) -> JabrError {
    let inputs: Vec<(String, String)> = d.params.iter().zip(args).map(|(prm, v)| (prm.name.clone(), show(v))).collect();
    let fix = if f.code == "E0302" {
        f.fix.clone()
    } else {
        Some(format!(
            "fn {} fails for this input, which satisfies its `requires`: fix the body, or rule the input out with `requires` or a refinement type",
            d.name
        ))
    };
    let mut e = JabrError::new(f.msg, f.line, f.col, &f.code).with_fix(fix);
    e.file = Some(f.file);
    e.extra.push(("input".into(), Extra::Values(inputs)));
    if let Some(r) = f.result {
        e.extra.push(("result".into(), Extra::Text(r)));
    }
    let own = format!("fn {}", d.name);
    e.trace = f.trace.into_iter().filter(|t| *t != own).collect();
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_random_numbers() {
        // the same numbers as Python's random.Random(12345) and random.Random(zlib.crc32(b"area"))
        let mut r = PyRandom::new(12345);
        assert_eq!(r.random(), 0.41661987254534116);
        assert_eq!(r.randint(-100, 100), -98);
        assert_eq!(r.choice(&"abcdefg".chars().collect::<Vec<_>>()), 'g');
        assert_eq!(r.uniform(-5.0, 5.0), 3.252065092537432);
        assert_eq!(r.randint(-1_000_000, 1_000_000), -373707);
        assert_eq!(r.getrandbits(45), 12965884090554);
        assert_eq!(crc32(b"area"), 0xd7943d68);
        let mut r = PyRandom::new(crc32(b"area"));
        assert_eq!(r.random(), 0.2767411933393986);
        assert_eq!(r.randint(0, 3), 3);
    }
}
