//! Runtime support that native Jabr code calls: printing, runtime errors, strings, lists and
//! math helpers. Output matches the interpreter exactly (floats print like Python's repr).
//!
//! Values cross into native code as 64-bit words:
//!   int: the integer itself     float: its bits     bool: 0 or 1
//!   str: pointer to a boxed Rust String (immutable)
//!   list: pointer to a `JList` whose items are 64-bit words in the same encoding
//! A value's type is described by a small integer (see `desc` in codegen.rs): the low
//! 3 bits give the kind (1 int, 2 float, 3 bool, 4 str, 5 list) and a list's item type
//! follows in the higher bits. Kind 6 is a record, sum type, tuple or result: the higher bits index `DESCS`. Kind 7 is an optional
//! (0 for none, otherwise a box holding the value), with the value's type above.
//! Memory is reclaimed by the conservative collector in gc.rs.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Write;
use std::borrow::Cow;
use std::mem::ManuallyDrop;
use std::ptr::NonNull;
use std::sync::OnceLock;

/// How to show and compare records, sum types and tuples: one entry per type, indexed by the
/// number in a type descriptor of kind 6.
pub struct ObjDesc {
    pub name: String,
    /// 0 a record or sum type, 1 a tuple, 2 a result (shown as Ok(x) / Err(e)),
    /// 3 a map (variants[0].2 holds the key and value descriptors), 4 a function value.
    pub style: u8,
    /// (constructor name, field names, field type descriptors), indexed by an object's tag.
    pub variants: Vec<(String, Vec<String>, Vec<i64>)>,
}

pub static DESCS: OnceLock<Vec<ObjDesc>> = OnceLock::new();

/// Pre-formatted runtime error messages, indexed by the id compiled into the code.
/// Each "\u{1}" in a message is replaced by a value at the time of the error.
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
    let mut s = format!("{:e}", f);
    // Halfway between two shortest forms (1418980313362273.25), Python takes the even one.
    let digits = s.bytes().take_while(|c| *c != b'e').filter(|c| c.is_ascii_digit()).count();
    let nearest = format!("{:.*e}", digits - 1, f);
    if nearest != s && nearest.parse() == Ok(f) {
        s = nearest;
    }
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

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\t', "\\t"))
}

// ---------- strings ----------

fn str_ref(p: i64) -> &'static String {
    unsafe { &*(p as *const String) }
}

fn make_str(s: String) -> i64 {
    let bytes = 24 + s.capacity();
    let p = Box::into_raw(Box::new(s)) as i64;
    crate::gc::register(p, crate::gc::Kind::Str, bytes);
    p
}

thread_local! {
    static INTERN: RefCell<HashMap<usize, i64>> = RefCell::new(HashMap::new());
}

/// A string literal: the same literal always gives the same string object.
#[no_mangle]
pub extern "C" fn jabr_str_lit(p: *const u8, n: i64) -> i64 {
    INTERN.with(|m| {
        *m.borrow_mut().entry(p as usize).or_insert_with(|| {
            let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
            make_str(String::from_utf8_lossy(bytes).into_owned())
        })
    })
}

#[no_mangle]
pub extern "C" fn jabr_str_concat(a: i64, b: i64) -> i64 {
    let mut s = String::with_capacity(str_ref(a).len() + str_ref(b).len());
    s.push_str(str_ref(a));
    s.push_str(str_ref(b));
    make_str(s)
}

#[no_mangle]
pub extern "C" fn jabr_str_len(s: i64) -> i64 {
    str_ref(s).chars().count() as i64
}

#[no_mangle]
pub extern "C" fn jabr_str_index(s: i64, i: i64, msg: i64) -> i64 {
    let st = str_ref(s);
    let n = st.chars().count() as i64;
    let j = if i < 0 { i + n } else { i }; // -1 is the last character
    if j < 0 || j >= n {
        fail_index(msg, i, n);
    }
    make_str(st.chars().nth(j as usize).unwrap().to_string())
}

#[no_mangle]
pub extern "C" fn jabr_str_eq(a: i64, b: i64) -> i8 {
    (str_ref(a) == str_ref(b)) as i8
}

#[no_mangle]
pub extern "C" fn jabr_str_cmp(a: i64, b: i64) -> i64 {
    match str_ref(a).cmp(str_ref(b)) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// String builder for interpolation: "{a} and {b}".
#[no_mangle]
pub extern "C" fn jabr_sb_new() -> i64 {
    make_str(String::new())
}
#[no_mangle]
pub extern "C" fn jabr_sb_text(sb: i64, p: *const u8, n: i64) {
    let s = unsafe { &mut *(sb as *mut String) };
    s.push_str(&String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(p, n as usize) }));
}
#[no_mangle]
pub extern "C" fn jabr_sb_val(sb: i64, bits: u64, d: i64) {
    let s = unsafe { &mut *(sb as *mut String) };
    show_bits(bits, d, false, s);
}

/// str(x)
#[no_mangle]
pub extern "C" fn jabr_show(bits: u64, d: i64) -> i64 {
    let mut s = String::new();
    show_bits(bits, d, false, &mut s);
    make_str(s)
}

/// 0 lower, 1 upper, 2 trim, 3 reverse
#[no_mangle]
pub extern "C" fn jabr_str_op(s: i64, which: i64) -> i64 {
    let st = str_ref(s);
    make_str(match which {
        0 => st.to_lowercase(),
        1 => st.to_uppercase(),
        2 => st.trim().to_string(),
        _ => st.chars().rev().collect(),
    })
}

/// 0 contains, 1 starts_with, 2 ends_with
#[no_mangle]
pub extern "C" fn jabr_str_test(a: i64, b: i64, which: i64) -> i8 {
    let (a, b) = (str_ref(a), str_ref(b));
    (match which {
        0 => a.contains(b.as_str()),
        1 => a.starts_with(b.as_str()),
        _ => a.ends_with(b.as_str()),
    }) as i8
}

/// 0 is_digits, 1 is_letters
#[no_mangle]
pub extern "C" fn jabr_str_is(s: i64, which: i64) -> i8 {
    let st = str_ref(s);
    (!st.is_empty()
        && match which {
            0 => st.chars().all(|c| c.is_ascii_digit()),
            _ => st.chars().all(|c| c.is_alphabetic()),
        }) as i8
}

#[no_mangle]
pub extern "C" fn jabr_str_replace(s: i64, a: i64, b: i64) -> i64 {
    make_str(str_ref(s).replace(str_ref(a).as_str(), str_ref(b)))
}

fn str_list(items: Vec<String>) -> i64 {
    make_list(items.into_iter().map(|s| make_str(s) as u64).collect())
}

/// split(s) splits on whitespace (sep = 0); split(s, sep) on a separator.
#[no_mangle]
pub extern "C" fn jabr_str_split(s: i64, sep: i64, msg: i64) -> i64 {
    let st = str_ref(s);
    if sep == 0 {
        return str_list(st.split_whitespace().map(String::from).collect());
    }
    let sep = str_ref(sep);
    if sep.is_empty() {
        fail_with(msg, vec![]);
    }
    str_list(st.split(sep.as_str()).map(String::from).collect())
}

#[no_mangle]
pub extern "C" fn jabr_str_chars(s: i64) -> i64 {
    str_list(str_ref(s).chars().map(|c| c.to_string()).collect())
}

#[no_mangle]
pub extern "C" fn jabr_str_lines(s: i64) -> i64 {
    str_list(str_ref(s).lines().map(String::from).collect())
}

#[no_mangle]
pub extern "C" fn jabr_str_join(list: i64, sep: i64) -> i64 {
    let sep = if sep == 0 { "" } else { str_ref(sep).as_str() };
    let parts: Vec<&str> = list_items(list).iter().map(|b| str_ref(*b as i64).as_str()).collect();
    make_str(parts.join(sep))
}

#[no_mangle]
pub extern "C" fn jabr_str_to_int(s: i64, msg: i64) -> i64 {
    let text: String = str_ref(s).trim().chars().filter(|c| *c != '_').collect();
    match text.parse::<i64>() {
        Ok(v) => v,
        Err(_) => fail_with(msg, vec![quote(str_ref(s))]),
    }
}

#[no_mangle]
pub extern "C" fn jabr_str_to_float(s: i64, msg: i64) -> f64 {
    match str_ref(s).trim().parse::<f64>() {
        Ok(v) => v,
        Err(_) => fail_with(msg, vec![quote(str_ref(s))]),
    }
}

// ---------- lists ----------

/// A list. Native code reads `len` (offset 0), `data` (offset 16) and `shared` (offset 24)
/// directly. `shared` is set when another name may see the same list, so that changing an
/// item (`xs[i] = v`) copies it first: lists behave as values.
///
/// `width` is the size of one item in bytes: 1 for a list of bools (stored as bytes, 0 or 1),
/// 8 for everything else (64-bit words). Native code picks the width from the static type;
/// the runtime reads it from here. An empty list takes the width of the first item pushed.
#[repr(C)]
pub struct JList {
    pub len: i64,
    pub cap: i64,
    pub data: *mut u8,
    pub shared: i64,
    pub width: i64,
}

fn list_ref(p: i64) -> &'static mut JList {
    unsafe { &mut *(p as *mut JList) }
}

/// The items as 64-bit words (bools are widened to 0 or 1).
fn list_items(p: i64) -> Cow<'static, [u64]> {
    let l = list_ref(p);
    if l.len == 0 {
        Cow::Borrowed(&[])
    } else if l.width == 1 {
        let bytes = unsafe { std::slice::from_raw_parts(l.data, l.len as usize) };
        Cow::Owned(bytes.iter().map(|b| *b as u64).collect())
    } else {
        Cow::Borrowed(unsafe { std::slice::from_raw_parts(l.data as *const u64, l.len as usize) })
    }
}

