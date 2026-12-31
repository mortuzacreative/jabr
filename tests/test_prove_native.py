"""`jabr prove` natively (jabrc/src/prove.rs) and in the interpreter (jabr/prove.py) give the same
report, the same counterexamples and the same exit code.

Needs the native toolchain and Z3 (python -m pip install z3-solver).
"""

import glob
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")

try:
    import z3  # noqa: F401
    HAVE_Z3 = True
except ImportError:
    HAVE_Z3 = False


def run(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", env=env, cwd=ROOT)
    return r.returncode, r.stdout.replace("\r\n", "\n"), r.stderr.replace("\r\n", "\n")


@unittest.skipUnless(os.path.exists(NATIVE) and HAVE_Z3, "needs the native toolchain and Z3")
class ProveNative(unittest.TestCase):
    def test_same_reports(self):
        files = sorted(glob.glob(os.path.join(ROOT, "tests", "prove", "*.jabr")))
        files += sorted(glob.glob(os.path.join(ROOT, "examples", "*.jabr")))
        files += sorted(glob.glob(os.path.join(ROOT, "bench", "tokens", "jabr", "*.jabr")))
        for f in files:
            rel = os.path.relpath(f, ROOT)
            with self.subTest(file=rel):
                py = run([sys.executable, "-m", "jabr", "prove", rel])
                native = run([NATIVE, "prove", rel])
                self.assertEqual(py, native)


@unittest.skipUnless(os.path.exists(NATIVE), "needs the native toolchain")
class GenericCopies(unittest.TestCase):
    def test_ever_larger_types(self):
        """Compiling makes a copy per type: a function that would need endless copies is refused."""
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "deep.jabr")
            with open(path, "w") as fh:
                fh.write("fn deep(x: a, k: int) -> int = if k == 0 then 0 else deep([x], k - 1) + deep((x, x), k - 1)\nprint(deep(1, 3))\n")
            self.assertEqual(run([sys.executable, "-m", "jabr", "run", path])[:2], (0, "0\n"))
            for cmd in (["run", path], ["build", path, "--wasm", "-o", os.path.join(d, "deep.wasm")]):
                code, _, err = run([NATIVE, *cmd])
                self.assertNotEqual(code, 0)
                self.assertIn("fn deep calls itself with ever larger types", err)


if __name__ == "__main__":
    unittest.main()
