//! `jabr build FILE --form`: a web page with a form for each of the file's `pub` functions, in
//! one HTML file that works offline. The functions are compiled as for a JavaScript package
//! (see js.rs); form.html draws the page from the description made here:
//!   {title, fresh, types: [...], fns: [{name, label, doc, params, ret, requires, ensures}]}
//! `plain` is a rule in words ("must be at least 0"), or null where it can't be said simply.

use std::rc::Rc;

use crate::ast::{Expr, FnDef, Lit, StrPart, TypeExpr, E, T};
use crate::error::{json_str, JabrError};
use crate::js;
use crate::lower::fmt_type;
use crate::program::{Program, TiKind, TypeInfo};

const PAGE: &str = include_str!("form.html");
/// In every page made here, so that no other file is overwritten.
pub const MARK: &str = "Made by `jabr build --form`";

pub struct Form {
    pub html: String,
    pub functions: Vec<String>,
    pub left_out: Vec<(String, String)>,
}

pub fn page(p: &Program, mid: usize, stem: &str) -> Result<Form, Vec<JabrError>> {
    let (fns, left_out) = js::callable(p, mid)?;
    let code = js::code(p, mid, &fns)?;
    let mut d = Describe { p, types: vec![] };
    let list: Vec<String> = fns.iter().map(|f| d.function(mid, f)).collect();
    let mut types = vec![];
    while types.len() < d.types.len() {
        let ti = d.types[types.len()].clone();
        types.push(d.named(&ti));
    }
    // functions that can remember something between calls start afresh for each calculation
    let fresh = p.modules.iter().any(|m| m.stmts.iter().any(|s| matches!(s.k, E::Let(_, true, ..))));
    let title = humanize(stem);
    let about = format!("{{\"title\": {}, \"fresh\": {}, \"types\": [{}], \"fns\": [{}]}}", json_str(&title), fresh, types.join(", "), list.join(", "));
    let host = js::HOST.replace("\r\n", "\n").replace("\nexport ", "\n");
    // each part goes in once, so nothing in one is taken for the place of another
    let mut html = String::new();
    let page = PAGE.replace("\r\n", "\n");
    let mut rest = page.as_str();
    let title = title.replace('&', "&amp;").replace('<', "&lt;");
    for (mark, part) in [("%TITLE%", title), ("%CODE%", code), ("%ABOUT%", about.replace('<', "\\u003c")), ("%HOST%", host)] {
        let (before, after) = rest.split_once(mark).expect("form.html has every mark, in this order");
        html += before;
        html += &part;
        rest = after;
    }
    html += rest;
    Ok(Form { html, functions: fns.iter().map(|d| d.name.clone()).collect(), left_out })
}

/// `order_total` as people write it: "Order total".
fn humanize(name: &str) -> String {
    let s = name.replace(['_', '-'], " ").trim().to_string();
    let mut cs = s.chars();
    cs.next().map_or(s.clone(), |c| c.to_uppercase().collect::<String>() + cs.as_str())
}

fn opt(s: Option<String>) -> String {
    s.map_or("null".into(), |s| json_str(&s))
}

struct Describe<'p> {
    p: &'p Program,
    types: Vec<Rc<TypeInfo>>,
}

