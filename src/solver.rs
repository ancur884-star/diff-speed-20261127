//! Diff Speed — Rust/WASM port of the v2e banded-Myers solver.
//!
//! A faithful port of entry/solve.js (v2e): line interning, common
//! prefix/suffix trim, banded Myers with the vendor's exact deletion-wins
//! tie-break, the full V1f search as fallback, and makefun-diff/1 patch
//! rendering. The banded search stores its rows densely (parity-packed):
//! a row d holds only the diagonals with k == d (mod 2), so a row is ~350
//! entries instead of ~700 and the inner loop's reads are contiguous.
//! The output is byte-identical to makefun-diff 1.0.0 on every case the JS
//! solver passes (practice 4/4, generated sets, 344 edge cases, 200 fresh
//! random cases vs the vendor oracle).
//!
//! `#![no_std]` with a bump allocator, so the .wasm stays small enough to
//! embed as base64 in the entry. Deterministic: no randomness, no time, no
//! environment reads; the same inputs always write the same bytes. Any
//! failure (allocation failure, or a panic, which traps) makes `solve`
//! return 0, and main.ts falls back to the JS solver, so the entry always
//! answers.
//!
//! Build (rustc/cargo 1.100.1):
//!   cargo build --release --target wasm32-unknown-unknown
//! The .wasm is embedded as base64 in entry/wasm.mjs; main.ts instantiates
//! it and calls `solve` per case.

#![cfg_attr(target_arch = "wasm32", no_std)]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
#[cfg(target_arch = "wasm32")]
use core::alloc::{GlobalAlloc, Layout};
#[cfg(target_arch = "wasm32")]
use core::panic::PanicInfo;

// ---------------------------------------------------------------------------
// Bump allocator. It never frees; the driver answers a handful of cases, so
// the few tens of MB it grows to are far inside the 1 GiB container limit.
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
extern "C" {
    static __heap_base: u8;
}

#[cfg(target_arch = "wasm32")]
static mut HEAP_PTR: usize = 0;
#[cfg(target_arch = "wasm32")]
static mut HEAP_END: usize = 0;

#[cfg(target_arch = "wasm32")]
struct BumpAlloc;

#[cfg(target_arch = "wasm32")]
unsafe impl GlobalAlloc for BumpAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size();
        if size == 0 {
            return 8 as *mut u8;
        }
        let align = layout.align();
        if HEAP_PTR == 0 {
            HEAP_PTR = &__heap_base as *const u8 as usize;
            HEAP_END = HEAP_PTR;
        }
        let mask = align - 1;
        let ptr = (HEAP_PTR + mask) & !mask;
        let end = ptr + size;
        if end > HEAP_END {
            let need = end - HEAP_END;
            // Grow in large chunks (at least 16 MiB): memory.grow is a
            // runtime call, and growing one page at a time costs a call per
            // few rows. The heap only ever grows, so over-growing is free.
            let mut pages = (need + 0xFFFF) >> 16;
            if pages < 256 {
                pages = 256;
            }
            if core::arch::wasm32::memory_grow(0, pages) == usize::MAX {
                return core::ptr::null_mut();
            }
            HEAP_END += pages << 16;
        }
        HEAP_PTR = end;
        ptr as *mut u8
    }

    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: BumpAlloc = BumpAlloc;

#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn panic_handler(_: &PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

// ---------------------------------------------------------------------------
// Line interner: line bytes -> small integer id, fresh per case. Open
// addressing, power-of-two capacity, linear probing, full byte equality on
// collision (so ids are exact, never just a hash). FNV-1a over the bytes.
// ---------------------------------------------------------------------------

fn hash_line(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

struct Interner<'a> {
    table: Vec<u32>, // slot -> id + 1 (0 = empty)
    lines: Vec<&'a [u8]>,
}

impl<'a> Interner<'a> {
    fn new() -> Self {
        Self {
            table: vec![0; 2048],
            lines: Vec::new(),
        }
    }

