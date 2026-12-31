//! Packages: `jabr.toml`, `jabr deps` (fetch dependencies with git, pin them in `jabr.lock`),
//! `jabr new`, and where `use` finds a dependency's modules.
//!
//! ```toml
//! [package]
//! name = "app"
//! version = "0.1.0"
//!
//! [dependencies]
//! textkit = "^1.2"                                                   # from the registry
//! colors = { git = "https://github.com/someone/colors", version = "~0.3" }
//! pinned = { git = "https://github.com/someone/pinned", rev = "a1b2c3d" }
//! shared = { path = "../shared" }
//! ```
//!
//! A version range picks the newest release tag that matches (`v1.4.2` or `1.4.2`): `^1.2`
//! (or `1.2`) is >= 1.2.0 and < 2.0.0 (for 0.x, < 0.(x+1).0), `~1.2` is >= 1.2.0 and < 1.3.0,
//! `=1.2.3` exactly that, `>=1.0, <1.5` both, `*` any. A registry is a git repository (or a
//! folder) with an `index.toml` mapping package names to git URLs: the one in `[registry]
//! index = "..."`, else $JABR_REGISTRY, else the Jabr repository's `registry/` folder.
//!
//! A repository can hold several packages: `dir = "packages/text"` (in a dependency or the
//! index) is where one is, and its release tags start with the folder's name: `text-v1.2.0`.
//!
//! `use textkit` loads the package's `lib.jabr`; `use textkit.words` loads its `words.jabr`. A
//! git dependency lives in `.jabr/deps/NAME` next to the `jabr.toml` that asks for it (so a
//! dependency's own dependencies live inside it, and two packages never clash).

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Git { url: String, dir: Option<String>, rev: Option<String>, version: Option<String> },
    Path(String),
    /// a package from the registry, with a version range
    Registry(String),
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub name: String,
    pub deps: Vec<(String, Source)>,
    /// `[registry] index = "..."`
    pub registry: Option<String>,
}

/// Where packages are listed when nothing else is set.
pub const DEFAULT_REGISTRY: &str = "https://github.com/mortuzacreative/jabr";

/// The part of TOML that `jabr.toml` uses: `[section]`, `key = "text"`,
/// `key = { a = "x", b = "y" }`, and `#` comments.
pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let mut section = String::new();
    let mut name = String::new();
    let mut deps = vec![];
    let mut registry = None;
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
            "registry" => {
                if key == "index" {
                    registry = Some(string(value).ok_or_else(|| at("the registry index must be a \"string\""))?);
                }
            }
            "dependencies" => {
                if !key.chars().all(|c| c.is_alphanumeric() || c == '_') || key.is_empty() {
                    return Err(at(&format!("a dependency name must be a plain name, like `textkit` (got `{}`)", key)));
                }
                if let Some(range) = string(value) {
                    // `textkit = "^1.2"`: from the registry
                    parse_req(&range).map_err(|e| at(&e))?;
                    deps.push((key, Source::Registry(range)));
                    continue;
                }
                let fields = table(value)
                    .ok_or_else(|| at("a dependency must be `\"VERSION\"`, `{ git = \"URL\" }` or `{ path = \"DIR\" }`"))?;
                let get = |k: &str| fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.clone());
                let source = match (get("git"), get("path")) {
                    (Some(url), None) => {
                        let (rev, version) = (get("rev"), get("version"));
                        if rev.is_some() && version.is_some() {
                            return Err(at("a git dependency has either `rev` or `version`, not both"));
                        }
                        if let Some(v) = &version {
                            parse_req(v).map_err(|e| at(&e))?;
                        }
                        let dir = get("dir");
                        check_dir(&dir).map_err(|e| at(&e))?;
                        Source::Git { url, dir, rev, version }
                    }
                    (None, Some(p)) => Source::Path(p),
                    _ => return Err(at("a dependency needs exactly one of `git` and `path`")),
                };
                deps.push((key, source));
            }
            _ => {}
        }
    }
    Ok(Manifest { name, deps, registry })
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
    // split at the commas outside strings
    let (mut parts, mut cur, mut in_str) = (vec![], String::new(), false);
    for c in inner.chars() {
        match c {
            '"' => in_str = !in_str,
            ',' if !in_str => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    parts.push(cur);
    let mut out = vec![];
    for part in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let (k, val) = part.split_once('=')?;
        out.push((k.trim().to_string(), string(val)?));
    }
    Some(out)
}

// ---------- versions ----------

/// A release version: major.minor.patch.
pub type Version = (u64, u64, u64);