fn list_width(p: i64) -> i64 {
    list_ref(p).width
}

/// Make a list from words, stored with `width` bytes per item.
fn make_list_w(v: Vec<u64>, width: i64) -> i64 {
    let l = if width == 1 {
        let mut b = ManuallyDrop::new(v.iter().map(|x| *x as u8).collect::<Vec<u8>>());
        JList { len: b.len() as i64, cap: b.capacity() as i64, data: b.as_mut_ptr(), shared: 0, width: 1 }
    } else {
        let mut v = ManuallyDrop::new(v);
        JList { len: v.len() as i64, cap: v.capacity() as i64, data: v.as_mut_ptr() as *mut u8, shared: 0, width: 8 }
    };
    let bytes = 40 + (l.width * l.cap) as usize;
    let p = Box::into_raw(Box::new(l)) as i64;
    crate::gc::register(p, crate::gc::Kind::List, bytes);
    p
}

fn make_list(v: Vec<u64>) -> i64 {
    make_list_w(v, 8)
}

/// Give back a list's item buffer.
unsafe fn free_items(l: &JList) {
    if l.width == 1 {
        drop(Vec::from_raw_parts(l.data, l.len as usize, l.cap as usize));
    } else {
        drop(Vec::from_raw_parts(l.data as *mut u64, l.len as usize, l.cap as usize));
    }
}

#[no_mangle]
pub extern "C" fn jabr_list_new(cap: i64, width: i64) -> i64 {
    let cap = cap.max(0) as usize;
    if width == 1 {
        let mut b = ManuallyDrop::new(Vec::<u8>::with_capacity(cap));
        let l = JList { len: 0, cap: b.capacity() as i64, data: b.as_mut_ptr(), shared: 0, width: 1 };
        let bytes = 40 + l.cap as usize;
        let p = Box::into_raw(Box::new(l)) as i64;
        crate::gc::register(p, crate::gc::Kind::List, bytes);
        p
    } else {
        make_list(Vec::with_capacity(cap))
    }
}

/// Append an item (in word form) to a list whose items are `width` bytes each.
#[no_mangle]
pub extern "C" fn jabr_list_push(p: i64, bits: u64, width: i64) {
    let l = list_ref(p);
    if l.len == 0 && l.width != width {
        // an empty list learns its item type from the first item
        unsafe { free_items(l) };
        l.cap = 0;
        l.width = width;
        l.data = if width == 1 { NonNull::<u8>::dangling().as_ptr() } else { NonNull::<u64>::dangling().as_ptr() as *mut u8 };
    }
    if l.width == 1 {
        let mut v = unsafe { Vec::from_raw_parts(l.data, l.len as usize, l.cap as usize) };
        v.push(bits as u8);
        let mut v = ManuallyDrop::new(v);
        l.data = v.as_mut_ptr();
        l.len = v.len() as i64;
        l.cap = v.capacity() as i64;
    } else {
        let mut v = unsafe { Vec::from_raw_parts(l.data as *mut u64, l.len as usize, l.cap as usize) };
        v.push(bits);
        let mut v = ManuallyDrop::new(v);
        l.data = v.as_mut_ptr() as *mut u8;
        l.len = v.len() as i64;
        l.cap = v.capacity() as i64;
    }
}

#[no_mangle]
pub extern "C" fn jabr_list_copy(p: i64) -> i64 {
    let l = list_ref(p);
    if l.width == 1 {
        let bytes = if l.len == 0 { vec![] } else { unsafe { std::slice::from_raw_parts(l.data, l.len as usize) }.to_vec() };
        let mut b = ManuallyDrop::new(bytes);
        let n = JList { len: b.len() as i64, cap: b.capacity() as i64, data: b.as_mut_ptr(), shared: 0, width: 1 };
        let size = 40 + n.cap as usize;
        let q = Box::into_raw(Box::new(n)) as i64;
        crate::gc::register(q, crate::gc::Kind::List, size);
        q
    } else {
        make_list(list_items(p).to_vec())
    }
}

/// a + b; `width` is the item width of the result's type.
#[no_mangle]
pub extern "C" fn jabr_list_concat(a: i64, b: i64, width: i64) -> i64 {
    let mut v = list_items(a).to_vec();
    v.extend_from_slice(&list_items(b));
    make_list_w(v, width)
}

/// The number of items in range(a, b, step) (step is not 0).
#[no_mangle]
pub extern "C" fn jabr_range_len(a: i64, b: i64, step: i64) -> i64 {
    let (a, b, step) = (a as i128, b as i128, step as i128);
    let n = if step > 0 && b > a {
        (b - a - 1) / step + 1
    } else if step < 0 && a > b {
        (a - b - 1) / -step + 1
    } else {
        0
    };
    n as i64
}

#[no_mangle]
pub extern "C" fn jabr_list_eq(a: i64, b: i64, d: i64) -> i8 {
    eq_bits(a as u64, b as u64, d) as i8
}

#[no_mangle]
pub extern "C" fn jabr_list_contains(p: i64, bits: u64, item_d: i64) -> i8 {
    list_items(p).iter().any(|x| eq_bits(*x, bits, item_d)) as i8
}

#[no_mangle]
pub extern "C" fn jabr_list_range(a: i64, b: i64, step: i64) -> i64 {
    let count = if step > 0 && b > a {
        ((b - a - 1) / step + 1) as usize
    } else if step < 0 && a > b {
        ((a - b - 1) / -step + 1) as usize
    } else {
        0
    };
    let mut v = Vec::with_capacity(count);
    let mut i = a;
    while (step > 0 && i < b) || (step < 0 && i > b) {
        v.push(i as u64);
        i += step;
    }
    make_list(v)
}

#[no_mangle]
pub extern "C" fn jabr_list_slice(p: i64, from: i64, to: i64) -> i64 {
    let items = list_items(p);
    let n = items.len() as i64;
    let (from, to) = (from.clamp(0, n) as usize, to.clamp(0, n) as usize);
    make_list_w(if from < to { items[from..to].to_vec() } else { vec![] }, list_width(p))
}

#[no_mangle]
pub extern "C" fn jabr_list_reverse(p: i64) -> i64 {
    make_list_w(list_items(p).iter().rev().copied().collect(), list_width(p))
}

/// Stable sort; descending = sorted ascending, then reversed (as the interpreter does).
#[no_mangle]
pub extern "C" fn jabr_list_sort(p: i64, item_d: i64, descending: i64) -> i64 {
    let mut v = list_items(p).to_vec();
    // numbers and text have their own comparison, so the type isn't looked up for each pair
    match item_d & 7 {
        1 => v.sort_unstable_by_key(|x| *x as i64), // (equal ints can't be told apart)
        2 => v.sort_by(|a, b| f64::from_bits(*a).partial_cmp(&f64::from_bits(*b)).unwrap_or(Ordering::Equal)),
        4 => v.sort_by(|a, b| str_ref(*a as i64).cmp(str_ref(*b as i64))),
        _ => v.sort_by(|a, b| cmp_bits(*a, *b, item_d)),
    }
    if descending != 0 {
        v.reverse();
    }
    make_list_w(v, list_width(p))
}

/// Stable sort of `items` by `keys`; descending keeps equal keys in their original order.
#[no_mangle]
pub extern "C" fn jabr_list_sort_by(items: i64, keys: i64, key_d: i64, descending: i64) -> i64 {
    let width = list_width(items);
    let (items, keys) = (list_items(items), list_items(keys));
    let mut idx: Vec<usize> = (0..items.len()).collect();
    idx.sort_by(|&a, &b| {
        let o = cmp_bits(keys[a], keys[b], key_d);
        if descending != 0 {
            o.reverse()
        } else {
            o
        }
    });
    make_list_w(idx.into_iter().map(|i| items[i]).collect(), width)
}

#[no_mangle]
pub extern "C" fn jabr_list_unique(p: i64, item_d: i64) -> i64 {
    let mut out: Vec<u64> = vec![];
    for x in list_items(p).iter() {
        if !out.iter().any(|y| eq_bits(*x, *y, item_d)) {
            out.push(*x);
        }
    }
    make_list_w(out, list_width(p))
}

#[no_mangle]
pub extern "C" fn jabr_list_flat(p: i64, width: i64) -> i64 {
    let mut out = vec![];
    for inner in list_items(p).iter() {
        out.extend_from_slice(&list_items(*inner as i64));
    }
    make_list_w(out, width)
}

/// min or max of a non-empty list (message `msg` when it's empty).
#[no_mangle]
pub extern "C" fn jabr_list_minmax(p: i64, item_d: i64, is_max: i64, msg: i64) -> u64 {
    let items = list_items(p);
    if items.is_empty() {
        fail_with(msg, vec![]);
    }
    let mut best = items[0];
    for x in &items[1..] {
        let o = cmp_bits(*x, best, item_d);
        if (is_max != 0 && o == Ordering::Greater) || (is_max == 0 && o == Ordering::Less) {
            best = *x;
        }
    }
    best
}

// ---------- records, sum types and tuples ----------

/// An object is a tag (the variant, for sum types) and a field count, followed by the fields
/// as 64-bit words. Native code reads and writes the fields directly at offset 16 + 8 * i.
#[no_mangle]
pub extern "C" fn jabr_obj_new(tag: i64, n: i64) -> i64 {
    let layout = std::alloc::Layout::from_size_align(16 + 8 * n.max(0) as usize, 8).unwrap();
    let p = unsafe { std::alloc::alloc_zeroed(layout) } as *mut i64;
    unsafe {
        *p = tag;
        *p.add(1) = n;
    }
    crate::gc::register(p as i64, crate::gc::Kind::Obj, 16 + 8 * n.max(0) as usize);
    p as i64
}

