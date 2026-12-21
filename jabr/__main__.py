"""Command line: python -m jabr run|test|check FILE [--json]"""

import json
import sys
import threading
import traceback

from . import __version__
from .errors import JabrError
from .interp import Interp

USAGE = """Jabr {v} (prototype interpreter)

usage:
  jabr run FILE [ARGS...] [-- ARGS...]   run a program (top-level code, then main());
                     args() gives ARGS (after `--`, even ones like --json)
  jabr test FILE     run the `test` blocks in a file, then test contracts with random inputs
  jabr check FILE    check a file without running it
  jabr prove FILE    show which contracts are proven for every input (needs z3-solver)
  jabr version

options:
  --json             print errors and test results as JSON (for tools and AI agents)
"""


def report(errors, interp, as_json):
    if as_json:
        print(json.dumps({"ok": False, "errors": [e.to_dict() for e in errors]}, indent=2))
    else:
        for e in errors:
            print(e.format(interp.sources.get(e.file)), file=sys.stderr)
            print(file=sys.stderr)


def prove_report(m, interp, path, as_json):
    from .prove import available
    if not available():
        print("jabr prove needs Z3: python -m pip install z3-solver", file=sys.stderr)
        return 2
    other = [e for e in interp.static_errors if e.extra.get("found_by") is None]
    if other:
        print("fix these errors first; contracts are proven only for well-typed code:", file=sys.stderr)
        report(other, interp, as_json)
        return 1
    counts = {"proven": 0, "fails": 0, "runtime": 0}
    for _, status, _ in m.proofs:
        counts[status] += 1
    if as_json:
        print(json.dumps({"ok": counts["fails"] == 0, **counts,
                          "contracts": [{"line": l, "status": s, "what": w} for l, s, w in m.proofs],
                          "errors": [e.to_dict() for e in interp.static_errors]}, indent=2))
    else:
        labels = {"proven": "PROVEN ", "fails": "FAILS  ", "runtime": "RUNTIME"}
        for line, status, what in m.proofs:
            print(f"{labels[status]}  {path}:{line}  {what}")
        if interp.static_errors:
            print()
            report(interp.static_errors, interp, False)
        print(f"\n{counts['proven']} proven, {counts['fails']} failing, "
              f"{counts['runtime']} left to runtime checks")
    return 0 if counts["fails"] == 0 else 1


def main(argv):
    # everything after `--` goes to the program (args()) as it is: `jabr run app.jabr -- --json`
    passed = []
    if "--" in argv:
        i = argv.index("--")
        argv, passed = argv[:i], argv[i + 1:]
    as_json = "--json" in argv
    argv = [a for a in argv if a != "--json"]
    if not argv or argv[0] in ("-h", "--help", "help"):
        print(USAGE.format(v=__version__))
        return 0
    cmd = argv[0]
    if cmd == "version":
        print(f"jabr {__version__}")
        return 0
    if cmd not in ("run", "test", "check", "prove") or len(argv) < 2 or (cmd != "run" and len(argv) != 2):
        print(USAGE.format(v=__version__), file=sys.stderr)
        return 2
    path = argv[1]
    try:
        with open(path, encoding="utf-8") as fh:
            src = fh.read()
    except OSError as e:
        print(f"jabr: can't read {path}: {e.strerror}", file=sys.stderr)
        return 2

    interp = Interp()
    interp.program_args = argv[2:] + passed
    try:
        m = interp.load_main(src, path)
    except JabrError as e:
        report([e], interp, as_json)
        return 1
    if cmd == "prove":
        return prove_report(m, interp, path, as_json)
    if interp.static_errors:
        report(interp.static_errors, interp, as_json)
        return 1

    if cmd == "check":
        if as_json:
            print(json.dumps({"ok": True, "errors": []}))
        else:
            print(f"{path}: ok")
        return 0

    if cmd == "run":
        try:
            interp.run_main(m)
        except JabrError as e:
            sys.stdout.flush()
            report([e], interp, as_json)
            return 1
        return 0

    try:
        from .props import run_props
        results = interp.run_tests(m) + run_props(interp, m)
    except JabrError as e:
        report([e], interp, as_json)
        return 1
    passed = sum(1 for _, ok, _ in results if ok)
    failed = len(results) - passed
    if as_json:
        tests = []
        for t, ok, msg in results:
            entry = {"name": t.name, "line": t.line, "ok": ok}
            if not ok:
                entry["error"] = msg.to_dict() if isinstance(msg, JabrError) else {"msg": msg}
            tests.append(entry)
        print(json.dumps({"ok": failed == 0, "passed": passed, "failed": failed, "tests": tests}, indent=2))
    else:
        for t, ok, msg in results:
            if ok:
                print(f"PASS  {t.name}")
            else:
                print(f"FAIL  {t.name}  ({path}:{t.line})")
                text = msg.format(interp.sources.get(msg.file)) if isinstance(msg, JabrError) else msg
                for line in text.split("\n"):
                    print(f"      {line}")
        print(f"\n{passed} passed, {failed} failed")
    return 0 if failed == 0 else 1


def run():
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except (AttributeError, ValueError):
            pass
    sys.setrecursionlimit(200_000)
    for mb in (256, 128, 64):  # deep recursion in Jabr needs a deep Python stack
        try:
            threading.stack_size(mb * 1024 * 1024)
            break
        except ValueError:
            continue
    result = []

    def target():
        try:
            result.append(main(sys.argv[1:]))
        except Exception:
            traceback.print_exc()
            print("jabr: internal error (this is a bug in the interpreter, not your program)", file=sys.stderr)
            result.append(70)

    t = threading.Thread(target=target)
    t.start()
    t.join()
    sys.exit(result[0] if result else 70)


if __name__ == "__main__":
    run()
