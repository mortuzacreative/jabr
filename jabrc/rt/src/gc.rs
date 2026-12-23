//! A conservative mark-and-sweep garbage collector for native Jabr programs.
//!
//! Every string, list, object (record, sum type, tuple, optional box, result) and map is
//! registered here when it's created. A collection happens only at a safe point compiled
//! into the program (function calls and loop heads), never inside a runtime function, so
//! every live value is somewhere in the program's own stack frames or registers. The
//! collector:
//!   1. saves the callee-saved registers onto the stack,
//!   2. treats every word on the program thread's stack that equals a registered object's
//!      address as a root (plus the interned string literals),
//!   3. follows list items, object fields and map entries the same way, and
//!   4. frees every registered object it didn't reach.
//! A word that only looks like a pointer keeps an object alive (a small leak), never the
//! other way round, so a value in use is never freed.
//!
//! JABR_GC_STRESS=1 collects at every safe point (for testing), JABR_GC_OFF=1 never collects
//! (for comparison), and JABR_GC_STATS=1 prints statistics at the end of the run.

use std::cell::RefCell;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

/// Set to 1 when a collection is due; compiled code checks it at every safe point.
#[export_name = "jabr_gc_flag"]
pub static GC_FLAG: AtomicI64 = AtomicI64::new(0);

/// Address near the top of the program thread's stack (set when the program starts).
pub static STACK_TOP: AtomicUsize = AtomicUsize::new(0);

/// The top-level variables that functions use, 8 bytes each (set when the program starts).
static GLOBALS: AtomicUsize = AtomicUsize::new(0);
static GLOBALS_LEN: AtomicUsize = AtomicUsize::new(0);

#[no_mangle]
pub extern "C" fn jabr_set_globals(at: i64, n: i64) {
    GLOBALS.store(at as usize, Ordering::Relaxed);
    GLOBALS_LEN.store(n as usize, Ordering::Relaxed);
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Str,
    List,
    Obj,
    Map,
}

const MIN_THRESHOLD: usize = 64 << 20; // collect after 64 MB of new allocations at the earliest

struct Heap {
    /// Every object: (address, kind, size). Appending is cheap; a collection sorts it once
    /// and finds candidate pointers by binary search.
    objs: Vec<(usize, Kind, usize)>,
    since_last: usize,
    threshold: usize,
    stress: bool,
    off: bool,
    collections: usize,
    freed: usize,
    peak_live: usize,
    allocated: usize,
}

thread_local! {
    static HEAP: RefCell<Heap> = RefCell::new(Heap {
        objs: Vec::new(),
        since_last: 0,
        threshold: MIN_THRESHOLD,
        stress: std::env::var("JABR_GC_STRESS").map_or(false, |v| v == "1"),
        off: std::env::var("JABR_GC_OFF").map_or(false, |v| v == "1"),
        collections: 0,
        freed: 0,
        peak_live: 0,
        allocated: 0,
    });
}

/// Record a new object. Asks for a collection at the next safe point when enough is allocated.
pub fn register(p: i64, kind: Kind, bytes: usize) {
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        h.objs.push((p as usize, kind, bytes));
        h.since_last += bytes;
        h.allocated += bytes;
        if !h.off && (h.stress || h.since_last >= h.threshold) {
            GC_FLAG.store(1, Ordering::Relaxed);
        }
    });
}

/// Called from a safe point in compiled code when GC_FLAG is set.
#[no_mangle]
pub extern "C" fn jabr_gc_poll() {
    GC_FLAG.store(0, Ordering::Relaxed);
    crate::rt::prop_check_stop(); // a property-test call that ran too long stops here
    collect_with_registers();
}

/// Save the callee-saved registers on the stack, then collect: a value the program keeps
/// in one of those registers is then on the stack too, where the scan finds it.
#[inline(never)]
fn collect_with_registers() {
    let mut regs = [0usize; 8];
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::asm!(
            "mov [{p}], rbx",
            "mov [{p} + 8], rbp",
            "mov [{p} + 16], rdi",
            "mov [{p} + 24], rsi",
            "mov [{p} + 32], r12",
            "mov [{p} + 40], r13",
            "mov [{p} + 48], r14",
            "mov [{p} + 56], r15",
            p = in(reg) regs.as_mut_ptr(),
        );
    }
    std::hint::black_box(&regs);
    collect();
    std::hint::black_box(&regs);
}

#[inline(never)]
fn collect() {
    let here = 0usize;
    let low = &here as *const usize as usize;
    let high = STACK_TOP.load(Ordering::Relaxed);
    HEAP.with(|h| {
        let mut h = h.borrow_mut();
        h.objs.sort_unstable_by_key(|o| o.0);
        let n = h.objs.len();
        let mut marked = vec![false; n];
        let mut work: Vec<usize> = vec![];
        let objs = &h.objs;
        let (lo, hi) = (objs.first().map_or(1, |o| o.0), objs.last().map_or(0, |o| o.0));
        let consider = |w: usize, marked: &mut Vec<bool>, work: &mut Vec<usize>| {
            if w < lo || w > hi || w & 7 != 0 {
                return; // can't be an object's address: most words are small numbers
            }
            if let Ok(i) = objs.binary_search_by_key(&w, |o| o.0) {
                if !marked[i] {
                    marked[i] = true;
                    work.push(i);
                }
            }
        };
        // roots: the program's stack (and the registers saved on it)
        if high > low {
            let mut a = low & !7;
            while a < high {
                let w = unsafe { std::ptr::read_volatile(a as *const usize) };
                consider(w, &mut marked, &mut work);
                a += 8;
            }
        }
        // roots: top-level variables that functions use
        let (at, n) = (GLOBALS.load(Ordering::Relaxed), GLOBALS_LEN.load(Ordering::Relaxed));
        for i in 0..n {
            let w = unsafe { std::ptr::read_volatile((at as *const usize).add(i)) };
            consider(w, &mut marked, &mut work);
        }
        // roots: interned string literals
        for w in crate::rt::interned() {
            consider(w as usize, &mut marked, &mut work);
        }
        // follow what reachable objects refer to
        while let Some(i) = work.pop() {
            let (p, kind, _) = objs[i];
            crate::rt::each_child(p as i64, kind, &mut |w| consider(w as usize, &mut marked, &mut work));
        }
        // free the rest
        let mut kept = Vec::with_capacity(n);
        let mut live = 0;
        let mut freed = 0;
        for (i, o) in h.objs.drain(..).enumerate() {
            if marked[i] {
                live += o.2;
                kept.push(o);
            } else {
                unsafe { crate::rt::free(o.0 as i64, o.1) };
                freed += 1;
            }
        }
        h.objs = kept;
        h.collections += 1;
        h.freed += freed;
        h.peak_live = h.peak_live.max(live + h.since_last);
        h.since_last = 0;
        h.threshold = MIN_THRESHOLD.max(live * 2);
    });
}

/// "gc: ..." statistics, when JABR_GC_STATS=1.
pub fn report() {
    if std::env::var("JABR_GC_STATS").map_or(true, |v| v != "1") {
        return;
    }
    HEAP.with(|h| {
        let h = h.borrow();
        let live: usize = h.objs.iter().map(|o| o.2).sum();
        eprintln!(
            "gc: {} MB allocated in total, {} collections, {} objects freed, {} objects live ({} KB), peak live about {} MB",
            h.allocated >> 20,
            h.collections,
            h.freed,
            h.objs.len(),
            live / 1024,
            h.peak_live.max(live + h.since_last) >> 20
        );
    });
}