#[no_mangle]
pub extern "C" fn jabr_obj_copy(p: i64) -> i64 {
    let n = unsafe { *(p as *const i64).add(1) };
    let q = jabr_obj_new(0, n);
    unsafe { std::ptr::copy_nonoverlapping(p as *const u8, q as *mut u8, 16 + 8 * n as usize) };
    q
}

fn obj_tag(p: u64) -> usize {
    unsafe { *(p as *const i64) as usize }
}

fn obj_fields(p: u64) -> &'static [u64] {
    let n = unsafe { *(p as *const i64).add(1) } as usize;
    unsafe { std::slice::from_raw_parts((p as *const u64).add(2), n) }
}

fn obj_desc(d: i64) -> &'static ObjDesc {
    &DESCS.get().expect("type descriptors are set before running")[(d >> 3) as usize]
}

/// Compare two values of any type: -1, 0 or 1 (tuples compare item by item).
#[no_mangle]
pub extern "C" fn jabr_val_cmp(a: u64, b: u64, d: i64) -> i64 {
    match cmp_bits(a, b, d) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

// ---------- maps ----------

/// A key, hashed and compared the way the interpreter compares map keys (1 and 1.0 are the same).
#[derive(Hash, PartialEq, Eq, Clone)]
enum Key {
    I(i64),
    F(u64),
    S(String),
    Seq(Vec<Key>),
    Tag(usize, Vec<Key>),
    Nothing,
}

fn key_of(bits: u64, d: i64) -> Key {
    match d & 7 {
        1 => Key::I(bits as i64),
        3 => Key::I((bits != 0) as i64),
        2 => {
            let f = f64::from_bits(bits);
            if f == f.trunc() && f.abs() < 9.2e18 {
                Key::I(f as i64)
            } else {
                Key::F(if f == 0.0 { 0 } else { bits })
            }
        }
        4 => Key::S(str_ref(bits as i64).clone()),
        5 => Key::Seq(list_items(bits as i64).iter().map(|x| key_of(*x, d >> 3)).collect()),
        6 if obj_desc(d).style == 3 => Key::Seq(vec![]),
        6 if obj_desc(d).style == 4 => Key::I(bits as i64),
        6 => {
            let od = obj_desc(d);
            let tag = obj_tag(bits);
            let fds = &od.variants[tag.min(od.variants.len() - 1)].2;
            Key::Tag(tag, obj_fields(bits).iter().zip(fds).map(|(f, fd)| key_of(*f, *fd)).collect())
        }
        7 => {
            if bits == 0 {
                Key::Nothing
            } else {
                key_of(obj_fields(bits)[0], d >> 3)
            }
        }
        _ => Key::Nothing,
    }
}

/// An insertion-ordered map. Native code reads `len` (offset 0) and `shared` (offset 24,
/// the same place as in a list: set when another name may see it, so changes copy first).
#[repr(C)]
pub struct JMap {
    pub len: i64,
    _pad: [i64; 2],
    pub shared: i64,
    keys: Vec<u64>,
    vals: Vec<u64>,
    index: HashMap<Key, usize>,
}

fn map_ref(p: i64) -> &'static mut JMap {
    unsafe { &mut *(p as *mut JMap) }
}

fn make_map(keys: Vec<u64>, vals: Vec<u64>, index: HashMap<Key, usize>) -> i64 {
    let bytes = 96 + 24 * keys.capacity();
    let m = JMap { len: keys.len() as i64, _pad: [0; 2], shared: 0, keys, vals, index };
    let p = Box::into_raw(Box::new(m)) as i64;
    crate::gc::register(p, crate::gc::Kind::Map, bytes);
    p
}

#[no_mangle]
pub extern "C" fn jabr_map_new() -> i64 {
    make_map(vec![], vec![], HashMap::new())
}

#[no_mangle]
pub extern "C" fn jabr_map_copy(p: i64) -> i64 {
    let m = map_ref(p);
    make_map(m.keys.clone(), m.vals.clone(), m.index.clone())
}

/// Set a key (in place: used on fresh or already-copied maps).
#[no_mangle]
pub extern "C" fn jabr_map_put(p: i64, k: u64, v: u64, kd: i64) {
    let m = map_ref(p);
    let key = key_of(k, kd);
    match m.index.get(&key) {
        Some(&i) => m.vals[i] = v,
        None => {
            m.index.insert(key, m.keys.len());
            m.keys.push(k);
            m.vals.push(v);
            m.len += 1;
        }
    }
}

/// The position of a key, or -1.
#[no_mangle]
pub extern "C" fn jabr_map_find(p: i64, k: u64, kd: i64) -> i64 {
    map_ref(p).index.get(&key_of(k, kd)).map_or(-1, |i| *i as i64)
}

/// m[k]: a missing key is a runtime error (message `msg` shows the key).
#[no_mangle]
pub extern "C" fn jabr_map_get(p: i64, k: u64, kd: i64, msg: i64) -> u64 {
    let m = map_ref(p);
    match m.index.get(&key_of(k, kd)) {
        Some(&i) => m.vals[i],
        None => {
            let mut s = String::new();
            show_bits(k, kd, true, &mut s);
            if s.chars().count() > 60 {
                s = s.chars().take(57).collect::<String>() + "...";
            }
            fail_with(msg, vec![s])
        }
    }
}

#[no_mangle]
pub extern "C" fn jabr_map_val(p: i64, i: i64) -> u64 {
    map_ref(p).vals[i as usize]
}

/// Remove a key (in place, on a copy), keeping the order of the rest.
#[no_mangle]
pub extern "C" fn jabr_map_remove(p: i64, k: u64, kd: i64) {
    let m = map_ref(p);
    if let Some(i) = m.index.remove(&key_of(k, kd)) {
        m.keys.remove(i);
        m.vals.remove(i);
        m.len -= 1;
        for v in m.index.values_mut() {
            if *v > i {
                *v -= 1;
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn jabr_map_keys(p: i64, width: i64) -> i64 {
    make_list_w(map_ref(p).keys.clone(), width)
}

#[no_mangle]
pub extern "C" fn jabr_map_values(p: i64, width: i64) -> i64 {
    make_list_w(map_ref(p).vals.clone(), width)
}

/// items(m): a list of (key, value) tuples.
#[no_mangle]
pub extern "C" fn jabr_map_items(p: i64) -> i64 {
    let m = map_ref(p);
    make_list(
        m.keys
            .iter()
            .zip(&m.vals)
            .map(|(k, v)| {
                let t = jabr_obj_new(0, 2);
                unsafe {
                    *(t as *mut u64).add(2) = *k;
                    *(t as *mut u64).add(3) = *v;
                }
                t as u64
            })
            .collect(),
    )
}

/// somes(xs): the values of the optionals that aren't none (each optional is 0 or a box).
#[no_mangle]
pub extern "C" fn jabr_somes(opts: i64, width: i64) -> i64 {
    let vals: Vec<u64> = list_items(opts).iter().filter(|b| **b != 0).map(|b| unsafe { *(*b as *const u64).add(2) }).collect();
    make_list_w(vals, width)
}

/// to_map(pairs): a map from (key, value) tuples; a repeated key keeps its place, last value wins.
#[no_mangle]
pub extern "C" fn jabr_to_map(pairs: i64, kd: i64) -> i64 {
    let m = jabr_map_new();
    for p in list_items(pairs).iter() {
        let f = obj_fields(*p);
        jabr_map_put(m, f[0], f[1], kd);
    }
    m
}

/// count_by: add one to the count for key k.
#[no_mangle]
pub extern "C" fn jabr_map_count_add(p: i64, k: u64, kd: i64) {
    let m = map_ref(p);
    match m.index.get(&key_of(k, kd)) {
        Some(&i) => m.vals[i] = (m.vals[i] as i64 + 1) as u64,
        None => jabr_map_put(p, k, 1, kd),
    }
}

/// group_by: add item x to the list for key k.
#[no_mangle]
pub extern "C" fn jabr_map_group_add(p: i64, k: u64, kd: i64, x: u64, width: i64) {
    let m = map_ref(p);
    let list = match m.index.get(&key_of(k, kd)) {
        Some(&i) => m.vals[i] as i64,
        None => {
            let l = jabr_list_new(1, width);
            jabr_map_put(p, k, l as u64, kd);
            l
        }
    };
    jabr_list_push(list, x, width);
}

// ---------- memory: what the collector needs to know ----------

/// Interned string literals: always alive.
pub fn interned() -> Vec<i64> {
    INTERN.with(|m| m.borrow().values().copied().collect())
}

/// Visit the words inside an object that may point to other objects.
pub fn each_child(p: i64, kind: crate::gc::Kind, f: &mut dyn FnMut(u64)) {
    use crate::gc::Kind;
    match kind {
        Kind::Str => {}
        Kind::List if list_width(p) == 1 => {} // bools hold no pointers
        Kind::List => list_items(p).iter().for_each(|w| f(*w)),
        Kind::Obj => obj_fields(p as u64).iter().for_each(|w| f(*w)),
        Kind::Map => {
            let m = map_ref(p);
            m.keys.iter().chain(m.vals.iter()).for_each(|w| f(*w));
        }
    }
}

/// Release an object the collector found unreachable.
pub unsafe fn free(p: i64, kind: crate::gc::Kind) {
    use crate::gc::Kind;
    match kind {
        Kind::Str => drop(Box::from_raw(p as *mut String)),
        Kind::List => {
            let l = Box::from_raw(p as *mut JList);
            free_items(&l);
        }
        Kind::Obj => {
            let n = *(p as *const i64).add(1);
            let layout = std::alloc::Layout::from_size_align(16 + 8 * n.max(0) as usize, 8).unwrap();
            std::alloc::dealloc(p as *mut u8, layout);
        }
        Kind::Map => drop(Box::from_raw(p as *mut JMap)),
    }
}

// ---------- optionals, results and I/O ----------

/// A one-field box: an optional that isn't none (tag 0), or Ok (tag 0) / Err (tag 1).
fn boxed(tag: i64, field: u64) -> i64 {
    let p = jabr_obj_new(tag, 1);
    unsafe { *(p as *mut u64).add(2) = field };
    p
}

/// read_line(): the next line of input, or none at the end.
#[no_mangle]
pub extern "C" fn jabr_read_line() -> i64 {
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) | Err(_) => 0,
        Ok(_) => boxed(0, make_str(line.trim_end_matches(['\n', '\r']).to_string()) as u64),
    }
}

/// An IoErr value (prelude: NotFound(path) | Denied(path) | IoFailed(msg)) inside Err.
fn io_err(e: std::io::Error, path: &str) -> i64 {
    let (tag, text) = match e.kind() {
        std::io::ErrorKind::NotFound => (0, path.to_string()),
        std::io::ErrorKind::PermissionDenied => (1, path.to_string()),
        _ => (2, e.to_string()),
    };
    boxed(1, boxed(tag, make_str(text) as u64) as u64)
}

#[no_mangle]
pub extern "C" fn jabr_read_file(path: i64) -> i64 {
    let p = str_ref(path);
    match std::fs::read_to_string(p) {
        Ok(text) => boxed(0, make_str(text) as u64),
        Err(e) => io_err(e, p),
    }
}

#[no_mangle]
pub extern "C" fn jabr_write_file(path: i64, text: i64) -> i64 {
    let p = str_ref(path);
    match std::fs::write(p, str_ref(text)) {
        Ok(()) => boxed(0, 0),
        Err(e) => io_err(e, p),
    }
}

// ---------- values by type descriptor ----------

fn show_bits(bits: u64, d: i64, nested: bool, out: &mut String) {
    match d & 7 {
        1 => out.push_str(&(bits as i64).to_string()),
        2 => out.push_str(&py_repr(f64::from_bits(bits))),
        3 => out.push_str(if bits != 0 { "true" } else { "false" }),
        4 => {
            let s = str_ref(bits as i64);
            if nested {
                out.push_str(&quote(s))
            } else {
                out.push_str(s)
            }
        }
        5 => {
            out.push('[');
            for (i, x) in list_items(bits as i64).iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                show_bits(*x, d >> 3, true, out);
            }
            out.push(']');
        }
        6 if obj_desc(d).style == 4 => {
            // a function value: field 1 is its name
            out.push_str("<fn ");
            out.push_str(str_ref(obj_fields(bits)[1] as i64));
            out.push('>');
        }
        6 if obj_desc(d).style == 3 => {
            let fds = &obj_desc(d).variants[0].2;
            let m = map_ref(bits as i64);
            out.push('{');
            for (i, (k, v)) in m.keys.iter().zip(&m.vals).enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                show_bits(*k, fds[0], true, out);
                out.push_str(": ");
                show_bits(*v, fds[1], true, out);
            }
            out.push('}');
        }
        6 => {
            let od = obj_desc(d);
            let (vname, names, fds) = &od.variants[obj_tag(bits).min(od.variants.len() - 1)];
            let fields = obj_fields(bits);
            if od.style == 2 {
                out.push_str(vname);
                out.push('(');
                show_bits(fields[0], fds[0], true, out);
                out.push(')');
            } else if od.style == 1 {
                out.push('(');
                for (i, (f, fd)) in fields.iter().zip(fds).enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    show_bits(*f, *fd, true, out);
                }
                if fields.len() == 1 {
                    out.push(',');
                }
                out.push(')');
            } else if names.is_empty() {
                out.push_str(vname);
            } else {
                out.push_str(vname);
                out.push('(');
                for (i, (name, fd)) in names.iter().zip(fds).enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(name);
                    out.push_str(": ");
                    show_bits(fields[i], *fd, true, out);
                }
                out.push(')');
            }
        }
        7 => {
            if bits == 0 {
                out.push_str("none");
            } else {
                show_bits(obj_fields(bits)[0], d >> 3, nested, out);
            }
        }
        _ => out.push_str("none"),
    }
}

