"""Make the Windows download: dist/jabr-VERSION-windows-x64.zip and its SHA-256.

  python tools/release.py

The toolchain is built in its own folder (jabrc/target/dist) with this computer's paths taken out
of it. The zip is then unpacked in a temp folder and tested there, with a PATH that has nothing
but Windows on it, as on a computer where only Jabr was installed.
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
JABRC = os.path.join(ROOT, "jabrc")
TARGET = os.path.join(JABRC, "target", "dist")
DIST = os.path.join(ROOT, "dist")
CARGO_HOME = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
os.environ["PATH"] = os.path.join(CARGO_HOME, "bin") + os.pathsep + os.environ["PATH"]

README = """Jabr {v} for Windows (64-bit)

A small language with short syntax and strict checks.

Try it, in this folder:

    .\\jabr run examples\\hello.jabr

To write just `jabr` anywhere, add this folder to your PATH. In PowerShell, in this folder:

    [Environment]::SetEnvironmentVariable("Path", [Environment]::GetEnvironmentVariable("Path", "User") + ";$PWD", "User")

and open a new terminal.

Documentation    https://mortuzacreative.github.io/jabr/  (also in documentation.txt)
Problems         https://github.com/mortuzacreative/jabr/issues

jabr.exe             the toolchain: run, check, test, prove, build, fmt, lsp, packages
libjabr_rt.a         goes into programs made by `jabr build`; keep it next to jabr.exe
wasm\\                runs programs made by `jabr build --wasm`: node wasm\\run.mjs app.wasm
examples\\            programs to read and run
documentation.txt    the whole documentation as one text, also for AI assistants
licenses\\            the licenses of Jabr and of the libraries in it

Needed only for some commands: Node.js to run WebAssembly, git for packages, Z3 for
`jabr prove` (python -m pip install z3-solver), and Rust's GNU toolchain for 1 MB executables
(without it, `jabr build` makes larger ones).

Windows may warn that it doesn't know the publisher: the program isn't code-signed yet.
"""


def out(*cmd, cwd=JABRC):
    return subprocess.run(cmd, cwd=cwd, check=True, capture_output=True, text=True, encoding="utf-8").stdout


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def build():
    flags = [f"--remap-path-prefix={CARGO_HOME}=/cargo", f"--remap-path-prefix={ROOT}=/jabr"]
    env = {**os.environ, "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(flags), "CARGO_PROFILE_RELEASE_STRIP": "symbols"}
    subprocess.run(["cargo", "build", "--release", "--locked", "--target-dir", TARGET], cwd=JABRC, env=env, check=True)


def licenses(folder):
    """The license texts of every crate in jabr.exe, each text once."""
    os.makedirs(folder)
    shutil.copyfile(os.path.join(ROOT, "LICENSE"), os.path.join(folder, "jabr.txt"))
    used = set(re.findall(r"^(\S+) v(\S+)", out("cargo", "tree", "-e", "normal", "--prefix", "none"), re.M))
    texts, none = {}, []
    for p in json.loads(out("cargo", "metadata", "--format-version", "1", "--locked"))["packages"]:
        if (p["name"], p["version"]) not in used or not p["source"]:
            continue
        here = os.path.dirname(p["manifest_path"])
        found = [f for f in sorted(os.listdir(here)) if re.match(r"(?i)(licen[sc]e|copying|unlicense|notice)", f) and os.path.isfile(os.path.join(here, f))]
        who = f"{p['name']} {p['version']} ({p['license']})"
        if not found:
            none.append((who, p["license"]))
        for f in found:
            texts.setdefault(read(os.path.join(here, f)).replace("\r\n", "\n").strip(), []).append(who)
    for who, kind in none:  # its text is in another crate of the same project
        same = [t for t, w in texts.items() if any(x.endswith(f"({kind})") for x in w)]
        if not same:
            sys.exit(f"no license text for {who}")
        texts[same[0]].append(who)
    with open(os.path.join(folder, "libraries.txt"), "w", encoding="utf-8", newline="\r\n") as f:
        f.write("jabr.exe contains these libraries. Each text applies to the ones named above it.\n")
        for text, who in texts.items():
            f.write("\n" + "=" * 90 + "\n" + "\n".join(sorted(set(who))) + "\n" + "=" * 90 + "\n\n" + text + "\n")
    # Rust's standard library is in jabr.exe, and in the programs it builds
    rust = os.path.join(out("rustc", "--print", "sysroot").strip(), "share", "doc", "rust", "COPYRIGHT-library.html")
    shutil.copyfile(rust, os.path.join(folder, "rust-standard-library.html"))
    with open(os.path.join(folder, "libraries.txt"), "a", encoding="utf-8", newline="\r\n") as f:
        f.write("\n" + "=" * 90 + "\nRust's standard library: see rust-standard-library.html\n"
                "The C start-up code comes with Rust's GNU toolchain, from MinGW-w64 (https://www.mingw-w64.org)\n"
                "and GCC's libgcc (GPL 3 with the GCC Runtime Library Exception, https://gcc.gnu.org).\n" + "=" * 90 + "\n")


def private(folder):
    """Files that still have this computer's home or project folder in them."""
    words = [p.encode() for w in (os.path.expanduser("~"), ROOT) for p in (w, w.replace("\\", "/"), w.replace("\\", "\\\\"))]
    bad = []
    for d, _, files in os.walk(folder):
        for f in files:
            with open(os.path.join(d, f), "rb") as fh:
                data = fh.read().lower()
            if any(w.lower() in data for w in words):
                bad.append(f)
    return bad


