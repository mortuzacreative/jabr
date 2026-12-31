"""Build the documentation site: website/pages/*.md -> website/out/ (plain files, for any web host).

  python website/build.py            # run every example, then write the site
  python website/build.py --quick    # only the examples that changed since the last build
  python -m http.server -d website/out 8000

Every ```jabr block is run with the interpreter AND natively. The build fails if they disagree, if
an example fails when it shouldn't, if a link goes nowhere, or if a builtin or an error code has no
entry in the reference. The output shown under an example is what it really printed.

After ```jabr:  (nothing)   run it and show the output
                error CODE  it must fail with this error, which is shown
                test/prove  run `jabr test` / `jabr prove` instead
                check       only check it (it needs the network, a file...)
                file=NAME   also save it as NAME, for the later examples on the page to `use`
                only        shown and saved, not run by itself
"""
import hashlib
import html
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(HERE, "out")
CACHE = os.path.join(HERE, ".cache.json")
NATIVE = os.path.join(ROOT, "jabrc", "target", "release", "jabr.exe" if os.name == "nt" else "jabr")
REPO = "https://github.com/mortuzacreative/jabr"
sys.path.insert(0, ROOT)

NAV = [
    ("Start here", ["index", "install", "tour"]),
    ("The language", ["values", "functions", "types", "collections", "pipelines", "control-flow", "matching", "errors"]),
    ("Safe by design", ["effects", "contracts", "testing"]),
    ("Projects and tools", ["modules", "packages", "cli", "building", "forms", "javascript", "editors", "ai"]),
    ("Reference", ["stdlib", "error-codes", "syntax", "examples", "performance", "limits"]),
]
problems = []

# ---------- running the examples ----------