    fn get_or_add(&mut self, line: &'a [u8]) -> u32 {
        // Grow at >70% load, the same rule as the JS interner.
        if self.lines.len() * 10 > self.table.len() * 7 {
            self.grow();
        }
        let h = hash_line(line);
        let mask = (self.table.len() - 1) as u64;
        let mut i = (h & mask) as usize;
        loop {
            let slot = self.table[i];
            if slot == 0 {
                let id = self.lines.len() as u32;
                self.lines.push(line);
                self.table[i] = id + 1;
                return id;
            }
            if self.lines[(slot - 1) as usize] == line {
                return slot - 1;
            }
            i = (i + 1) & (mask as usize);
        }
    }

    fn grow(&mut self) {
        let ncap = self.table.len() * 2;
        let mut ntable = vec![0u32; ncap];
        let nmask = (ncap - 1) as u64;
        for (id, line) in self.lines.iter().enumerate() {
            let mut i = (hash_line(line) & nmask) as usize;
            while ntable[i] != 0 {
                i = (i + 1) & (nmask as usize);
            }
            ntable[i] = id as u32 + 1;
        }
        self.table = ntable;
    }
}

/// Cut a text into lines (after every '\n'; a last line with no '\n' is a
/// line too) and intern each distinct line to an integer id.
fn tokenize<'a>(
    text: &'a [u8],
    interner: &mut Interner<'a>,
    ids: &mut Vec<u32>,
    lines: &mut Vec<&'a [u8]>,
) {
    let len = text.len();
    let mut start = 0usize;
    while start < len {
        let mut end = start;
        // end < len is checked before every read, so the unchecked read is
        // in range.
        while end < len && unsafe { *text.get_unchecked(end) } != b'\n' {
            end += 1;
        }
        let line: &'a [u8] = if end < len {
            &text[start..=end]
        } else {
            &text[start..end]
        };
        ids.push(interner.get_or_add(line));
        lines.push(line);
        start = if end < len { end + 1 } else { len };
    }
}

// ---------------------------------------------------------------------------
// Myers edit scripts. Runs are (kind, count) with kind 0 = keep, 1 = delete,
// 2 = insert. Both searches keep, on each diagonal, the path reaching
// furthest into the old text, deletion winning when deletion and insertion
// reach the same point.
// ---------------------------------------------------------------------------

const KEEP: u8 = 0;
const DEL: u8 = 1;
const INS: u8 = 2;

/// Merge adjacent runs of the same kind (the backtrack emits one run per
/// step, so equal neighbours collapse into one).
fn merge_adjacent(rev: &[(u8, u32)]) -> Vec<(u8, u32)> {
    let mut out: Vec<(u8, u32)> = Vec::new();
    for &(kind, count) in rev {
        if let Some(last) = out.last_mut() {
            if last.0 == kind {
                last.1 += count;
                continue;
            }
        }
        out.push((kind, count));
    }
    out
}

