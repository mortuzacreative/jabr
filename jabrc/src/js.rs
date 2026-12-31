//! `jabr build FILE --js`: a JavaScript package with the file's `pub` functions, for apps
//! written in JavaScript or TypeScript. The functions are compiled to WebAssembly (see
//! wasm::compile_library); the package's own files are
//!   index.js      the module, and an export for each function
//!   index.d.ts    their TypeScript types, with each function's signature and contracts
//!   host.mjs      the host functions and the conversion of values (jabrc/wasm/host.mjs)
//!   package.json  written once; edits to it are kept

use std::path::Path;
use std::rc::Rc;

use crate::ast::{type_letter, Expr, FnDef, Item, TypeExpr, T};
use crate::error::{json_str, JabrError};
use crate::lower::fmt_type;
use crate::program::{Program, TiKind, TypeInfo};
use crate::wasm;

pub const HOST: &str = include_str!("../wasm/host.mjs");

/// Words that can't name a variable in JavaScript, but can name a Jabr function or parameter.
const RESERVED: [&str; 44] = [
    "arguments", "async", "await", "case", "catch", "class", "const", "debugger", "default", "delete", "do", "enum", "eval", "export",
    "extends", "finally", "function", "implements", "import", "instanceof", "interface", "new", "null", "package", "private", "protected",
    "public", "static", "super", "switch", "this", "throw", "try", "typeof", "undefined", "void", "yield", "declare", "NaN", "Infinity",
    "globalThis", "JabrError", "abstract", "get",
];

