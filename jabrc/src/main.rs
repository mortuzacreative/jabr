//! Native Jabr toolchain. `jabr check FILE` type-checks; `jabr run FILE` compiles to machine code (Cranelift) and runs;
//! `jabr build FILE` writes a self-contained executable.
//! Tests and contract proofs still use the Python version for now.

// Some syntax-tree fields (contract texts, positions) are only used by later phases.
#![allow(dead_code)]

mod ast;
mod check;
mod codegen;
mod embed;
mod error;
mod lexer;
mod link;
mod parser;
mod program;
mod suggest;

use error::JabrError;
use jabr_rt::{gc, rt};
use program::Program;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> String {
    format!(
        "Jabr {} (native toolchain)\n\n\
         usage:\n  \
         jabr check FILE    parse and type-check a file without running it\n  \
         jabr run FILE      compile to machine code and run\n  \
         jabr build FILE [-o OUT.exe] [--embed]   write a self-contained executable\n  \
         jabr version\n\n\
         options:\n  \
         --json             print errors as JSON (for tools and AI agents)\n  \
         --embed            build: embed the program and compile it when it starts,\n                     \
         instead of compiling it now (needs no linker)\n\n\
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
    // an executable made by `jabr build` runs its embedded program
    if let Some((name, src)) = embed::embedded() {
        std::process::exit(run_source(&src, &name, false));
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let json = args.iter().any(|a| a == "--json");
    args.retain(|a| a != "--json");
    let embed_mode = args.iter().any(|a| a == "--embed");
    args.retain(|a| a != "--embed");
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
        Some("build") if args.len() == 2 || (args.len() == 4 && args[2] == "-o") => {
            build(&args[1], args.get(3).map(|s| s.as_str()), embed_mode, json)
        }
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

fn read(path: &str) -> Result<String, i32> {
    std::fs::read_to_string(path).map_err(|e| {
        eprintln!("jabr: can't read {}: {}", path, e);
        2
    })
}

/// Load and type-check a program. Reports errors itself.
fn load(src: &str, path: &str, json: bool) -> Result<(Program, usize), i32> {
    let mut p = Program::new();
    let mid = match p.load_main(src, path) {
        Err(e) => {
            report(&[e], &p, json);
            return Err(1);
        }
        Ok(mid) => mid,
    };
    if !p.static_errors.is_empty() {
        let errors = p.static_errors.clone();
        report(&errors, &p, json);
        return Err(1);
    }
    Ok((p, mid))
}

/// Type-check and compile to machine code with Cranelift. Reports errors itself.
fn compile(src: &str, path: &str, json: bool) -> Result<codegen::Native, i32> {
    let (p, mid) = load(src, path, json)?;
    codegen::compile(&p, mid).map_err(|errors| {
        report(&errors, &p, json);
        1
    })
}

fn run_source(src: &str, path: &str, json: bool) -> i32 {
    match compile(src, path, json) {
        Ok(native) => {
            native.run();
            0
        }
        Err(code) => code,
    }
}

/// Type-check, compile to machine code with Cranelift, and run.
fn run(path: &str, json: bool) -> i32 {
    match read(path) {
        Ok(src) => run_source(&src, path, json),
        Err(code) => code,
    }
}

/// Check and compile now (so every error shows up at build time), then write the executable:
/// machine code linked with the runtime, or (with --embed) the toolchain with the source inside.
fn build(path: &str, out: Option<&str>, embed_mode: bool, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let out = match out {
        Some(o) => std::path::PathBuf::from(o),
        None => std::path::Path::new(path).with_extension(std::env::consts::EXE_EXTENSION),
    };
    let written = if embed_mode {
        if let Err(code) = compile(&src, path, json) {
            return code;
        }
        let name = std::path::Path::new(path).file_name().map_or(path.to_string(), |n| n.to_string_lossy().into_owned());
        embed::write(&out, &name, &src).map_err(|e| format!("can't write {}: {}", out.display(), e))
    } else {
        let (p, mid) = match load(&src, path, json) {
            Ok(x) => x,
            Err(code) => return code,
        };
        let obj = match codegen::compile_object(&p, mid) {
            Ok(o) => o,
            Err(errors) => {
                report(&errors, &p, json);
                return 1;
            }
        };
        link::link(&obj, &out)
    };
    match written {
        Ok(()) => {
            if json {
                println!("{{\"ok\": true, \"errors\": [], \"output\": {}}}", error::json_str(&out.to_string_lossy()));
            } else {
                println!("built {}", out.display());
            }
            0
        }
        Err(e) => {
            eprintln!("jabr: {}", e);
            2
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
