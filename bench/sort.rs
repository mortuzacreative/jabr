// The same test as sort.jabr, with Rust's built-in sorts, and the same radix sort (with shifts).
use std::time::Instant;

fn check(a: &[i64]) -> i64 {
    a.iter().fold(0, |h, v| (h * 31 + v) % 1000000007)
}

fn radix(xs: &[i64]) -> Vec<i64> {
    let (low, high) = (*xs.iter().min().unwrap(), *xs.iter().max().unwrap());
    let mut a: Vec<i64> = xs.iter().map(|v| v - low).collect();
    let mut b = vec![0; a.len()];
    let mut shift = 0;
    while shift < 63 && (high - low) >> shift > 0 {
        let mut next = [0usize; 2048];
        for v in &a {
            next[(v >> shift) as usize & 2047] += 1;
        }
        let mut at = 0;
        for n in &mut next {
            at += std::mem::replace(n, at);
        }
        for v in &a {
            let d = (v >> shift) as usize & 2047;
            b[next[d]] = *v;
            next[d] += 1;
        }
        std::mem::swap(&mut a, &mut b);
        shift += 11;
    }
    a.iter_mut().for_each(|v| *v += low);
    a
}

fn main() {
    let mut x: i64 = 42;
    let xs: Vec<i64> = (0..5000000).map(|_| { x = x * 48271 % 2147483647; x }).collect();
    for _ in 0..5 {
        let t = Instant::now();
        let mut a = xs.clone();
        a.sort();
        let stable = t.elapsed().as_millis();
        let t = Instant::now();
        let mut b = xs.clone();
        b.sort_unstable();
        let unstable = t.elapsed().as_millis();
        let t = Instant::now();
        let c = radix(&xs);
        let r = t.elapsed().as_millis();
        println!("sort {stable} {}  sort_unstable {unstable} {}  radix {r} {}", check(&a), check(&b), check(&c));
    }
}