fn eq_bits(a: u64, b: u64, d: i64) -> bool {
    match d & 7 {
        6 if obj_desc(d).style == 4 => a == b, // function values: the same closure
        2 => f64::from_bits(a) == f64::from_bits(b),
        4 => str_ref(a as i64) == str_ref(b as i64),
        5 => {
            let (x, y) = (list_items(a as i64), list_items(b as i64));
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(p, q)| eq_bits(*p, *q, d >> 3))
        }
        6 if obj_desc(d).style == 3 => {
            let fds = &obj_desc(d).variants[0].2;
            let (x, y) = (map_ref(a as i64), map_ref(b as i64));
            x.len == y.len
                && x.keys.iter().zip(&x.vals).all(|(k, v)| match y.index.get(&key_of(*k, fds[0])) {
                    Some(&j) => eq_bits(*v, y.vals[j], fds[1]),
                    None => false,
                })
        }
        6 => {
            if obj_tag(a) != obj_tag(b) {
                return false;
            }
            let od = obj_desc(d);
            let fds = &od.variants[obj_tag(a).min(od.variants.len() - 1)].2;
            obj_fields(a).iter().zip(obj_fields(b)).zip(fds).all(|((p, q), fd)| eq_bits(*p, *q, *fd))
        }
        7 => {
            if a == 0 || b == 0 {
                a == b
            } else {
                eq_bits(obj_fields(a)[0], obj_fields(b)[0], d >> 3)
            }
        }
        _ => a == b,
    }
}