impl Describe<'_> {
    fn function(&mut self, mid: usize, f: &FnDef) -> String {
        let params: Vec<String> = f
            .params
            .iter()
            .map(|prm| {
                let default = prm.default.as_ref().map_or("null".to_string(), |(e, text)| {
                    format!("{{\"text\": {}, \"value\": {}}}", json_str(text), literal(e).unwrap_or("null".into()))
                });
                format!("{{\"name\": {}, \"label\": {}, \"type\": {}, \"default\": {}}}", json_str(&prm.name), json_str(&humanize(&prm.name)), self.ty(&prm.ty, mid), default)
            })
            .collect();
        let rules = |rules: &[(Expr, String)], result: bool| {
            let rs: Vec<String> = rules
                .iter()
                .map(|(e, text)| {
                    let mut on = vec![];
                    e.walk(&mut |x| {
                        if let E::Name(n) = &x.k {
                            if f.params.iter().any(|q| q.name == *n) && !on.contains(&json_str(n)) {
                                on.push(json_str(n));
                            }
                        }
                    });
                    let plain = plain(e, if result { "is" } else { "must be" });
                    format!("{{\"text\": {}, \"plain\": {}, \"on\": [{}]}}", json_str(text), opt(plain), on.join(", "))
                })
                .collect();
            rs.join(", ")
        };
        format!(
            "{{\"name\": {}, \"label\": {}, \"doc\": {}, \"params\": [{}], \"ret\": {}, \"requires\": [{}], \"ensures\": [{}]}}",
            json_str(&f.name),
            json_str(&humanize(&f.name)),
            json_str(&js::comment_above(self.p, mid, f.line).join("\n")),
            params.join(", "),
            f.ret.as_ref().map_or("{\"k\": \"none\"}".into(), |t| self.ty(t, mid)),
            rules(&f.requires, false),
            rules(&f.ensures, true)
        )
    }

    /// {k: kind, ...}; `rules` are those of the type names it's written with.
    fn ty(&mut self, t: &TypeExpr, mid: usize) -> String {
        let mut rules: Vec<String> = vec![];
        let (mut t, mut mid) = (t.clone(), mid);
        // through the names of other types to the type itself
        while let T::Name(n) = &t.k {
            let Some(ti) = self.p.find_type(n, mid) else { break };
            let TiKind::Alias(base, rule) = &ti.kind else { break };
            if let Some((e, text)) = rule {
                rules.push(format!("{{\"name\": {}, \"text\": {}, \"plain\": {}}}", json_str(&ti.name), json_str(text), opt(plain(e, "must be"))));
            }
            let base = base.clone();
            mid = ti.module;
            t = base;
        }
        let kind = match &t.k {
            T::Name(n) => match self.p.find_type(n, mid) {
                Some(ti) => {
                    let i = self.types.iter().position(|x| Rc::ptr_eq(x, &ti)).unwrap_or_else(|| {
                        self.types.push(ti.clone());
                        self.types.len() - 1
                    });
                    format!("\"k\": \"named\", \"i\": {}", i)
                }
                None => format!("\"k\": {}", json_str(n)),
            },
            T::List(x) => format!("\"k\": \"list\", \"of\": {}", self.ty(x, mid)),
            T::Opt(x) => format!("\"k\": \"opt\", \"of\": {}", self.ty(x, mid)),
            T::Map(a, b) => format!("\"k\": \"map\", \"key\": {}, \"val\": {}", self.ty(a, mid), self.ty(b, mid)),
            T::Res(a, b) => format!("\"k\": \"res\", \"ok\": {}, \"err\": {}", self.ty(a, mid), self.ty(b, mid)),
            T::Tuple(ts) => format!("\"k\": \"tuple\", \"of\": [{}]", ts.iter().map(|x| self.ty(x, mid)).collect::<Vec<_>>().join(", ")),
            T::Fn(..) => format!("\"k\": {}", json_str(&fmt_type(&t))),
        };
        format!("{{{}, \"rules\": [{}]}}", kind, rules.join(", "))
    }

    fn named(&mut self, ti: &Rc<TypeInfo>) -> String {
        let mut fields = |fs: &[(String, TypeExpr)]| {
            let fs: Vec<String> = fs
                .iter()
                .map(|(n, t)| format!("{{\"name\": {}, \"label\": {}, \"type\": {}}}", json_str(n), json_str(&humanize(n)), self.ty(t, ti.module)))
                .collect();
            fs.join(", ")
        };
        let body = match &ti.kind {
            TiKind::Record(fs) => format!("\"fields\": [{}]", fields(fs)),
            TiKind::Sum(vs) => {
                let vs: Vec<String> = vs.iter().map(|(v, fs)| format!("{{\"name\": {}, \"label\": {}, \"fields\": [{}]}}", json_str(v), json_str(&words(v)), fields(fs))).collect();
                format!("\"cases\": [{}]", vs.join(", "))
            }
            TiKind::Alias(..) => String::new(),
        };
        format!("{{\"name\": {}, \"label\": {}, {}}}", json_str(&ti.name), json_str(&words(&ti.name)), body)
    }
}

