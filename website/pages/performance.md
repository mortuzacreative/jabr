# Performance

How fast programs run, how that was measured, and what to know when speed matters.

## Measurements

Milliseconds, lower is better. Median of three runs on one Windows 11 computer, December 2026.

| Language | `fib(32)`, recursive | Primes up to 10,000,000 |
|---|---|---|
| Java 17 | 11 | 38 |
| **Jabr, native** | **32** | **86** |
| JavaScript (Node 24) | 41 | 48 |
| Python 3.12 | 589 | 2039 |

The first is all function calls, and the second is loops and list access. These are two small tests, not a verdict on whole programs. The other languages were warmed up first. The code and notes are in [bench](https://github.com/mortuzacreative/jabr/tree/main/bench).

Jabr's times include all its safety checks: overflow, list positions and call depth.

The interpreter is far slower. It takes about 3.2 seconds for `fib(25)`, which native code does in 2 ms. Use it to learn or to check, not for heavy work.

WebAssembly in Node.js is close to native speed on both tests. In a browser, a single very long loop can run a few times slower.

## Starting up

A built `.exe` starts and finishes a small program in about 17 ms. `jabr run` compiles first, which takes a few milliseconds more for a small program.

## Writing fast programs

Most programs need no care. If one spot is slow:

- **Use pipelines freely.** They compile to plain loops.
- **Lists of `bool` are compact,** with one byte for each item.
- **Changing one item of a list in a `var` is cheap,** unless another name still holds the same list. Then the first change copies it.
- **Build text with `join`.** Adding to a string in a long loop copies it each time: collect the parts in a list, then `parts | join`.
- **Use a map for lookups.** `x in map` takes the same time however large the map is; `x in list` looks at each item.