def run(cmd, cwd):
    env = dict(os.environ, PYTHONPATH=ROOT, PYTHONIOENCODING="utf-8")
    try:
        r = subprocess.run(cmd, cwd=cwd, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    except subprocess.TimeoutExpired:
        return 124, "", "timed out"
    fix = lambda b: b.decode("utf-8", "replace").replace("\r\n", "\n").rstrip()
    return r.returncode, fix(r.stdout), fix(r.stderr)


def run_example(job):
    """(printed, error text, problem) of one example."""
    where, src, mode, code, files = job
    with tempfile.TemporaryDirectory() as d:
        for name, text in files.items():
            os.makedirs(os.path.dirname(os.path.join(d, name)) or d, exist_ok=True)
            with open(os.path.join(d, name), "w", encoding="utf-8", newline="\n") as fh:
                fh.write(text)
        with open(os.path.join(d, "main.jabr"), "w", encoding="utf-8", newline="\n") as fh:
            fh.write(src)
        verb = mode if mode in ("test", "prove", "check") else "run"
        c, out, err = run([sys.executable, "-m", "jabr", verb, "main.jabr"], d)
        c2, out2, err2 = run([NATIVE, verb, "main.jabr"], d)
    if verb == "test":  # timing or skipped-input notes aside, both print the same report
        out, out2 = out.strip(), out2.strip()
    if code:
        if f"error[{code}]" not in err + out:
            return out, err, f"{where}: expected {code}, got: {(err or out or 'no error')[:300]}"
    elif c != 0:
        return out, err, f"{where}: failed: {(err or out)[:400]}"
    if verb == "run" and "found_by: proof" in err:
        # the interpreter proved it wrong before running (it has Z3): show what everyone sees
        first = lambda e: re.sub(r": error.*", "", e.split("\n")[0])
        return out2, err2, None if c2 and f"error[{code}]" in err2 and first(err) == first(err2) else f"{where}: native differs from the proof: {err2}"
    if (c, out, err) != (c2, out2, err2):
        return out, err, f"{where}: native differs:\n  interpreter: {out} {err}\n  native:      {out2} {err2}"
    return out, err, None


# ---------- colouring code ----------

KEYWORDS = "fn let var if then else match for in while break continue return type use pub requires ensures where test uses with and or not".split()
JABR = re.compile(
    r'(?P<com>#[^\n]*)|(?P<str>"""[\s\S]*?"""|r?"(?:\\.|[^"\\\n])*")|(?P<num>\b(?:0x[0-9a-fA-F_]+|\d[\d_]*(?:\.\d+)?(?:e-?\d+)?)\b)'
    r"|(?P<lit>\b(?:true|false|none)\b)|(?P<kw>\b(?:" + "|".join(KEYWORDS) + r")\b)"
    r"|(?P<typ>\b(?:int|float|bool|str|bytes|any)\b(?!\()|\b[A-Z]\w*)|(?P<pun>->|\|)")


def color(src):
    out, at = [], 0
    for m in JABR.finditer(src):
        out.append(html.escape(src[at:m.start()], quote=False))
        kind, text = m.lastgroup, m.group()
        if kind == "str" and not text.startswith("r"):
            parts = re.split(r"((?<!\\)\{[^{}]*\})", text)
            text = "".join(f"<i class=in>{html.escape(p, quote=False)}</i>" if i % 2 else html.escape(p, quote=False)
                           for i, p in enumerate(parts))
        else:
            text = html.escape(text, quote=False)
        out.append(f"<i class={kind}>{text}</i>")
        at = m.end()
    return "".join(out) + html.escape(src[at:], quote=False)


# ---------- Markdown ----------

def slug(text):
    return re.sub(r"[^a-z0-9]+", "-", re.sub(r"[`*]", "", text).lower()).strip("-")


def inline(text):
    keep = []

    def hold(s):
        keep.append(s)
        return f"\x00{len(keep) - 1}\x00"

    text = re.sub(r"``(.+?)``|`([^`]+)`", lambda m: hold(f"<code>{html.escape((m.group(1) or m.group(2)).strip() or ' ', quote=False)}</code>"), text)
    text = html.escape(text, quote=False)
    text = re.sub(r"\[([^\]]+)\]\(([^)]+)\)", lambda m: f'<a href="{html.escape(re.sub(r"[.]md(?=#|$)", ".html", m.group(2)))}">{m.group(1)}</a>', text)
    text = re.sub(r"\*\*(.+?)\*\*", r"<b>\1</b>", text)
    text = re.sub(r"(?<![\w*])\*([^*\n]+)\*(?![\w*])", r"<em>\1</em>", text)
    return re.sub("\x00(\\d+)\x00", lambda m: keep[int(m.group(1))], text)


def cells(line):
    return [c.strip().replace("\x01", "|") for c in line.replace("\\|", "\x01").strip().strip("|").split("|")]


class Page:
    def __init__(self, name):
        self.name = name
        self.src = open(os.path.join(HERE, "pages", name + ".md"), encoding="utf-8").read().replace("\r\n", "\n")
        # `@include FILE [MODE]` is a program from the repository
        self.src = re.sub(r"^@include (\S+)(.*)$", lambda m: f"```jabr{m.group(2)}\n{open(os.path.join(ROOT, m.group(1)), encoding='utf-8').read().rstrip()}\n```", self.src, flags=re.M)
        head = re.match(r"# (.+)\n+(.+)\n", self.src)
        self.title, self.summary = head.group(1), head.group(2)
        self.body = self.src[head.end():]
        self.heads, self.ids, self.jobs, self.search = [], set(), [], []
        files = {}
        for i, m in enumerate(re.finditer(r"^```jabr([^\n]*)\n(.*?)^```$", self.body, re.S | re.M)):
            opts = m.group(1).split()
            named = next((o[5:] for o in opts if o.startswith("file=")), None)
            mode = next((o for o in opts if o in ("error", "test", "prove", "check", "only")), "run")
            code = next((o for o in opts if re.fullmatch(r"E\d{4}", o)), None)
            line = self.src[:head.end() + m.start()].count("\n") + 1
            self.jobs.append(None if mode == "only" else (f"{name}.md:{line}", m.group(2), mode, code, dict(files)))
            if named:
                files[named] = m.group(2)

    def render(self, results):
        lines, out, i = self.body.split("\n"), [], 0
        n = 0
        text = []
        section = [self.title, ""]

        def flush_search():
            body = re.sub(r"\[([^\]]+)\]\([^)\s]+\)", r"\1", " ".join(text))  # links as plain text
            if body or section[1]:
                self.search.append([self.name, section[1], section[0], body[:700]])
            text.clear()

        while i < len(lines):
            ln = lines[i]
            if ln.startswith("```"):
                info = ln[3:].strip()
                j = i + 1
                while lines[j] != "```":
                    j += 1
                code = "\n".join(lines[i + 1:j])
                if info.split()[:1] == ["jabr"]:
                    out.append(self.example(code, info.split()[1:], results[n]))
                    n += 1
                else:
                    cls = " cmd" if info == "powershell" else ""
                    out.append(f'<div class="ex{cls}"><pre><code>{html.escape(code, quote=False)}</code></pre></div>')
                i = j + 1
                continue
            h = re.match(r"(#{2,4}) (.+)", ln)
            if h:
                flush_search()
                level, t = len(h.group(1)), h.group(2)
                id_ = slug(t)
                while id_ in self.ids:
                    id_ += "-2"
                self.ids.add(id_)
                if level < 4:
                    self.heads.append((level, id_, re.sub(r"`", "", t)))
                section[:] = [re.sub(r"[`*]", "", t), id_]
                sig = f'<div class="sig">{signature(t.strip("`"))}</div>' if self.name == "stdlib" and level == 3 else ""
                out.append(f'<h{level} id="{id_}"><a class="hash" href="#{id_}" aria-label="Link to this section">#</a>{inline(t)}</h{level}>{sig}')
                i += 1
            elif ln.startswith("<"):  # HTML, up to an empty line
                j = i
                while j < len(lines) and lines[j].strip():
                    j += 1
                out.append("\n".join(lines[i:j]))
                i = j
            elif ln.startswith("|"):
                rows = []
                while i < len(lines) and lines[i].startswith("|"):
                    rows.append(cells(lines[i]))
                    i += 1
                body = "".join("<tr>" + "".join(f'<td data-l="{html.escape(re.sub(r"[`*]", "", rows[0][k]))}">{inline(c)}</td>' for k, c in enumerate(r)) + "</tr>" for r in rows[2:])
                out.append(f'<div class="tw"><table class="{"wide" if len(rows[0]) > 2 else "two"}"><thead><tr>{"".join(f"<th>{inline(c)}</th>" for c in rows[0])}</tr></thead><tbody>{body}</tbody></table></div>')
                text.extend(re.sub(r"[`*]", "", " ".join(r)) for r in rows[2:])
            elif ln.startswith("> "):
                part = []
                while i < len(lines) and lines[i].startswith(">"):
                    part.append(lines[i][1:].strip())
                    i += 1
                out.append(f'<aside class="note"><p>{inline(" ".join(part))}</p></aside>')
                text.append(re.sub(r"[`*]", "", " ".join(part)))
            elif re.match(r"(- |\d+\. )", ln):
                kind = "ul" if ln.startswith("- ") else "ol"
                items = []
                while i < len(lines) and (re.match(r"(- |\d+\. )", lines[i]) or (lines[i].startswith("  ") and lines[i].strip())):
                    if re.match(r"(- |\d+\. )", lines[i]):
                        items.append(re.sub(r"^(- |\d+\. )", "", lines[i]))
                    else:
                        items[-1] += " " + lines[i].strip()
                    i += 1
                out.append(f"<{kind}>" + "".join(f"<li>{inline(x)}</li>" for x in items) + f"</{kind}>")
                text.extend(re.sub(r"[`*]", "", x) for x in items)
            elif ln.strip():
                part = []
                while i < len(lines) and lines[i].strip() and not re.match(r"```|#{2,4} |\||> |- |\d+\. |<", lines[i]):
                    part.append(lines[i].strip())
                    i += 1
                if not part:
                    raise SystemExit(f"{self.name}: can't read line: {ln}")
                p = " ".join(part)
                out.append(f"<p>{inline(p)}</p>")
                text.append(re.sub(r"[`*]|\]\([^)]*\)|\[", "", p))
            else:
                i += 1
        flush_search()
        return "\n".join(out)

    def example(self, code, opts, result):
        named = next((o[5:] for o in opts if o.startswith("file=")), "")
        label = f'<div class="fn">{html.escape(named)}</div>' if named else ""
        show = ""
        if result:
            printed, err = result[0], result[1]
            verb = next((f"jabr {o}" for o in opts if o in ("test", "prove")), "Output")
            if printed and "check" not in opts:
                show += f'<div class="res"><b>{verb}</b><pre>{html.escape(printed, quote=False)}</pre></div>'
            if err and "error" in opts:
                show += f'<div class="res bad"><b>Error</b><pre>{html.escape(err, quote=False)}</pre></div>'
        can = not any(o in ("test", "prove", "check", "only") for o in opts) and "use " not in code and not re.search(r"\b(read_file|write_file|append_file|list_dir|file_exists|http_|parse_json|to_json|json_get|env\()", code)
        go = f'<a class="try" target="_blank" rel="noopener" data-try href="playground/index.html">Try it</a>' if can else ""
        return f'<div class="ex">{label}<pre><code class="jabr">{color(code)}</code></pre><div class="acts">{go}<button type="button" class="copy">Copy</button></div>{show}</div>'


# ---------- the reference must be complete ----------

from jabr.typecheck import SIGS  # noqa: E402


def signature(name):
    effects = {**{k: v for k, v in __import__("jabr.stdlib", fromlist=["EFFECTFUL"]).EFFECTFUL.items()}}
    out = []
    for name in name.split(", "):
        name = name.strip("`")
        uses = f" <i class=kw>uses</i> {', '.join(sorted(effects[name]))}" if name in effects else ""
        for s in SIGS.get(name, ["(any, ...) -> none"]):
            out.append(f"<code>{html.escape(name)}{color(s)}{uses}</code>")
    return "".join(out)


def error_codes():
    found = set()
    for d, pat in (("jabr", r'"(E\d{4})"'), ("jabrc/src", r'"(E\d{4})"')):
        for f in os.listdir(os.path.join(ROOT, d)):
            if f.endswith((".py", ".rs")):
                found |= set(re.findall(pat, open(os.path.join(ROOT, d, f), encoding="utf-8").read()))
    return found - {"E0000", "E0101"}  # defaults that no error uses


def check_complete(pages):
    std = set(re.findall(r"`([^`]+)`", " ".join(re.findall(r"^### (.+)$", pages["stdlib"].src, re.M))))
    for n in sorted((set(SIGS) | {"print"}) - std):
        problems.append(f"stdlib.md: `{n}` isn't documented")
    for n in sorted(std - set(SIGS) - {"print"}):
        problems.append(f"stdlib.md: `{n}` isn't a builtin")
    codes = set(re.findall(r"^### (E\d{4})", pages["error-codes"].src, re.M))
    for c in sorted(error_codes() - codes):
        problems.append(f"error-codes.md: {c} isn't documented")
    for c in sorted(codes - error_codes()):
        problems.append(f"error-codes.md: {c} doesn't exist")


# ---------- the site ----------

def layout(page, body, pages):
    order = [n for _, ns in NAV for n in ns]
    nav = "".join(f"<h2>{g}</h2><ul>" + "".join(
        f'<li><a href="{n}.html"{" aria-current=page" if n == page.name else ""}>{html.escape("Overview" if n == "index" else pages[n].title)}</a></li>' for n in ns) + "</ul>" for g, ns in NAV)
    k = order.index(page.name) if page.name in order else -1
    move = ""
    if k > 0:
        move += f'<a class="prev" href="{order[k - 1]}.html"><span>Previous</span>{html.escape(pages[order[k - 1]].title)}</a>'
    if 0 <= k < len(order) - 1:
        move += f'<a class="next" href="{order[k + 1]}.html"><span>Next</span>{html.escape(pages[order[k + 1]].title)}</a>'
    toc = "".join(f'<li class="l{lv}"><a href="#{i}">{html.escape(t)}</a></li>' for lv, i, t in page.heads if lv == 2 or page.name not in ("stdlib", "error-codes"))
    home = page.name == "index"
    title = "Jabr: a compact language that checks its own work" if home else f"{page.title} - Jabr"
    top = "" if home else f"<h1>{inline(page.title)}</h1><p class=lead>{inline(page.summary)}</p>"
    edit = f'<p class="edit"><a href="{REPO}/blob/main/website/pages/{page.name}.md">Suggest a change to this page</a></p>' if page.name in order else ""
    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)}</title>
