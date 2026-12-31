"""Packages end to end: jabr.toml, `jabr deps` with real git repositories (in a temp folder),
jabr.lock, `use pkg` / `use pkg.mod` in both the interpreter and native code, and `jabr new`.

Needs the native toolchain (for `jabr deps`) and git.
"""

import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")


def sh(cmd, cwd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    return subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8", env=env)


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def commit(repo, msg):
    sh(["git", "add", "-A"], repo)
    r = sh(["git", "-c", "user.name=jabr test", "-c", "user.email=test@example.invalid", "commit", "-q", "-m", msg], repo)
    assert r.returncode == 0, r.stderr


@unittest.skipUnless(os.path.exists(NATIVE) and shutil.which("git"), "needs the native toolchain and git")
class Packages(unittest.TestCase):
    def test_git_and_path_dependencies(self):
        with tempfile.TemporaryDirectory() as d:
            colors = os.path.join(d, "remote", "colors")
            textkit = os.path.join(d, "remote", "textkit")
            for repo in (colors, textkit):
                os.makedirs(repo)
                sh(["git", "init", "-q"], repo)
            write(os.path.join(colors, "lib.jabr"), 'pub fn red(s: str) -> str = "<red>{s}</red>"\n')
            commit(colors, "colors")
            write(os.path.join(textkit, "jabr.toml"),
                  f'[package]\nname = "textkit"\n\n[dependencies]\ncolors = {{ git = "{colors.replace(os.sep, "/")}" }}\n')
            write(os.path.join(textkit, "lib.jabr"), "use colors\n\npub fn shout(s: str) -> str = colors.red(s.upper + \"!\")\n")
            write(os.path.join(textkit, "words.jabr"), "pub fn count(s: str) -> int = len(s.split)\n")
            commit(textkit, "textkit 1")

            shared = os.path.join(d, "shared")
            write(os.path.join(shared, "lib.jabr"), "pub fn twice(n: int) -> int = n * 2\n")
            app = os.path.join(d, "app")
            write(os.path.join(app, "jabr.toml"),
                  '[package]\nname = "app"\n\n[dependencies]\n'
                  f'textkit = {{ git = "{textkit.replace(os.sep, "/")}" }}\nshared = {{ path = "../shared" }}\n')
            write(os.path.join(app, "main.jabr"),
                  "use textkit\nuse textkit.words\nuse shared (twice)\n\n"
                  'print(textkit.shout("hi"), words.count("a b c"), twice(21))\n')
            run_py = [sys.executable, "-m", "jabr", "run", "main.jabr"]
            run_native = [NATIVE, "run", "main.jabr"]

            # not installed yet: a clear error
            r = sh(run_native, app)
            self.assertIn("E0607", r.stderr)
            self.assertIn("jabr deps", r.stderr)

            r = sh([NATIVE, "deps"], app)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("textkit", r.stdout)
            self.assertIn("colors", r.stdout)  # textkit's own dependency, inside it
            self.assertTrue(os.path.isdir(os.path.join(app, ".jabr", "deps", "textkit", ".jabr", "deps", "colors")))
            lock = read(os.path.join(app, "jabr.lock"))
            self.assertIn("textkit", lock)

            want = "<red>HI!</red> 3 42\n"
            for cmd in (run_py, run_native):
                r = sh(cmd, app)
                self.assertEqual(r.stdout, want, r.stderr)

            # a new commit upstream: the lock keeps the old one until --update
            write(os.path.join(textkit, "lib.jabr"), "use colors\n\npub fn shout(s: str) -> str = colors.red(s.upper + \"!!\")\n")
            commit(textkit, "textkit 2")
            sh([NATIVE, "deps"], app)
            self.assertEqual(sh(run_native, app).stdout, want)
            r = sh([NATIVE, "deps", "--update"], app)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertNotEqual(read(os.path.join(app, "jabr.lock")), lock)
            for cmd in (run_py, run_native):
                self.assertEqual(sh(cmd, app).stdout, "<red>HI!!</red> 3 42\n")

    def test_registry_and_version_ranges(self):
        with tempfile.TemporaryDirectory() as d:
            # a package with three releases
            greet = os.path.join(d, "remote", "greet")
            os.makedirs(greet)
            sh(["git", "init", "-q"], greet)
            for version, word in (("v1.0.0", "hello"), ("v1.2.0", "hi"), ("v2.0.0", "hey")):
                write(os.path.join(greet, "lib.jabr"), f'pub fn greet(n: str) -> str = "{word} {{n}}"\n')
                commit(greet, version)
                sh(["git", "tag", version], greet)
            # a registry: a folder with index.toml
            registry = os.path.join(d, "registry")
            write(os.path.join(registry, "index.toml"),
                  "# Jabr packages\n[packages]\n"
                  f'greet = {{ git = "{greet.replace(os.sep, "/")}", description = "Greetings, politely" }}\n')
            app = os.path.join(d, "app")
            write(os.path.join(app, "jabr.toml"), '[package]\nname = "app"\n\n[registry]\nindex = "../registry"\n\n'
                  '[dependencies]\ngreet = "^1.0"\n')
            write(os.path.join(app, "main.jabr"), 'use greet\n\nprint(greet.greet("ada"))\n')
            run_py = [sys.executable, "-m", "jabr", "run", "main.jabr"]
            run_native = [NATIVE, "run", "main.jabr"]

            r = sh([NATIVE, "search", "polite"], app)
            self.assertIn("greet  Greetings, politely", r.stdout, r.stderr)

            # ^1.0: the newest 1.x release
            r = sh([NATIVE, "deps"], app)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("greet 1.2.0", r.stdout)
            self.assertIn(" 1.2.0\n", read(os.path.join(app, "jabr.lock")))
            for cmd in (run_py, run_native):
                self.assertEqual(sh(cmd, app).stdout, "hi ada\n")

            # a narrower range that the locked release doesn't fit: resolved again
            toml = read(os.path.join(app, "jabr.toml"))
            write(os.path.join(app, "jabr.toml"), toml.replace('"^1.0"', '"~1.0"'))
            r = sh([NATIVE, "deps"], app)
            self.assertIn("greet 1.0.0", r.stdout, r.stderr)
            self.assertEqual(sh(run_native, app).stdout, "hello ada\n")

            # no release fits: a clear error that lists them
            write(os.path.join(app, "jabr.toml"), toml.replace('"^1.0"', '"^3"'))
            r = sh([NATIVE, "deps"], app)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("releases: 1.0.0, 1.2.0, 2.0.0", r.stderr)

            # jabr add: the newest release, as ^X.Y.Z
            write(os.path.join(app, "jabr.toml"), '[package]\nname = "app"\n\n[registry]\nindex = "../registry"\n\n[dependencies]\n')
            r = sh([NATIVE, "add", "greet"], app)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn('greet = "^2.0.0"', read(os.path.join(app, "jabr.toml")))
            for cmd in (run_py, run_native):
                self.assertEqual(sh(cmd, app).stdout, "hey ada\n")
            r = sh([NATIVE, "add", "nosuch"], app)
            self.assertIn("no package named 'nosuch'", r.stderr)

    def test_packages_in_folders_of_one_repository(self):
        with tempfile.TemporaryDirectory() as d:
            repo = os.path.join(d, "remote", "kit")
            os.makedirs(repo)
            sh(["git", "init", "-q"], repo)
            write(os.path.join(repo, "pkgs", "hi", "lib.jabr"), 'pub fn hi() -> str = "hi 1"\n')
            write(os.path.join(repo, "pkgs", "hi", "more", "deep.jabr"), "pub fn n() -> int = 7\n")
            write(os.path.join(repo, "pkgs", "bye", "lib.jabr"), 'pub fn bye() -> str = "bye"\n')
            commit(repo, "one")
            for tag in ("hi-v1.0.0", "bye-v0.1.0", "v5.0.0"):
                sh(["git", "tag", tag], repo)
            url = repo.replace(os.sep, "/")
            write(os.path.join(d, "registry", "index.toml"), "[packages]\n"
                  f'hi = {{ git = "{url}", dir = "pkgs/hi", description = "Says hi, twice" }}\n')
            app = os.path.join(d, "app")
            write(os.path.join(app, "jabr.toml"), '[package]\nname = "app"\n\n[registry]\nindex = "../registry"\n\n[dependencies]\n'
                  f'bye = {{ git = "{url}", dir = "pkgs/bye", version = "*" }}\n')
            write(os.path.join(app, "main.jabr"), "use hi\nuse hi.more.deep\nuse bye\n\nprint(hi.hi(), deep.n(), bye.bye())\n")
            run = lambda: [sh(c, app).stdout for c in ([sys.executable, "-m", "jabr", "run", "main.jabr"], [NATIVE, "run", "main.jabr"])]

            r = sh([NATIVE, "add", "hi"], app)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn('hi = "^1.0.0"', read(os.path.join(app, "jabr.toml")))
            self.assertIn("bye 0.1.0", r.stdout)
            self.assertEqual(run(), ["hi 1 7 bye\n"] * 2)

            # a new release: only with --update, and what the old one had is gone
            shutil.rmtree(os.path.join(repo, "pkgs", "hi", "more"))
            write(os.path.join(repo, "pkgs", "hi", "lib.jabr"), 'pub fn hi() -> str = "hi 2"\n')
            commit(repo, "two")
            sh(["git", "tag", "hi-v1.1.0"], repo)
            sh([NATIVE, "deps"], app)
            self.assertEqual(run(), ["hi 1 7 bye\n"] * 2)
            r = sh([NATIVE, "deps", "--update"], app)
            self.assertIn("hi 1.1.0", r.stdout, r.stderr)
            self.assertFalse(os.path.exists(os.path.join(app, ".jabr", "deps", "hi", "more")))
            write(os.path.join(app, "main.jabr"), "use hi\nuse bye\n\nprint(hi.hi(), bye.bye())\n")
            self.assertEqual(run(), ["hi 2 bye\n"] * 2)

            # a folder outside the repository is refused
            write(os.path.join(app, "jabr.toml"), f'[dependencies]\nhi = {{ git = "{url}", dir = "../x" }}\n')
            self.assertIn("inside the repository", sh([NATIVE, "deps"], app).stderr)

    def test_the_packages_of_this_repository(self):
        with open(os.path.join(ROOT, "registry", "index.toml"), "rb") as fh:
            listed = tomllib.load(fh)["packages"]
        self.assertEqual(sorted(listed), sorted(p for p in os.listdir(os.path.join(ROOT, "packages")) if p != "README.md"))
        for name, entry in listed.items():
            self.assertEqual(entry["dir"], f"packages/{name}")
            lib = os.path.join(ROOT, "packages", name, "lib.jabr")
            r = sh([NATIVE, "test", lib], ROOT)
            self.assertIn(" 0 failed", r.stdout, r.stdout + r.stderr)
            self.assertEqual(sh([NATIVE, "fmt", "--check", lib], ROOT).returncode, 0, f"{name} isn't formatted")

    def test_search_after_the_registry_changed(self):
        # only the newest commit is kept, also when the registry's history was rewritten
        with tempfile.TemporaryDirectory() as d:
            reg, home = os.path.join(d, "reg"), os.path.join(d, "home")
            os.makedirs(home)
            env = dict(os.environ, USERPROFILE=home, HOME=home, JABR_REGISTRY="file:///" + reg.replace("\\", "/").lstrip("/"))
            git = ["git", "-C", reg, "-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"]

            def commit(name, *args):
                write(os.path.join(reg, "index.toml"), f'[packages]\n{name} = {{ git = "u", description = "d" }}\n')
                subprocess.run([*git, "add", "."], check=True, capture_output=True)
                subprocess.run([*git, "commit", "-m", name, *args], check=True, capture_output=True)

            def search():
                r = subprocess.run([NATIVE, "search"], cwd=d, capture_output=True, text=True, env=env)
                self.assertEqual(r.returncode, 0, r.stderr)
                return r.stdout.split()[0]

            os.makedirs(reg)
            subprocess.run(["git", "init", "-q", reg], check=True, capture_output=True)
            commit("one")
            self.assertEqual(search(), "one")
            commit("two")
            commit("three")
            self.assertEqual(search(), "three")
            commit("four", "--amend")
            self.assertEqual(search(), "four")

    def test_built_programs_hold_all_their_files(self):
        with tempfile.TemporaryDirectory() as d:
            app = os.path.join(d, "app")
            write(os.path.join(app, "jabr.toml"), '[package]\nname = "app"\n\n[dependencies]\nutil = { path = "../util" }\n')
            write(os.path.join(d, "util", "lib.jabr"), "use more\n\npub fn f(n: int) -> int = more.g(n)\n")
            write(os.path.join(d, "util", "more.jabr"), "pub fn g(n: int) -> int = div(10, n)\n")
            write(os.path.join(app, "lib.jabr"), "pub fn f(n: int) -> int = n * 2\n")
            write(os.path.join(app, "main.jabr"), "use util\nuse lib\n\nprint(util.f(5), lib.f(5))\nprint(util.f(0))\n")
            away = os.path.join(d, "away")
            os.makedirs(away)
            for name, options in (("small.exe", []), ("big.exe", ["--embed"])):
                r = sh([NATIVE, "build", "main.jabr", "-o", os.path.join(away, name), *options], app)
                self.assertEqual(r.returncode, 0, r.stderr)
            shutil.rmtree(app)
            shutil.rmtree(os.path.join(d, "util"))
            for name in ("small.exe", "big.exe"):
                r = sh([os.path.join(away, name)], away)
                self.assertEqual(r.stdout, "2 10\n", r.stderr)
                self.assertIn("E0707", r.stderr)
                self.assertNotIn(os.path.basename(d), r.stderr)  # short file names only
                with open(os.path.join(away, name), "rb") as fh:
                    self.assertNotIn(os.path.basename(d).encode(), fh.read())

    def test_new_project(self):
        with tempfile.TemporaryDirectory() as d:
            r = sh([NATIVE, "new", "demo"], d)
            self.assertEqual(r.returncode, 0, r.stderr)
            demo = os.path.join(d, "demo")
            self.assertEqual(sorted(os.listdir(demo)), [".gitignore", "jabr.toml", "main.jabr"])
            self.assertEqual(sh([NATIVE, "run", "main.jabr"], demo).stdout, "hello from demo\n")
            self.assertEqual(sh([NATIVE, "deps"], demo).stdout, "no dependencies\n")
            self.assertNotEqual(sh([NATIVE, "new", "demo"], d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
