# Benchmark results (2026-12-20)

Machine: Windows 11, 16 logical cores. Median of 3 runs, in milliseconds. Lower is better.

| Language | fib(32) recursive | sieve(10,000,000) | vs Java (fib) |
|---|---|---|---|
| Java 17 (HotSpot JIT) | 11 | 38 | 1× |
| **Jabr, native (Cranelift JIT)** | **32** | **86** | ~2.9× |
| JavaScript (Node 24, V8 JIT) | 41 | 48 | ~4× |
| Python 3.12 + NumPy | — | 40 | — |
| Python 3.12 (pure) | 589 | 2039 | ~54× |

- fib(32) tests function-call overhead. sieve tests loops and array access.
- Jabr native (2026-12-21): `jabrc\target\release\jabr.exe run bench\fib.jabr`. It keeps every safety check:
  64-bit overflow checks on each `+`, and a call-depth counter for stack-overflow errors.
  The Jabr interpreter (Python) takes 3237 ms for fib(25), which native code runs in 2 ms.
- Jabr native sieve (2026-12-21): `bench\sieve.jabr`, with a bounds check on every `flags[j] = false`.
  It was 225 ms before three changes: lists of bools now take 1 byte per item, as in Java (10 MB here,
  was 80 MB); `range(n + 1) | map ...` no longer builds the range list; and a loop that only indexes a
  list and creates no objects checks copy-on-write and reads the length once, before the loop
  (108 → 83 ms in back-to-back runs). Total memory went from 152 MB to 9.5 MB. The interpreter takes 38,171 ms for a
  sieve of 100,000, which native code runs in 4 ms.
- Memory (2026-12-21): `bench\churn.jabr` allocates 411 MB of short-lived strings and lists in total.
  Native peak memory: 1,109 MB with the garbage collector off (`JABR_GC_OFF=1`), 222 MB with it on.
  Timings on this machine varied by up to 50% between identical runs during this session.
- Built executables (2026-12-21): `jabr build bench\fib.jabr` compiles ahead of time to a 1 MB `.exe` with the same
  speed as `jabr run` (fib 31 ms, sieve 82 ms). Functions are aligned to 64 bytes; without that, the built sieve
  took 100 ms against 82 ms under the JIT, because of where a hot loop happened to sit in memory.
  `examples\shapes.jabr` built takes 17 ms from process start to exit (31 ms with `--embed`, which compiles at start).
- Call traces (2026-12-21): native code now records each running function's name, so errors can list the
  calls that led to them. That costs one store per call: fib(32), which is nothing but calls, went from
  about 31 to about 34 ms. The sieve is unchanged.
- JIT languages were warmed up before timing; Python has no JIT.
- C, C++, Rust and Go were not measured: no compiler for them is installed on this machine.

Run again: `python bench.py`, `python bench_numpy.py`, `node bench.js`, `javac Bench.java && java Bench`.