fn cmp_bits(a: u64, b: u64, d: i64) -> Ordering {
    match d & 7 {
        1 => (a as i64).cmp(&(b as i64)),
        2 => f64::from_bits(a).partial_cmp(&f64::from_bits(b)).unwrap_or(Ordering::Equal),
        3 => a.cmp(&b),
        4 => str_ref(a as i64).cmp(str_ref(b as i64)),
        6 if obj_desc(d).style == 1 => {
            let fds = &obj_desc(d).variants[0].2;
            for ((p, q), fd) in obj_fields(a).iter().zip(obj_fields(b)).zip(fds) {
                let o = cmp_bits(*p, *q, *fd);
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        }
        _ => Ordering::Equal,
    }
}

// ---------- printing ----------

fn out(s: &str) {
    let _ = std::io::stdout().lock().write_all(s.as_bytes());
}

#[no_mangle]
pub extern "C" fn jabr_print_int(v: i64) {
    out(&v.to_string());
}
#[no_mangle]
pub extern "C" fn jabr_print_float(v: f64) {
    out(&py_repr(v));
}
#[no_mangle]
pub extern "C" fn jabr_print_bool(v: i8) {
    out(if v != 0 { "true" } else { "false" });
}
#[no_mangle]
pub extern "C" fn jabr_print_none() {
    out("none");
}
#[no_mangle]
pub extern "C" fn jabr_print_str(p: *const u8, n: i64) {
    let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
    let _ = std::io::stdout().lock().write_all(bytes);
}
/// Print a string or list value (strings at the top level print without quotes).
#[no_mangle]
pub extern "C" fn jabr_print_val(bits: u64, d: i64) {
    let mut s = String::new();
    show_bits(bits, d, false, &mut s);
    out(&s);
}
#[no_mangle]
pub extern "C" fn jabr_print_sep() {
    out(" ");
}
#[no_mangle]
pub extern "C" fn jabr_print_end() {
    out("\n");
}

// ---------- runtime errors ----------

/// Nested calls allowed before a stack overflow error (E0711); the same as codegen::MAX_DEPTH.
pub const MAX_DEPTH: usize = 100_000;

/// The name (a NUL-terminated string in the program's data) of each running user function, by
/// call depth (slot 0 is unused): what an error's "in fn ..." lines show, innermost first.
#[export_name = "jabr_call_names"]
pub static mut CALL_NAMES: [usize; MAX_DEPTH + 2] = [0; MAX_DEPTH + 2];

/// The address of the innermost slot in use in CALL_NAMES. A call writes its name one slot up
/// and moves this there; returning moves it back. (So the call depth is (top - base) / 8.)
#[export_name = "jabr_call_top"]
pub static CALL_TOP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn call_base() -> usize {
    std::ptr::addr_of!(CALL_NAMES) as usize
}

/// The functions an error happened in, innermost first (at most 15, as in the interpreter).
fn call_trace() -> String {
    let top = CALL_TOP.load(std::sync::atomic::Ordering::Relaxed);
    let depth = (top.saturating_sub(call_base()) / 8).min(MAX_DEPTH + 1);
    let mut out = String::new();
    for d in (1..=depth).rev().take(15) {
        let p = unsafe { (*std::ptr::addr_of!(CALL_NAMES))[d] } as *const std::ffi::c_char;
        if p.is_null() {
            continue;
        }
        let name = unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy();
        out.push_str(&format!("\n  in fn {}", name));
    }
    out
}

/// The message id of the place of the last call through a function value (lower::site_message).
#[export_name = "jabr_site"]
pub static SITE: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

fn fail_with(i: i64, values: Vec<String>) -> ! {
    let _ = std::io::stdout().flush();
    let messages = MESSAGES.get().expect("messages are set before running");
    let mut text = messages[i as usize].clone();
    if let Some(at_site) = text.strip_prefix('\u{2}') {
        // an error in the contract of a function called through a value: \u{2}CODE\u{3}TEXT\u{3}REST
        let parts: Vec<&str> = at_site.splitn(3, '\u{3}').collect();
        let site = &messages[SITE.load(std::sync::atomic::Ordering::Relaxed) as usize];
        text = site.replace('\u{5}', parts[0]).replace('\u{4}', parts[1]) + parts[2];
    }
    for v in values {
        text = text.replacen('\u{1}', &v, 1);
    }
    let text = format!("{}{}", text, call_trace());
    if PROP_WORKER.with(|w| w.get()) {
        prop_finish(PropOutcome::Failed(text)); // a property test: only this call ends
    }
    eprintln!("{}\n", text);
    std::process::exit(1)
}

// ---------- property tests: one call per thread ----------

/// How a property-test call ended.
#[derive(Debug, Clone)]
pub enum PropOutcome {
    Returned,
    /// a runtime error, as it would be printed (with its "in fn" lines)
    Failed(String),
    /// stopped after running too long
    Slow,
}

thread_local! {
    static PROP_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static PROP_STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static PROP_SENDER: std::sync::Mutex<Option<std::sync::mpsc::Sender<PropOutcome>>> = std::sync::Mutex::new(None);

#[cfg(windows)]
fn end_this_thread() -> ! {
    #[link(name = "kernel32")]
    extern "system" {
        fn ExitThread(code: u32) -> !;
    }
    unsafe { ExitThread(0) }
}

#[cfg(not(windows))]
fn end_this_thread() -> ! {
    std::process::exit(1)
}

fn prop_finish(outcome: PropOutcome) -> ! {
    if let Some(tx) = PROP_SENDER.lock().unwrap().as_ref() {
        let _ = tx.send(outcome);
    }
    end_this_thread()
}

/// Called at every safe point: a call the watchdog asked to stop ends here.
pub fn prop_check_stop() {
    if PROP_STOP.load(std::sync::atomic::Ordering::Relaxed) && PROP_WORKER.with(|w| w.get()) {
        prop_finish(PropOutcome::Slow);
    }
}

/// Run `code(args)` on a thread of its own. A runtime error ends only that thread; a call that
/// takes longer than `limit` is stopped at its next safe point. None: it couldn't be stopped
/// (the caller should give up on property tests: that thread may still be running).
pub fn prop_call(code: extern "C" fn(i64), args: i64, limit: std::time::Duration) -> Option<PropOutcome> {
    use std::sync::atomic::Ordering;
    let (tx, rx) = std::sync::mpsc::channel();
    *PROP_SENDER.lock().unwrap() = Some(tx.clone());
    PROP_STOP.store(false, Ordering::Relaxed);
    let spawned = std::thread::Builder::new().stack_size(1 << 28).spawn(move || {
        PROP_WORKER.with(|w| w.set(true));
        CALL_TOP.store(call_base(), Ordering::Relaxed);
        let top = 0usize;
        crate::gc::STACK_TOP.store(&top as *const usize as usize, Ordering::Relaxed);
        std::hint::black_box(&top);
        code(args);
        let _ = tx.send(PropOutcome::Returned);
    });
    if spawned.is_err() {
        return None;
    }
    match rx.recv_timeout(limit) {
        Ok(o) => Some(o),
        Err(_) => {
            // too slow: ask it to stop at its next safe point
            PROP_STOP.store(true, Ordering::Relaxed);
            crate::gc::GC_FLAG.store(1, Ordering::Relaxed);
            let r = rx.recv_timeout(std::time::Duration::from_secs(2)).ok();
            PROP_STOP.store(false, Ordering::Relaxed);
            r
        }
    }
}

/// Values for property tests, built by the toolchain.
pub fn prop_str(s: &str) -> i64 {
    make_str(s.to_string())
}
pub fn prop_set_tables(messages: Vec<String>, descs: Vec<ObjDesc>) {
    let _ = MESSAGES.set(messages);
    let _ = DESCS.set(descs);
}

/// A contract error with a `values:` line: `values` is a tuple of the values to show.
#[no_mangle]
pub extern "C" fn jabr_fail_values(i: i64, values: u64, d: i64) {
    let fds = obj_desc(d).variants[0].2.clone();
    let shown = obj_fields(values)
        .iter()
        .zip(fds)
        .map(|(v, fd)| {
            let mut s = String::new();
            show_bits(*v, fd, true, &mut s);
            // as the interpreter's short(): at most 60 characters
            if s.chars().count() > 60 {
                s = s.chars().take(57).collect::<String>() + "...";
            }
            s
        })
        .collect();
    fail_with(i, shown)
}

fn fail_index(msg: i64, i: i64, len: i64) -> ! {
    fail_with(msg, vec![i.to_string(), len.to_string()])
}

#[no_mangle]
pub extern "C" fn jabr_fail(i: i64) {
    fail_with(i, vec![])
}
#[no_mangle]
pub extern "C" fn jabr_fail_int(i: i64, v: i64) {
    fail_with(i, vec![v.to_string()])
}
#[no_mangle]
pub extern "C" fn jabr_fail_float(i: i64, v: f64) {
    fail_with(i, vec![py_repr(v)])
}
#[no_mangle]
pub extern "C" fn jabr_fail_bool(i: i64, v: i8) {
    fail_with(i, vec![if v != 0 { "true".into() } else { "false".into() }])
}
/// A function value is about to use effects (bits, in the order fs, net, io, db): stop if the
/// function running doesn't declare them. The byte after a function's name (and its
/// NUL) says which it has.
#[no_mangle]
pub extern "C" fn jabr_effects(msg: i64, needed: i64) {
    let top = CALL_TOP.load(std::sync::atomic::Ordering::Relaxed);
    if top <= call_base() {
        return; // the top level, or a test: anything goes
    }
    let name = unsafe { *(top as *const usize) } as *const u8;
    let f = unsafe { std::ffi::CStr::from_ptr(name as *const std::ffi::c_char) };
    let has = (unsafe { *name.add(f.to_bytes().len() + 1) } & 15) as i64;
    if needed & !has == 0 {
        return;
    }
    let list = |bits: i64| {
        let names = [("db", 8), ("fs", 1), ("io", 4), ("net", 2)];
        names.iter().filter(|(_, b)| bits & b != 0).map(|(n, _)| *n).collect::<Vec<_>>().join(", ")
    };
    let f = f.to_string_lossy().into_owned();
    fail_with(msg, vec![f.clone(), list(needed & !has), list(needed | has), f])
}
/// Show any value (by descriptor) in a message, the way the interpreter's short() does.
#[no_mangle]
pub extern "C" fn jabr_fail_val(i: i64, bits: u64, d: i64) {
    let mut s = String::new();
    show_bits(bits, d, true, &mut s);
    if s.chars().count() > 60 {
        s = s.chars().take(57).collect::<String>() + "...";
    }
    fail_with(i, vec![s])
}
#[no_mangle]
pub extern "C" fn jabr_fail_index(i: i64, idx: i64, len: i64) {
    fail_index(i, idx, len)
}

// ---------- math ----------

#[no_mangle]
pub extern "C" fn jabr_now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A random float from 0 up to 1 (SplitMix64, started from the system's randomness).
#[no_mangle]
pub extern "C" fn jabr_random() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    thread_local!(static STATE: std::cell::Cell<u64> =
        std::cell::Cell::new(std::collections::hash_map::RandomState::new().build_hasher().finish()));
    let s = STATE.get().wrapping_add(0x9e37_79b9_7f4a_7c15);
    STATE.set(s);
    let z = (s ^ (s >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

/// round(x, digits) as Python does it: the exact value of x to that many decimal places (or, for
/// negative digits, to tens, hundreds...), an exact half going to the even digit.
#[no_mangle]
pub extern "C" fn jabr_round_to(x: f64, digits: i64) -> f64 {
    if !x.is_finite() || digits > 323 {
        return x;
    }
    if digits >= 0 {
        return format!("{:.*}", digits as usize, x).parse().unwrap_or(x);
    }
    // the digits of the whole part, and whether anything follows the ones that go
    let whole = format!("{:.0}", x.abs().trunc());
    let drop = digits.unsigned_abs() as usize;
    if drop > whole.len() {
        return 0.0f64.copysign(x);
    }
    let (keep, gone) = whole.split_at(whole.len() - drop);
    let rest_zero = gone[1..].bytes().all(|b| b == b'0') && x.fract() == 0.0;
    let odd = keep.bytes().last().is_some_and(|b| (b - b'0') % 2 == 1);
    let first = gone.as_bytes()[0];
    let up = first > b'5' || (first == b'5' && (!rest_zero || odd));
    let zeros = "0".repeat(drop);
    let mut kept: Vec<u8> = std::iter::once(b'0').chain(keep.bytes()).collect();
    if up {
        for d in kept.iter_mut().rev() {
            if *d == b'9' {
                *d = b'0';
            } else {
                *d += 1;
                break;
            }
        }
    }
    let r: f64 = format!("{}{}", String::from_utf8(kept).unwrap(), zeros).parse().unwrap_or(0.0);
    r.copysign(x)
}

/// Python's float modulo: the result has the sign of the divisor.
#[no_mangle]
pub extern "C" fn jabr_fmod(a: f64, b: f64) -> f64 {
    let r = a % b;
    if r == 0.0 {
        return 0.0f64.copysign(b); // (a zero has the divisor's sign too)
    }
    if (r < 0.0) != (b < 0.0) {
        r + b
    } else {
        r
    }
}

#[no_mangle]
pub extern "C" fn jabr_pow_float(a: f64, b: f64) -> f64 {
    a.powf(b)
}

/// int ** int with e >= 0; overflow is a runtime error (message id `msg`).
#[no_mangle]
pub extern "C" fn jabr_pow_int(b: i64, e: i64, msg: i64) -> i64 {
    let r = u32::try_from(e).ok().and_then(|e| b.checked_pow(e)).or(match b {
        0 | 1 => Some(b),
        -1 => Some(if e % 2 == 0 { 1 } else { -1 }),
        _ => None,
    });
    match r {
        Some(v) => v,
        None => fail_with(msg, vec![]),
    }
}

// ---------- the table the code generator uses ----------

/// Machine types in runtime signatures: 64-bit int, 64-bit float, 8-bit bool.
#[derive(Clone, Copy)]
pub enum A {
    I,
    F,
    B,
}

/// (name, address, parameter types, result type) of every runtime function.
pub fn functions() -> Vec<(&'static str, *const u8, Vec<A>, Option<A>)> {
    use A::*;
    macro_rules! f {
        ($name:ident, [$($p:expr),*], $r:expr) => {
            (stringify!($name), $name as *const u8, vec![$($p),*], $r)
        };
    }
    vec![
        f!(jabr_print_int, [I], None),
        f!(jabr_print_float, [F], None),
        f!(jabr_print_bool, [B], None),
        f!(jabr_print_none, [], None),
        f!(jabr_print_str, [I, I], None),
        f!(jabr_print_val, [I, I], None),
        f!(jabr_print_sep, [], None),
        f!(jabr_print_end, [], None),
        f!(jabr_fail, [I], None),
        f!(jabr_fail_int, [I, I], None),
        f!(jabr_effects, [I, I], None),
        f!(jabr_fail_float, [I, F], None),
        f!(jabr_fail_bool, [I, B], None),
        f!(jabr_fail_val, [I, I, I], None),
        f!(jabr_fail_index, [I, I, I], None),
        f!(jabr_now, [], Some(F)),
        f!(jabr_random, [], Some(F)),
        f!(jabr_fmod, [F, F], Some(F)),
        ("jabr_set_globals", crate::gc::jabr_set_globals as *const u8, vec![I, I], None),
        f!(jabr_round_to, [F, I], Some(F)),
        f!(jabr_pow_float, [F, F], Some(F)),
        f!(jabr_pow_int, [I, I, I], Some(I)),
        f!(jabr_str_lit, [I, I], Some(I)),
        f!(jabr_str_concat, [I, I], Some(I)),
        f!(jabr_str_len, [I], Some(I)),
        f!(jabr_str_index, [I, I, I], Some(I)),
        f!(jabr_str_eq, [I, I], Some(B)),
        f!(jabr_str_cmp, [I, I], Some(I)),
        f!(jabr_sb_new, [], Some(I)),
        f!(jabr_sb_text, [I, I, I], None),
        f!(jabr_sb_val, [I, I, I], None),
        f!(jabr_show, [I, I], Some(I)),
        f!(jabr_str_op, [I, I], Some(I)),
        f!(jabr_str_test, [I, I, I], Some(B)),
        f!(jabr_str_is, [I, I], Some(B)),
        f!(jabr_str_replace, [I, I, I], Some(I)),
        f!(jabr_str_split, [I, I, I], Some(I)),
        f!(jabr_str_chars, [I], Some(I)),
        f!(jabr_str_lines, [I], Some(I)),
        f!(jabr_str_join, [I, I], Some(I)),
        f!(jabr_str_to_int, [I, I], Some(I)),
        f!(jabr_str_to_float, [I, I], Some(F)),
        f!(jabr_list_new, [I, I], Some(I)),
        f!(jabr_to_map, [I, I], Some(I)),
        f!(jabr_somes, [I, I], Some(I)),
        f!(jabr_fail_values, [I, I, I], None),
        f!(jabr_test_result, [B, I, I, I, I], None),
        f!(jabr_append_file, [I, I], Some(I)),
        f!(jabr_file_exists, [I], Some(B)),
        f!(jabr_list_dir, [I], Some(I)),
        f!(jabr_args, [], Some(I)),
        f!(jabr_env, [I], Some(I)),
        f!(jabr_parse_json, [I], Some(I)),
        f!(jabr_to_json, [I], Some(I)),
        f!(jabr_json_get, [I, I], Some(I)),
        f!(jabr_http_get, [I], Some(I)),
        f!(jabr_http_post, [I, I], Some(I)),
        f!(jabr_list_push, [I, I, I], None),
        f!(jabr_list_copy, [I], Some(I)),
        f!(jabr_list_concat, [I, I, I], Some(I)),
        f!(jabr_range_len, [I, I, I], Some(I)),
        f!(jabr_list_eq, [I, I, I], Some(B)),
        f!(jabr_list_contains, [I, I, I], Some(B)),
        f!(jabr_list_range, [I, I, I], Some(I)),
        f!(jabr_list_slice, [I, I, I], Some(I)),
        f!(jabr_list_reverse, [I], Some(I)),
        f!(jabr_list_sort, [I, I, I], Some(I)),
        f!(jabr_list_sort_by, [I, I, I, I], Some(I)),
        f!(jabr_list_unique, [I, I], Some(I)),
        f!(jabr_list_flat, [I, I], Some(I)),
        f!(jabr_list_minmax, [I, I, I, I], Some(I)),
        f!(jabr_obj_new, [I, I], Some(I)),
        f!(jabr_obj_copy, [I], Some(I)),
        f!(jabr_val_cmp, [I, I, I], Some(I)),
        f!(jabr_read_line, [], Some(I)),
        (stringify!(jabr_gc_poll), crate::gc::jabr_gc_poll as *const u8, vec![], None),
        f!(jabr_map_new, [], Some(I)),
        f!(jabr_map_copy, [I], Some(I)),
        f!(jabr_map_put, [I, I, I, I], None),
        f!(jabr_map_find, [I, I, I], Some(I)),
        f!(jabr_map_get, [I, I, I, I], Some(I)),
        f!(jabr_map_val, [I, I], Some(I)),
        f!(jabr_map_remove, [I, I, I], None),
        f!(jabr_map_keys, [I, I], Some(I)),
        f!(jabr_map_values, [I, I], Some(I)),
        f!(jabr_map_items, [I], Some(I)),
        f!(jabr_map_count_add, [I, I, I], None),
        f!(jabr_map_group_add, [I, I, I, I, I], None),
        f!(jabr_read_file, [I], Some(I)),
        f!(jabr_write_file, [I, I], Some(I)),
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
            (1418980313362273.25, "1418980313362273.2"),
            (5e-324, "5e-324"),
        ] {
            assert_eq!(py_repr(f), s);
        }
    }
}

// ---------- starting a program ----------

/// Run compiled code: on a thread with a large stack (for deep recursion), with the collector
/// scanning that thread's stack. Used by `jabr run` (JIT) and by built executables.
pub fn run_program(code: extern "C" fn()) {
    let handle = std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || {
            CALL_TOP.store(call_base(), std::sync::atomic::Ordering::Relaxed);
            // the collector scans this thread's stack from here down
            let top = 0usize;
            crate::gc::STACK_TOP.store(&top as *const usize as usize, std::sync::atomic::Ordering::Relaxed);
            std::hint::black_box(&top);
            code();
            crate::gc::report();
        })
        .expect("start program thread");
    let _ = handle.join();
    let _ = std::io::stdout().flush();
}

/// Entry point of an executable built ahead of time: `main` in the program's object file calls
/// this with the program's top-level function and its tables (see encode_tables).
#[no_mangle]
pub extern "C" fn jabr_rt_start(code: extern "C" fn(), tables: *const u8, len: usize) -> i32 {
    let _ = PROGRAM_ARGS.set(std::env::args().skip(1).collect());
    let bytes = unsafe { std::slice::from_raw_parts(tables, len) };
    let (messages, descs) = decode_tables(bytes);
    let _ = MESSAGES.set(messages);
    let _ = DESCS.set(descs);
    run_program(code);
    0
}

/// The runtime error messages and type descriptions, as bytes to embed in an object file.
pub fn encode_tables(messages: &[String], descs: &[ObjDesc]) -> Vec<u8> {
    fn num(out: &mut Vec<u8>, n: u64) {
        out.extend_from_slice(&n.to_le_bytes());
    }
    fn text(out: &mut Vec<u8>, s: &str) {
        num(out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    }
    let mut out = vec![];
    num(&mut out, messages.len() as u64);
    for m in messages {
        text(&mut out, m);
    }
    num(&mut out, descs.len() as u64);
    for d in descs {
        text(&mut out, &d.name);
        num(&mut out, d.style as u64);
        num(&mut out, d.variants.len() as u64);
        for (name, fields, field_descs) in &d.variants {
            text(&mut out, name);
            num(&mut out, fields.len() as u64);
            for f in fields {
                text(&mut out, f);
            }
            num(&mut out, field_descs.len() as u64);
            for fd in field_descs {
                num(&mut out, *fd as u64);
            }
        }
    }
    out
}

pub fn decode_tables(bytes: &[u8]) -> (Vec<String>, Vec<ObjDesc>) {
    let mut at = 0usize;
    fn take_text(bytes: &[u8], at: &mut usize) -> String {
        let n = u64::from_le_bytes(bytes[*at..*at + 8].try_into().unwrap()) as usize;
        *at += 8;
        let s = String::from_utf8_lossy(&bytes[*at..*at + n]).into_owned();
        *at += n;
        s
    }
    fn take_num(bytes: &[u8], at: &mut usize) -> u64 {
        let n = u64::from_le_bytes(bytes[*at..*at + 8].try_into().unwrap());
        *at += 8;
        n
    }
    let messages = (0..take_num(bytes, &mut at)).map(|_| take_text(bytes, &mut at)).collect();
    let mut descs = vec![];
    for _ in 0..take_num(bytes, &mut at) {
        let name = take_text(bytes, &mut at);
        let style = take_num(bytes, &mut at) as u8;
        let mut variants = vec![];
        for _ in 0..take_num(bytes, &mut at) {
            let vname = take_text(bytes, &mut at);
            let fields = (0..take_num(bytes, &mut at)).map(|_| take_text(bytes, &mut at)).collect();
            let field_descs = (0..take_num(bytes, &mut at)).map(|_| take_num(bytes, &mut at) as i64).collect();
            variants.push((vname, fields, field_descs));
        }
        descs.push(ObjDesc { name, style, variants });
    }
    (messages, descs)
}

#[cfg(test)]
mod table_tests {
    use super::*;

    #[test]
    fn tables_round_trip() {
        let messages = vec!["index \u{1} is out of range".to_string(), String::new(), "é ✓".to_string()];
        let descs = vec![
            ObjDesc { name: "Shape".into(), style: 0, variants: vec![("Circle".into(), vec!["r".into()], vec![2]), ("Dot".into(), vec![], vec![])] },
            ObjDesc { name: String::new(), style: 3, variants: vec![(String::new(), vec![], vec![4, -1, 1 << 40])] },
        ];
        let (m2, d2) = decode_tables(&encode_tables(&messages, &descs));
        assert_eq!(m2, messages);
        assert_eq!(d2.len(), 2);
        assert_eq!(d2[0].name, "Shape");
        assert_eq!(d2[0].variants, descs[0].variants);
        assert_eq!((d2[1].style, &d2[1].variants), (3, &descs[1].variants));
    }
}

// ---------- files, program arguments and environment ----------

/// What args() gives: set by `jabr run FILE ARGS...` or from an executable's command line.
pub static PROGRAM_ARGS: OnceLock<Vec<String>> = OnceLock::new();

#[no_mangle]
pub extern "C" fn jabr_append_file(path: i64, text: i64) -> i64 {
    use std::io::Write as _;
    let p = str_ref(path);
    let res = std::fs::OpenOptions::new().append(true).create(true).open(p).and_then(|mut f| f.write_all(str_ref(text).as_bytes()));
    match res {
        Ok(()) => boxed(0, 0),
        Err(e) => io_err(e, p),
    }
}

#[no_mangle]
pub extern "C" fn jabr_file_exists(path: i64) -> i8 {
    std::path::Path::new(str_ref(path)).exists() as i8
}

/// The names in a folder, sorted (as the interpreter's sorted(os.listdir(path))).
#[no_mangle]
pub extern "C" fn jabr_list_dir(path: i64) -> i64 {
    let p = str_ref(path);
    match std::fs::read_dir(p) {
        Ok(entries) => {
            let mut names: Vec<String> = entries.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            boxed(0, str_list(names) as u64)
        }
        Err(e) => io_err(e, p),
    }
}

#[no_mangle]
pub extern "C" fn jabr_args() -> i64 {
    str_list(PROGRAM_ARGS.get().cloned().unwrap_or_default())
}

#[no_mangle]
pub extern "C" fn jabr_env(name: i64) -> i64 {
    match std::env::var(str_ref(name)) {
        Ok(v) => boxed(0, make_str(v) as u64),
        Err(_) => 0,
    }
}

// ---------- JSON (the same rules and messages as jabr/jsonlib.py) ----------
//
// Json = JNull | JBool(value) | JNum(value) | JStr(value) | JList(items) | JObj(fields):
// objects with tags 0..5 and one field slot (the type's largest variant has one field).

const J_NULL: i64 = 0;
const J_BOOL: i64 = 1;
const J_NUM: i64 = 2;
const J_STR: i64 = 3;
const J_LIST: i64 = 4;
const J_OBJ: i64 = 5;

fn json_val(tag: i64, field: u64) -> u64 {
    let p = jabr_obj_new(tag, 1);
    unsafe { *(p as *mut u64).add(2) = field };
    p as u64
}

struct JsonParser {
    s: Vec<char>,
    i: usize,
}

type JResult<T> = Result<T, (String, usize)>;

impl JsonParser {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], ' ' | '\t' | '\n' | '\r') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }
    fn digit(&self) -> bool {
        matches!(self.peek(), Some(c) if c.is_ascii_digit())
    }
    fn starts(&self, word: &str) -> bool {
        let w: Vec<char> = word.chars().collect();
        self.s.len() >= self.i + w.len() && self.s[self.i..self.i + w.len()] == w[..]
    }
    fn value(&mut self) -> JResult<u64> {
        match self.peek() {
            Some('{') => return self.obj(),
            Some('[') => return self.arr(),
            Some('"') => {
                let s = self.string()?;
                return Ok(json_val(J_STR, make_str(s) as u64));
            }
            _ => {}
        }
        for (word, tag, v) in [("null", J_NULL, 0u64), ("true", J_BOOL, 1), ("false", J_BOOL, 0)] {
            if self.starts(word) {
                self.i += word.len();
                return Ok(json_val(tag, v));
            }
        }
        if self.peek() == Some('-') || self.digit() {
            let f = self.number()?;
            return Ok(json_val(J_NUM, f.to_bits()));
        }
        Err(("expected a value".into(), self.i))
    }
    fn digits(&mut self) -> JResult<()> {
        if !self.digit() {
            return Err(("expected a digit".into(), self.i));
        }
        while self.digit() {
            self.i += 1;
        }
        Ok(())
    }
    fn number(&mut self) -> JResult<f64> {
        let start = self.i;
        if self.peek() == Some('-') {
            self.i += 1;
        }
        if self.peek() == Some('0') {
            self.i += 1;
        } else {
            self.digits()?;
        }
        if self.peek() == Some('.') {
            self.i += 1;
            self.digits()?;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.i += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.i += 1;
            }
            self.digits()?;
        }
        let text: String = self.s[start..self.i].iter().collect();
        Ok(text.parse::<f64>().unwrap_or(f64::NAN))
    }
    fn hex4(&self, at: usize) -> JResult<u32> {
        let ok = at + 4 <= self.s.len() && self.s[at..at + 4].iter().all(|c| c.is_ascii_hexdigit());
        if !ok {
            return Err(("invalid \\u escape in a string".into(), at - 2));
        }
        let text: String = self.s[at..at + 4].iter().collect();
        Ok(u32::from_str_radix(&text, 16).unwrap())
    }
    fn string(&mut self) -> JResult<String> {
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        loop {
            let Some(c) = self.peek() else { return Err(("unterminated string".into(), start)) };
            if c == '"' {
                self.i += 1;
                return Ok(out);
            }
            if (c as u32) < 0x20 {
                return Err(("control character in a string".into(), self.i));
            }
            if c == '\\' {
                let e = self.s.get(self.i + 1).copied();
                let simple = match e {
                    Some('"') => Some('"'),
                    Some('\\') => Some('\\'),
                    Some('/') => Some('/'),
                    Some('b') => Some('\u{8}'),
                    Some('f') => Some('\u{c}'),
                    Some('n') => Some('\n'),
                    Some('r') => Some('\r'),
                    Some('t') => Some('\t'),
                    _ => None,
                };
                if let Some(ch) = simple {
                    out.push(ch);
                    self.i += 2;
                } else if e == Some('u') {
                    let mut code = self.hex4(self.i + 2)?;
                    self.i += 6;
                    if (0xD800..0xDC00).contains(&code) && self.starts("\\u") {
                        let low = self.hex4(self.i + 2)?;
                        if (0xDC00..0xE000).contains(&low) {
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            self.i += 6;
                        }
                    }
                    out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                } else {
                    return Err(("invalid escape in a string".into(), self.i));
                }
                continue;
            }
            out.push(c);
            self.i += 1;
        }
    }
    fn arr(&mut self) -> JResult<u64> {
        self.i += 1;
        let mut items = vec![];
        self.ws();
        if self.peek() == Some(']') {
            self.i += 1;
            return Ok(json_val(J_LIST, make_list(items) as u64));
        }
        loop {
            self.ws();
            items.push(self.value()?);
            self.ws();
            match self.peek() {
                Some(',') => self.i += 1,
                Some(']') => {
                    self.i += 1;
                    return Ok(json_val(J_LIST, make_list(items) as u64));
                }
                _ => return Err(("expected ',' or ']'".into(), self.i)),
            }
        }
    }
    fn obj(&mut self) -> JResult<u64> {
        self.i += 1;
        let m = jabr_map_new();
        self.ws();
        if self.peek() == Some('}') {
            self.i += 1;
            return Ok(json_val(J_OBJ, m as u64));
        }
        loop {
            self.ws();
            if self.peek() != Some('"') {
                return Err(("expected a string key".into(), self.i));
            }
            let key = self.string()?;
            self.ws();
            if self.peek() != Some(':') {
                return Err(("expected ':'".into(), self.i));
            }
            self.i += 1;
            self.ws();
            let v = self.value()?;
            jabr_map_put(m, make_str(key) as u64, v, 4); // a repeated key keeps its place
            self.ws();
            match self.peek() {
                Some(',') => self.i += 1,
                Some('}') => {
                    self.i += 1;
                    return Ok(json_val(J_OBJ, m as u64));
                }
                _ => return Err(("expected ',' or '}'".into(), self.i)),
            }
        }
    }
}

