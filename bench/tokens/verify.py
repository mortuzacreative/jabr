"""Checks that each Python program and its Jabr twin print the same output.

Comparison ignores case, because Python prints True/False and Jabr prints true/false.
"""

import glob
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))


def run(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", env=env)
    return r.returncode, r.stdout, r.stderr


failed = 0
for jb in sorted(glob.glob(os.path.join(HERE, "jabr", "*.jabr"))):
    name = os.path.splitext(os.path.basename(jb))[0]
    c2, out2, err2 = run([sys.executable, "-m", "jabr", "run", jb])
    for folder in ("py", "py_safe"):
        py = os.path.join(HERE, folder, name + ".py")
        if not os.path.exists(py):
            continue
        c1, out1, err1 = run([sys.executable, py])
        same = c1 == 0 and c2 == 0 and out1.lower() == out2.lower()
        print(f"{'SAME' if same else 'DIFF'}  {folder}/{name}")
        if not same:
            failed += 1
            print("  python:", out1 or err1)
            print("  jabr:  ", out2 or err2)
sys.exit(1 if failed else 0)