/// A version from a tag or a range: `v1.2.3`, `1.2.3`, `1.2` (= 1.2.0), `1`. Pre-releases
/// (`1.2.3-beta`) aren't releases: None.
pub fn parse_version(s: &str) -> Option<Version> {
    let s = s.trim().trim_start_matches('v');
    let parts: Vec<&str> = s.split('.').collect();
    if parts.is_empty() || parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.chars().all(|c| c.is_ascii_digit())) {
        return None;
    }
    let n = |i: usize| parts.get(i).map(|p| p.parse::<u64>().ok()).unwrap_or(Some(0));
    Some((n(0)?, n(1)?, n(2)?))
}

/// A version range: comparisons that must all hold.
pub type Req = Vec<(&'static str, Version)>;

pub fn parse_req(text: &str) -> Result<Req, String> {
    let bad = || format!("`{}` isn't a version range (try \"^1.2\", \"~1.2.3\", \"=1.0.0\", \">=1.0, <2.0\" or \"*\")", text);
    let mut out = vec![];
    for part in text.split(',').map(str::trim) {
        if part == "*" {
            continue;
        }
        let (op, rest) = ["^", "~", ">=", "<=", ">", "<", "="].iter().find_map(|op| part.strip_prefix(op).map(|r| (*op, r))).unwrap_or(("^", part));
        let v = parse_version(rest).ok_or_else(bad)?;
        let given = rest.trim().trim_start_matches('v').split('.').count();
        match op {
            // ^1.2.3: same major (0.x: same minor; 0.0.x: same patch)
            "^" => {
                let upper = if v.0 > 0 || given == 1 {
                    (v.0 + 1, 0, 0)
                } else if v.1 > 0 || given == 2 {
                    (0, v.1 + 1, 0)
                } else {
                    (0, 0, v.2 + 1)
                };
                out.push((">=", v));
                out.push(("<", upper));
            }
            // ~1.2.3: same minor (~1: same major)
            "~" => {
                out.push((">=", v));
                out.push(("<", if given == 1 { (v.0 + 1, 0, 0) } else { (v.0, v.1 + 1, 0) }));
            }
            _ => out.push((op, v)),
        }
    }
    if text.trim().is_empty() {
        return Err(bad());
    }
    Ok(out)
}

pub fn matches(req: &Req, v: Version) -> bool {
    req.iter().all(|(op, w)| match *op {
        ">=" => v >= *w,
        "<=" => v <= *w,
        ">" => v > *w,
        "<" => v < *w,
        _ => v == *w,
    })
}

/// A package's folder in its repository must stay inside it.
fn check_dir(dir: &Option<String>) -> Result<(), String> {
    match dir {
        Some(d) if d.is_empty() || d.starts_with('/') || d.contains(':') || d.split(['/', '\\']).any(|p| p == ".." || p.is_empty()) => {
            Err(format!("`dir` must be a folder inside the repository, like \"packages/text\" (got \"{}\")", d))
        }
        _ => Ok(()),
    }
}

/// A release tag's version. The tags of a package in a folder start with the folder's name.
fn tag_version(tag: &str, dir: &Option<String>) -> Option<Version> {
    match dir {
        Some(d) => parse_version(tag.strip_prefix(d.rsplit(['/', '\\']).next()?)?.strip_prefix('-')?),
        None => parse_version(tag),
    }
}

/// The newest of these tags that is a release (of the package in `dir`) matching the range.
pub fn best_tag(tags: &[String], dir: &Option<String>, req: &Req) -> Option<(String, Version)> {
    tags.iter().filter_map(|t| tag_version(t, dir).map(|v| (t.clone(), v))).filter(|(_, v)| matches(req, *v)).max_by_key(|(_, v)| *v)
}

fn show_version(v: Version) -> String {
    format!("{}.{}.{}", v.0, v.1, v.2)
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
        Source::Git { .. } | Source::Registry(_) => manifest_dir.join(".jabr").join("deps").join(name),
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
            Source::Git { .. } | Source::Registry(_) => format!("package '{}' isn't installed yet: run `jabr deps` in {}", name, dir.display()),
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

/// jabr.lock: `name url commit [version]` per git dependency.
fn read_lock(dir: &Path) -> Vec<(String, String, String, Option<Version>)> {
    std::fs::read_to_string(dir.join("jabr.lock"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let p: Vec<&str> = l.split_whitespace().collect();
            (p.len() == 3 || p.len() == 4).then(|| (p[0].to_string(), p[1].to_string(), p[2].to_string(), p.get(3).and_then(|v| parse_version(v))))
        })
        .collect()
}

// ---------- the registry ----------

/// A package listed in a registry.
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub url: String,
    pub dir: Option<String>,
    pub description: String,
}

/// The registry's packages, and the place they were listed.
pub fn registry_index(manifest: Option<&Manifest>, refresh: bool) -> Result<(String, Vec<Entry>), String> {
    let place = manifest
        .and_then(|m| m.registry.clone())
        .or_else(|| std::env::var("JABR_REGISTRY").ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| DEFAULT_REGISTRY.to_string());
    let local = Path::new(&place);
    let dir = if local.is_dir() {
        local.to_path_buf()
    } else {
        // a git repository: kept in ~/.jabr/registry/<its name>
        let home = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")).map_err(|_| "can't find the home folder for the registry cache".to_string())?;
        let key: String = place.chars().map(|c| if c.is_alphanumeric() { c } else { '_' }).collect();
        let cache = Path::new(&home).join(".jabr").join("registry").join(key);
        if !cache.join(".git").exists() {
            std::fs::create_dir_all(cache.parent().unwrap()).map_err(|e| e.to_string())?;
            git(&["clone", "--quiet", "--depth", "1", &place, &cache.to_string_lossy()], None)?;
        } else if refresh {
            // (not `git pull`: with only the newest commit here, git may see no history in common)
            git(&["fetch", "--quiet", "--depth", "1", "origin", "HEAD"], Some(&cache))?;
            git(&["reset", "--quiet", "--hard", "FETCH_HEAD"], Some(&cache))?;
        }
        cache
    };
    let file = [dir.join("index.toml"), dir.join("registry").join("index.toml")].into_iter().find(|f| f.exists());
    let Some(file) = file else { return Err(format!("the registry {} has no index.toml", place)) };
    let text = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
    let mut out = vec![];
    let mut section = String::new();
    for (i, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(|c| c == '[' || c == ']').trim().to_string();
            continue;
        }
        if section != "packages" {
            continue;
        }
        let bad = || format!("{} line {}: expected `name = {{ git = \"URL\", description = \"...\" }}`", file.display(), i + 1);
        let (k, v) = line.split_once('=').ok_or_else(bad)?;
        let fields = table(v).ok_or_else(bad)?;
        let get = |f: &str| fields.iter().find(|(x, _)| x == f).map(|(_, v)| v.clone());
        let dir = get("dir");
        check_dir(&dir)?;
        out.push(Entry { name: k.trim().to_string(), url: get("git").ok_or_else(bad)?, dir, description: get("description").unwrap_or_default() });
    }
    Ok((place, out))
}

