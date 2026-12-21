//! Native Jabr toolchain. `jabr check FILE` type-checks; `jabr run FILE` compiles to machine code (Cranelift) and runs.
//! Tests and contract proofs still use the Python version for now.

// Some syntax-tree fields (contract texts, positions) are only used by later phases.
#![allow(dead_code)]

mod ast;
mod check;
mod codegen;
mod rt;
mod error;
mod lexer;
mod parser;
mod program;
mod suggest;

use error::JabrError;
use program::Program;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> String {
    format!(
        "Jabr {} (native toolchain)\n\n\
         usage:\n  \
         jabr check FILE    parse and type-check a file without running it\n  \
         jabr run FILE      compile to machine code and run (numeric subset for now)\n  \
         jabr version\n\n\
         options:\n  \
         --json             print errors as JSON (for tools and AI agents)\n\n\
         Testing and contract proofs: python -m jabr test|prove FILE\n",
        VERSION
    )
}

fn report(errors: &[JabrError], p: &Program, json: bool) {
    if json {
        let items: Vec<String> = errors.iter().map(|e| e.to_json()).collect();
        println!("{{\"ok\": false, \"errors\": [{}]}}", items.join(", "));
    } else {
        for e in errors {
            let src = e.file.as_ref().and_then(|f| p.sources.get(f)).map(|s| s.as_str());
            eprintln!("{}\n", e.format(src));
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let json = args.iter().any(|a| a == "--json");
    args.retain(|a| a != "--json");
    let code = match args.first().map(|s| s.as_str()) {
        None | Some("-h") | Some("--help") | Some("help") => {
            print!("{}", usage());
            0
        }
        Some("version") => {
            println!("jabr {} (native)", VERSION);
            0
        }
        Some("check") if args.len() == 2 => check(&args[1], json),
        Some("run") if args.len() == 2 => run(&args[1], json),
        Some(cmd @ ("test" | "prove")) => {
            eprintln!("the native jabr supports `check` and `run` so far; use `python -m jabr {}`", cmd);
            2
        }
        _ => {
            eprint!("{}", usage());
            2
        }
    };
    std::process::exit(code);
}

/// Type-check, compile to machine code with Cranelift, and run.
fn run(path: &str, json: bool) -> i32 {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("jabr: can't read {}: {}", path, e);
            return 2;
        }
    };
    let mut p = Program::new();
    let mid = match p.load_main(&src, path) {
        Err(e) => {
            report(&[e], &p, json);
            return 1;
        }
        Ok(mid) => mid,
    };
    if !p.static_errors.is_empty() {
        let errors = p.static_errors.clone();
        report(&errors, &p, json);
        return 1;
    }
    match codegen::compile(&p, mid) {
        Err(errors) => {
            report(&errors, &p, json);
            1
        }
        Ok(native) => {
            native.run();
            0
        }
    }
}

fn check(path: &str, json: bool) -> i32 {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("jabr: can't read {}: {}", path, e);
            return 2;
        }
    };
    let mut p = Program::new();
    match p.load_main(&src, path) {
        Err(e) => {
            report(&[e], &p, json);
            1
        }
        Ok(_) if !p.static_errors.is_empty() => {
            let errors = p.static_errors.clone();
            report(&errors, &p, json);
            1
        }
        Ok(_) => {
            if json {
                println!("{{\"ok\": true, \"errors\": []}}");
            } else {
                println!("{}: ok", path);
            }
            0
        }
    }
}
