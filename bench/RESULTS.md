# Benchmark results (2026-12-20)

Machine: Windows 11, 16 logical cores. Median of 3 runs, in milliseconds. Lower is better.

| Language | fib(32) recursive | sieve(10,000,000) | vs Java (fib) |
|---|---|---|---|
| Java 17 (HotSpot JIT) | 11 | 38 | 1× |
| **Jabr, native (Cranelift JIT)** | **38** | — | ~3.5× |
| JavaScript (Node 24, V8 JIT) | 41 | 48 | ~4× |
| Python 3.12 + NumPy | — | 40 | — |
| Python 3.12 (pure) | 589 | 2039 | ~54× |

- fib(32) tests function-call overhead. sieve tests loops and array access.
- Jabr native (2026-12-21): `jabrc\target\release\jabr.exe run bench\fib.jabr`. It keeps every safety check:
  64-bit overflow checks on each `+`, and a call-depth counter for stack-overflow errors.
  The Jabr interpreter (Python) takes 3237 ms for fib(25), which native code runs in 2 ms.
  Sieve isn't measured because lists aren't native yet.
- JIT languages were warmed up before timing; Python has no JIT.
- C, C++, Rust and Go were not measured: no compiler for them is installed on this machine.

Run again: `python bench.py`, `python bench_numpy.py`, `node bench.js`, `javac Bench.java && java Bench`.
