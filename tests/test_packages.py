"""Packages end to end: jabr.toml, `jabr deps` with real git repositories (in a temp folder),
jabr.lock, `use pkg` / `use pkg.mod` in both the interpreter and native code, and `jabr new`.

Needs the native toolchain (for `jabr deps`) and git.
"""

import os
import shutil
import subprocess
import sys
import tempfile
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
