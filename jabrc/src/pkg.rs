//! Packages: `jabr.toml`, `jabr deps` (fetch dependencies with git, pin them in `jabr.lock`),
//! `jabr new`, and where `use` finds a dependency's modules.
//!
//! ```toml
//! [package]
//! name = "app"
//! version = "0.1.0"
//!
//! [dependencies]
//! textkit = { git = "https://github.com/someone/textkit", rev = "v1.2" }
//! shared = { path = "../shared" }
//! ```
//!
//! `use textkit` loads the package's `lib.jabr`; `use textkit.words` loads its `words.jabr`. A
//! git dependency lives in `.jabr/deps/NAME` next to the `jabr.toml` that asks for it (so a
//! dependency's own dependencies live inside it, and two packages never clash).

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Git { url: String, rev: Option<String> },
    Path(String),
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub name: String,
    pub deps: Vec<(String, Source)>,
}

/// The part of TOML that `jabr.toml` uses: `[section]`, `key = "text"`,
/// `key = { a = "x", b = "y" }`, and `#` comments.
pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let mut section = String::new();
    let mut name = String::new();
    let mut deps = vec![];
    for (i, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        let at = |msg: &str| format!("jabr.toml line {}: {}", i + 1, msg);
        if line.starts_with('[') {
            if !line.ends_with(']') {
                return Err(at("a section name must end with ]"));
            }
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { return Err(at("expected `key = value`")) };
        let (key, value) = (key.trim().trim_matches('"').to_string(), value.trim());
        match section.as_str() {
            "package" => {
                if key == "name" {
                    name = string(value).ok_or_else(|| at("the package name must be a \"string\""))?;
                }
            }
            "dependencies" => {
                if !key.chars().all(|c| c.is_alphanumeric() || c == '_') || key.is_empty() {
                    return Err(at(&format!("a dependency name must be a plain name, like `textkit` (got `{}`)", key)));
                }
                let fields = table(value).ok_or_else(|| at("a dependency must be `{ git = \"URL\" }` or `{ path = \"DIR\" }`"))?;
                let get = |k: &str| fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone());
                let source = match (get("git"), get("path")) {
                    (Some(url), None) => Source::Git { url, rev: get("rev") },
                    (None, Some(p)) => Source::Path(p),
                    _ => return Err(at("a dependency needs exactly one of `git` and `path`")),
                };
                deps.push((key, source));
            }
            _ => {}
        }
    }
    Ok(Manifest { name, deps })
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

fn string(v: &str) -> Option<String> {
    let v = v.trim();
    (v.len() >= 2 && v.starts_with('"') && v.ends_with('"')).then(|| v[1..v.len() - 1].to_string())
}

fn table(v: &str) -> Option<Vec<(String, String)>> {
    let v = v.trim();
    let inner = v.strip_prefix('{')?.strip_suffix('}')?;
    let mut out = vec![];
    for part in inner.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, val) = part.split_once('=')?;
        out.push((k.trim().to_string(), string(val)?));
    }
    Some(out)
}

/// The nearest `jabr.toml` at or above `dir`: its folder and contents.
pub fn find_manifest(dir: &Path) -> Option<(PathBuf, Result<Manifest, String>)> {
    let mut d = std::path::absolute(dir).ok()?;
    loop {
        let f = d.join("jabr.toml");
        if f.exists() {
            let text = std::fs::read_to_string(&f).unwrap_or_default();
            return Some((d, parse_manifest(&text)));
        }
        if !d.pop() {
            return None;
        }
    }
}

/// Where a dependency's files are.
pub fn dep_root(manifest_dir: &Path, name: &str, source: &Source) -> PathBuf {
    match source {
        Source::Path(p) => manifest_dir.join(p),
        Source::Git { .. } => manifest_dir.join(".jabr").join("deps").join(name),
    }
}

/// `use a.b` from a file in `from_dir`: the file to load when `a` is a dependency of the
/// nearest package, or an error to show; None when it isn't a dependency (a local module).
pub fn resolve(from_dir: &Path, parts: &[String]) -> Option<Result<PathBuf, String>> {
    let (dir, manifest) = find_manifest(from_dir)?;
    let manifest = match manifest {
        Ok(m) => m,
        Err(e) => return Some(Err(e)),
    };
    let (name, source) = manifest.deps.iter().find(|(n, _)| *n == parts[0])?;
    let root = dep_root(&dir, name, source);
    if !root.exists() {
        return Some(Err(match source {
            Source::Git { .. } => format!("package '{}' isn't installed yet: run `jabr deps` in {}", name, dir.display()),
            Source::Path(p) => format!("package '{}' should be at {} (path = \"{}\"), but that folder doesn't exist", name, root.display(), p),
        }));
    }
    let mut path = root;
    if parts.len() == 1 {
        path.push("lib");
    } else {
        for p in &parts[1..] {
            path.push(p);
        }
    }
    path.set_extension("jabr");
    Some(Ok(path))
}

