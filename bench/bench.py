import time, sys
def fib(n): return n if n < 2 else fib(n-1) + fib(n-2)
def sieve(n):
    s = bytearray([1])*(n+1); s[0]=s[1]=0
    i = 2
    while i*i <= n:
        if s[i]:
            j = i*i
            while j <= n: s[j] = 0; j += i
        i += 1
    return sum(s)
t=time.perf_counter(); r=fib(32); print(f"fib {r} {(time.perf_counter()-t)*1000:.0f}")
t=time.perf_counter(); r=sieve(10_000_000); print(f"sieve {r} {(time.perf_counter()-t)*1000:.0f}")
