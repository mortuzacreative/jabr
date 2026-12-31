// As much of a web page as the forms of `jabr build --form` use, for tests/test_form.mjs.
class Text {
  constructor(text) { this.textContent = text; }
}
export class Element {
  constructor(tag) { Object.assign(this, { tag, kids: [], attrs: {}, on: {}, value: tag === "select" ? "" : undefined, hidden: false }); }
  append(...xs) {
    for (const x of xs) {
      const kid = x instanceof Element ? x : new Text(String(x));
      kid.parent = this;
      this.kids.push(kid);
    }
  }
  replaceChildren(...xs) { this.kids = []; this.append(...xs); }
  setAttribute(k, v) { this.attrs[k] = v; }
  removeAttribute(k) { delete this.attrs[k]; }
  addEventListener(type, f) { (this.on[type] ??= []).push(f); }
  focus() {}
  get textContent() { return this.kids.map((k) => k.textContent).join(""); }
  set textContent(t) { this.kids = [new Text(t)]; }
  /** What a person sees, one line for each piece of text. */
  get seen() { return this.hidden ? [] : this.kids.flatMap((k) => (k instanceof Text ? (k.textContent ? [k.textContent] : []) : k.seen)); }
  all(...tags) { return this.kids.flatMap((k) => (k instanceof Element ? [...(tags.includes(k.tag) ? [k] : []), ...k.all(...tags)] : [])); }
  querySelector(tags) { return this.all(...tags.split(", "))[0] ?? null; }
  /** Send an event here, and up through what this is in. */
  fire(type) { for (let e = this; e; e = e.parent) for (const f of e.on[type] ?? []) f({ preventDefault() {} }); }
}