// ---------- jabr deps ----------

fn git(args: &[&str], dir: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    let out = cmd.args(args).output().map_err(|e| format!("can't run git (is it installed?): {}", e))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

fn read_lock(dir: &Path) -> Vec<(String, String, String)> {
    std::fs::read_to_string(dir.join("jabr.lock"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            (p.len() == 3).then(|| (p[0].to_string(), p[1].to_string(), p[2].to_string()))
        })
        .collect()
}

/// Install the dependencies of the package in `dir` (and theirs), pinning git ones in
/// `jabr.lock`. With `update`, move them to the newest commit of their `rev` (or default branch).
pub fn install(dir: &Path, update: bool, depth: usize, out: &mut Vec<String>) -> Result<(), String> {
    if depth > 20 {
        return Err("dependencies nest more than 20 deep (is there a cycle?)".into());
    }
    let Some((dir, manifest)) = find_manifest(dir) else {
        return Err(format!("no jabr.toml in {} or above it (create one with `jabr new NAME`)", dir.display()));
    };
    let manifest = manifest?;
    let lock = read_lock(&dir);
    let mut new_lock = vec![];
    for (name, source) in &manifest.deps {
        let root = dep_root(&dir, name, source);
        let indent = "  ".repeat(depth);
        match source {
            Source::Path(p) => {
                if !root.exists() {
                    return Err(format!("package '{}': no folder at {} (path = \"{}\")", name, root.display(), p));
                }
                out.push(format!("{}{} (path {})", indent, name, p));
            }
            Source::Git { url, rev } => {
                let locked = lock.iter().find(|(n, u, _)| n == name && u == url).map(|(_, _, c)| c.clone());
                if !root.exists() {
                    std::fs::create_dir_all(root.parent().unwrap()).map_err(|e| e.to_string())?;
                    git(&["clone", "--quiet", url, &root.to_string_lossy()], None)?;
                } else if update || locked.is_none() {
                    git(&["fetch", "--quiet", "--tags", "origin"], Some(&root))?;
                }
                let target = match (&locked, update, rev) {
                    (Some(c), false, _) => c.clone(),
                    (_, _, Some(r)) => {
                        // a tag or commit as it is; a branch as its newest commit on the remote
                        let remote = format!("origin/{}", r);
                        if git(&["rev-parse", "--verify", "--quiet", &remote], Some(&root)).is_ok() {
                            remote
                        } else {
                            r.clone()
                        }
                    }
                    (_, _, None) => "origin/HEAD".to_string(),
                };
                git(&["checkout", "--quiet", "--detach", &target], Some(&root))?;
                let commit = git(&["rev-parse", "HEAD"], Some(&root))?;
                out.push(format!("{}{} {} ({})", indent, name, &commit[..12.min(commit.len())], url));
                new_lock.push((name.clone(), url.clone(), commit));
            }
        }
        if root.join("jabr.toml").exists() {
            install(&root, update, depth + 1, out)?;
        }
    }
    if !new_lock.is_empty() || dir.join("jabr.lock").exists() {
        let mut text = String::from("# Written by `jabr deps`: the exact commit of each git dependency.\n");
        for (n, u, c) in &new_lock {
            text.push_str(&format!("{} {} {}\n", n, u, c));
        }
        std::fs::write(dir.join("jabr.lock"), text).map_err(|e| format!("can't write jabr.lock: {}", e))?;
    }
    Ok(())
}

/// `jabr new NAME`: a folder with jabr.toml, main.jabr and .gitignore.
pub fn new_project(name: &str) -> Result<(), String> {
    if !name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-') || name.is_empty() {
        return Err(format!("`{}` isn't a good package name: use letters, digits, `_` and `-`", name));
    }
    let dir = Path::new(name);
    if dir.exists() {
        return Err(format!("{} already exists", dir.display()));
    }
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let files = [
        ("jabr.toml", format!("[package]\nname = \"{}\"\nversion = \"0.1.0\"\n\n[dependencies]\n", name)),
        ("main.jabr", "fn main() -> none uses io\n  print(\"hello from {}\")\n".replace("{}", name)),
        (".gitignore", ".jabr/\n".to_string()),
    ];
    for (f, text) in files {
        std::fs::write(dir.join(f), text).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest() {
        let m = parse_manifest(
            "# app\n[package]\nname = \"app\"  # its name\n\n[dependencies]\ntext = { git = \"https://x/t#1\", rev = \"v1\" }\nlocal = { path = \"../l\" }\n",
        )
        .unwrap();
        assert_eq!(m.name, "app");
        assert_eq!(m.deps[0], ("text".into(), Source::Git { url: "https://x/t#1".into(), rev: Some("v1".into()) }));
        assert_eq!(m.deps[1], ("local".into(), Source::Path("../l".into())));
        assert!(parse_manifest("[dependencies]\nx = { git = \"a\", path = \"b\" }\n").is_err());
    }
}
