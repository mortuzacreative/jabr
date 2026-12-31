{
  const $ = (id) => document.getElementById(id);
  const esc = (s) => s.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);

  $("menu").onclick = () => {
    const open = document.body.classList.toggle("open");
    $("menu").setAttribute("aria-expanded", open);
  };

  for (const ex of document.querySelectorAll(".ex")) {
    const code = ex.querySelector("code").textContent;
    const go = ex.querySelector("[data-try]");
    if (go) go.href += "#code=" + encodeURIComponent(code);
    let copy = ex.querySelector(".copy");
    if (!copy) {
      copy = Object.assign(document.createElement("button"), { type: "button", className: "copy", textContent: "Copy" });
      const acts = Object.assign(document.createElement("div"), { className: "acts" });
      acts.append(copy);
      ex.append(acts);
    }
    copy.onclick = async () => {
      try { await navigator.clipboard.writeText(code); copy.textContent = "Copied"; } catch { copy.textContent = "Press Ctrl+C"; }
      setTimeout(() => (copy.textContent = "Copy"), 1500);
    };
  }

  // search: every section, best matches first
  let index = null, at = -1;
  const q = $("q"), hits = $("hits");
  const load = async () => (index ??= await (await fetch("search.json")).json());
  const show = async () => {
    const words = q.value.toLowerCase().split(/\s+/).filter(Boolean);
    if (!words.length) return (hits.hidden = true);
    const found = [];
    for (const s of await load()) {
      const [title, body, page] = [s[2].toLowerCase(), s[3].toLowerCase(), s[4].toLowerCase()];
      let score = 0;
      for (const w of words) {
        const n = title === w ? 60 : title.split(/[^a-z0-9_]+/).includes(w) ? 30 : title.includes(w) ? 15 : page.includes(w) ? 6 : body.includes(w) ? 3 : 0;
        if (!n) { score = 0; break; }
        score += n;
      }
      if (score) found.push([score, s, body.indexOf(words[0])]);
    }
    found.sort((a, b) => b[0] - a[0]);
    at = -1;
    hits.innerHTML = found.slice(0, 9).map(([, s, i]) => {
      const from = Math.max(0, i - 30);
      return `<a href="${s[0]}.html${s[1] ? "#" + s[1] : ""}"><b>${esc(s[2])}</b> <span>${esc(s[4])}</span><small>${esc((from ? "…" : "") + s[3].slice(from, from + 90))}</small></a>`;
    }).join("") || `<p>Nothing found for “${esc(q.value)}”.</p>`;
    hits.hidden = false;
  };
  q.oninput = show;
  q.onfocus = () => q.value && show();
  q.onkeydown = (e) => {
    const all = [...hits.querySelectorAll("a")];
    if (e.key === "Escape") { hits.hidden = true; q.blur(); }
    else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      at = Math.max(0, Math.min(all.length - 1, at + (e.key === "ArrowDown" ? 1 : -1)));
      all.forEach((a, i) => a.classList.toggle("on", i === at));
    } else if (e.key === "Enter" && all.length) location.href = all[Math.max(0, at)].href;
  };
  addEventListener("click", (e) => { if (!e.target.closest(".find")) hits.hidden = true; });
  hits.addEventListener("click", () => (hits.hidden = true));
  addEventListener("keydown", (e) => {
    if (e.key === "/" && !/INPUT|TEXTAREA|SELECT/.test(e.target.tagName)) { e.preventDefault(); q.focus(); }
  });

  // mark the section being read
  const links = new Map([...document.querySelectorAll(".toc a")].map((a) => [a.hash.slice(1), a]));
  if (links.size) {
    const heads = [...links.keys()].map((id) => $(id));
    const mark = () => {
      let now = heads[0];
      for (const h of heads) if (h.getBoundingClientRect().top < 120) now = h;
      for (const [id, a] of links) a.classList.toggle("on", id === now.id);
    };
    addEventListener("scroll", mark, { passive: true });
    mark();
  }
}