fn registry_entry(manifest: &Manifest, name: &str, refresh: bool) -> Result<Entry, String> {
    let (place, index) = registry_index(Some(manifest), refresh)?;
    if let Some(e) = index.iter().find(|e| e.name == name) {
        return Ok(e.clone());
    }
    if !refresh {
        // maybe it was added since the registry was fetched
        return registry_entry(manifest, name, true);
    }
    Err(format!("there's no package named '{}' in the registry ({}): see `jabr search`", name, place))
}

/// The release tags of a git repository (without cloning it).
fn remote_tags(url: &str) -> Result<Vec<String>, String> {
    let out = git(&["ls-remote", "--tags", "--refs", url], None)?;
    Ok(out.lines().filter_map(|l| l.split("refs/tags/").nth(1)).map(String::from).collect())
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
            Source::Git { .. } | Source::Registry(_) => {
                let (url, sub, rev, version) = match source {
                    Source::Git { url, dir, rev, version } => (url.clone(), dir.clone(), rev.clone(), version.clone()),
                    Source::Registry(range) => {
                        let e = registry_entry(&manifest, name, update)?;
                        (e.url, e.dir, None, Some(range.clone()))
                    }
                    Source::Path(_) => unreachable!(),
                };
                // a package in a folder: the repository is kept aside, and the folder copied
                let package = root.clone();
                let root = if sub.is_some() { dir.join(".jabr").join("deps").join(".src").join(name) } else { package.clone() };
                let req = version.as_deref().map(parse_req).transpose()?;
                let entry = lock.iter().find(|(n, u, _, _)| n == name && *u == url);
                // a locked commit stays unless its version no longer fits the range
                let locked = entry.filter(|(_, _, _, v)| match (&req, v) {
                    (Some(r), Some(v)) => matches(r, *v),
                    (Some(_), None) => false,
                    _ => true,
                });
                let locked_version = locked.and_then(|(_, _, _, v)| *v);
                let locked = locked.map(|(_, _, c, _)| c.clone());
                if !root.exists() {
                    std::fs::create_dir_all(root.parent().unwrap()).map_err(|e| e.to_string())?;
                    git(&["clone", "--quiet", &url, &root.to_string_lossy()], None)?;
                } else if update || locked.is_none() {
                    git(&["fetch", "--quiet", "--tags", "origin"], Some(&root))?;
                }
                let mut picked: Option<Version> = None;
                let target = match (&locked, update, &rev, &req) {
                    (Some(c), false, _, _) => {
                        picked = locked_version;
                        c.clone()
                    }
                    (_, _, _, Some(r)) => {
                        let tags: Vec<String> = git(&["tag", "--list"], Some(&root))?.lines().map(String::from).collect();
                        let Some((tag, v)) = best_tag(&tags, &sub, r) else {
                            let mut have: Vec<Version> = tags.iter().filter_map(|t| tag_version(t, &sub)).collect();
                            have.sort();
                            let have: Vec<String> = have.iter().map(|v| show_version(*v)).collect();
                            return Err(format!(
                                "package '{}': no release matches \"{}\" ({})",
                                name,
                                version.clone().unwrap_or_default(),
                                if have.is_empty() { "it has no release tags like v1.0.0".to_string() } else { format!("releases: {}", have.join(", ")) }
                            ));
                        };
                        picked = Some(v);
                        format!("refs/tags/{}", tag)
                    }
                    (_, _, Some(r), _) => {
                        // a tag or commit as it is; a branch as its newest commit on the remote
                        let remote = format!("origin/{}", r);
                        if git(&["rev-parse", "--verify", "--quiet", &remote], Some(&root)).is_ok() {
                            remote
                        } else {
                            r.clone()
                        }
                    }
                    (_, _, None, None) => "origin/HEAD".to_string(),
                };
                git(&["checkout", "--quiet", "--detach", &target], Some(&root))?;
                let commit = git(&["rev-parse", "HEAD"], Some(&root))?;
                let shown = match picked {
                    Some(v) => format!("{} ", show_version(v)),
                    None => String::new(),
                };
                out.push(format!("{}{} {}{} ({})", indent, name, shown, &commit[..12.min(commit.len())], url));
                if let Some(sub) = &sub {
                    let mark = root.with_file_name(format!("{}.commit", name));
                    if !package.exists() || std::fs::read_to_string(&mark).ok().as_deref() != Some(&commit) {
                        let from = root.join(sub);
                        if !from.is_dir() {
                            return Err(format!("package '{}': there's no folder {} in {}", name, sub, url));
                        }
                        if package.exists() {
                            std::fs::remove_dir_all(&package).map_err(|e| format!("can't replace {}: {}", package.display(), e))?;
                        }
                        copy_dir(&from, &package).map_err(|e| format!("can't write {}: {}", package.display(), e))?;
                        std::fs::write(&mark, &commit).map_err(|e| e.to_string())?;
                    }
                }
                new_lock.push((name.clone(), url.clone(), commit, picked));
            }
        }
        if root.join("jabr.toml").exists() {
            install(&root, update, depth + 1, out)?;
        }
    }
    if !new_lock.is_empty() || dir.join("jabr.lock").exists() {
        let mut text = String::from("# Written by `jabr deps`: the exact commit (and release) of each git dependency.\n");
        for (n, u, c, v) in &new_lock {
            match v {
                Some(v) => text.push_str(&format!("{} {} {} {}\n", n, u, c, show_version(*v))),
                None => text.push_str(&format!("{} {} {}\n", n, u, c)),
            }
        }
        std::fs::write(dir.join("jabr.lock"), text).map_err(|e| format!("can't write jabr.lock: {}", e))?;
    }
    Ok(())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

