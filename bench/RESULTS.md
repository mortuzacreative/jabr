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
- C, C++ and Go were not measured: no compiler for them is installed on this machine.

## Sorting 5,000,000 whole numbers (2026-12-31)

Random 31-bit numbers, the same in every language, in milliseconds. AMD Ryzen 7 5800H. A typical run of
several, after warming up; expect about 10% either way. Every result had the same checksum.

| Sort | Time |
|---|---|
| Java 17, `Arrays.parallelSort` (all cores) | 54 |
| Java 17, radix sort written in Java | 72 |
| Rust 1.100.1, radix sort written in Rust | 84 |
| Rust, `sort_unstable` | 95 |
| **Jabr, `sort`** | **97** |
| Rust, `sort` | 150 |
| **Jabr, radix sort written in Jabr** | **205** |
| NumPy 1.26, `np.sort` | 290 |
| Java 17, `Arrays.sort` | 332 |
| JavaScript (Node 24), `Float64Array.sort` | 700 |
| Python 3.12, `sorted` | 2200 |
| JavaScript, `Array.sort` with a comparison | 3100 |

- Jabr's `sort` took 390 ms before: it looked up the type of the items for every comparison. For numbers it now
  calls Rust's `sort_unstable`, so it can't be faster than Rust.
- `sort.jabr` has the radix sort. Its first version took 360 ms, with two hardware divisions for each digit. Moving
  the digits around, so that it only divides by 2048, made that 230 ms; compiling that to a shift, about 200 ms.
  What's left against Rust's 84 ms is probably the checks on each list access and sum, and the lists it creates.

Run again: `jabr run sort.jabr`, `node sort.js`, `python sort.py`, `javac Sort.java && java Sort`,
`rustc -O sort.rs && sort`.

The first table again: `python bench.py`, `python bench_numpy.py`, `node bench.js`, `javac Bench.java && java Bench`.
