//! Runtime support that native Jabr code calls: printing, runtime errors and a few math helpers.
//! Output matches the interpreter exactly (same float formatting as Python's repr).

use std::io::Write;
use std::sync::OnceLock;

/// Pre-formatted runtime error messages, indexed by the id compiled into the code.
/// "\u{1}" in a message is replaced by the offending value.
pub static MESSAGES: OnceLock<Vec<String>> = OnceLock::new();

/// Python's repr() for floats: shortest round-trip digits, exponent form outside 1e-4..1e16.
pub fn py_repr(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0".into() } else { "0.0".into() };
    }
    let s = format!("{:e}", f);
    let (mant, exp) = s.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let body = if (-4..16).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            if digits.len() <= int_len {
                format!("{}{}.0", digits, "0".repeat(int_len - digits.len()))
            } else {
                format!("{}.{}", &digits[..int_len], &digits[int_len..])
            }
        } else {
            format!("0.{}{}", "0".repeat((-exp - 1) as usize), digits)
        }
    } else {
        let m = if digits.len() > 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits.clone() };
        format!("{}e{}{:02}", m, if exp < 0 { '-' } else { '+' }, exp.abs())
    };
    if neg {
        format!("-{}", body)
    } else {
        body
    }
}

fn out(s: &str) {
    let _ = std::io::stdout().lock().write_all(s.as_bytes());
}

pub extern "C" fn jabr_print_int(v: i64) {
    out(&v.to_string());
}
pub extern "C" fn jabr_print_float(v: f64) {
    out(&py_repr(v));
}
pub extern "C" fn jabr_print_bool(v: i8) {
    out(if v != 0 { "true" } else { "false" });
}
pub extern "C" fn jabr_print_none() {
    out("none");
}
pub extern "C" fn jabr_print_str(p: *const u8, n: i64) {
    let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
    let _ = std::io::stdout().lock().write_all(bytes);
}
pub extern "C" fn jabr_print_sep() {
    out(" ");
}
pub extern "C" fn jabr_print_end() {
    out("\n");
}

fn fail_with(i: i64, value: Option<String>) -> ! {
    let _ = std::io::stdout().flush();
    let msg = &MESSAGES.get().expect("messages are set before running")[i as usize];
    let text = match value {
        Some(v) => msg.replacen('\u{1}', &v, 1),
        None => msg.clone(),
    };
    eprintln!("{}\n", text);
    std::process::exit(1)
}

pub extern "C" fn jabr_fail(i: i64) {
    fail_with(i, None)
}
pub extern "C" fn jabr_fail_int(i: i64, v: i64) {
    fail_with(i, Some(v.to_string()))
}
pub extern "C" fn jabr_fail_float(i: i64, v: f64) {
    fail_with(i, Some(py_repr(v)))
}
pub extern "C" fn jabr_fail_bool(i: i64, v: i8) {
    fail_with(i, Some(if v != 0 { "true".into() } else { "false".into() }))
}

pub extern "C" fn jabr_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Python's float modulo: the result has the sign of the divisor.
pub extern "C" fn jabr_fmod(a: f64, b: f64) -> f64 {
    let r = a % b;
    if r != 0.0 && ((r < 0.0) != (b < 0.0)) {
        r + b
    } else {
        r
    }
}

pub extern "C" fn jabr_pow_float(a: f64, b: f64) -> f64 {
    a.powf(b)
}

/// int ** int with e >= 0; overflow is a runtime error (message id `msg`).
pub extern "C" fn jabr_pow_int(b: i64, e: i64, msg: i64) -> i64 {
    let r = u32::try_from(e).ok().and_then(|e| b.checked_pow(e)).or(match b {
        0 | 1 => Some(b),
        -1 => Some(if e % 2 == 0 { 1 } else { -1 }),
        _ => None,
    });
    match r {
        Some(v) => v,
        None => fail_with(msg, None),
    }
}

/// (name, pointer) for every runtime function, registered with the JIT.
pub fn symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        ("jabr_print_int", jabr_print_int as *const u8),
        ("jabr_print_float", jabr_print_float as *const u8),
        ("jabr_print_bool", jabr_print_bool as *const u8),
        ("jabr_print_none", jabr_print_none as *const u8),
        ("jabr_print_str", jabr_print_str as *const u8),
        ("jabr_print_sep", jabr_print_sep as *const u8),
        ("jabr_print_end", jabr_print_end as *const u8),
        ("jabr_fail", jabr_fail as *const u8),
        ("jabr_fail_int", jabr_fail_int as *const u8),
        ("jabr_fail_float", jabr_fail_float as *const u8),
        ("jabr_fail_bool", jabr_fail_bool as *const u8),
        ("jabr_now", jabr_now as *const u8),
        ("jabr_fmod", jabr_fmod as *const u8),
        ("jabr_pow_float", jabr_pow_float as *const u8),
        ("jabr_pow_int", jabr_pow_int as *const u8),
    ]
}

#[cfg(test)]
mod tests {
    use super::py_repr;

    #[test]
    fn floats_print_like_python() {
        for (f, s) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (3.14159, "3.14159"),
            (25.14159, "25.14159"),
            (1e16, "1e+16"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (123456789.0, "123456789.0"),
            (-2.5, "-2.5"),
            (1.5e300, "1.5e+300"),
            (2880067194370816120.0, "2.880067194370816e+18"),
        ] {
            assert_eq!(py_repr(f), s);
        }
    }
}
