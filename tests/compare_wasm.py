"""Compare the WebAssembly backend with native code: same output, errors and exit code.

  python tests/compare_wasm.py [--gc-stress] [FILE...]

Builds every program in tests/wasm/ (these must build) and every other test, example and
benchmark program the backend accepts with `jabr build --wasm`, runs it under Node
(jabrc/wasm/run.mjs) and compares with `jabr run`, or with the interpreter for the few things
only WebAssembly supports. --gc-stress collects garbage at every safe point.
"""
import glob
import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
JABR = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
RUNNER = os.path.join(ROOT, "jabrc", "wasm", "run.mjs")
STRESS = "--gc-stress" in sys.argv


def run(cmd, **env):
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", timeout=300, cwd=ROOT,
                       env=dict(os.environ, PYTHONIOENCODING="utf-8", **env))
    return r.returncode, r.stdout.replace("\r\n", "\n"), r.stderr.replace("\r\n", "\n")


def compare(path, must, folder):
    """(status, message): "same", "skip" (doesn't build) or "bad"."""
    rel = os.path.relpath(path, ROOT)
    out = os.path.join(folder, rel.replace(os.sep, "_") + ".wasm")
    code, _, err = run([JABR, "build", path, "--wasm", "-o", out])
    if code != 0:
        why = next((l for l in err.splitlines() if "error[" in l), err)
        return ("bad" if must else "skip"), f"{rel}: doesn't build: {why.split('error', 1)[-1]}"
    got = run(["node", RUNNER, out], JABR_GC_STRESS="1" if STRESS else "0")
    want = run([JABR, "run", path])
    if "E0801" in want[2]:
        want = run([sys.executable, "-m", "jabr", "run", path])
    if got != want:
        return "bad", f"DIFF {rel}\n  want: {want}\n  wasm: {got}"
    return "same", rel


def main():
    files = [os.path.abspath(a) for a in sys.argv[1:] if not a.startswith("-")]
    must = files or sorted(glob.glob(os.path.join(ROOT, "tests", "wasm", "*.jabr")))
    maybe = [] if files else [p for d in ("tests/native", "examples", "bench/tokens/jabr") for p in sorted(glob.glob(os.path.join(ROOT, d, "*.jabr")))]
    with tempfile.TemporaryDirectory() as d, ThreadPoolExecutor(max(2, (os.cpu_count() or 4) // 2)) as pool:
        jobs = [pool.submit(compare, p, p in must, d) for p in must + maybe]
        results = [j.result() for j in jobs]
    for status, text in results:
        if status == "bad" or (status == "skip" and "-v" in sys.argv):
            print(text)
    count = lambda s: sum(r[0] == s for r in results)
    print(f"{count('same')} programs agree, {count('bad')} differ, {count('skip')} not supported yet")
    sys.exit(1 if count("bad") else 0)


if __name__ == "__main__":
    main()
