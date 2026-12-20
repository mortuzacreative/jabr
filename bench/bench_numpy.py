import time, numpy as np
def sieve(n):
    s = np.ones(n+1, dtype=bool); s[:2] = False
    for i in range(2, int(n**0.5)+1):
        if s[i]: s[i*i::i] = False
    return int(s.sum())
t=time.perf_counter(); r=sieve(10_000_000); print(f"sieve {r} {(time.perf_counter()-t)*1000:.0f}")
