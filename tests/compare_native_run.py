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
import http.server
import os
import re
import subprocess
import sys
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
ERR = re.compile(r"^(.*?):(\d+):(\d+): error\[(E\d+)\]")


GC_STRESS = "--gc-stress" in sys.argv
WORKERS = max(2, (os.cpu_count() or 4) // 2)
BUILD = "--build" in sys.argv
BUILD_DIR = tempfile.mkdtemp(prefix="jabr_build_") if BUILD else None


class TestServer(http.server.BaseHTTPRequestHandler):
    """A small local HTTP server for tests/native/stdlib_http.jabr (JABR_TEST_URL)."""

    def reply(self, code, body):
        data = body.encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/hello":
            self.reply(200, "hi there")
        elif self.path == "/user?id=7":
            self.reply(200, '{"id": 7, "name": "Ada", "langs": ["jabr", "rust"]}')
        else:
            self.reply(404, "no page " + self.path)

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode("utf-8")
        self.reply(201, f"{self.headers.get('Content-Type')} {body}")

    def log_message(self, *args):
        pass


def start_server():
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), TestServer)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return f"http://127.0.0.1:{server.server_address[1]}"


TEST_URL = None


def run(cmd):
    env = dict(os.environ, PYTHONPATH=ROOT, JABR_TEST_URL=TEST_URL or "")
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


def compare_tests(files):
    """`jabr test` natively and in the interpreter: the same tests pass and fail, the test blocks
    and the contract tests with random inputs (same names, same input counts)."""
    import json
    with_tests = [f for f in files if 'test "' in open(f, encoding="utf-8").read() or "ensures" in open(f, encoding="utf-8").read()]
    with_tests += sorted(glob.glob(os.path.join(ROOT, "tests", "props", "*.jabr")))
    def compare(f):
        rel = os.path.relpath(f, ROOT)
        _, pout, perr = run([sys.executable, "-m", "jabr", "test", rel, "--json"])
        _, nout, nerr = run([NATIVE, "test", rel, "--json"])
        try:
            # what the tests print comes first; the results are the JSON after it
            start = lambda text: re.search(r"(?m)^\{", text).start()
            pj, nj = json.loads(pout[start(pout):]), json.loads(nout[start(nout):])
            pr = [(t["name"], t["ok"]) for t in pj["tests"]]
            nr = [(t["name"], t["ok"]) for t in nj["tests"]]
        except (ValueError, KeyError, IndexError, AttributeError):
            pr, nr = (pout + perr), (nout + nerr)
        return rel, pr, nr

    bad = 0
    with ThreadPoolExecutor(WORKERS) as pool:
        for rel, pr, nr in pool.map(compare, with_tests):
            print(f"{'SAME' if pr == nr else 'DIFF'}  test {rel}")
            if pr != nr:
                bad += 1
                print(f"  interpreter: {pr}\n  native:      {nr}")
    print(f"\n{len(with_tests) - bad}/{len(with_tests)} test files agree")
    return bad


def main():
    global TEST_URL
    if not os.path.exists(NATIVE):
        sys.exit(f"build the native compiler first: cargo build --release (looked for {NATIVE})")
    TEST_URL = start_server()
    files = sorted(glob.glob(os.path.join(ROOT, "tests", "native", "*.jabr")))
    # examples and benchmark programs that only use natively supported features
    native_ready = [f"examples/{n}.jabr" for n in ("bank", "errors", "fib", "hello", "logstat", "orders", "shapes", "todo", "users")]
    native_ready += [f"bench/tokens/jabr/{n}.jabr" for n in (
        "01_users", "02_fizzbuzz", "03_word_count", "04_shapes", "05_bank", "06_errors", "07_fib", "08_orders",
        "09_grades", "10_palindrome", "11_commands", "12_config", "13_log_levels", "14_recursive", "15_latest")]
    files += [os.path.join(ROOT, *f.split("/")) for f in native_ready]
    def compare(f):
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
        return ok, rel, detail

    bad = 0
    with ThreadPoolExecutor(WORKERS) as pool:
        for ok, rel, detail in pool.map(compare, files):
            print(f"{'SAME' if ok else 'DIFF'}  {rel}")
            if not ok:
                bad += 1
                print(detail)
    print(f"\n{len(files) - bad}/{len(files)} programs agree")
    if not BUILD:
        bad += compare_tests(files)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
