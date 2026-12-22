// The Jabr front end in the browser (or Node): check, format and compile to WebAssembly.
//   const jabr = await loadJabr(bytesOf("jabr_web.wasm"));
//   jabr.check(src)    -> [errors]                  (each has code, line, col, msg, fix, text)
//   jabr.format(src)   -> {ok, text} or {ok: false, errors}
//   jabr.compile(src)  -> {ok, bytes} or {ok: false, errors}
const enc = new TextEncoder();
const dec = new TextDecoder();

export async function loadJabr(bytes) {
  const { instance } = await WebAssembly.instantiate(bytes, {});
  const x = instance.exports;
  const call = (fn, src) => {
    const b = enc.encode(src);
    const p = x.alloc(b.length);
    new Uint8Array(x.memory.buffer, p, b.length).set(b);
    const r = x[fn](p, b.length);
    x.dealloc(p, b.length);
    const out = new Uint8Array(x.memory.buffer, x.out_ptr(), x.out_len()).slice();
    return { r, out };
  };
  return {
    check(src) {
      return JSON.parse(dec.decode(call("check", src).out));
    },
    format(src) {
      const { r, out } = call("format", src);
      return r ? { ok: true, text: dec.decode(out) } : { ok: false, errors: JSON.parse(dec.decode(out)) };
    },
    compile(src) {
      const { r, out } = call("compile", src);
      return r ? { ok: true, bytes: out } : { ok: false, errors: JSON.parse(dec.decode(out)) };
    },
  };
}