pub struct Package {
    /// (name, contents)
    pub files: Vec<(&'static str, String)>,
    pub functions: Vec<String>,
    /// `pub` functions that aren't in it, and why
    pub left_out: Vec<(String, String)>,
}

/// Why JavaScript can't call this function, if it can't.
fn obstacle(p: &Program, mid: usize, d: &FnDef) -> Option<String> {
    if let Some(e) = d.effects.iter().find(|e| *e != "io") {
        return Some(format!("it uses {}, which WebAssembly can't", e));
    }
    let types = d.params.iter().map(|prm| &prm.ty).chain(&d.ret);
    types.into_iter().find_map(|t| cant_cross(p, mid, t, &mut vec![]))
}

fn cant_cross(p: &Program, mid: usize, t: &TypeExpr, seen: &mut Vec<Rc<TypeInfo>>) -> Option<String> {
    match &t.k {
        T::Fn(..) => Some("it takes or returns a function".into()),
        T::List(x) | T::Opt(x) => cant_cross(p, mid, x, seen),
        T::Map(a, b) | T::Res(a, b) => cant_cross(p, mid, a, seen).or_else(|| cant_cross(p, mid, b, seen)),
        T::Tuple(ts) => ts.iter().find_map(|x| cant_cross(p, mid, x, seen)),
        T::Name(n) => {
            let Some(ti) = p.find_type(n, mid) else {
                return type_letter(n).map(|_| "it's generic: write one for the types you need, which calls it".to_string());
            };
            if seen.iter().any(|s| Rc::ptr_eq(s, &ti)) {
                return None;
            }
            seen.push(ti.clone());
            match &ti.kind {
                TiKind::Record(fs) => fs.iter().find_map(|(_, x)| cant_cross(p, ti.module, x, seen)),
                TiKind::Sum(vs) => vs.iter().flat_map(|(_, fs)| fs).find_map(|(_, x)| cant_cross(p, ti.module, x, seen)),
                TiKind::Alias(x, _) => cant_cross(p, ti.module, x, seen),
            }
        }
    }
}

/// The `pub` functions JavaScript can call (at least one), and the names of the others with why not.
#[allow(clippy::type_complexity)]
pub fn callable(p: &Program, mid: usize) -> Result<(Vec<Rc<FnDef>>, Vec<(String, String)>), Vec<JabrError>> {
    let (mut fns, mut left_out) = (vec![], vec![]);
    for item in &p.modules[mid].items {
        let Item::Fn(d) = item else { continue };
        match obstacle(p, mid, d) {
            _ if !d.is_pub => {}
            Some(why) => left_out.push((d.name.clone(), why)),
            None => fns.push(d.clone()),
        }
    }
    if fns.is_empty() {
        let text = match left_out.first() {
            Some((n, why)) => format!("no function JavaScript can call: {} is left out, because {}", n, why),
            None => "no function JavaScript can call: nothing here is `pub`".to_string(),
        };
        let mut e = JabrError::new(text, 1, 1, "E0801").with_fix(Some("write `pub fn` for the functions to call from JavaScript".into()));
        e.file = Some(p.modules[mid].file.clone());
        return Err(vec![e]);
    }
    Ok((fns, left_out))
}

/// These functions compiled to WebAssembly, in base64.
pub fn code(p: &Program, mid: usize, fns: &[Rc<FnDef>]) -> Result<String, Vec<JabrError>> {
    wasm::compile_library(p, mid, fns).map(|bytes| base64(&bytes))
}

/// Make the package for module `mid`; `name` is its npm name.
pub fn package(p: &Program, mid: usize, name: &str) -> Result<Package, Vec<JabrError>> {
    let (fns, left_out) = callable(p, mid)?;
    let code = code(p, mid, &fns)?;

    let mut index = String::from("// Made by `jabr build --js`. Don't edit it: change the Jabr file and build again.\n");
    index += "import { JabrError, loadLibrary } from \"./host.mjs\";\n\n";
    index += &format!("const $code = \"{}\";\n", code);
    index += "const $fns = loadLibrary(Uint8Array.from(atob($code), (c) => c.charCodeAt(0)));\n\n";
    index += "export { JabrError };\n";
    for d in &fns {
        index += &if RESERVED.contains(&d.name.as_str()) {
            format!("const ${0} = $fns[\"{0}\"];\nexport {{ ${0} as {0} }};\n", d.name)
        } else {
            format!("export const {0} = $fns[\"{0}\"];\n", d.name)
        };
    }

    let json = format!(
        "{{\n  \"name\": {},\n  \"version\": \"1.0.0\",\n  \"type\": \"module\",\n  \"main\": \"./index.js\",\n  \"types\": \"./index.d.ts\",\n  \
         \"exports\": {{\n    \".\": {{\n      \"types\": \"./index.d.ts\",\n      \"default\": \"./index.js\"\n    }}\n  }},\n  \
         \"jabr\": {}\n}}\n",
        json_str(name),
        json_str(env!("CARGO_PKG_VERSION"))
    );
    let types = Types { p, named: vec![] }.file(mid, &fns);
    Ok(Package {
        files: vec![("index.js", index), ("index.d.ts", types), ("host.mjs", HOST.replace("\r\n", "\n")), ("package.json", json)],
        functions: fns.iter().map(|d| d.name.clone()).collect(),
        left_out,
    })
}

/// Write the package's files. A folder with something else in it is left alone.
pub fn write(dir: &Path, package: &Package) -> Result<(), String> {
    let json = dir.join("package.json");
    let ours = std::fs::read_to_string(&json).is_ok_and(|s| s.contains("\"jabr\""));
    let used = dir.exists() && std::fs::read_dir(dir).map_or(true, |mut d| d.next().is_some());
    if used && !ours {
        return Err(format!("{} already has something else in it; choose another folder with -o", dir.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {}", dir.display(), e))?;
    for (name, text) in &package.files {
        let path = dir.join(name);
        if *name == "package.json" && ours {
            continue; // (it may have been edited: the name, the version)
        }
        std::fs::write(&path, text).map_err(|e| format!("can't write {}: {}", path.display(), e))?;
    }
    Ok(())
}

/// A name npm allows, from a file's: lower case, with `-` for anything unusual.
pub fn npm_name(stem: &str) -> String {
    let s: String = stem.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    let s = s.trim_matches(|c| c == '-' || c == '_');
    if s.is_empty() {
        "jabr-rules".into()
    } else {
        s.to_string()
    }
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { DIGITS[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}

/// Writes index.d.ts.
struct Types<'p> {
    p: &'p Program,
    /// the Jabr types used so far, with their names here
    named: Vec<(Rc<TypeInfo>, String)>,
}

impl Types<'_> {
    fn file(mut self, mid: usize, fns: &[Rc<FnDef>]) -> String {
        let mut out = String::from("// Made by `jabr build --js`. Don't edit it: change the Jabr file and build again.\n\n");
        out += "/** Thrown when a contract or a type's rule is broken, or anything else stops the Jabr code. */\n\
                export class JabrError extends Error {\n  \
                /** Jabr's code for the kind of error, like \"E0301\". */\n  readonly code: string;\n  \
                /** What to do about it. */\n  readonly fix?: string;\n  \
                /** The values involved, as text. */\n  readonly values?: string;\n  \
                /** The whole error, as `jabr run` prints it. */\n  readonly report: string;\n}\n";
        for d in fns {
            let params: Vec<String> = d
                .params
                .iter()
                .enumerate()
                .map(|(i, prm)| {
                    let name = if RESERVED.contains(&prm.name.as_str()) { format!("{}_", prm.name) } else { prm.name.clone() };
                    let mut t = self.ts(&prm.ty, mid);
                    if let T::Map(k, v) = &prm.ty.k {
                        // (a plain object will do for a map with text keys)
                        if matches!(&k.k, T::Name(n) if n == "str") {
                            t += &format!(" | {{ [key: string]: {} }}", self.ts(v, mid));
                        }
                    }
                    // (`?` only if nothing after it is required)
                    match &prm.default {
                        Some(_) if d.params[i..].iter().all(|q| q.default.is_some()) => format!("{}?: {}", name, t),
                        Some(_) => format!("{}: {} | undefined", name, t),
                        None => format!("{}: {}", name, t),
                    }
                })
                .collect();
            let ret = match &d.ret {
                Some(TypeExpr { k: T::Name(n), .. }) if n == "none" => "void".to_string(),
                Some(t) => self.ts(t, mid),
                None => "void".to_string(),
            };
            let mut doc = comment_above(self.p, mid, d.line);
            if !doc.is_empty() {
                doc.push(String::new());
            }
            doc.push("```".into());
            let sig: Vec<String> = d
                .params
                .iter()
                .map(|prm| format!("{}: {}{}", prm.name, fmt_type(&prm.ty), prm.default.as_ref().map_or(String::new(), |(_, s)| format!(" = {}", s))))
                .collect();
            doc.push(format!("fn {}({}){}", d.name, sig.join(", "), d.ret.as_ref().map_or(String::new(), |t| format!(" -> {}", fmt_type(t)))));
            let contracts = |word: &str, cs: &[(Expr, String)]| cs.iter().map(|(_, s)| format!("  {} {}", word, s)).collect::<Vec<_>>();
            doc.extend(contracts("requires", &d.requires));
            doc.extend(contracts("ensures", &d.ensures));
            doc.push("```".into());
            let (head, tail) = if RESERVED.contains(&d.name.as_str()) {
                (format!("declare function ${}", d.name), format!("export {{ ${0} as {0} }};\n", d.name))
            } else {
                (format!("export function {}", d.name), String::new())
            };
            out += &format!("\n{}{}({}): {};\n{}", jsdoc(&doc, ""), head, params.join(", "), ret, tail);
        }
        let mut k = 0;
        while k < self.named.len() {
            let (ti, name) = self.named[k].clone();
            k += 1;
            out += "\n";
            match &ti.kind {
                TiKind::Record(fs) => {
                    let fs: Vec<String> = fs.iter().map(|(n, t)| format!("  {}: {};\n", n, self.ts(t, ti.module))).collect();
                    out += &format!("export interface {} {{\n{}}}\n", name, fs.concat());
                }
                TiKind::Sum(vs) => {
                    let plain = vs.iter().all(|(_, fs)| fs.is_empty());
                    let vs: Vec<String> = vs
                        .iter()
                        .map(|(v, fs)| {
                            let fs: Vec<String> = fs.iter().map(|(n, t)| format!("; {}: {}", n, self.ts(t, ti.module))).collect();
                            if plain { format!("\n  | \"{}\"", v) } else { format!("\n  | {{ type: \"{}\"{} }}", v, fs.concat()) }
                        })
                        .collect();
                    out += &format!("export type {} ={};\n", name, vs.concat());
                }
                TiKind::Alias(t, rule) => {
                    if let Some((_, text)) = rule {
                        out += &jsdoc(&[format!("`{} where {}`", fmt_type(t), text)], "");
                    }
                    out += &format!("export type {} = {};\n", name, self.ts(t, ti.module));
                }
            }
        }
        out
    }

    fn ts(&mut self, t: &TypeExpr, mid: usize) -> String {
        match &t.k {
            T::Name(n) => match n.as_str() {
                "int" | "float" => "number".into(),
                "bool" => "boolean".into(),
                "str" => "string".into(),
                "none" => "null".into(),
                _ => self.p.find_type(n, mid).map_or("unknown".into(), |ti| self.name(&ti)),
            },
            T::List(x) => match self.ts(x, mid) {
                s if s.contains(' ') => format!("({})[]", s),
                s => format!("{}[]", s),
            },
            T::Opt(x) => format!("{} | null", self.ts(x, mid)),
            T::Map(k, v) => format!("globalThis.Map<{}, {}>", self.ts(k, mid), self.ts(v, mid)),
            T::Tuple(ts) => format!("[{}]", ts.iter().map(|x| self.ts(x, mid)).collect::<Vec<_>>().join(", ")),
            T::Res(a, b) => format!("{{ ok: true; value: {} }} | {{ ok: false; error: {} }}", self.ts(a, mid), self.ts(b, mid)),
            T::Fn(..) => "never".into(),
        }
    }

    /// The name of a Jabr type here (types of different modules can have the same).
    fn name(&mut self, ti: &Rc<TypeInfo>) -> String {
        if let Some((_, n)) = self.named.iter().find(|(t, _)| Rc::ptr_eq(t, ti)) {
            return n.clone();
        }
        let taken = |n: &str| RESERVED.contains(&n) || matches!(n, "string" | "number" | "boolean" | "object" | "any" | "unknown" | "never" | "symbol" | "bigint")
            || self.named.iter().any(|(_, m)| m == n);
        let mut name = ti.name.clone();
        let mut k = 2;
        while taken(&name) {
            name = format!("{}_{}", ti.name, k);
            k += 1;
        }
        self.named.push((ti.clone(), name.clone()));
        name
    }
}

/// The `#` comment right above a line.
pub fn comment_above(p: &Program, mid: usize, line: usize) -> Vec<String> {
    let Some(src) = p.sources.get(&p.modules[mid].file) else { return vec![] };
    let lines: Vec<&str> = src.lines().collect();
    let above = lines[..(line - 1).min(lines.len())].iter().rev().map_while(|l| l.trim().strip_prefix('#'));
    let mut out: Vec<String> = above.map(|l| l.strip_prefix(' ').unwrap_or(l).to_string()).collect();
    out.reverse();
    out
}

fn jsdoc(lines: &[String], indent: &str) -> String {
    let clean: Vec<String> = lines.iter().map(|l| l.replace("*/", "*\u{200b}/")).collect();
    if let [one] = clean.as_slice() {
        return format!("{}/** {} */\n", indent, one);
    }
    let body: String = clean.iter().map(|l| format!("{} * {}\n", indent, l).replace(" * \n", " *\n")).collect();
    format!("{0}/**\n{1}{0} */\n", indent, body)
}
