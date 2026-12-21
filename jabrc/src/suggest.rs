//! "Did you mean ...?" suggestions. Ports Python's difflib.get_close_matches so both
//! implementations suggest exactly the same names.

use std::collections::HashMap;

pub fn hint(name: &str) -> Option<&'static str> {
    Some(match name {
        "filter" => "Jabr calls this `where`: xs | where (x -> x > 0)",
        "null" | "nil" | "None" => "use `none`",
        "True" => "use `true`",
        "False" => "use `false`",
        "elif" => "write `else if`",
        "def" | "function" => "functions start with `fn`",
        "lambda" => "write a lambda as `x -> x * 2`",
        "self" => "Jabr has no methods or `self`; write a fn that takes the record as its first parameter",
        "this" => "Jabr has no methods or `this`; write a fn that takes the record as its first parameter",
        "push" | "append" => "lists are values: write `xs = xs + [x]` (xs must be a `var`)",
        "length" | "size" => "use `len(x)` or `x.len`",
        "toString" | "to_string" => "use `str(x)` or interpolation \"{x}\"",
        "println" => "use `print(...)`",
        "printf" => "use `print(...)` with interpolation",
        "console" => "use `print(...)`",
        "Some" => "optionals need no wrapper: return the value itself, or `none`",
        "throw" | "raise" => "Jabr has no exceptions: return an error value from a fn whose return type is `T ! E`",
        "try" => "use `?` after a call to pass its error up",
        "foreach" => "use `for x in xs` or `xs | map f`",
        "result" => "`result` only exists inside `ensures`",
        _ => return None,
    })
}

pub fn suggest(name: &str, options: &[String]) -> Option<String> {
    if let Some(h) = hint(name) {
        return Some(h.to_string());
    }
    let opts: Vec<&String> = options.iter().filter(|o| !o.starts_with("__")).collect();
    close_match(name, &opts).map(|m| format!("did you mean '{}'?", m))
}

/// difflib.get_close_matches(word, possibilities, n=1, cutoff=0.7)
fn close_match(word: &str, possibilities: &[&String]) -> Option<String> {
    let b: Vec<char> = word.chars().collect();
    let mut b2j: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, c) in b.iter().enumerate() {
        b2j.entry(*c).or_default().push(j);
    }
    let mut best: Option<(f64, String)> = None;
    for x in possibilities {
        let a: Vec<char> = x.chars().collect();
        let total = a.len() + b.len();
        let r = if total == 0 { 1.0 } else { 2.0 * matching_chars(&a, &b, &b2j) as f64 / total as f64 };
        if r >= 0.7 {
            let better = match &best {
                None => true,
                Some((s, n)) => r > *s || (r == *s && x.as_str() > n.as_str()),
            };
            if better {
                best = Some((r, x.to_string()));
            }
        }
    }
    best.map(|(_, n)| n)
}

fn matching_chars(a: &[char], b: &[char], b2j: &HashMap<char, Vec<usize>>) -> usize {
    let mut total = 0;
    let mut queue = vec![(0, a.len(), 0, b.len())];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (i, j, k) = longest_match(a, b2j, alo, ahi, blo, bhi);
        if k > 0 {
            total += k;
            if alo < i && blo < j {
                queue.push((alo, i, blo, j));
            }
            if i + k < ahi && j + k < bhi {
                queue.push((i + k, ahi, j + k, bhi));
            }
        }
    }
    let _ = b;
    total
}

fn longest_match(
    a: &[char],
    b2j: &HashMap<char, Vec<usize>>,
    alo: usize,
    ahi: usize,
    blo: usize,
    bhi: usize,
) -> (usize, usize, usize) {
    let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for i in alo..ahi {
        let mut new: HashMap<usize, usize> = HashMap::new();
        if let Some(js) = b2j.get(&a[i]) {
            for &j in js {
                if j < blo {
                    continue;
                }
                if j >= bhi {
                    break;
                }
                let k = if j > 0 { j2len.get(&(j - 1)).copied().unwrap_or(0) } else { 0 } + 1;
                new.insert(j, k);
                if k > bestsize {
                    besti = i + 1 - k;
                    bestj = j + 1 - k;
                    bestsize = k;
                }
            }
        }
        j2len = new;
    }
    (besti, bestj, bestsize)
}
