//! Sorting. The stable sort merges the runs that the slice has, or short
//! ones it makes, through a buffer that `alloc` gives it, in the order of
//! rustc's driftsort. The unstable sort is an in-place quicksort that falls
//! back to heapsort, as rustc's ipnsort. Up to 20 elements, both sort by
//! insertion, comparing in the same order as rustc.
//!
//! Whatever `is_less` answers, and if it panics, a slice keeps the elements
//! it had.
//!
//! `merge_up`, `merge_down`, the order of merges and the choice of a pivot
//! are adapted from rustc's `core::slice::sort`, by the Rust Project
//! Contributors, MIT OR Apache-2.0.

use crate::mem::{ManuallyDrop, MaybeUninit, size_of};
use crate::ops::{Drop, FnMut};
use crate::option::Option::{self, None, Some};
use crate::panicking::__panic_unwind_enabled;
use crate::ptr;

/// Slices and runs this long or shorter are sorted by insertion, as rustc
/// sorts slices of up to 20 elements.
const INSERTION: usize = 20;

/// Elements taken out of a slice: `start..end` go back to `dst`, where
/// there is a gap as long, when this is dropped.
struct Gap<T> {
    start: *mut T,
    end: *mut T,
    dst: *mut T,
}

impl<T> Drop for Gap<T> {
    fn drop(&mut self) {
        // SAFETY: the gap has room for exactly the elements taken out.
        unsafe {
            let len = self.end.offset_from(self.start) as usize;
            ptr::copy_nonoverlapping(self.start, self.dst, len);
        }
    }
}

/// Inserts each element from `sorted` on into the sorted run before it.
fn insertion<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], sorted: usize, is_less: &mut F) {
    let len = v.len();
    let base = v.as_mut_ptr();
    let mut i = sorted;
    while i < len {
        // SAFETY: `i` and the positions before it are in the slice. The
        // element taken out goes back where the last one shifted was, also
        // if `is_less` panics.
        unsafe {
            let mut at = base.add(i);
            if is_less(&*at, &*at.sub(1)) {
                let mut element = ManuallyDrop::new(ptr::read(at));
                let element: *mut T = &mut *element;
                let mut gap = Gap { start: element, end: element.add(1), dst: at };
                loop {
                    ptr::copy_nonoverlapping(at.sub(1), at, 1);
                    at = at.sub(1);
                    gap.dst = at;
                    if at == base || !is_less(&*element, &*at.sub(1)) {
                        break;
                    }
                }
            }
        }
        i += 1;
    }
}

/// How long the run at the start of `v` is, and whether it strictly
/// descends rather than ascends.
fn run<T, F: FnMut(&T, &T) -> bool>(v: &[T], is_less: &mut F) -> (usize, bool) {
    let len = v.len();
    if len < 2 {
        return (len, false);
    }
    let descending = is_less(&v[1], &v[0]);
    let mut end = 2;
    while end < len && is_less(&v[end], &v[end - 1]) == descending {
        end += 1;
    }
    (end, descending)
}

/// Sorts `v` stably. `scratch` must have room for half of its elements if
/// there are more than 20.
pub fn stable<T, F: FnMut(&T, &T) -> bool>(
    v: &mut [T],
    scratch: &mut [MaybeUninit<T>],
    is_less: &mut F,
) {
    let len = v.len();
    if size_of::<T>() == 0 || len < 2 {
        return;
    }
    if len <= INSERTION {
        insertion(v, 1, is_less);
        return;
    }
    assert!(scratch.len() >= len / 2);

    // The runs not merged yet, and how deep in the tree of merges each is
    // merged with the next. The depths ascend, so there are at most 64, and
    // the first, empty run.
    let mut runs = [(0, 0); 66];
    let mut count = 0;
    let scale = (1u64 << 62).div_ceil(len as u64);
    let mut start = 0;
    let mut previous = 0;
    loop {
        let (next, depth) = if start < len {
            let next = make_run(&mut v[start..], is_less);
            // The depth of the first binary fraction between the middles
            // of the two runs.
            let left = (2 * start - previous) as u64;
            let right = (2 * start + next) as u64;
            (next, (scale.wrapping_mul(left) ^ scale.wrapping_mul(right)).leading_zeros())
        } else {
            (0, 0)
        };
        while count > 1 && runs[count - 1].1 >= depth {
            let left = runs[count - 1].0;
            merge(&mut v[start - previous - left..start], left, scratch, is_less);
            previous += left;
            count -= 1;
        }
        runs[count] = (previous, depth);
        count += 1;
        if start >= len {
            return;
        }
        start += next;
        previous = next;
    }
}

/// Makes a sorted run at the start of `v`, the one that is there if it is
/// long enough, and returns its length.
fn make_run<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], is_less: &mut F) -> usize {
    let (found, descending) = run(v, is_less);
    if descending {
        v[..found].reverse();
    }
    if found >= INSERTION {
        return found;
    }
    let len = crate::cmp::min(INSERTION, v.len());
    insertion(&mut v[..len], found, is_less);
    len
}

