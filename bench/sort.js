// The same test as sort.jabr, with JavaScript's built-in sorts.
const n = 5000000;
const xs = new Array(n);
let x = 42;
for (let i = 0; i < n; i++) xs[i] = x = (x * 48271) % 2147483647;
const check = (a) => a.reduce((h, v) => (h * 31 + v) % 1000000007, 0);
for (let r = 0; r < 5; r++) {
  let a = xs.slice();
  let t = performance.now();
  a.sort((p, q) => p - q);
  const array = performance.now() - t;
  const b = Float64Array.from(xs);
  t = performance.now();
  b.sort();
  const typed = performance.now() - t;
  console.log(`array ${Math.round(array)} ${check(a)}  Float64Array ${Math.round(typed)} ${check(b)}`);
}