/// parse_json(text): Ok(Json), or Err(BadJson(msg, pos)) with pos counting characters.
#[no_mangle]
pub extern "C" fn jabr_parse_json(text: i64) -> i64 {
    let mut p = JsonParser { s: str_ref(text).chars().collect(), i: 0 };
    p.ws();
    let r = p.value().and_then(|v| {
        p.ws();
        if p.i < p.s.len() {
            Err(("extra text after the JSON value".into(), p.i))
        } else {
            Ok(v)
        }
    });
    match r {
        Ok(v) => boxed(0, v),
        Err((msg, pos)) => {
            let e = jabr_obj_new(0, 2);
            unsafe {
                *(e as *mut u64).add(2) = make_str(msg) as u64;
                *(e as *mut u64).add(3) = pos as u64;
            }
            boxed(1, e as u64)
        }
    }
}

fn json_quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_dump(v: u64, out: &mut String) {
    let f = unsafe { *(v as *const u64).add(2) };
    match obj_tag(v) as i64 {
        J_NULL => out.push_str("null"),
        J_BOOL => out.push_str(if f != 0 { "true" } else { "false" }),
        J_NUM => {
            let x = f64::from_bits(f);
            if !x.is_finite() {
                out.push_str("null"); // JSON has no NaN or infinity
            } else if x == x.trunc() && x.abs() < 1e16 {
                out.push_str(&(x as i64).to_string());
            } else {
                out.push_str(&py_repr(x));
            }
        }
        J_STR => json_quote(str_ref(f as i64), out),
        J_LIST => {
            out.push('[');
            for (i, x) in list_items(f as i64).iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_dump(*x, out);
            }
            out.push(']');
        }
        _ => {
            let m = map_ref(f as i64);
            out.push('{');
            for (i, (k, x)) in m.keys.iter().zip(&m.vals).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_quote(str_ref(*k as i64), out);
                out.push(':');
                json_dump(*x, out);
            }
            out.push('}');
        }
    }
}

