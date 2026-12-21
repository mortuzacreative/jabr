"""Runs programs with both the interpreter and native code, and checks they agree.

- Programs that succeed must print exactly the same output.
- Programs named err_*.jabr must fail with the same error code, line and column.
  (Messages can differ slightly: the interpreter's Z3 prover may report a contract
  error before running, where native code reports it when it happens.)

Run: python tests/compare_native_run.py   (build first: cargo build --release in jabrc/)
"""

import glob
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
ERR = re.compile(r"^(.*?):(\d+):(\d+): error\[(E\d+)\]")


def run(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", env=env, cwd=ROOT)
    return r.returncode, r.stdout, r.stderr


def first_error(stderr):
    for line in stderr.splitlines():
        m = ERR.match(line)
        if m:
            return m.group(4), int(m.group(2)), int(m.group(3))
    return None


def main():
    if not os.path.exists(NATIVE):
        sys.exit(f"build the native compiler first: cargo build --release (looked for {NATIVE})")
    files = sorted(glob.glob(os.path.join(ROOT, "tests", "native", "*.jabr")))
    files += [os.path.join(ROOT, "examples", "fib.jabr")]
    bad = 0
    for f in files:
        rel = os.path.relpath(f, ROOT)
        pc, pout, perr = run([sys.executable, "-m", "jabr", "run", rel])
        nc, nout, nerr = run([NATIVE, "run", rel])
        if os.path.basename(f).startswith("err_"):
            pe, ne = first_error(perr), first_error(nerr)
            ok = pc == 1 and nc == 1 and pe is not None and pe == ne
            detail = f"  interpreter: exit {pc}, {pe}\n  native:      exit {nc}, {ne}\n{nerr}"
        else:
            ok = pc == 0 and nc == 0 and pout == nout
            detail = f"  interpreter (exit {pc}):\n{pout}{perr}\n  native (exit {nc}):\n{nout}{nerr}"
        print(f"{'SAME' if ok else 'DIFF'}  {rel}")
        if not ok:
            bad += 1
            print(detail)
    print(f"\n{len(files) - bad}/{len(files)} programs agree")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
