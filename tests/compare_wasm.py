"""Compare the WebAssembly backend with native code: same output and exit code.

  python tests/compare_wasm.py

Builds every program in tests/wasm/ (and every tests/native/ program the backend accepts) with
`jabr build --wasm`, runs it under Node (jabrc/wasm/run.mjs) and compares with `jabr run`.
"""
import glob
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
JABR = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
RUNNER = os.path.join(ROOT, "jabrc", "wasm", "run.mjs")


def run(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", timeout=300)
    return r.returncode, r.stdout.replace("\r\n", "\n"), r.stderr.replace("\r\n", "\n")


def main():
    must = sorted(glob.glob(os.path.join(ROOT, "tests", "wasm", "*.jabr")))
    maybe = sorted(glob.glob(os.path.join(ROOT, "tests", "native", "*.jabr")))
    bad = checked = 0
    with tempfile.TemporaryDirectory() as d:
        out = os.path.join(d, "p.wasm")
        for path in must + maybe:
            rel = os.path.relpath(path, ROOT)
            code, _, err = run([JABR, "build", path, "--wasm", "-o", out])
            if code != 0:
                if path in must:
                    bad += 1
                    print(f"FAIL {rel}: doesn't build\n{err}")
                continue
            checked += 1
            got = run(["node", RUNNER, out])
            want = run([JABR, "run", path])
            if got != want:
                bad += 1
                print(f"DIFF {rel}\n  native: {want}\n  wasm:   {got}")
    print(f"{checked} programs checked, {bad} differ")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
