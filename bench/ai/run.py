"""Does a model write correct Jabr as often as correct Python?

For each task in tasks.json, the model writes a complete program in Jabr and in Python. The program
is run and its output compared with the expected output, which comes from the reference Python
programs in bench/tokens/py (never shown to the model). Jabr is new to the model, so its request
carries GUIDE.md as the language reference (prompt-cached: repeated calls read it from the cache).

  python bench/ai/run.py --dry-run          # show one prompt and the estimated cost; no API calls
  python bench/ai/run.py --trials 3         # run (needs `pip install anthropic` and credentials)
  python bench/ai/run.py --repair           # also give each failure one fix attempt with the error

Writes results.json and RESULTS.md next to this file. Every run costs real money: see --dry-run.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
MODEL = "claude-opus-5-5"

LANGS = {
    "jabr": {"ext": ".jabr", "fence": "jabr"},
    "python": {"ext": ".py", "fence": "python"},
}


def system_prompt(lang):
    if lang == "jabr":
        guide = open(os.path.join(ROOT, "GUIDE.md"), encoding="utf-8").read()
        return ("You write programs in Jabr, a small programming language. This is its guide; follow it "
                "exactly, it is all you know about Jabr.\n\n" + guide)
    return "You write programs in Python 3.12."


def user_prompt(lang, spec):
    name = "Jabr" if lang == "jabr" else "Python"
    fence = LANGS[lang]["fence"]
    return (f"Write a complete {name} program for this task. It runs with no input and prints its result.\n\n"
            f"Task: {spec}\n\n"
            f"Reply with the program only, in one ```{fence} code block.")


def extract_code(text, fence):
    m = re.search(r"```(?:" + fence + r")?\n(.*?)```", text, re.S)
    return m.group(1) if m else text


def run_program(lang, code):
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "prog" + LANGS[lang]["ext"])
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(code)
        cmd = [sys.executable, "-m", "jabr", "run", path] if lang == "jabr" else [sys.executable, path]
        env = dict(os.environ, PYTHONPATH=ROOT)
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", env=env, timeout=60)
            return r.returncode, r.stdout, r.stderr
        except subprocess.TimeoutExpired:
            return -1, "", "timed out after 60 s"


def normalize(out):
    # Python prints True / 'a'; Jabr prints true / "a": compare without those differences
    return [line.rstrip() for line in out.strip().lower().replace("'", '"').splitlines()]


def expected_outputs():
    out = {}
    for t in json.load(open(os.path.join(HERE, "tasks.json"), encoding="utf-8")):
        ref = os.path.join(ROOT, "bench", "tokens", "py", t["id"] + ".py")
        r = subprocess.run([sys.executable, ref], capture_output=True, text=True, encoding="utf-8")
        out[t["id"]] = r.stdout
    return out


def ask(client, lang, messages):
    """One request; returns (text, usage)."""
    response = client.beta.messages.create(
        model=MODEL,
        max_tokens=16000,
        betas=["server-side-fallback-2026-07-01"],
        fallbacks="default",
        output_config={"effort": "medium"},
        system=[{"type": "text", "text": system_prompt(lang), "cache_control": {"type": "ephemeral"}}],
        messages=messages,
    )
    if response.stop_reason == "refusal":
        return "", response.usage
    text = "".join(b.text for b in response.content if b.type == "text")
    return text, response.usage


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--trials", type=int, default=3)
    ap.add_argument("--repair", action="store_true", help="give each failure one fix attempt")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--only", help="run one task id")
    args = ap.parse_args()

    tasks = json.load(open(os.path.join(HERE, "tasks.json"), encoding="utf-8"))
    if args.only:
        tasks = [t for t in tasks if t["id"] == args.only]
    expected = expected_outputs()

    if args.dry_run:
        guide_tokens = len(system_prompt("jabr")) // 4  # rough: ~4 characters per token
        calls = len(tasks) * len(LANGS) * args.trials
        out_tokens = 3000  # program plus thinking, rough
        # Opus 5.5: $4 / $20 per million tokens; a cache read is $0.20 per million
        cost = calls * (out_tokens * 20 + 300 * 4) / 1e6 + (len(tasks) * args.trials) * guide_tokens * 0.20 / 1e6 + guide_tokens * 5 / 1e6
        print(f"{calls} requests ({len(tasks)} tasks x {len(LANGS)} languages x {args.trials} trials), model {MODEL}")
        print(f"Jabr reference: about {guide_tokens} tokens, cached after the first request")
        print(f"estimated cost: about ${cost:.2f} (more with --repair)\n")
        print("--- example Jabr prompt ---")
        print(user_prompt("jabr", tasks[0]["spec"]))
        print("--- expected output (hidden from the model) ---")
        print(expected[tasks[0]["id"]])
        return

    import anthropic
    client = anthropic.Anthropic()
    results = []
    totals = {"input": 0, "cache_read": 0, "cache_write": 0, "output": 0}
    for t in tasks:
        for lang in LANGS:
            for trial in range(args.trials):
                messages = [{"role": "user", "content": user_prompt(lang, t["spec"])}]
                text, usage = ask(client, lang, messages)
                for k, attr in (("input", "input_tokens"), ("cache_read", "cache_read_input_tokens"),
                                ("cache_write", "cache_creation_input_tokens"), ("output", "output_tokens")):
                    totals[k] += getattr(usage, attr) or 0
                code = extract_code(text, LANGS[lang]["fence"])
                rc, out, err = run_program(lang, code)
                first = rc == 0 and normalize(out) == normalize(expected[t["id"]])
                fixed = first
                if not first and args.repair and text:
                    feedback = (f"Running it printed:\n{out}\n{err}\nThe expected output is different. "
                                "Fix the program; reply with the whole program in one code block.")
                    messages += [{"role": "assistant", "content": text}, {"role": "user", "content": feedback}]
                    text2, usage2 = ask(client, lang, messages)
                    totals["output"] += usage2.output_tokens or 0
                    totals["input"] += usage2.input_tokens or 0
                    code = extract_code(text2, LANGS[lang]["fence"])
                    rc, out, err = run_program(lang, code)
                    fixed = rc == 0 and normalize(out) == normalize(expected[t["id"]])
                results.append({"task": t["id"], "lang": lang, "trial": trial, "first_try": first, "after_fix": fixed,
                                "error": "" if first else (err.strip().splitlines() or [""])[0][:200]})
                print(f"{t['id']:16} {lang:7} trial {trial}: {'pass' if first else 'FAIL'}"
                      + ("" if first or not args.repair else f" -> {'fixed' if fixed else 'still failing'}"))
                time.sleep(0.2)

    json.dump({"model": MODEL, "results": results, "tokens": totals}, open(os.path.join(HERE, "results.json"), "w"), indent=2)
    lines = [f"# AI correctness: Jabr vs Python ({MODEL})", "", "| Language | First try | After one fix |", "|---|---|---|"]
    for lang in LANGS:
        rs = [r for r in results if r["lang"] == lang]
        first = sum(r["first_try"] for r in rs)
        fixed = sum(r["after_fix"] for r in rs)
        lines.append(f"| {lang} | {first}/{len(rs)} ({100 * first // max(len(rs), 1)}%) | "
                     + (f"{fixed}/{len(rs)}" if args.repair else "not run") + " |")
    lines += ["", "Per task (first try, out of trials):", "", "| Task | Jabr | Python |", "|---|---|---|"]
    for t in tasks:
        cell = lambda lang: str(sum(r["first_try"] for r in results if r["task"] == t["id"] and r["lang"] == lang))
        lines.append(f"| {t['id']} | {cell('jabr')} | {cell('python')} |")
    lines += ["", f"Tokens: {totals}"]
    open(os.path.join(HERE, "RESULTS.md"), "w", encoding="utf-8").write("\n".join(lines) + "\n")
    print("\n".join(lines[:6]))


if __name__ == "__main__":
    main()