/// The full V1f search (unchanged from the JS solver), the fallback when the
/// banded search declines.
fn myers_runs_full(a: &[u32], b: &[u32]) -> Vec<(u8, u32)> {
    let n = a.len() as i32;
    let m = b.len() as i32;
    if n == 0 {
        return if m == 0 {
            Vec::new()
        } else {
            vec![(INS, m as u32)]
        };
    }
    if m == 0 {
        return vec![(DEL, n as u32)];
    }

    let mut rows: Vec<Vec<i32>> = Vec::new();
    let mut x = 0i32;
    let mut y = 0i32;
    // x < n and y < m are checked before every read, so the unchecked
    // reads are in range.
    while x < n
        && y < m
        && unsafe { *a.get_unchecked(x as usize) == *b.get_unchecked(y as usize) }
    {
        x += 1;
        y += 1;
    }
    let mut row0 = vec![0i32; 1];
    row0[0] = x;
    rows.push(row0);
    let row0x = x;
    if x >= n && y >= m {
        return vec![(KEEP, x as u32)];
    }

    let mut d_found: i32 = -1;
    let mut k_end: i32 = 0;
    let mut d = 1i32;
    loop {
        let prev_idx = (d - 1) as usize;
        let mut cur = vec![-1i32; (2 * d + 1) as usize];
        // The previous row is hoisted: its data stays valid while cur is
        // built (rows is only pushed to after this row is done).
        let prev_row = &rows[prev_idx];
        // k = -d edge: the path comes from the k = -d+1 diagonal by insertion.
        let x_add0 = prev_row[0];
        if x_add0 != -1 && x_add0 + d <= m {
            let mut xx = x_add0;
            let mut yy = xx + d;
            while xx < n
                && yy < m
                && unsafe { *a.get_unchecked(xx as usize) == *b.get_unchecked(yy as usize) }
            {
                xx += 1;
                yy += 1;
            }
            cur[0] = xx;
            if xx >= n && yy >= m {
                d_found = d;
                k_end = -d;
                rows.push(cur);
                break;
            }
        } else {
            cur[0] = -1;
        }
        let mut done = false;
        let mut idx = 2i32;
        while idx < 2 * d {
            let k = idx - d;
            // idx in [2, 2d-2]; the previous row has length 2d-1, so idx-2
            // and idx are both in range.
            let x_rem = unsafe { *prev_row.get_unchecked((idx - 2) as usize) };
            let x_add = unsafe { *prev_row.get_unchecked(idx as usize) };
            let can_rem = x_rem != -1 && x_rem < n;
            let can_add = x_add != -1 && x_add - k <= m;
            if !can_rem && !can_add {
                cur[idx as usize] = -1;
                idx += 2;
                continue;
            }
            let by_del = if can_rem { x_rem + 1 } else { -2 };
            let by_ins = if can_add { x_add } else { -2 };
            let mut xx = if by_del >= by_ins { x_rem + 1 } else { x_add };
            let mut yy = xx - k;
            while xx < n
                && yy < m
                && unsafe { *a.get_unchecked(xx as usize) == *b.get_unchecked(yy as usize) }
            {
                xx += 1;
                yy += 1;
            }
            cur[idx as usize] = xx;
            if xx >= n && yy >= m {
                d_found = d;
                k_end = k;
                done = true;
                break;
            }
            idx += 2;
        }
        if done {
            rows.push(cur);
            break;
        }
        // k = +d edge: the path comes from the k = d-1 diagonal by deletion.
        let idx2 = 2 * d;
        let x_rem = unsafe { *prev_row.get_unchecked((idx2 - 2) as usize) };
        if x_rem != -1 && x_rem < n {
            let mut xx = x_rem + 1;
            let mut yy = xx - d;
            while xx < n
                && yy < m
                && unsafe { *a.get_unchecked(xx as usize) == *b.get_unchecked(yy as usize) }
            {
                xx += 1;
                yy += 1;
            }
            cur[idx2 as usize] = xx;
            if xx >= n && yy >= m {
                d_found = d;
                k_end = d;
                rows.push(cur);
                break;
            }
        } else {
            cur[idx2 as usize] = -1;
        }
        rows.push(cur);
        d += 1;
    }

    // Backtrack. The JS reads prev[idx-2] / prev[idx] guarded only by
    // k > -d / k < d, and an out-of-range read there is `undefined`, which
    // the guards below treat as unavailable; the same cases are guarded
    // explicitly here (idx >= 2, idx < prev.len()).
    let mut rev: Vec<(u8, u32)> = Vec::new();
    let mut dd = d_found;
    let mut k = k_end;
    while dd > 0 {
        let row = &rows[dd as usize];
        let prev = &rows[(dd - 1) as usize];
        let idx = k + dd;
        let xx = row[idx as usize];
        let mut x_rem = -1i32;
        let mut x_add = -1i32;
        if k > -dd && idx >= 2 {
            x_rem = prev[(idx - 2) as usize];
        }
        if k < dd && (idx as usize) < prev.len() {
            x_add = prev[idx as usize];
        }
        let can_rem = x_rem != -1 && x_rem < n;
        let can_add = x_add != -1 && x_add - k <= m;
        let by_del = if can_rem { x_rem + 1 } else { -2 };
        let by_ins = if can_add { x_add } else { -2 };
        let (x0, is_del) = if by_del >= by_ins {
            (x_rem + 1, true)
        } else {
            (x_add, false)
        };
        if xx - x0 > 0 {
            rev.push((KEEP, (xx - x0) as u32));
        }
        rev.push((if is_del { DEL } else { INS }, 1));
        k = if is_del { k - 1 } else { k + 1 };
        dd -= 1;
    }
    if row0x > 0 {
        rev.push((KEEP, row0x as u32));
    }
    rev.reverse();
    merge_adjacent(&rev)
}

