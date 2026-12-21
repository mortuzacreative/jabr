"""Runs programs with both the interpreter and native code, and checks they agree.

- Programs that succeed must print exactly the same output.
- Programs named err_*.jabr must fail with the same error code, line and column.
  (Messages can differ slightly: the interpreter's Z3 prover may report a contract
  error before running, where native code reports it when it happens.)

Run: python tests/compare_native_run.py   (build first: cargo build --release in jabrc/)
     python tests/compare_native_run.py --gc-stress   (collect garbage at every safe point)
     python tests/compare_native_run.py --build       (run each program as a `jabr build` executable)
"""

import glob
import os
import re
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
ERR = re.compile(r"^(.*?):(\d+):(\d+): error\[(E\d+)\]")


GC_STRESS = "--gc-stress" in sys.argv
BUILD = "--build" in sys.argv
BUILD_DIR = tempfile.mkdtemp(prefix="jabr_build_") if BUILD else None


def run(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    if GC_STRESS and cmd[0] == NATIVE:
        env["JABR_GC_STRESS"] = "1"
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
    # examples and benchmark programs that only use natively supported features
    native_ready = [f"examples/{n}.jabr" for n in ("bank", "errors", "fib", "hello", "orders", "shapes", "users")]
    native_ready += [f"bench/tokens/jabr/{n}.jabr" for n in (
        "01_users", "02_fizzbuzz", "03_word_count", "04_shapes", "05_bank", "06_errors", "07_fib", "08_orders",
        "09_grades", "10_palindrome")]
    files += [os.path.join(ROOT, *f.split("/")) for f in native_ready]
    bad = 0
    for f in files:
        rel = os.path.relpath(f, ROOT)
        pc, pout, perr = run([sys.executable, "-m", "jabr", "run", rel])
        if BUILD:
            exe = os.path.join(BUILD_DIR, os.path.splitext(os.path.basename(f))[0] + ".exe")
            bc, bout, berr = run([NATIVE, "build", rel, "-o", exe])
            nc, nout, nerr = run([exe]) if bc == 0 else (bc, "", berr)
        else:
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
