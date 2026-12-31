// The same test as sort.jabr, with Java's built-in sorts, and the same radix sort (with shifts).
import java.util.Arrays;

public class Sort {
    static long check(long[] a) {
        long h = 0;
        for (long v : a) h = (h * 31 + v) % 1000000007L;
        return h;
    }

    static long[] radix(long[] xs) {
        long low = Long.MAX_VALUE, high = Long.MIN_VALUE;
        for (long v : xs) { low = Math.min(low, v); high = Math.max(high, v); }
        long[] a = new long[xs.length], b = new long[xs.length];
        for (int i = 0; i < xs.length; i++) a[i] = xs[i] - low;
        for (int shift = 0; shift < 63 && (high - low) >> shift > 0; shift += 11) {
            int[] next = new int[2048];
            for (long v : a) next[(int) (v >> shift) & 2047]++;
            int at = 0;
            for (int d = 0; d < 2048; d++) { int n = next[d]; next[d] = at; at += n; }
            for (long v : a) b[next[(int) (v >> shift) & 2047]++] = v;
            long[] t = a; a = b; b = t;
        }
        for (int i = 0; i < a.length; i++) a[i] += low;
        return a;
    }

    public static void main(String[] args) {
        long[] xs = new long[5000000];
        long x = 42;
        for (int i = 0; i < xs.length; i++) xs[i] = x = x * 48271 % 2147483647L;
        for (int r = 0; r < 8; r++) {
            long t = System.nanoTime();
            long[] a = xs.clone();
            Arrays.sort(a);
            long one = System.nanoTime() - t;
            t = System.nanoTime();
            long[] b = xs.clone();
            Arrays.parallelSort(b);
            long all = System.nanoTime() - t;
            t = System.nanoTime();
            long[] c = radix(xs);
            long radix = System.nanoTime() - t;
            System.out.printf("Arrays.sort %d %d  parallelSort %d %d  radix %d %d%n", one / 1000000, check(a), all / 1000000, check(b), radix / 1000000, check(c));
        }
    }
}