/// to_json(j): compact JSON text, keys in their order.
#[no_mangle]
pub extern "C" fn jabr_to_json(v: i64) -> i64 {
    let mut out = String::new();
    json_dump(v as u64, &mut out);
    make_str(out)
}

/// json_get(j, key): a field of a JSON object, or JNull when it's missing or j isn't an object.
#[no_mangle]
pub extern "C" fn jabr_json_get(v: i64, key: i64) -> i64 {
    if obj_tag(v as u64) as i64 == J_OBJ {
        let m = unsafe { *(v as *const u64).add(2) } as i64;
        let i = jabr_map_find(m, key as u64, 4);
        if i >= 0 {
            return map_ref(m).vals[i as usize] as i64;
        }
    }
    json_val(J_NULL, 0) as i64
}

// ---------- HTTP (WinHTTP, part of Windows) ----------

fn http_err(tag: i64, a: u64, b: Option<u64>) -> i64 {
    let e = jabr_obj_new(tag, 2);
    unsafe {
        *(e as *mut u64).add(2) = a;
        *(e as *mut u64).add(3) = b.unwrap_or(0);
    }
    boxed(1, e as u64)
}

/// Ok(body) for a 2xx/3xx reply (redirects are followed), Err(HttpStatus(code, body)) for
/// 4xx/5xx, Err(HttpFailed(msg)) when there's no reply.
fn http(method: &str, url: &str, body: Option<&str>) -> i64 {
    match winhttp::request(method, url, body) {
        Ok((code, text)) if code < 400 => boxed(0, make_str(text) as u64),
        Ok((code, text)) => http_err(1, code as u64, Some(make_str(text) as u64)),
        Err(msg) => http_err(0, make_str(msg) as u64, None),
    }
}