/// `NextDay` as people write it: "Next day".
fn words(name: &str) -> String {
    let mut out = String::new();
    let cs: Vec<char> = name.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        let starts = i > 0 && c.is_uppercase() && cs[i - 1].is_lowercase();
        if starts {
            out.push(' ');
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    humanize(&out)
}

/// A default that can be filled in, as JSON.
fn literal(e: &Expr) -> Option<String> {
    match &e.k {
        E::Lit(Lit::Int(n)) if n.unsigned_abs() < 1 << 53 => Some(n.to_string()),
        E::Lit(Lit::Float(x)) if x.is_finite() => Some(format!("{:?}", x)),
        E::Lit(Lit::Bool(b)) => Some(b.to_string()),
        E::Unary(op, x) if op == "-" => literal(x).filter(|s| s.starts_with(|c: char| c.is_ascii_digit())).map(|s| format!("-{}", s)),
        _ => string(e).map(|s| json_str(&s)),
    }
}

fn string(e: &Expr) -> Option<String> {
    match &e.k {
        E::Lit(Lit::Str(s)) => Some(s.clone()),
        E::Str(parts) => parts.iter().map(|x| if let StrPart::Text(t) = x { Some(t.as_str()) } else { None }).collect(),
        _ => None,
    }
}

/// A rule in words: "must be at least 0 and at most 100" for `it`, "Sales must be at least 0"
/// for a parameter, "The result is at most sales". None if it isn't made of simple comparisons.
fn plain(e: &Expr, be: &str) -> Option<String> {
    let mut parts = vec![];
    comparisons(e, &mut parts)?;
    let mut out = String::new();
    let mut last = None;
    for (subject, is) in parts {
        if last.as_ref() == Some(&subject) {
            out += &format!(" and {}", is);
            continue;
        }
        let shown = match subject.as_str() {
            "it" => String::new(),
            "the length of it" => "its length ".into(),
            s => format!("{} ", s),
        };
        let is = match is.as_str() {
            "not empty" if be == "must be" => "must not be empty".to_string(),
            _ => format!("{} {}", be, is),
        };
        out += &format!("{}{}{}", if out.is_empty() { "" } else { ", and " }, shown, is);
        last = Some(subject);
    }
    Some(if out.starts_with("must ") || out.starts_with("its ") { out } else { humanize(&out) })
}

fn comparisons(e: &Expr, out: &mut Vec<(String, String)>) -> Option<()> {
    let E::Binary(op, a, b) = &e.k else { return None };
    if op == "and" {
        comparisons(a, out)?;
        return comparisons(b, out);
    }
    let (mut a, mut b, mut op) = (a, b, op.as_str());
    if matches!(a.k, E::Lit(_)) {
        (a, b) = (b, a);
        op = match op {
            "<" => ">",
            "<=" => ">=",
            ">" => "<",
            ">=" => "<=",
            other => other,
        };
    }
    let subject = operand(a).filter(|_| !matches!(a.k, E::Lit(_) | E::Str(_)))?;
    let number = |n: i128| matches!(&b.k, E::Lit(Lit::Int(x)) if *x == n);
    let some = matches!(op, ">" | "!=") && number(0) || op == ">=" && number(1);
    if let (Some(whole), true) = (subject.strip_prefix("the length of "), some) {
        out.push((whole.to_string(), "not empty".into()));
        return Some(());
    }
    if op == "!=" && string(b).is_some_and(|s| s.is_empty()) {
        out.push((subject, "not empty".into()));
        return Some(());
    }
    let is = match op {
        ">=" => "at least ",
        "<=" => "at most ",
        ">" => "more than ",
        "<" => "less than ",
        "==" => "",
        "!=" => "something other than ",
        _ => return None,
    };
    out.push((subject, format!("{}{}", is, operand(b)?)));
    Some(())
}

/// A name, a length or a plain value, in words.
fn operand(e: &Expr) -> Option<String> {
    match &e.k {
        E::Name(n) if n == "result" => Some("the result".into()),
        E::Name(n) => Some(n.replace('_', " ")),
        E::Attr(x, crate::ast::AttrName::Field(f)) if f != "len" => Some(format!("the {} of {}", f.replace('_', " "), operand(x)?)),
        E::Call(f, args, kw) if kw.is_empty() && args.len() == 1 && matches!(&f.k, E::Name(n) if n == "len") => Some(format!("the length of {}", operand(&args[0])?)),
        E::Lit(Lit::Bool(_)) | E::Lit(Lit::None) => None,
        _ => literal(e),
    }
}
