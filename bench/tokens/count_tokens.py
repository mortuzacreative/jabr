"""Counts tokens for each program in plain Python, same-safety Python and Jabr; writes RESULTS.md.

Uses OpenAI's public tokenizers via tiktoken (Claude's tokenizer isn't public).
Install: python -m pip install tiktoken
"""

import glob
import os
import sys

try:
    import tiktoken
except ImportError:
    sys.exit("tiktoken isn't installed: python -m pip install tiktoken")

HERE = os.path.dirname(os.path.abspath(__file__))
ENCODINGS = ["o200k_base", "cl100k_base"]  # GPT-4o family, GPT-4 family
MAIN = ENCODINGS[0]
VARIANTS = [("py", "py", ".py"), ("safe", "py_safe", ".py"), ("jb", "jabr", ".jabr")]


def read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


encs = {name: tiktoken.get_encoding(name) for name in ENCODINGS}
rows = []
for jb in sorted(glob.glob(os.path.join(HERE, "jabr", "*.jabr"))):
    name = os.path.splitext(os.path.basename(jb))[0]
    row = {"name": name}
    for key, folder, ext in VARIANTS:
        src = read(os.path.join(HERE, folder, name + ext))
        row[f"{key}_chars"] = len(src)
        row[f"{key}_lines"] = len([l for l in src.splitlines() if l.strip()])
        for enc_name, enc in encs.items():
            row[f"{key}_{enc_name}"] = len(enc.encode(src))
    rows.append(row)

helper = len(encs[MAIN].encode(read(os.path.join(HERE, "py_safe", "safety.py"))))
tot = {k: sum(r[k] for r in rows) for k in rows[0] if k != "name"}


def saving(base, jb):
    return f"{(base - jb) / base * 100:.0f}%"


def t(r, key):
    return r[f"{key}_{MAIN}"]


lines = [
    "# Token benchmark: Python vs Jabr",
    "",
    "Ten small programs, each written three ways. All three versions print the same output (checked by `verify.py`).",
    "",
    "- **Python**: idiomatic Python 3.12 with type hints.",
    "- **Python, same safety**: Python that checks what Jabr checks: argument, return and field types on every call",
    "  (`@typed`), immutable records, contracts as explicit checks, and exhaustive `match`.",
    "- **Jabr**: the Jabr version, where those checks are built in.",
    "",
    f"Tokens counted with tiktoken `{MAIN}` (GPT-4o family). Claude's tokenizer isn't public,",
    "so treat these as a close proxy, not exact Claude numbers.",
    "",
    "| Program | Python | Python, same safety | Jabr | Jabr saves vs Python | Jabr saves vs same safety |",
    "|---|---|---|---|---|---|",
]
for r in rows:
    lines.append(f"| {r['name']} | {t(r, 'py')} | {t(r, 'safe')} | {t(r, 'jb')} | "
                 f"{saving(t(r, 'py'), t(r, 'jb'))} | {saving(t(r, 'safe'), t(r, 'jb'))} |")
lines.append(f"| **Total** | **{tot['py_' + MAIN]}** | **{tot['safe_' + MAIN]}** | **{tot['jb_' + MAIN]}** | "
             f"**{saving(tot['py_' + MAIN], tot['jb_' + MAIN])}** | **{saving(tot['safe_' + MAIN], tot['jb_' + MAIN])}** |")
lines += [
    "",
    f"The same-safety programs also need the shared `safety.py` checker ({helper} tokens), which isn't included above.",
    "In practice you'd install a library such as beartype instead.",
    "",
    "## Totals by measure",
    "",
    "| Measure | Python | Python, same safety | Jabr |",
    "|---|---|---|---|",
]
for enc_name in ENCODINGS:
    lines.append(f"| tokens ({enc_name}) | {tot['py_' + enc_name]} | {tot['safe_' + enc_name]} | {tot['jb_' + enc_name]} |")
lines.append(f"| characters | {tot['py_chars']} | {tot['safe_chars']} | {tot['jb_chars']} |")
lines.append(f"| non-blank lines | {tot['py_lines']} | {tot['safe_lines']} | {tot['jb_lines']} |")

report = "\n".join(lines) + "\n"
with open(os.path.join(HERE, "RESULTS.md"), "w", encoding="utf-8") as fh:
    fh.write(report)
print(report)
