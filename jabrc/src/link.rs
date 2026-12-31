//! Linking a program compiled ahead of time (an object file) with the runtime library into an
//! executable. Uses the linker that comes with the Rust GNU toolchain (the same one cargo uses),
//! and libjabr_rt.a, which cargo builds next to the jabr executable.

use std::path::{Path, PathBuf};
use std::process::Command;

/// System libraries the runtime needs, as rustc passes them on this toolchain
/// (`rustc --print link-args`): Windows libraries, then the MinGW C runtime.
const SYSTEM_LIBS: &[&str] = &[
    "-lwinhttp", "-lkernel32", "-lntdll", "-luserenv", "-lws2_32", "-ldbghelp", "-lsynchronization",
    "-lgcc_eh", "-l:libpthread.a", "-lmsvcrt", "-lmingwex", "-lmingw32", "-lgcc", "-lmsvcrt",
    "-lmingwex", "-luser32", "-lkernel32",
];

/// The linker, in the Rust GNU toolchain's folder.
const GCC: &str = "lib/rustlib/x86_64-pc-windows-gnu/bin/self-contained/x86_64-w64-mingw32-gcc.exe";

/// The runtime library: $JABR_RT_LIB, or libjabr_rt.a next to this executable.
fn runtime_lib() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("JABR_RT_LIB") {
        return Ok(PathBuf::from(p));
    }
    let exe = std::env::current_exe().map_err(|e| format!("can't find the jabr executable: {}", e))?;
    let lib = exe.with_file_name("libjabr_rt.a");
    if lib.exists() {
        Ok(lib)
    } else {
        Err(format!(
            "the runtime library {} is missing; build it with `cargo build --release` in jabrc",
            lib.display()
        ))
    }
}

/// The Rust toolchain's folder, from `rustc --print sysroot`.
fn sysroot() -> Option<PathBuf> {
    let mut candidates = vec![PathBuf::from("rustc")];
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        candidates.push(Path::new(&home).join(".cargo").join("bin").join("rustc"));
    }
    for rustc in candidates {
        if let Ok(out) = Command::new(&rustc).args(["--print", "sysroot"]).output() {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !s.is_empty() {
                    // another toolchain may be the default: the GNU one is next to it
                    let root = PathBuf::from(s);
                    let gnu = root.with_file_name("stable-x86_64-pc-windows-gnu");
                    let has_linker = |r: &Path| r.join(GCC).exists();
                    return Some(if !has_linker(&root) && has_linker(&gnu) { gnu } else { root });
                }
            }
        }
    }
    None
}

/// The linker and the folders with its start-up files: $JABR_LINKER, or the GNU toolchain's.
fn linker() -> Result<(PathBuf, Vec<PathBuf>), String> {
    let root = sysroot();
    let dirs: Vec<PathBuf> = root
        .iter()
        .flat_map(|r| {
            let base = r.join("lib").join("rustlib").join("x86_64-pc-windows-gnu");
            [base.join("bin").join("self-contained"), base.join("lib").join("self-contained"), base.join("lib")]
        })
        .filter(|d| d.exists())
        .collect();
    if let Ok(p) = std::env::var("JABR_LINKER") {
        return Ok((PathBuf::from(p), dirs));
    }
    match &root {
        Some(r) => {
            let gcc = r.join(GCC);
            if gcc.exists() {
                Ok((gcc, dirs))
            } else {
                Err(format!("no linker found at {}; install the Rust GNU toolchain (stable-x86_64-pc-windows-gnu)", gcc.display()))
            }
        }
        None => Err("no Rust toolchain found (rustc), which provides the linker; install Rust, or use `jabr build --embed`".into()),
    }
}

/// Can `link` work here? (Without the Rust toolchain it can't.)
pub fn available() -> bool {
    runtime_lib().is_ok() && linker().is_ok_and(|(_, dirs)| dirs.iter().any(|d| d.join("crt2.o").exists()))
}

/// Link the object file `obj` with the runtime into the executable `out`.
pub fn link(obj: &[u8], out: &Path) -> Result<(), String> {
    let lib = runtime_lib()?;
    let (gcc, dirs) = linker()?;
    let obj_path = std::env::temp_dir().join(format!("jabr-{}.o", std::process::id()));
    std::fs::write(&obj_path, obj).map_err(|e| format!("can't write {}: {}", obj_path.display(), e))?;
    // the same way rustc links on this toolchain: its own start-up file and libraries
    let crt2 = dirs.iter().map(|d| d.join("crt2.o")).find(|p| p.exists()).ok_or("the linker's start-up file crt2.o is missing")?;
    let mut cmd = Command::new(&gcc);
    cmd.args(["-fno-use-linker-plugin", "-m64", "-nostartfiles", "-nodefaultlibs"]); // only a linker: no LTO plugin
    for d in &dirs {
        cmd.arg(format!("-B{}", d.display())).arg(format!("-L{}", d.display())); // -B: where ld is
    }
    cmd.arg(&crt2).arg(&obj_path).arg(&lib).args(SYSTEM_LIBS);
    cmd.args(["-Wl,--dynamicbase", "-Wl,--high-entropy-va", "-Wl,--nxcompat", "-Wl,--gc-sections", "-Wl,-O1", "-s", "-o"]).arg(out);
    let result = cmd.output();
    let _ = std::fs::remove_file(&obj_path);
    let result = result.map_err(|e| format!("can't run the linker {}: {}", gcc.display(), e))?;
    if result.status.success() {
        Ok(())
    } else {
        Err(format!("linking failed:\n{}", String::from_utf8_lossy(&result.stderr).trim()))
    }
}