/// Merges the sorted runs `v[..mid]` and `v[mid..]` stably, through
/// `scratch`, which must have room for the shorter one.
fn merge<T, F: FnMut(&T, &T) -> bool>(
    v: &mut [T],
    mid: usize,
    scratch: &mut [MaybeUninit<T>],
    is_less: &mut F,
) {
    let len = v.len();
    if mid == 0 || mid == len || !is_less(&v[mid], &v[mid - 1]) {
        return;
    }
    let shorter = crate::cmp::min(mid, len - mid);
    assert!(shorter <= scratch.len());
    let base = v.as_mut_ptr();
    let buffer = scratch.as_mut_ptr() as *mut T;
    // SAFETY: the shorter run is in the buffer, and the gap, wherever it
    // is, has as much room as elements are left there. Each element is
    // moved once, so that this also holds if `is_less` panics.
    unsafe {
        let middle = base.add(mid);
        let end = base.add(len);
        if mid == shorter {
            ptr::copy_nonoverlapping(base, buffer, shorter);
            let mut left = Gap { start: buffer, end: buffer.add(shorter), dst: base };
            merge_up(&mut left, middle, end, is_less);
        } else {
            ptr::copy_nonoverlapping(middle, buffer, shorter);
            let mut right = Gap { start: buffer, end: buffer.add(shorter), dst: middle };
            merge_down(&mut right, base, end, is_less);
        }
    }
}

/// Merges `left`, taken out, with `right..end`, which is after its gap.
unsafe fn merge_up<T, F: FnMut(&T, &T) -> bool>(
    left: &mut Gap<T>,
    mut right: *mut T,
    end: *mut T,
    is_less: &mut F,
) {
    // `left` is up to date whenever `is_less` may unwind.
    let (mut start, last, mut dst) = (left.start, left.end, left.dst);
    while start != last && right != end {
        // SAFETY: neither run is empty.
        unsafe {
            let take_right = is_less(&*right, &*start);
            let source = if take_right { right } else { start };
            ptr::copy_nonoverlapping(source, dst, 1);
            right = right.add(take_right as usize);
            start = start.add(!take_right as usize);
            dst = dst.add(1);
        }
        if __panic_unwind_enabled() {
            left.start = start;
            left.dst = dst;
        }
    }
    left.start = start;
    left.dst = dst;
}

/// Merges `right`, taken out, with `base..right.dst`, which is before its
/// gap, backwards from `end`.
unsafe fn merge_down<T, F: FnMut(&T, &T) -> bool>(
    right: &mut Gap<T>,
    base: *mut T,
    mut end: *mut T,
    is_less: &mut F,
) {
    // `right` is up to date whenever `is_less` may unwind.
    let (first, mut last, mut dst) = (right.start, right.end, right.dst);
    while first != last && dst != base {
        // SAFETY: neither run is empty.
        unsafe {
            let left_last = dst.sub(1);
            let right_last = last.sub(1);
            end = end.sub(1);
            let take_left = is_less(&*right_last, &*left_last);
            let source = if take_left { left_last } else { right_last };
            ptr::copy_nonoverlapping(source, end, 1);
            dst = dst.sub(take_left as usize);
            last = last.sub(!take_left as usize);
        }
        if __panic_unwind_enabled() {
            right.dst = dst;
            right.end = last;
        }
    }
    right.dst = dst;
    right.end = last;
}

/// Sorts `v` in place, maybe reordering equal elements.
pub(super) fn unstable<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], is_less: &mut F) {
    let len = v.len();
    if size_of::<T>() == 0 || len < 2 {
        return;
    }
    if len <= INSERTION {
        insertion(v, 1, is_less);
        return;
    }
    let (sorted, descending) = run(v, is_less);
    if sorted < len {
        quicksort(v, None, 2 * len.ilog2(), is_less);
    } else if descending {
        v.reverse();
    }
}

/// Sorts `v`, whose elements are not less than `before`. After `limit` bad
/// choices of a pivot, it uses heapsort.
fn quicksort<'a, T, F: FnMut(&T, &T) -> bool>(
    mut v: &'a mut [T],
    mut before: Option<&'a T>,
    mut limit: u32,
    is_less: &mut F,
) {
    while v.len() > INSERTION {
        if limit == 0 {
            heapsort(v, is_less);
            return;
        }
        limit -= 1;
        let pivot = choose_pivot(v, is_less);
        if let Some(least) = before
            && !is_less(least, &v[pivot])
        {
            // The pivot is the least element: those equal to it are done.
            let equal = partition(v, pivot, &mut |a: &T, b: &T| !is_less(b, a));
            v = &mut v[equal + 1..];
            before = None;
            continue;
        }
        let less = partition(v, pivot, is_less);
        let (left, rest) = v.split_at_mut(less);
        let (pivot, right) = rest.split_first_mut().unwrap();
        quicksort(left, before, limit, is_less);
        v = right;
        before = Some(pivot);
    }
    insertion(v, 1, is_less);
}

