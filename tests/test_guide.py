"""Runs every example in GUIDE.md, so the guide stays correct.

A block that starts with `# error E0xxx` must fail with that error; every other block must run
without errors (with the interpreter, and natively when the native toolchain is built).
"""

import os
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")


def blocks():
    text = open(os.path.join(ROOT, "GUIDE.md"), encoding="utf-8").read()
    return re.findall(r"```jabr\n(.*?)```", text, re.S)


def run(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    return subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", env=env, cwd=ROOT)


class Guide(unittest.TestCase):
    def test_every_example(self):
        found = blocks()
        self.assertGreater(len(found), 8)
        for i, src in enumerate(found):
            with self.subTest(example=i + 1), tempfile.TemporaryDirectory() as d:
                path = os.path.join(d, f"example{i + 1}.jabr")
                with open(path, "w", encoding="utf-8") as fh:
                    fh.write(src)
                want = re.match(r"# error (E\d+)", src)
                cmds = [[sys.executable, "-m", "jabr", "run", path]]
                if os.path.exists(NATIVE):
                    cmds.append([NATIVE, "run", path])
                outputs = []
                for cmd in cmds:
                    r = run(cmd)
                    if want:
                        self.assertIn(f"error[{want.group(1)}]", r.stderr, r.stderr)
                    else:
                        self.assertEqual(r.returncode, 0, r.stderr)
                        outputs.append(r.stdout)
                if len(outputs) == 2:
                    self.assertEqual(outputs[0], outputs[1], "native and interpreter output differ")


if __name__ == "__main__":
    unittest.main()
