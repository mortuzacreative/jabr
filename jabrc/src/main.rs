//! Native Jabr toolchain. `jabr check FILE` type-checks; `jabr run FILE` compiles to machine code (Cranelift) and runs;
//! `jabr build FILE` writes a self-contained executable.

// Some syntax-tree fields (contract texts, positions) are only used by later phases.
#![allow(dead_code)]

mod ast;
mod check;
mod codegen;
mod embed;
mod error;
mod fmt;
mod lexer;
mod lower;
mod lsp;
mod link;
mod parser;
mod pkg;
mod program;
mod prove;
mod props;
mod refs;
mod suggest;
mod form;
mod js;
mod wasm;

use error::JabrError;
use jabr_rt::{gc, rt};
use program::Program;

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn usage() -> String {
    format!(
        "Jabr {} (native toolchain)\n\n\
         usage:\n  \
         jabr check FILE    parse and type-check a file without running it\n  \
         jabr run FILE [ARGS...] [-- ARGS...]   compile to machine code and run; args() gives\n                     \
         ARGS (after `--`, even ones like --json)\n  \
         jabr build FILE [-o OUT.exe] [--embed]   write a self-contained executable\n  \
         jabr build FILE --wasm [-o OUT.wasm]   write WebAssembly (needs Node.js or a browser to run)\n  \
         jabr build FILE --js [-o DIR]   write a JavaScript package with the file's `pub` functions\n  \
         jabr build FILE --form [-o OUT.html]   write a web page with a form for each `pub` function\n  \
         jabr test FILE     run the file's `test` blocks, then its contracts with random inputs\n  \
         jabr prove FILE    which contracts hold for every input (needs the Z3 library)\n  \
         jabr lsp           a language server for editors (errors as you type, formatting)\n  \
         jabr new NAME      start a package (jabr.toml, main.jabr)\n  \
         jabr deps [--update]   fetch the dependencies in jabr.toml (git), pinned in jabr.lock\n  \
         jabr add NAME [RANGE]   add a registry package to jabr.toml (newest release) and install it\n  \
         jabr search [WORD]   list the registry's packages\n  \
         jabr fmt FILE... [--check]   rewrite files in the canonical layout\n  \
         jabr version\n\n\
         options:\n  \
         --json             print errors as JSON (for tools and AI agents)\n  \
         --embed            build: embed the program and compile it when it starts,\n                     \
         instead of compiling it now (needs no linker)\n\n\
         Documentation: https://mortuzacreative.github.io/jabr/\n",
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
    if let Some(bundle) = embed::embedded() {
        let _ = rt::PROGRAM_ARGS.set(std::env::args().skip(1).collect());
        std::process::exit(match load_bundle(bundle).and_then(|(p, mid)| compile(&p, mid, false)) {
            Ok(native) => {
                native.run();
                0
            }
            Err(code) => code,
        });
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // everything after `--` goes to the program (args()) as it is: `jabr run app.jabr -- --json`
    let passed: Vec<String> = match args.iter().position(|a| a == "--") {
        Some(i) => {
            let rest = args[i + 1..].to_vec();
            args.truncate(i);
            rest
        }
        None => vec![],
    };
    let json = args.iter().any(|a| a == "--json");
    args.retain(|a| a != "--json");
    let embed_mode = args.iter().any(|a| a == "--embed");
    args.retain(|a| a != "--embed");
    let wasm_mode = args.iter().any(|a| a == "--wasm");
    args.retain(|a| a != "--wasm");
    let js_mode = args.iter().any(|a| a == "--js");
    args.retain(|a| a != "--js");
    let form_mode = args.iter().any(|a| a == "--form");
    args.retain(|a| a != "--form");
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
        Some("fmt") if args.len() >= 2 => format_files(&args[1..], json),
        Some("lsp") => lsp::run(),
        Some("deps") => {
            let update = args.iter().any(|a| a == "--update");
            let mut out = vec![];
            match pkg::install(std::path::Path::new("."), update, 0, &mut out) {
                Ok(()) => {
                    for l in &out {
                        println!("{}", l);
                    }
                    if out.is_empty() {
                        println!("no dependencies");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("jabr: {}", e);
                    1
                }
            }
        }
        Some("add") if args.len() == 2 || args.len() == 3 => {
            let mut out = vec![];
            let r = pkg::add(std::path::Path::new("."), &args[1], args.get(2).map(|s| s.as_str()), &mut out);
            for l in &out {
                println!("{}", l);
            }
            match r {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("jabr: {}", e);
                    1
                }
            }
        }
        Some("search") if args.len() <= 2 => match pkg::search(std::path::Path::new("."), args.get(1).map(|s| s.as_str()).unwrap_or("")) {
            Ok(found) => {
                if found.is_empty() {
                    println!("no packages found");
                }
                for f in found {
                    println!("{}", f);
                }
                0
            }
            Err(e) => {
                eprintln!("jabr: {}", e);
                1
            }
        },
        Some("new") if args.len() == 2 => match pkg::new_project(&args[1]) {
            Ok(()) => {
                println!("created {0}/ (jabr.toml, main.jabr): cd {0} and run `jabr run main.jabr`", args[1]);
                0
            }
            Err(e) => {
                eprintln!("jabr: {}", e);
                1
            }
        },
        Some("run") if args.len() >= 2 => {
            let _ = rt::PROGRAM_ARGS.set([&args[2..], &passed[..]].concat()); // what args() gives
            run(&args[1], json)
        }
        Some("build") if args.len() == 2 || (args.len() == 4 && args[2] == "-o") => {
            if form_mode {
                build_form(&args[1], args.get(3).map(|s| s.as_str()), json)
            } else if js_mode {
                build_js(&args[1], args.get(3).map(|s| s.as_str()), json)
            } else if wasm_mode {
                build_wasm(&args[1], args.get(3).map(|s| s.as_str()), json)
            } else {
                build(&args[1], args.get(3).map(|s| s.as_str()), embed_mode, json)
            }
        }
        Some("test") if args.len() == 2 => test(&args[1], json),
        Some("prove") if args.len() == 2 => prove_file(&args[1], json),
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
    load_into(Program::new(), src, path, json)
}

fn load_into(mut p: Program, src: &str, path: &str, json: bool) -> Result<(Program, usize), i32> {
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

fn load_bundle(b: embed::Bundle) -> Result<(Program, usize), i32> {
    let (name, src) = b.main();
    let mut p = Program::new();
    p.bundled = b.modules();
    load_into(p, &src, &name, false)
}

/// Compile to machine code with Cranelift. Reports errors itself.
fn compile(p: &Program, mid: usize, json: bool) -> Result<codegen::Native, i32> {
    codegen::compile(p, mid).map_err(|errors| {
        report(&errors, p, json);
        1
    })
}

fn run_source(src: &str, path: &str, json: bool) -> i32 {
    match load(src, path, json).and_then(|(p, mid)| compile(&p, mid, json)) {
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
/// machine code linked with the runtime, or (with --embed, or where there's no linker) the
/// toolchain with the source inside.
fn build(path: &str, out: Option<&str>, embed_mode: bool, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let out = match out {
        Some(o) => std::path::PathBuf::from(o),
        None => std::path::Path::new(path).with_extension(std::env::consts::EXE_EXTENSION),
    };
    let (p, mid) = match load(&src, path, json) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let no_linker = !embed_mode && !link::available();
    let bundle = embed::Bundle::of(&p, path, &src);
    let written = if embed_mode || no_linker {
        if let Err(code) = compile(&p, mid, json) {
            return code;
        }
        embed::write(&out, &bundle).map_err(|e| format!("can't write {}: {}", out.display(), e))
    } else {
        // error messages in the program name its files: by their short names, not with this
        // computer's folders. (Errors reported now do have the full names.)
        let obj = load_bundle(bundle).ok().and_then(|(p, mid)| codegen::compile_object(&p, mid).ok());
        let obj = match obj.map_or_else(|| codegen::compile_object(&p, mid), Ok) {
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
                if no_linker {
                    println!("(it holds the compiler too, because no linker was found; with Rust's GNU toolchain installed it's about 1 MB)");
                }
            }
            0
        }
        Err(e) => {
            eprintln!("jabr: {}", e);
            2
        }
    }
}

/// `jabr fmt FILE...`: rewrite each file in the canonical layout. With --check, change nothing
/// and list the files that aren't formatted (exit 1 if there are any).
fn format_files(args: &[String], json: bool) -> i32 {
    let check_only = args.iter().any(|a| a == "--check");
    let mut code = 0;
    let mut changed = vec![];
    for path in args.iter().filter(|a| *a != "--check") {
        let src = match read(path) {
            Ok(s) => s,
            Err(c) => return c,
        };
        match fmt::format(&src) {
            Err(mut e) => {
                e.file = Some(path.clone());
                let mut p = Program::new();
                p.sources.insert(path.clone(), src.clone());
                report(&[e], &p, json);
                code = 1;
            }
            Ok(out) => {
                if out != src.replace("\r\n", "\n") {
                    changed.push(path.clone());
                    if !check_only {
                        if let Err(e) = std::fs::write(path, &out) {
                            eprintln!("jabr: can't write {}: {}", path, e);
                            return 2;
                        }
                    }
                }
            }
        }
    }
    if json {
        let items: Vec<String> = changed.iter().map(|c| error::json_str(c)).collect();
        println!("{{\"ok\": {}, \"changed\": [{}]}}", code == 0 && (!check_only || changed.is_empty()), items.join(", "));
    } else {
        for c in &changed {
            println!("{} {}", if check_only { "not formatted:" } else { "formatted" }, c);
        }
    }
    if check_only && !changed.is_empty() {
        code = 1;
    }
    code
}

/// `jabr test FILE`: run each `test` block in a child process (`jabr test FILE` again, with
/// JABR_TEST_RUN=i), so a runtime error in one test is a failure of that test only. Prints what
/// the tests printed, then the results, in the same form as the interpreter.
fn test(path: &str, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let (p, mid) = match load(&src, path, json) {
        Ok(x) => x,
        Err(code) => return code,
    };
    if let Ok(i) = std::env::var("JABR_TEST_RUN") {
        // the child: one test
        let i: usize = i.parse().unwrap_or(0);
        return match codegen::compile_test(&p, mid, i) {
            Ok(native) => {
                native.run();
                0
            }
            Err(errors) => {
                report(&errors, &p, false);
                1
            }
        };
    }
    let tests = p.modules[mid].tests.clone();
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("jabr: can't find the jabr executable: {}", e);
            return 2;
        }
    };
    let mut results: Vec<(String, usize, Result<(), String>)> = vec![];
    let mut errors_json: Vec<Option<String>> = vec![]; // for property tests: the error as JSON
    for (i, t) in tests.iter().enumerate() {
        let out = std::process::Command::new(&exe)
            .args(["test", path])
            .env("JABR_TEST_RUN", i.to_string())
            .stdin(std::process::Stdio::null())
            .output();
        let out = match out {
            Ok(o) => o,
            Err(e) => {
                eprintln!("jabr: can't run a test: {}", e);
                return 2;
            }
        };
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let mut verdict: Option<Result<(), String>> = None;
        let mut printed = String::new();
        for line in stdout.split_inclusive('\n') {
            if let Some(rest) = line.trim_end_matches('\n').strip_prefix(rt::TEST_MARK) {
                verdict = Some(match rest.strip_prefix("FAIL ") {
                    Some(msg) => Err(msg.replace("\\n", "\n")),
                    None => Ok(()),
                });
                printed.pop(); // the blank line printed before the marker
            } else {
                printed.push_str(line);
            }
        }
        print!("{}", printed);
        let verdict = verdict.unwrap_or_else(|| {
            let err = String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n");
            Err(err.trim_end().to_string())
        });
        results.push((t.name.clone(), t.line, verdict));
        errors_json.push(None);
    }
    // then the contracts, with random inputs (as the interpreter does after the test blocks)
    for (name, line, r) in props::run(&p, mid) {
        match r {
            Ok(()) => {
                results.push((name, line, Ok(())));
                errors_json.push(None);
            }
            Err(e) => {
                let src = e.file.as_ref().and_then(|f| p.sources.get(f)).map(|s| s.as_str());
                results.push((name, line, Err(e.format(src))));
                errors_json.push(Some(e.to_json()));
            }
        }
    }
    let passed = results.iter().filter(|r| r.2.is_ok()).count();
    let failed = results.len() - passed;
    if json {
        let items: Vec<String> = results
            .iter()
            .zip(errors_json.iter())
            .map(|((name, line, r), ej)| {
                let mut s = format!("{{\"name\": {}, \"line\": {}, \"ok\": {}", error::json_str(name), line, r.is_ok());
                if let Err(msg) = r {
                    match ej {
                        Some(j) => s.push_str(&format!(", \"error\": {}", j)),
                        None => s.push_str(&format!(", \"error\": {{\"msg\": {}}}", error::json_str(msg))),
                    }
                }
                s + "}"
            })
            .collect();
        println!("{{\"ok\": {}, \"passed\": {}, \"failed\": {}, \"tests\": [{}]}}", failed == 0, passed, failed, items.join(", "));
    } else {
        for (name, line, r) in &results {
            match r {
                Ok(()) => println!("PASS  {}", name),
                Err(msg) => {
                    println!("FAIL  {}  ({}:{})", name, path, line);
                    for l in msg.split('\n') {
                        println!("      {}", l);
                    }
                }
            }
        }
        println!("\n{} passed, {} failed", passed, failed);
    }
    if failed == 0 {
        0
    } else {
        1
    }
}

/// `jabr prove FILE`: which contracts hold for every input (Z3), in the interpreter's format.
fn prove_file(path: &str, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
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
        eprintln!("fix these errors first; contracts are proven only for well-typed code:");
        let errors = p.static_errors.clone();
        report(&errors, &p, json);
        return 1;
    }
    let z3 = match prove::Z3::load() {
        Ok(z) => z,
        Err(msg) => {
            eprintln!("{}", msg);
            return 2;
        }
    };
    let (errors, rep) = prove::prove(&p, mid, &z3);
    let count = |s: &str| rep.iter().filter(|r| r.1 == s).count();
    let (proven, fails, runtime) = (count("proven"), count("fails"), count("runtime"));
    if json {
        let contracts: Vec<String> = rep
            .iter()
            .map(|(l, s, w)| format!("{{\"line\": {}, \"status\": {}, \"what\": {}}}", l, error::json_str(s), error::json_str(w)))
            .collect();
        let errs: Vec<String> = errors.iter().map(|e| e.to_json()).collect();
        println!(
            "{{\"ok\": {}, \"proven\": {}, \"fails\": {}, \"runtime\": {}, \"contracts\": [{}], \"errors\": [{}]}}",
            fails == 0, proven, fails, runtime, contracts.join(", "), errs.join(", ")
        );
    } else {
        for (line, status, what) in &rep {
            let label = match *status {
                "proven" => "PROVEN ",
                "fails" => "FAILS  ",
                _ => "RUNTIME",
            };
            println!("{}  {}:{}  {}", label, path, line, what);
        }
        if !errors.is_empty() {
            println!();
            for e in &errors {
                let src = p.sources.get(path).map(|s| s.as_str());
                eprintln!("{}\n", e.format(src));
            }
        }
        println!("\n{} proven, {} failing, {} left to runtime checks", proven, fails, runtime);
    }
    if fails == 0 {
        0
    } else {
        1
    }
}

/// `jabr build FILE --wasm`: a WebAssembly module (see wasm.rs for what it supports so far).
fn build_wasm(path: &str, out: Option<&str>, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let (p, mid) = match load(&src, path, json) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let bytes = match wasm::compile(&p, mid) {
        Ok(b) => b,
        Err(errors) => {
            report(&errors, &p, json);
            return 1;
        }
    };
    let out = match out {
        Some(o) => std::path::PathBuf::from(o),
        None => std::path::Path::new(path).with_extension("wasm"),
    };
    if let Err(e) = std::fs::write(&out, bytes) {
        eprintln!("jabr: can't write {}: {}", out.display(), e);
        return 2;
    }
    if json {
        println!("{{\"ok\": true, \"errors\": [], \"output\": {}}}", error::json_str(&out.to_string_lossy()));
    } else {
        // the runner is in wasm/ next to jabr.exe in a release, or in jabrc/wasm/ in the repository
        let exe = std::env::current_exe().unwrap_or_default();
        let runner = [exe.parent(), exe.ancestors().nth(3)].into_iter().flatten().map(|d| d.join("wasm").join("run.mjs")).find(|p| p.exists());
        let runner = runner.map_or("jabrc/wasm/run.mjs".to_string(), |p| p.to_string_lossy().into_owned());
        println!("built {} (run it with: node \"{}\" {})", out.display(), runner, out.display());
    }
    0
}

/// `jabr build FILE --form`: a web page that calls the file's `pub` functions (see form.rs).
fn build_form(path: &str, out: Option<&str>, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let (p, mid) = match load(&src, path, json) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let stem = std::path::Path::new(path).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let page = match form::page(&p, mid, &stem) {
        Ok(x) => x,
        Err(errors) => {
            report(&errors, &p, json);
            return 1;
        }
    };
    let out = match out {
        Some(o) => std::path::PathBuf::from(o),
        None => std::path::Path::new(path).with_extension("html"),
    };
    if out.exists() && !std::fs::read_to_string(&out).is_ok_and(|s| s.contains(form::MARK)) {
        eprintln!("jabr: {} is something else already; choose another name with -o", out.display());
        return 2;
    }
    if let Err(e) = std::fs::write(&out, page.html) {
        eprintln!("jabr: can't write {}: {}", out.display(), e);
        return 2;
    }
    print_built(&out, &page.functions, &page.left_out, json);
    0
}

/// Say what `--js` or `--form` made.
fn print_built(out: &std::path::Path, functions: &[String], left_out: &[(String, String)], json: bool) {
    if json {
        let functions: Vec<String> = functions.iter().map(|n| error::json_str(n)).collect();
        let left_out: Vec<String> = left_out.iter().map(|(n, why)| format!("{{\"name\": {}, \"why\": {}}}", error::json_str(n), error::json_str(why))).collect();
        println!(
            "{{\"ok\": true, \"errors\": [], \"output\": {}, \"functions\": [{}], \"left_out\": [{}]}}",
            error::json_str(&out.to_string_lossy()),
            functions.join(", "),
            left_out.join(", ")
        );
    } else {
        println!("built {}: {}", out.display(), functions.join(", "));
        for (n, why) in left_out {
            println!("left out {}: {}", n, why);
        }
    }
}

/// `jabr build FILE --js`: a JavaScript package with the file's `pub` functions (see js.rs).
fn build_js(path: &str, out: Option<&str>, json: bool) -> i32 {
    let src = match read(path) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let (p, mid) = match load(&src, path, json) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let stem = std::path::Path::new(path).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let package = match js::package(&p, mid, &js::npm_name(&stem)) {
        Ok(x) => x,
        Err(errors) => {
            report(&errors, &p, json);
            return 1;
        }
    };
    let out = match out {
        Some(o) => std::path::PathBuf::from(o),
        None => std::path::Path::new(path).with_file_name(format!("{}-js", stem)),
    };
    if let Err(e) = js::write(&out, &package) {
        eprintln!("jabr: {}", e);
        return 2;
    }
    print_built(&out, &package.functions, &package.left_out, json);
    0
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
