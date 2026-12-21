"""Checks that the native (Rust) `jabr check` gives exactly the same errors as the Python one.

Corpus: every example, every benchmark program, every program the Python test suite loads,
and a small multi-module program. For each, both checkers run with --json and the errors
are compared by code, line, column, message and fix. Contract-proof errors (Python only,
found by Z3) are left out, since the native front end doesn't prove contracts yet.

Run: python tests/compare_native.py   (build first: cargo build --release in jabrc/)
"""

import glob
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
sys.path.insert(0, ROOT)


def collect_test_sources():
    """Run the Python test suite and record every program it loads."""
    from jabr.interp import Interp
    seen = []
    original = Interp.load_main

    def recording(self, src, file):
        if src not in seen:
            seen.append(src)
        return original(self, src, file)

    Interp.load_main = recording
    try:
        suite = unittest.defaultTestLoader.discover(os.path.join(ROOT, "tests"), pattern="test_jabr.py")
        unittest.TextTestRunner(stream=io.StringIO(), verbosity=0).run(suite)
    finally:
        Interp.load_main = original
    return seen


def errors_of(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT)
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", env=env)
    try:
        data = json.loads(r.stdout)
    except json.JSONDecodeError:
        return None, r.stdout + r.stderr
    errs = [e for e in data["errors"] if "found_by" not in e]
    return [(e["code"], e["line"], e["col"], e["msg"], e.get("fix")) for e in errs], None


def compare(path, label, mismatches):
    py, py_raw = errors_of([sys.executable, "-m", "jabr", "check", path, "--json"])
    rs, rs_raw = errors_of([NATIVE, "check", path, "--json"])
    if py_raw is not None or rs_raw is not None:
        mismatches.append((label, f"bad output\n  python: {py_raw}\n  native: {rs_raw}"))
    elif py != rs:
        lines = [f"  python: {e}" for e in py] + [f"  native: {e}" for e in rs]
        mismatches.append((label, "\n".join(lines) or "  (both empty?)"))
    return py


def main():
    if not os.path.exists(NATIVE):
        sys.exit(f"build the native checker first: cargo build --release (looked for {NATIVE})")
    mismatches, total, with_errors = [], 0, 0
    files = sorted(glob.glob(os.path.join(ROOT, "examples", "*.jabr")) +
                   glob.glob(os.path.join(ROOT, "bench", "tokens", "jabr", "*.jabr")))
    for f in files:
        total += 1
        with_errors += bool(compare(f, os.path.relpath(f, ROOT), mismatches))

    sources = collect_test_sources()
    with tempfile.TemporaryDirectory() as d:
        for i, src in enumerate(sources):
            path = os.path.join(d, f"t{i}.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(src)
            total += 1
            with_errors += bool(compare(path, f"test program #{i}:\n" + src.strip()[:300], mismatches))

        with open(os.path.join(d, "lib.jabr"), "w", encoding="utf-8") as fh:
            fh.write("pub fn double(x: int) -> int = x * 2\nfn hidden() -> int = 1\npub type Shape = Dot | Line(len: int)\n")
        cases = {
            "modules ok": "use lib\nuse lib (double, Shape)\nprint(double(2), lib.double(3), Line(4))\n",
            "modules not pub": "use lib (hidden)\n",
            "modules type error": 'use lib\nlet x: str = lib.double(1)\n',
            "modules missing": "use nothere\n",
        }
        for label, src in cases.items():
            path = os.path.join(d, "main.jabr")
            with open(path, "w", encoding="utf-8") as fh:
                fh.write(src)
            total += 1
            with_errors += bool(compare(path, label, mismatches))

    for label, detail in mismatches:
        print(f"DIFF  {label}\n{detail}\n")
    print(f"{total - len(mismatches)}/{total} programs give identical results "
          f"({with_errors} of them have errors)")
    sys.exit(1 if mismatches else 0)


if __name__ == "__main__":
    main()