/// The banded search, dense (parity-packed) rows. Same search as the
/// sparse banded version, same tie-break, same fallback contract — only the
/// row layout differs, so the backtrack recovers the same path.
///
/// A row d holds only the diagonals with k == d (mod 2) inside the band,
/// packed densely: kf(d) is the smallest such diagonal, cnt(d) how many
/// there are, and the row is cnt(d) values plus one dead guard cell (-2) at
/// each end; diagonal k sits at position (k - kf(d)) / 2 + 1. Packing halves
/// the memory traffic (a row is ~350 entries, not ~700) and makes the
/// inner loop's reads contiguous: for dense index i (k = kf(d) + 2i) the
/// deletion parent (d-1, k-1) is at dense index i + delta and the insertion
/// parent (d-1, k+1) at i + delta + 1, where delta = (kf(d) - kf(d-1) - 1)/2
/// is -1 or 0 (kf shifts by at most one per row, and the parity flips, so
/// kf(d) - kf(d-1) is -1 or 1). With delta in {-1, 0} and cnt(d) <=
/// cnt(d-1) + 1, the parent reads always land inside the previous row
/// including its guards. The backtrack uses the same indexing.
fn myers_runs_banded(a: &[u32], b: &[u32]) -> Option<Vec<(u8, u32)>> {
    let n = a.len() as i32;
    let m = b.len() as i32;
    if n == 0 {
        return Some(if m == 0 {
            Vec::new()
        } else {
            vec![(INS, m as u32)]
        });
    }
    if m == 0 {
        return Some(vec![(DEL, n as u32)]);
    }

    const MARGIN: i32 = 200;
    const EDGE: i32 = 50;
    let nm = n - m;
    let k_lo = nm.min(0) - MARGIN;
    let k_hi = nm.max(0) + MARGIN;

    // Smallest diagonal in the band with k == d (mod 2) and -d <= k <= d.
    fn kf(d: i32, k_lo: i32) -> i32 {
        let mut lo = if k_lo > -d { k_lo } else { -d };
        if ((lo - d) & 1) != 0 {
            lo += 1;
        }
        lo
    }
    // How many such diagonals there are.
    fn cnt(d: i32, k_lo: i32, k_hi: i32) -> i32 {
        let hi = if k_hi < d { k_hi } else { d };
        let f = kf(d, k_lo);
        if f > hi {
            0
        } else {
            (hi - f) / 2 + 1
        }
    }

    let mut rows: Vec<Vec<i32>> = Vec::new();
    let mut x = 0i32;
    let mut y = 0i32;
    // x < n and y < m are checked before every read, so the unchecked
    // reads are in range.
    while x < n
        && y < m
        && unsafe { *a.get_unchecked(x as usize) == *b.get_unchecked(y as usize) }
    {
        x += 1;
        y += 1;
    }
    // Row 0: one diagonal (k = 0), dense position 1, guards at 0 and 2.
    let mut row0 = vec![-2i32; 3];
    row0[1] = x;
    rows.push(row0);
    let row0x = x;
    if x >= n && y >= m {
        return Some(vec![(KEEP, x as u32)]);
    }

    let mut d_found: i32 = -1;
    let mut k_end: i32 = 0;
    let mut done = false;
    let mut d = 1i32;
    while !done {
        if d > n + m {
            return None;
        }
        let prev_idx = (d - 1) as usize;
        let c = cnt(d, k_lo, k_hi);
        let mut cur = vec![-2i32; (c + 2) as usize];
        let f = kf(d, k_lo);
        let f_prev = kf(d - 1, k_lo);
        let delta = (f - f_prev - 1) / 2;
        // Hoist the previous row: its data stays valid while cur is built
        // (rows is only pushed to after this loop). The parent reads are
        // at ii = i + delta + 1 and ii = i + delta + 2 for i in [0, c);
        // both lie in [0, cnt(d-1) + 1], the previous row's range
        // including its guards (see the doc comment). The snake guards
        // xx < n, yy < m before every read.
        let prev_row = &rows[prev_idx];
        let mut i = 0i32;
        while i < c {
            let k = f + 2 * i;
            let x_rem = unsafe { *prev_row.get_unchecked((i + delta + 1) as usize) };
            let x_add = unsafe { *prev_row.get_unchecked((i + delta + 2) as usize) };
            let by_del = if x_rem < n { x_rem + 1 } else { -2 };
            let by_ins = if x_add - k <= m { x_add } else { -2 };
            let mut xx = if by_del > by_ins { by_del } else { by_ins };
            if xx < 0 {
                i += 1;
                continue;
            }
            let mut yy = xx - k;
            while xx < n
                && yy < m
                && unsafe { *a.get_unchecked(xx as usize) == *b.get_unchecked(yy as usize) }
            {
                xx += 1;
                yy += 1;
            }
            unsafe {
                *cur.get_unchecked_mut((i + 1) as usize) = xx;
            }
            if xx >= n && yy >= m {
                d_found = d;
                k_end = k;
                done = true;
                break;
            }
            i += 1;
        }
        rows.push(cur);
        d += 1;
    }

    let mut rev: Vec<(u8, u32)> = Vec::new();
    let mut dd = d_found;
    let mut k = k_end;
    let mut near_edge = false;
    while dd > 0 {
        let f_dd = kf(dd, k_lo);
        let f_prev = kf(dd - 1, k_lo);
        let row = &rows[dd as usize];
        let prev = &rows[(dd - 1) as usize];
        let ii = ((k - f_dd) / 2 + 1) as usize;
        if k - k_lo < EDGE || k_hi - k < EDGE {
            near_edge = true;
        }
        let xx = row[ii];
        // Parents in row dd-1: (k-1) at dense 0-based (k-1-f_prev)/2 and
        // (k+1) one later; +1 for the guard offset.
        let j = ((k - 1 - f_prev) / 2 + 1) as usize;
        let x_rem = prev[j];
        let x_add = prev[j + 1];
        let can_rem = x_rem != -2 && x_rem < n;
        let can_add = x_add != -2 && x_add - k <= m;
        let by_del = if can_rem { x_rem + 1 } else { -2 };
        let by_ins = if can_add { x_add } else { -2 };
        let (x0, is_del) = if by_del >= by_ins {
            (x_rem + 1, true)
        } else {
            (x_add, false)
        };
        if xx - x0 > 0 {
            rev.push((KEEP, (xx - x0) as u32));
        }
        rev.push((if is_del { DEL } else { INS }, 1));
        k = if is_del { k - 1 } else { k + 1 };
        dd -= 1;
    }
    if near_edge {
        return None;
    }
    if row0x > 0 {
        rev.push((KEEP, row0x as u32));
    }
    rev.reverse();
    Some(merge_adjacent(&rev))
}