<meta name="description" content="{html.escape(re.sub(r'[`*]', '', page.summary))}">
<link rel="icon" href="icon.svg" type="image/svg+xml">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link href="https://fonts.googleapis.com/css2?family=Schibsted+Grotesk:wght@400;600;800&amp;family=JetBrains+Mono:wght@400;600&amp;display=swap" rel="stylesheet">
<link rel="stylesheet" href="style.css">
</head>
<body class="{'home' if home else 'doc'}">
<a class="skip" href="#main">Skip to the text</a>
<header class="bar">
<button id="menu" type="button" aria-expanded="false" aria-controls="nav">Menu</button>
<a class="brand" href="index.html">Jabr</a>
<div class="find"><input id="q" type="search" placeholder="Search the docs" aria-label="Search the docs" autocomplete="off"><div id="hits" hidden></div></div>
<a class="top" href="playground/index.html">Playground</a><a class="top" href="{REPO}">GitHub</a>
</header>
<div class="cols">
<nav id="nav" aria-label="Pages">{nav}</nav>
<main id="main">{top}
{body}
<div class="move">{move}</div>{edit}</main>
<aside class="toc" aria-label="On this page">{f"<h2>On this page</h2><ul>{toc}</ul>" if toc and not home else ""}</aside>
</div>
<script src="site.js"></script>
</body>
</html>
"""


def check_links(pages, bodies):
    for name, body in bodies.items():
        for href in re.findall(r'href="([^"]+)"', body):
            if re.match(r"https?:|mailto:", href) or href.startswith("playground/"):
                continue
            file, _, frag = href.partition("#")
            target = file[:-5] if file.endswith(".html") else (name if not file else None)
            if target not in pages and not os.path.exists(os.path.join(HERE, file)) and file != "llms-full.txt" and file != "llms.txt":
                problems.append(f"{name}.md: broken link {href}")
            elif frag and target in pages and frag not in pages[target].ids:
                problems.append(f"{name}.md: no section #{frag} in {target}.md")


def main():
    if not os.path.exists(NATIVE):
        raise SystemExit("build the native toolchain first: cd jabrc; cargo build --release")
    names = [n for _, ns in NAV for n in ns]
    pages = {n: Page(n) for n in names}
    check_complete(pages)
    stamp = f"{os.path.getmtime(NATIVE)}" + "".join(f"{os.path.getmtime(os.path.join(ROOT, 'jabr', f))}" for f in sorted(os.listdir(os.path.join(ROOT, "jabr"))) if f.endswith(".py"))
    cache = json.load(open(CACHE, encoding="utf-8")) if "--quick" in sys.argv and os.path.exists(CACHE) else {}
    key = lambda job: hashlib.sha256(json.dumps([stamp, job[1:]], sort_keys=True).encode()).hexdigest()
    jobs = [j for p in pages.values() for j in p.jobs if j]
    todo = [j for j in jobs if key(j) not in cache]
    with ThreadPoolExecutor(max(2, (os.cpu_count() or 4) // 2)) as pool:
        for job, r in zip(todo, pool.map(run_example, todo)):
            if r[2]:
                problems.append(r[2])
            else:
                cache[key(job)] = r
    json.dump({key(j): cache[key(j)] for j in jobs if key(j) in cache}, open(CACHE, "w", encoding="utf-8"))

    if os.path.exists(OUT):
        shutil.rmtree(OUT)
    os.makedirs(OUT)
    bodies, search = {}, []
    for n, p in pages.items():
        bodies[n] = p.render([cache.get(key(j), ["", "", None]) if j else None for j in p.jobs])
        search += p.search
    check_links(pages, bodies)

    def write(name, text):
        with open(os.path.join(OUT, name), "w", encoding="utf-8", newline="\n") as fh:
            fh.write(text)

    for n, p in pages.items():
        write(n + ".html", layout(p, bodies[n], pages))
    lost = Page.__new__(Page)
    lost.name, lost.title, lost.summary, lost.heads = "404", "Page not found", "There's no page at this address. The search above and the list of pages will get you there.", []
    write("404.html", layout(lost, "", pages).replace('<meta charset="utf-8">', '<meta charset="utf-8">\n<base href="/jabr/">'))
    write("search.json", json.dumps([[p, i, t, x, pages[p].title] for p, i, t, x in search], ensure_ascii=False))
    write(".nojekyll", "")
    plain = lambda p: re.sub(r"^<[\s\S]*?\n\n", "", p.src, flags=re.M)
    write("llms-full.txt", "\n\n".join(plain(p) for p in pages.values()))
    write("llms.txt", "# Jabr\n\n> A compact, statically typed language with contracts and effects in every function signature, made to be written by AI and read by people.\n\n"
          "Everything in one file: llms-full.txt\n\n" + "\n".join(f"- [{p.title}]({n}.html): {re.sub(r'[`*]', '', p.summary)}" for n, p in pages.items()) + "\n")
    for f in ("style.css", "site.js", "icon.svg"):
        shutil.copyfile(os.path.join(HERE, f), os.path.join(OUT, f))
    os.makedirs(os.path.join(OUT, "playground"))
    for f in ("index.html", "worker.mjs", "host.mjs", "jabr.mjs", "jabr_web.wasm"):
        shutil.copyfile(os.path.join(ROOT, "playground", f), os.path.join(OUT, "playground", f))
    for p in problems:
        print("PROBLEM", p)
    print(f"{len(pages)} pages, {len(jobs)} examples ({len(todo)} run now), {len(problems)} problems")
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