#[no_mangle]
pub extern "C" fn jabr_http_get(url: i64) -> i64 {
    http("GET", str_ref(url), None)
}

#[no_mangle]
pub extern "C" fn jabr_http_post(url: i64, body: i64) -> i64 {
    http("POST", str_ref(url), Some(str_ref(body)))
}

#[cfg(windows)]
mod winhttp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    type H = *mut c_void;

    #[repr(C)]
    struct UrlComponents {
        size: u32,
        scheme: *mut u16,
        scheme_len: u32,
        n_scheme: i32,
        host: *mut u16,
        host_len: u32,
        port: u16,
        user: *mut u16,
        user_len: u32,
        password: *mut u16,
        password_len: u32,
        path: *mut u16,
        path_len: u32,
        extra: *mut u16,
        extra_len: u32,
    }

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> H;
        fn WinHttpCrackUrl(url: *const u16, len: u32, flags: u32, c: *mut UrlComponents) -> i32;
        fn WinHttpConnect(s: H, host: *const u16, port: u16, reserved: u32) -> H;
        fn WinHttpOpenRequest(c: H, verb: *const u16, path: *const u16, version: *const u16, referrer: *const u16, accept: *const *const u16, flags: u32) -> H;
        fn WinHttpSetTimeouts(h: H, resolve: i32, connect: i32, send: i32, receive: i32) -> i32;
        fn WinHttpSendRequest(r: H, headers: *const u16, headers_len: u32, body: *const c_void, body_len: u32, total: u32, ctx: usize) -> i32;
        fn WinHttpReceiveResponse(r: H, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(r: H, level: u32, name: *const u16, buf: *mut c_void, len: *mut u32, index: *mut u32) -> i32;
        fn WinHttpReadData(r: H, buf: *mut c_void, n: u32, read: *mut u32) -> i32;
        fn WinHttpCloseHandle(h: H) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLastError() -> u32;
    }

    const ACCESS_AUTOMATIC_PROXY: u32 = 4;
    const FLAG_SECURE: u32 = 0x0080_0000;
    const SCHEME_HTTPS: i32 = 2;
    const QUERY_STATUS_CODE: u32 = 19;
    const QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn failed(what: &str) -> String {
        let code = unsafe { GetLastError() };
        let reason = match code {
            12002 => "the request timed out",
            12005 => "the URL is not valid",
            12006 => "the URL scheme must be http or https",
            12007 => "the server name could not be resolved",
            12029 => "could not connect to the server",
            12030 => "the connection was closed",
            12175 => "a secure connection could not be made",
            _ => "",
        };
        if reason.is_empty() {
            format!("{} failed (WinHTTP error {})", what, code)
        } else {
            reason.to_string()
        }
    }

    struct Handle(H);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    pub fn request(method: &str, url: &str, body: Option<&str>) -> Result<(u32, String), String> {
        unsafe {
            let wurl = wide(url);
            let mut c: UrlComponents = std::mem::zeroed();
            c.size = std::mem::size_of::<UrlComponents>() as u32;
            c.scheme_len = u32::MAX;
            c.host_len = u32::MAX;
            c.path_len = u32::MAX;
            c.extra_len = u32::MAX;
            if WinHttpCrackUrl(wurl.as_ptr(), 0, 0, &mut c) == 0 {
                return Err(failed("reading the URL"));
            }
            let host = String::from_utf16_lossy(std::slice::from_raw_parts(c.host, c.host_len as usize));
            let mut path = String::from_utf16_lossy(std::slice::from_raw_parts(c.path, c.path_len as usize));
            if c.extra_len > 0 {
                path.push_str(&String::from_utf16_lossy(std::slice::from_raw_parts(c.extra, c.extra_len as usize)));
            }
            let session = Handle(WinHttpOpen(wide("jabr").as_ptr(), ACCESS_AUTOMATIC_PROXY, null(), null(), 0));
            if session.0.is_null() {
                return Err(failed("starting HTTP"));
            }
            WinHttpSetTimeouts(session.0, 30_000, 30_000, 30_000, 30_000);
            let conn = Handle(WinHttpConnect(session.0, wide(&host).as_ptr(), c.port, 0));
            if conn.0.is_null() {
                return Err(failed("connecting"));
            }
            let flags = if c.n_scheme == SCHEME_HTTPS { FLAG_SECURE } else { 0 };
            let req = Handle(WinHttpOpenRequest(conn.0, wide(method).as_ptr(), wide(&path).as_ptr(), null(), null(), null(), flags));
            if req.0.is_null() {
                return Err(failed("opening the request"));
            }
            let headers = wide("Content-Type: application/json\r\n");
            let (hp, hl) = if body.is_some() { (headers.as_ptr(), u32::MAX) } else { (null(), 0) };
            let bytes = body.map(|b| b.as_bytes().to_vec()).unwrap_or_default();
            if WinHttpSendRequest(req.0, hp, hl, bytes.as_ptr() as *const c_void, bytes.len() as u32, bytes.len() as u32, 0) == 0 {
                return Err(failed("sending the request"));
            }
            if WinHttpReceiveResponse(req.0, null_mut()) == 0 {
                return Err(failed("reading the response"));
            }
            let mut code: u32 = 0;
            let mut len = 4u32;
            WinHttpQueryHeaders(req.0, QUERY_STATUS_CODE | QUERY_FLAG_NUMBER, null(), &mut code as *mut u32 as *mut c_void, &mut len, null_mut());
            let mut data = vec![];
            let mut buf = vec![0u8; 16384];
            loop {
                let mut got = 0u32;
                if WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut got) == 0 {
                    return Err(failed("reading the response"));
                }
                if got == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..got as usize]);
            }
            Ok((code, String::from_utf8_lossy(&data).into_owned()))
        }
    }
}

#[cfg(not(windows))]
mod winhttp {
    pub fn request(_method: &str, _url: &str, _body: Option<&str>) -> Result<(u32, String), String> {
        Err("http_get and http_post are only native on Windows so far".into())
    }
}

// ---------- tests ----------

/// The marker line a test program prints for `jabr test` (which runs each test in a child
/// process, so a runtime error in one test doesn't stop the others).
pub const TEST_MARK: &str = "\u{1}JABR_TEST ";

/// The result of a test's last line. For `a == b`: ok, and both values with their type
/// descriptors (to show them when they differ); for a bool line: ok and zeros.
#[no_mangle]
pub extern "C" fn jabr_test_result(ok: i8, left: u64, left_d: i64, right: u64, right_d: i64) {
    let line = if ok != 0 {
        "PASS".to_string()
    } else if left_d == 0 {
        "FAIL the last expression was false, expected true".to_string()
    } else {
        let (mut l, mut r) = (String::new(), String::new());
        show_bits(left, left_d, true, &mut l);
        show_bits(right, right_d, true, &mut r);
        format!("FAIL expected {}, got {}", r, l)
    };
    let mut out = std::io::stdout();
    let _ = writeln!(out, "\n{}{}", TEST_MARK, line.replace('\n', "\\n"));
    let _ = out.flush();
}