def test(zip_path, name, version):
    """Use the download as someone who has nothing else installed."""
    with tempfile.TemporaryDirectory() as tmp:
        with zipfile.ZipFile(zip_path) as z:
            z.extractall(tmp)
        jabr = os.path.join(tmp, name, "jabr.exe")
        work = os.path.join(tmp, "my work")  # a space, as in many real folders
        os.makedirs(os.path.join(work, "home"))
        win = os.environ["SystemRoot"]
        bare = {"SystemRoot": win, "PATH": f"{win}\\System32;{win}", "TEMP": work, "TMP": work, "USERPROFILE": os.path.join(work, "home")}

        def run(*cmd, cwd=work, env=bare, code=0):
            r = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, encoding="utf-8", stdin=subprocess.DEVNULL)
            if r.returncode != code:
                sys.exit(f"FAILED: {' '.join(cmd)}\nexit code {r.returncode}\n{r.stdout}{r.stderr}")
            print("  ok", " ".join(os.path.basename(c) for c in cmd))
            return r.stdout.replace("\r\n", "\n")

        assert version in run(jabr, "version")
        for f in sorted(os.listdir(os.path.join(tmp, name, "examples"))):
            if f.endswith(".jabr"):
                run(jabr, "check", os.path.join(tmp, name, "examples", f))
        run(jabr, "test", os.path.join(tmp, name, "examples", "bank.jabr"))
        run(jabr, "new", "shop")
        shop = os.path.join(work, "shop")
        with open(os.path.join(shop, "main.jabr"), "w") as f:
            f.write('use lib.tax\n\nfn main() -> none uses io =\n  print("total", tax.with_tax(100), args())\n')
        os.makedirs(os.path.join(shop, "lib"))
        with open(os.path.join(shop, "lib", "tax.jabr"), "w") as f:
            f.write("pub fn with_tax(n: int) -> int = n + div(n, 4)\n")
        run(jabr, "fmt", "main.jabr", cwd=shop)
        assert run(jabr, "run", "main.jabr", "a", cwd=shop) == 'total 125 ["a"]\n'

        # without a linker, then with the one on this computer; both must work anywhere, alone
        assert "compiler too" in run(jabr, "build", "main.jabr", "-o", "big.exe", cwd=shop)
        run(jabr, "build", "main.jabr", "-o", "small.exe", cwd=shop, env={**bare, "PATH": os.environ["PATH"], "RUSTUP_HOME": os.environ.get("RUSTUP_HOME") or os.path.join(os.path.expanduser("~"), ".rustup")})
        away = os.path.join(work, "away")
        os.makedirs(away)
        for exe in ("big.exe", "small.exe"):
            shutil.move(os.path.join(shop, exe), away)
        shutil.move(shop, os.path.join(work, "gone"))
        for exe in ("big.exe", "small.exe"):
            assert run(os.path.join(away, exe), "b", cwd=away) == 'total 125 ["b"]\n'
            print(f"     {os.path.getsize(os.path.join(away, exe)) / 1e6:.1f} MB")
        assert os.path.getsize(os.path.join(away, "small.exe")) < 3e6
        if private(away):
            sys.exit(f"FAILED: this computer's paths are in {private(away)}")

        node = shutil.which("node")
        gone = os.path.join(work, "gone")
        with open(os.path.join(gone, "web.jabr"), "w") as f:
            f.write('use lib.tax\n\nprint("total", tax.with_tax(100))\n')
        assert os.path.join(name, "wasm", "run.mjs") in run(jabr, "build", "web.jabr", "--wasm", cwd=gone)
        assert run(node, os.path.join(tmp, name, "wasm", "run.mjs"), "web.wasm", cwd=gone) == "total 125\n"