/// Moves the element at `pivot` to its place, after the elements that
/// `is_less` says are less than it, and returns that place.
fn partition<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], pivot: usize, is_less: &mut F) -> usize {
    v.swap(0, pivot);
    let (pivot, rest) = v.split_first_mut().unwrap();
    let len = rest.len();
    let base = rest.as_mut_ptr();
    let mut less = 0;
    let mut i = 0;
    while i < len {
        // SAFETY: `less` is at most `i`, which is in the slice.
        unsafe {
            let is_less = is_less(&*base.add(i), pivot);
            ptr::swap(base.add(i), base.add(less));
            less += is_less as usize;
        }
        i += 1;
    }
    v.swap(0, less);
    less
}

/// Where a likely median of more than 20 elements is.
fn choose_pivot<T, F: FnMut(&T, &T) -> bool>(v: &[T], is_less: &mut F) -> usize {
    let eighth = v.len() / 8;
    let (a, b, c) = (0, eighth * 4, eighth * 7);
    if v.len() < 64 {
        median(v, a, b, c, is_less)
    } else {
        pseudomedian(v, a, b, c, eighth, is_less)
    }
}

/// About the median of the `n` elements from each of `a`, `b` and `c`.
fn pseudomedian<T, F: FnMut(&T, &T) -> bool>(
    v: &[T],
    mut a: usize,
    mut b: usize,
    mut c: usize,
    n: usize,
    is_less: &mut F,
) -> usize {
    if n >= 8 {
        let n = n / 8;
        a = pseudomedian(v, a, a + n * 4, a + n * 7, n, is_less);
        b = pseudomedian(v, b, b + n * 4, b + n * 7, n, is_less);
        c = pseudomedian(v, c, c + n * 4, c + n * 7, n, is_less);
    }
    median(v, a, b, c, is_less)
}

fn median<T, F: FnMut(&T, &T) -> bool>(
    v: &[T],
    a: usize,
    b: usize,
    c: usize,
    is_less: &mut F,
) -> usize {
    let x = is_less(&v[a], &v[b]);
    if x != is_less(&v[a], &v[c]) {
        a
    } else if x != is_less(&v[b], &v[c]) {
        c
    } else {
        b
    }
}

#[inline(never)]
fn heapsort<T, F: FnMut(&T, &T) -> bool>(v: &mut [T], is_less: &mut F) {
    let len = v.len();
    let mut i = len + len / 2;
    while i > 0 {
        i -= 1;
        let mut node = 0;
        if i >= len {
            node = i - len;
        } else {
            v.swap(0, i);
        }
        let heap = &mut v[..crate::cmp::min(i, len)];
        loop {
            let mut child = 2 * node + 1;
            if child >= heap.len() {
                break;
            }
            if child + 1 < heap.len() && is_less(&heap[child], &heap[child + 1]) {
                child += 1;
            }
            if !is_less(&heap[node], &heap[child]) {
                break;
            }
            heap.swap(node, child);
            node = child;
        }
    }
}

/// Rotates `v` left by `mid`: three reversals.
pub(super) const fn rotate<T>(v: &mut [T], mid: usize) {
    let (left, right) = v.split_at_mut(mid);
    left.reverse();
    right.reverse();
    v.reverse();
}

/// Selects a rank with median-of-medians pivots and a three-way partition.
/// Moving the medians of groups of five to the front bounds each recursive
/// partition's size; equal values leave the active range in one step.
pub(super) fn select<T, F: FnMut(&T, &T) -> bool>(
    mut values: &mut [T], mut index: usize, is_less: &mut F,
) {
    loop {
        let len = values.len();
        if len <= 5 {
            insertion(values, 1, is_less);
            return;
        }
        let groups = len / 5 + if len % 5 == 0 { 0 } else { 1 };
        for group in 0..groups {
            let start = group * 5;
            let end = (start + 5).min(len);
            insertion(&mut values[start..end], 1, is_less);
            values.swap(group, start + (end - start) / 2);
        }
        let median = groups / 2;
        select(&mut values[..groups], median, is_less);
        values.swap(median, len - 1);
        let mut lower = 0;
        let mut scan = 0;
        let mut upper = len - 1;
        while scan < upper {
            if (*is_less)(&values[scan], &values[len - 1]) {
                values.swap(lower, scan);
                lower += 1;
                scan += 1;
            } else if (*is_less)(&values[len - 1], &values[scan]) {
                upper -= 1;
                values.swap(scan, upper);
            } else {
                scan += 1;
            }
        }
        values.swap(upper, len - 1);
        if index < lower {
            values = &mut values[..lower];
        } else if index > upper {
            index -= upper + 1;
            values = &mut values[upper + 1..];
        } else {
            return;
        }
    }
}
