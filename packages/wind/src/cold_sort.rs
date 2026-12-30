// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at
// https://opensource.org/licenses/Apache-2.0

//! Size-first sorts for cold paths, so each caller does not instantiate the slice quicksort.

use core::cmp::Ordering;
use alloc::string::String;

/// Sorts indices in place with a heap sort: no allocation, no generic comparator.
#[cold]
#[optimize(size)]
pub(crate) fn cold_sort_indices(
    indices: &mut [usize],
    cmp: &mut dyn FnMut(usize, usize) -> Ordering,
) {
    heapsort(indices, &mut |left, right| cmp(*left, *right));
}

/// Sorts `u32` keys in place with the same heap sort.
#[cold]
#[optimize(size)]
pub(crate) fn cold_sort_u32(slice: &mut [u32], cmp: &mut dyn FnMut(u32, u32) -> Ordering) {
    heapsort(slice, &mut |left, right| cmp(*left, *right));
}

/// Sorts `u64` keys ascending with the same heap sort.
#[cold]
#[optimize(size)]
pub(crate) fn cold_sort_u64(slice: &mut [u64]) {
    heapsort(slice, &mut |left, right| left.cmp(right));
}

/// Sorts `(u32, u32)` pairs ascending with the same heap sort.
#[cold]
#[optimize(size)]
pub(crate) fn cold_sort_u32_pairs(slice: &mut [(u32, u32)]) {
    heapsort(slice, &mut |left, right| left.cmp(right));
}

/// Sorts `(page, class)` entries by page descending with the same heap sort.
#[cold]
#[optimize(size)]
pub(crate) fn cold_sort_pages_desc(slice: &mut [(u32, u8)]) {
    heapsort(slice, &mut |left, right| right.0.cmp(&left.0));
}

/// Sorts strings by their byte order with the same heap sort.
#[cold]
#[optimize(size)]
#[cfg(feature = "intl")]
pub(crate) fn cold_sort_strings(slice: &mut [String]) {
    heapsort(slice, &mut |left, right| left.cmp(right));
}

/// Sorts strings by UTF-16 code units with the same heap sort.
#[cold]
#[optimize(size)]
pub(crate) fn cold_sort_strings_utf16(slice: &mut [String]) {
    heapsort(slice, &mut |left, right| {
        left.encode_utf16().cmp(right.encode_utf16())
    });
}

/// Sorts string references by their byte order with the same heap sort.
#[cold]
#[optimize(size)]
#[cfg(feature = "intl")]
pub(crate) fn cold_sort_strs(slice: &mut [&str]) {
    heapsort(slice, &mut |left, right| left.cmp(right));
}

/// Sorts `(key, value)` string pairs ascending with the same heap sort.
#[cold]
#[optimize(size)]
#[cfg(feature = "intl")]
pub(crate) fn cold_sort_string_pairs(slice: &mut [(String, String)]) {
    heapsort(slice, &mut |left, right| left.cmp(right));
}

/// Sorts `(key, value)` string pairs by key with the same heap sort.
#[cold]
#[optimize(size)]
#[cfg(feature = "intl")]
pub(crate) fn cold_sort_string_pairs_by_key(slice: &mut [(String, String)]) {
    heapsort(slice, &mut |left, right| left.0.cmp(&right.0));
}

fn heapsort<T>(slice: &mut [T], cmp: &mut dyn FnMut(&T, &T) -> Ordering) {
    let len = slice.len();
    for root in (0..len / 2).rev() {
        sift_down(slice, root, len, cmp);
    }
    for end in (1..len).rev() {
        slice.swap(0, end);
        sift_down(slice, 0, end, cmp);
    }
}

fn sift_down<T>(
    slice: &mut [T],
    mut root: usize,
    end: usize,
    cmp: &mut dyn FnMut(&T, &T) -> Ordering,
) {
    loop {
        let left = root * 2 + 1;
        if left >= end {
            return;
        }
        let right = left + 1;
        let child = if right < end && cmp(&slice[right], &slice[left]) == Ordering::Greater {
            right
        } else {
            left
        };
        if cmp(&slice[child], &slice[root]) != Ordering::Greater {
            return;
        }
        slice.swap(root, child);
        root = child;
    }
}
