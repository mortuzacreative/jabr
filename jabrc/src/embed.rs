//! Self-contained executables without a linker: `jabr build app.jabr --embed` writes app.exe, a
//! copy of this native Jabr toolchain with the program appended: its main file and the modules
//! and packages it uses. When app.exe starts it finds the program, compiles it to machine code
//! and runs it, so it needs nothing else installed.
//!
//! Layout at the end of the file: the texts of Bundle::parts, each with its length before it as
//! a little-endian u64, the size of all that as a u64, then the 8-byte marker below.

use crate::program::Program;
use std::collections::HashMap;
use std::path::Path;

const MARKER: &[u8; 8] = b"JABRPRG2";
const TRAILER: usize = 8 + 8;

/// A program with all its files.
#[derive(Clone, Debug, PartialEq)]
pub struct Bundle {
    /// (name, text); the main file is first
    files: Vec<(String, String)>,
    /// (a file, the dotted name of a module it uses, that module's file)
    uses: Vec<(String, String, String)>,
}

impl Bundle {
    /// The loaded program p, whose main file is at `path`. Files get short names, relative to the
    /// main file, so that nothing about this computer's folders ends up in the executable.
    pub fn of(p: &Program, path: &str, src: &str) -> Bundle {
        let main = Path::new(path);
        let dir = std::path::absolute(main).ok().and_then(|d| d.parent().map(Path::to_path_buf)).unwrap_or_default();
        let mut names = vec![(path.to_string(), main.file_name().map_or(path.to_string(), |n| n.to_string_lossy().into_owned()))];
        let mut files = vec![(names[0].1.clone(), src.to_string())];
        for (_, dotted, target) in &p.uses {
            if names.iter().any(|(t, _)| t == target) {
                continue;
            }
            let short = match Path::new(target).strip_prefix(&dir) {
                Ok(rest) => rest.to_string_lossy().into_owned(),
                Err(_) => format!("{}.jabr", dotted.replace('.', "/")),
            };
            let mut name = short.clone();
            let mut n = 2;
            while names.iter().any(|(_, x)| *x == name) {
                name = format!("{} ({})", short, n);
                n += 1;
            }
            files.push((name.clone(), p.sources.get(target).cloned().unwrap_or_default()));
            names.push((target.clone(), name));
        }
        let short = |f: &String| names.iter().find(|(t, _)| t == f).map_or(f.clone(), |(_, n)| n.clone());
        let mut uses: Vec<_> = p.uses.iter().map(|(f, d, t)| (short(f), d.clone(), short(t))).collect();
        uses.sort();
        uses.dedup();
        Bundle { files, uses }
    }

    /// The main file's name and text.
    pub fn main(&self) -> (String, String) {
        self.files[0].clone()
    }

    /// What each `use` means: (file, dotted name) to the module's file and text.
    pub fn modules(&self) -> HashMap<(String, String), (String, String)> {
        let text = |t: &String| self.files.iter().find(|(n, _)| n == t).cloned();
        self.uses.iter().filter_map(|(f, d, t)| Some(((f.clone(), d.clone()), text(t)?))).collect()
    }

    fn parts(&self) -> Vec<String> {
        let mut out = vec![self.files.len().to_string()];
        out.extend(self.files.iter().flat_map(|(n, s)| [n.clone(), s.clone()]));
        out.extend(self.uses.iter().flat_map(|(f, d, t)| [f.clone(), d.clone(), t.clone()]));
        out
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![];
        for part in self.parts() {
            out.extend_from_slice(&(part.len() as u64).to_le_bytes());
            out.extend_from_slice(part.as_bytes());
        }
        out
    }

    fn from_bytes(mut b: &[u8]) -> Option<Bundle> {
        let mut parts = vec![];
        while !b.is_empty() {
            let len = u64::from_le_bytes(b.get(..8)?.try_into().ok()?) as usize;
            parts.push(String::from_utf8(b.get(8..8usize.checked_add(len)?)?.to_vec()).ok()?);
            b = &b[8 + len..];
        }
        let n: usize = parts.first()?.parse().ok()?;
        let (files, uses) = parts[1..].split_at_checked(n.checked_mul(2)?)?;
        if n == 0 {
            return None;
        }
        Some(Bundle {
            files: files.chunks_exact(2).map(|c| (c[0].clone(), c[1].clone())).collect(),
            uses: uses.chunks_exact(3).map(|c| (c[0].clone(), c[1].clone(), c[2].clone())).collect(),
        })
    }
}

/// The executable without any embedded program, and the program if there is one.
fn split(bytes: &[u8]) -> (&[u8], Option<Bundle>) {
    let found = || {
        let rest = bytes.strip_suffix(MARKER)?;
        let end = rest.len().checked_sub(8)?;
        let size = u64::from_le_bytes(rest[end..].try_into().ok()?) as usize;
        let start = end.checked_sub(size)?;
        Some((&bytes[..start], Bundle::from_bytes(&bytes[start..end])?))
    };
    match found() {
        Some((base, b)) => (base, Some(b)),
        None => (bytes, None),
    }
}

/// The program embedded in this executable, if it was made by `jabr build`.
pub fn embedded() -> Option<Bundle> {
    use std::io::{Read, Seek, SeekFrom};
    let exe = std::env::current_exe().ok()?;
    // most runs are of jabr itself: look at the end before reading it all
    let mut f = std::fs::File::open(&exe).ok()?;
    f.seek(SeekFrom::End(-(TRAILER as i64))).ok()?;
    let mut end = [0u8; TRAILER];
    f.read_exact(&mut end).ok()?;
    if !end.ends_with(MARKER) {
        return None;
    }
    split(&std::fs::read(exe).ok()?).1
}

/// Write `out`: this toolchain plus the program (any program already embedded is replaced).
pub fn write(out: &Path, program: &Bundle) -> std::io::Result<()> {
    let exe = std::fs::read(std::env::current_exe()?)?;
    let mut data = split(&exe).0.to_vec();
    let bytes = program.to_bytes();
    data.extend_from_slice(&bytes);
    data.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
    data.extend_from_slice(MARKER);
    std::fs::write(out, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let s = |x: &str| x.to_string();
        let b = Bundle {
            files: vec![(s("app.jabr"), s("use lib\nprint(\"é\")\n")), (s("lib.jabr"), s(""))],
            uses: vec![(s("app.jabr"), s("lib"), s("lib.jabr"))],
        };
        let mut data = b"MZ fake executable".to_vec();
        let bytes = b.to_bytes();
        data.extend_from_slice(&bytes);
        data.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        data.extend_from_slice(MARKER);
        let (base, prog) = split(&data);
        assert_eq!(base, b"MZ fake executable");
        assert_eq!(prog.as_ref(), Some(&b));
        assert_eq!(b.modules(), HashMap::from([((s("app.jabr"), s("lib")), (s("lib.jabr"), s("")))]));
        assert_eq!(split(b"no program here").1, None);
    }
}