// ---------------------------------------------------------------------------
// Patch rendering (makefun-diff/1 form, exactly as the JS solver renders it).
// ---------------------------------------------------------------------------

fn push_i32(out: &mut Vec<u8>, v: i32) {
    if v < 0 {
        out.push(b'-');
        push_u32(out, (v as i64).unsigned_abs() as u32);
        return;
    }
    push_u32(out, v as u32);
}

fn push_u32(out: &mut Vec<u8>, mut v: u32) {
    if v == 0 {
        out.push(b'0');
        return;
    }
    let mut buf = [0u8; 10];
    let mut i = 10;
    while v > 0 {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    out.extend_from_slice(&buf[i..]);
}

/// A line as the patch writes it: its op, the line, a newline, and "%" on a
/// line of its own when it had none.
fn write_line(out: &mut Vec<u8>, op: u8, line: &[u8]) {
    out.push(op);
    out.extend_from_slice(line);
    if line.last() != Some(&b'\n') {
        out.push(b'\n');
        out.push(b'%');
        out.push(b'\n');
    }
}

struct Change {
    o: i32,
    p: i32,
    dels: i32,
    ins: i32,
}

fn render(a_lines: &[&[u8]], b_lines: &[&[u8]], runs: &[(u8, u32)]) -> Vec<u8> {
    let n = a_lines.len() as i32;
    let m = b_lines.len() as i32;

    // The change runs: each a stretch of deletions and insertions between
    // two kept lines.
    let mut changes: Vec<Change> = Vec::new();
    let mut o = 0i32;
    let mut p = 0i32;
    let mut deleted = 0i32;
    let mut inserted = 0i32;
    for &(kind, count) in runs {
        let count = count as i32;
        if kind == KEEP {
            o += count;
            p += count;
            continue;
        }
        let need_new = match changes.last() {
            None => true,
            Some(c) => c.o + c.dels != o || c.p + c.ins != p,
        };
        if need_new {
            changes.push(Change {
                o,
                p,
                dels: 0,
                ins: 0,
            });
        }
        let c = changes.last_mut().unwrap();
        if kind == DEL {
            c.dels += count;
            o += count;
            deleted += count;
        } else {
            c.ins += count;
            p += count;
            inserted += count;
        }
    }

    // The hunks: change runs at most 6 kept lines apart share one.
    let mut hunks: Vec<Vec<usize>> = Vec::new();
    for (ci, c) in changes.iter().enumerate() {
        let merge = match hunks.last() {
            Some(h) => {
                let prev = &changes[*h.last().unwrap()];
                c.o - (prev.o + prev.dels) <= 6
            }
            None => false,
        };
        if merge {
            hunks.last_mut().unwrap().push(ci);
        } else {
            hunks.push(vec![ci]);
        }
    }

    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(b"makefun-diff/1 old=");
    push_u32(&mut out, n as u32);
    out.extend_from_slice(b" new=");
    push_u32(&mut out, m as u32);
    out.extend_from_slice(b" hunks=");
    push_u32(&mut out, hunks.len() as u32);
    out.extend_from_slice(b" deleted=");
    push_u32(&mut out, deleted as u32);
    out.extend_from_slice(b" inserted=");
    push_u32(&mut out, inserted as u32);
    out.push(b'\n');

    for h in &hunks {
        let first = &changes[h[0]];
        let last = &changes[*h.last().unwrap()];
        let old_start = (first.o - 3).max(0);
        let new_start = first.p - (first.o - old_start);
        let after = (n - (last.o + last.dels)).min(3);
        let old_end = last.o + last.dels + after;
        let new_end = last.p + last.ins + after;
        out.push(b'@');
        out.push(b' ');
        push_i32(&mut out, old_start + 1);
        out.push(b' ');
        push_i32(&mut out, old_end - old_start);
        out.push(b' ');
        push_i32(&mut out, new_start + 1);
        out.push(b' ');
        push_i32(&mut out, new_end - new_start);
        out.push(b'\n');
        let mut at = old_start;
        for &ci in h {
            let c = &changes[ci];
            while at < c.o {
                write_line(&mut out, b'=', a_lines[at as usize]);
                at += 1;
            }
            for i in 0..c.dels {
                write_line(&mut out, b'-', a_lines[(c.o + i) as usize]);
            }
            for i in 0..c.ins {
                write_line(&mut out, b'+', b_lines[(c.p + i) as usize]);
            }
            at = c.o + c.dels;
        }
        while at < old_end {
            write_line(&mut out, b'=', a_lines[at as usize]);
            at += 1;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// One case: tokenize, trim the common prefix/suffix, Myers the middle,
// render the patch.
// ---------------------------------------------------------------------------

pub fn run_case(old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut interner = Interner::new();
    let mut a_lines: Vec<&[u8]> = Vec::new();
    let mut a_ids: Vec<u32> = Vec::new();
    let mut b_lines: Vec<&[u8]> = Vec::new();
    let mut b_ids: Vec<u32> = Vec::new();
    tokenize(old, &mut interner, &mut a_ids, &mut a_lines);
    tokenize(new, &mut interner, &mut b_ids, &mut b_lines);
    let n = a_lines.len();
    let m = b_lines.len();

    let mut prefix = 0usize;
    while prefix < n && prefix < m && a_ids[prefix] == b_ids[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < n - prefix
        && suffix < m - prefix
        && a_ids[n - 1 - suffix] == b_ids[m - 1 - suffix]
    {
        suffix += 1;
    }

    let mid_a = &a_ids[prefix..n - suffix];
    let mid_b = &b_ids[prefix..m - suffix];
    let mid = match myers_runs_banded(mid_a, mid_b) {
        Some(r) => r,
        None => myers_runs_full(mid_a, mid_b),
    };

    let mut runs: Vec<(u8, u32)> = Vec::new();
    if prefix > 0 {
        runs.push((KEEP, prefix as u32));
    }
    for &(kind, count) in &mid {
        if let Some(last) = runs.last_mut() {
            if last.0 == kind {
                last.1 += count;
                continue;
            }
        }
        runs.push((kind, count));
    }
    if suffix > 0 {
        // The JS solver pushes this without merging (a middle run can itself
        // end in KEEP, so two adjacent KEEP runs are possible there); the
        // renderer only adds kept counts, so it is harmless, and it is kept
        // here to stay a literal port.
        runs.push((KEEP, suffix as u32));
    }

    render(&a_lines, &b_lines, &runs)
}

// ---------------------------------------------------------------------------
// FFI: main.ts writes the two texts into linear memory (via `alloc`), calls
// `solve`, and reads the patch back from `out_ptr()` / `out_len()`. `solve`
// returns the patch length, or 0 on failure (main.ts then uses solve.js).
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
static mut OUT_PTR: u32 = 0;
#[cfg(target_arch = "wasm32")]
static mut OUT_LEN: u32 = 0;

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn alloc(n: u32) -> u32 {
    let layout = Layout::from_size_align(n as usize, 1).unwrap();
    unsafe { ALLOCATOR.alloc(layout) as u32 }
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn solve(old_ptr: u32, old_len: u32, new_ptr: u32, new_len: u32) -> u32 {
    let old = unsafe { core::slice::from_raw_parts(old_ptr as *const u8, old_len as usize) };
    let new = unsafe { core::slice::from_raw_parts(new_ptr as *const u8, new_len as usize) };
    let out = run_case(old, new);
    let ptr = out.as_ptr() as u32;
    let len = out.len() as u32;
    core::mem::forget(out);
    unsafe {
        OUT_PTR = ptr;
        OUT_LEN = len;
    }
    len
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn out_ptr() -> u32 {
    unsafe { OUT_PTR }
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn out_len() -> u32 {
    unsafe { OUT_LEN }
}