/// `jabr add NAME [RANGE]`: add a registry package to jabr.toml (by default its newest
/// release, as `^X.Y.Z`), then install.
pub fn add(dir: &Path, name: &str, range: Option<&str>, out: &mut Vec<String>) -> Result<(), String> {
    let Some((dir, manifest)) = find_manifest(dir) else {
        return Err(format!("no jabr.toml in {} or above it (create one with `jabr new NAME`)", dir.display()));
    };
    let manifest = manifest?;
    if manifest.deps.iter().any(|(n, _)| n == name) {
        return Err(format!("'{}' is already a dependency in {}", name, dir.join("jabr.toml").display()));
    }
    let entry = registry_entry(&manifest, name, false)?;
    let range = match range {
        Some(r) => {
            parse_req(r)?;
            r.to_string()
        }
        None => {
            let tags = remote_tags(&entry.url)?;
            match best_tag(&tags, &entry.dir, &vec![]) {
                Some((_, v)) => format!("^{}", show_version(v)),
                None => return Err(format!("package '{}' has no releases yet (tags like v1.0.0)", name)),
            }
        }
    };
    let path = dir.join("jabr.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let line = format!("{} = \"{}\"", name, range);
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    match lines.iter().position(|l| strip_comment(l).trim() == "[dependencies]") {
        Some(i) => {
            // after the section's last entry
            let mut at = i + 1;
            while at < lines.len() && !strip_comment(&lines[at]).trim().starts_with('[') {
                at += 1;
            }
            while at > i + 1 && lines[at - 1].trim().is_empty() {
                at -= 1;
            }
            lines.insert(at, line.clone());
        }
        None => {
            lines.push(String::new());
            lines.push("[dependencies]".into());
            lines.push(line.clone());
        }
    }
    std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| e.to_string())?;
    out.push(format!("added {} to {}", line, path.display()));
    install(&dir, false, 0, out)
}

