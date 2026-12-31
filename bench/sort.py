"""The same test as sort.jabr, with Python's and NumPy's built-in sorts."""
import time

import numpy as np

xs, x = [], 42
for _ in range(5000000):
    x = x * 48271 % 2147483647
    xs.append(x)
arr = np.array(xs, dtype=np.int64)


def check(a):
    h = 0
    for v in a:
        h = (h * 31 + v) % 1000000007
    return h


for r in range(5):
    t = time.perf_counter()
    a = sorted(xs)
    python = time.perf_counter() - t
    t = time.perf_counter()
    b = np.sort(arr)
    numpy = time.perf_counter() - t
    print(f"sorted {python * 1000:.0f}  numpy {numpy * 1000:.0f}" + (f"  {check(a)} {check(b.tolist())}" if r == 0 else ""))
