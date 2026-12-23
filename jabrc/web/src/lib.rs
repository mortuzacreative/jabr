//! The Jabr front end compiled to WebAssembly, for the browser playground (playground/).
//!
//! Build: cargo build -p jabr_web --release --target wasm32-unknown-unknown
//!
//! It shares the native toolchain's source files (lexer, parser, type checker, formatter and the
//! WebAssembly backend), so the playground reports exactly the errors `jabr check` does. The
//! exports use plain numbers: the page writes the source into memory from `alloc`, calls a
//! function, and reads its answer from `out_ptr()` / `out_len()`.

#![allow(dead_code)]

#[path = "../../src/ast.rs"]
mod ast;
#[path = "../../src/check.rs"]
mod check;
#[path = "../../src/error.rs"]
mod error;
#[path = "../../src/fmt.rs"]
mod fmt;
#[path = "../../src/lexer.rs"]
mod lexer;
#[path = "../../src/lower.rs"]
mod lower;
#[path = "../../src/parser.rs"]
mod parser;
#[path = "../../src/pkg.rs"]
mod pkg;
#[path = "../../src/program.rs"]
mod program;
#[path = "../../src/suggest.rs"]
mod suggest;
#[path = "../../src/wasm.rs"]
mod wasm;

use std::cell::RefCell;

use error::JabrError;
use program::Program;

thread_local! {
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

const FILE: &str = "main.jabr";

/// Memory for the page to write the source into.
#[no_mangle]
pub extern "C" fn alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

#[no_mangle]
pub extern "C" fn dealloc(p: *mut u8, n: usize) {
    unsafe { drop(Vec::from_raw_parts(p, 0, n.max(1))) }
}

#[no_mangle]
pub extern "C" fn out_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn out_len() -> usize {
    OUT.with(|o| o.borrow().len())
}

fn input(p: *const u8, n: usize) -> String {
    let bytes = unsafe { std::slice::from_raw_parts(p, n) };
    String::from_utf8_lossy(bytes).into_owned()
}

fn answer(bytes: Vec<u8>) {
    OUT.with(|o| *o.borrow_mut() = bytes);
}

fn errors_json(errors: &[JabrError], p: Option<&Program>, src: &str) -> String {
    // each error as JSON, plus the text `jabr check` prints for it
    let items: Vec<String> = errors
        .iter()
        .map(|e| {
            let text = match p.and_then(|p| e.file.as_ref().and_then(|f| p.sources.get(f))) {
                Some(s) => e.format(Some(s)),
                None => e.format(Some(src)),
            };
            let j = e.to_json();
            format!("{}, \"text\": {}}}", &j[..j.len() - 1], error::json_str(&text))
        })
        .collect();
    format!("[{}]", items.join(", "))
}

fn load(src: &str) -> Result<(Program, usize), String> {
    let mut p = Program::new();
    match p.load_main(src, FILE) {
        Err(e) => Err(errors_json(&[e], Some(&p), src)),
        Ok(_) if !p.static_errors.is_empty() => {
            let errors = p.static_errors.clone();
            Err(errors_json(&errors, Some(&p), src))
        }
        Ok(mid) => Ok((p, mid)),
    }
}

/// Check a program: the answer is a JSON list of errors (empty when it's fine).
#[no_mangle]
pub extern "C" fn check(p: *const u8, n: usize) {
    let src = input(p, n);
    let out = match load(&src) {
        Ok(_) => "[]".to_string(),
        Err(json) => json,
    };
    answer(out.into_bytes());
}

/// Format a program: answers 1 and the formatted text, or 0 and the errors as JSON.
#[no_mangle]
pub extern "C" fn format(p: *const u8, n: usize) -> i32 {
    let src = input(p, n);
    match fmt::format(&src) {
        Ok(text) => {
            answer(text.into_bytes());
            1
        }
        Err(e) => {
            answer(errors_json(&[e], None, &src).into_bytes());
            0
        }
    }
}

/// Compile a program to a WebAssembly module: answers 1 and the module's bytes, or 0 and the
/// errors as JSON.
#[no_mangle]
pub extern "C" fn compile(p: *const u8, n: usize) -> i32 {
    let src = input(p, n);
    let (prog, mid) = match load(&src) {
        Ok(x) => x,
        Err(json) => {
            answer(json.into_bytes());
            return 0;
        }
    };
    match wasm::compile(&prog, mid) {
        Ok(bytes) => {
            answer(bytes);
            1
        }
        Err(errors) => {
            answer(errors_json(&errors, Some(&prog), &src).into_bytes());
            0
        }
    }
}