/// `jabr search [WORD]`: the registry's packages whose name or description has the word.
pub fn search(dir: &Path, word: &str) -> Result<Vec<String>, String> {
    let manifest = find_manifest(dir).and_then(|(_, m)| m.ok());
    let (_, index) = registry_index(manifest.as_ref(), true)?;
    let w = word.to_lowercase();
    Ok(index
        .into_iter()
        .filter(|e| e.name.to_lowercase().contains(&w) || e.description.to_lowercase().contains(&w))
        .map(|e| {
            let place = e.dir.map_or(e.url.clone(), |d| format!("{} ({})", e.url, d));
            if e.description.is_empty() { format!("{}  {}", e.name, place) } else { format!("{}  {}\n    {}", e.name, e.description, place) }
        })
        .collect())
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
        assert_eq!(m.deps[0], ("text".into(), Source::Git { url: "https://x/t#1".into(), dir: None, rev: Some("v1".into()), version: None }));
        assert_eq!(m.deps[1], ("local".into(), Source::Path("../l".into())));
        assert!(parse_manifest("[dependencies]\nx = { git = \"a\", path = \"b\" }\n").is_err());
        let m = parse_manifest("[registry]\nindex = \"../reg\"\n[dependencies]\ntk = \"^1.2\"\nc = { git = \"u\", version = \"~0.3\" }\n").unwrap();
        assert_eq!(m.registry.as_deref(), Some("../reg"));
        assert_eq!(m.deps[0].1, Source::Registry("^1.2".into()));
        assert!(parse_manifest("[dependencies]\nx = \"one\"\n").is_err());
        assert!(parse_manifest("[dependencies]\nx = { git = \"a\", rev = \"b\", version = \"1\" }\n").is_err());
    }

    #[test]
    fn version_ranges() {
        let tags: Vec<String> = ["v0.9.0", "v1.0.0", "1.2.0", "v1.4.2", "v1.5.0-beta", "v2.0.0", "nightly"].iter().map(|s| s.to_string()).collect();
        let best = |r: &str| best_tag(&tags, &None, &parse_req(r).unwrap()).map(|(t, _)| t);
        assert_eq!(best("^1.2").as_deref(), Some("v1.4.2"));
        assert_eq!(best("1.0").as_deref(), Some("v1.4.2"));
        assert_eq!(best("~1.2").as_deref(), Some("1.2.0"));
        assert_eq!(best("=1.0.0").as_deref(), Some("v1.0.0"));
        assert_eq!(best(">=1.0, <1.3").as_deref(), Some("1.2.0"));
        assert_eq!(best("*").as_deref(), Some("v2.0.0"));
        assert_eq!(best("^0.9").as_deref(), Some("v0.9.0"));
        assert_eq!(best("^3"), None);
        // a package in a folder has its own tags
        let tags: Vec<String> = ["v9.0.0", "text-v1.0.0", "text-v1.1.0", "textual-v2.0.0", "text-1.0.5"].iter().map(|s| s.to_string()).collect();
        let of = |d: &str| best_tag(&tags, &Some(d.to_string()), &vec![]).map(|(t, _)| t);
        assert_eq!((of("packages/text").as_deref(), of("textual").as_deref(), of("csv")), (Some("text-v1.1.0"), Some("textual-v2.0.0"), None));
        assert!(check_dir(&Some("../x".into())).is_err() && check_dir(&Some("a/b".into())).is_ok());
        assert!(parse_req("one").is_err());
        assert!(matches(&parse_req("^0.3.1").unwrap(), (0, 3, 9)) && !matches(&parse_req("^0.3.1").unwrap(), (0, 4, 0)));
    }
}