def main():
    version = re.search(r'^version = "(.+)"', read(os.path.join(JABRC, "Cargo.toml")), re.M).group(1)
    from_py = re.search(r'__version__ = "(.+)"', read(os.path.join(ROOT, "jabr", "__init__.py"))).group(1)
    if version != from_py or f"## {version}" not in read(os.path.join(ROOT, "CHANGELOG.md")):
        sys.exit(f"the version differs: {version} in jabrc/Cargo.toml, {from_py} in jabr/__init__.py; CHANGELOG.md needs `## {version}`")
    name = f"jabr-{version}-windows-x64"
    print("building", name)
    build()
    if subprocess.run([sys.executable, os.path.join(ROOT, "website", "build.py"), "--quick"]).returncode:
        sys.exit("the documentation has problems")

    folder = os.path.join(DIST, name)
    shutil.rmtree(folder, ignore_errors=True)  # (made by an earlier run)
    os.makedirs(os.path.join(folder, "wasm"))
    for f in ("jabr.exe", "libjabr_rt.a"):
        shutil.copyfile(os.path.join(TARGET, "release", f), os.path.join(folder, f))
    for f in ("run.mjs", "host.mjs"):
        shutil.copyfile(os.path.join(JABRC, "wasm", f), os.path.join(folder, "wasm", f))
    tracked = out("git", "ls-files", "examples", cwd=ROOT).split("\n")
    for f in filter(None, tracked):
        os.makedirs(os.path.dirname(os.path.join(folder, f)), exist_ok=True)
        # as committed: an edit someone is trying out doesn't belong in the download
        with open(os.path.join(folder, f), "wb") as fh:
            fh.write(subprocess.run(["git", "show", f"HEAD:{f}"], cwd=ROOT, check=True, capture_output=True).stdout)
    shutil.copyfile(os.path.join(ROOT, "website", "out", "llms-full.txt"), os.path.join(folder, "documentation.txt"))
    with open(os.path.join(folder, "README.txt"), "w", encoding="utf-8", newline="\r\n") as f:
        f.write(README.format(v=version))
    licenses(os.path.join(folder, "licenses"))
    if private(folder):
        sys.exit(f"this computer's paths are in {private(folder)}")

    zip_path = os.path.join(DIST, name + ".zip")
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
        for d, _, files in os.walk(folder):
            for f in sorted(files):
                full = os.path.join(d, f)
                z.write(full, os.path.relpath(full, DIST))
    print("testing the zip")
    test(zip_path, name, version)
    with open(zip_path, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    with open(zip_path + ".sha256", "w", newline="\n") as f:
        f.write(f"{digest}  {name}.zip\n")
    print(f"\n{zip_path}\n{os.path.getsize(zip_path) / 1e6:.1f} MB, SHA-256 {digest}")


if __name__ == "__main__":
    main()
