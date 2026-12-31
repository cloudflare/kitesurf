// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Branchless lower bound and Eytzinger (BFS heap-order) range tables.

/// Returns the first index whose key is not less than `key`.
/// Shar's branchless halving loop compiles to a conditional move or Wasm
/// `select`, so there is no data-dependent branch to mispredict.
#[inline]
pub(crate) fn branchless_lower_bound<T, K: Ord>(
    slice: &[T],
    key: K,
    key_fn: impl Fn(&T) -> K,
) -> usize {
    let mut base = 0usize;
    let mut len = slice.len();
    while len > 1 {
        let half = len / 2;
        let mid = base + half;
        base = if key_fn(&slice[mid]) < key { mid } else { base };
        len -= half;
    }
    base + usize::from(base < slice.len() && key_fn(&slice[base]) < key)
}

/// Number of nodes in the left subtree of a complete binary tree of `n` nodes.
const fn left_size(n: usize) -> usize {
    if n <= 1 {
        return 0;
    }
    let mut levels = 0usize;
    while (1usize << (levels + 1)) - 1 <= n {
        levels += 1;
    }
    let above_last = (1usize << levels) - 1;
    let last = n - above_last;
    let half_last = 1usize << (levels - 1);
    (half_last - 1) + if last < half_last { last } else { half_last }
}

const fn eytzinger_fill<const N: usize>(
    out: &mut [(u32, u32); N],
    sorted: &[(u32, u32); N],
    node: usize,
    lo: usize,
    hi: usize,
) {
    if lo >= hi {
        return;
    }
    let mid = lo + left_size(hi - lo);
    out[node - 1] = sorted[mid];
    eytzinger_fill(out, sorted, node * 2, lo, mid);
    eytzinger_fill(out, sorted, node * 2 + 1, mid + 1, hi);
}

/// Rebuilds a sorted table into 1-indexed BFS heap order in a 0-indexed array.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const fn eytzinger_build<const N: usize>(sorted: &[(u32, u32); N]) -> [(u32, u32); N] {
    let mut out = [(0, 0); N];
    eytzinger_fill(&mut out, sorted, 1, 0, N);
    out
}

/// Returns `true` when `cp` lies in one of the sorted, disjoint `(lo, hi)` ranges.
#[cfg_attr(not(test), allow(dead_code))]
#[inline]
pub(crate) fn eytzinger_in_range(table: &[(u32, u32)], cp: u32) -> bool {
    let mut node = 1usize;
    while node <= table.len() {
        let (lo, hi) = table[node - 1];
        if cp < lo {
            node *= 2;
        } else if cp > hi {
            node = node * 2 + 1;
        } else {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    #[test]
    fn branchless_lower_bound_matches_partition_point() {
        for &len in &[0usize, 1, 2, 3, 7, 8, 15, 16, 17, 100] {
            let data: Vec<u32> = (0..len).map(|i| (i as u32) * 3 + 5).collect();
            let max = data.last().copied().unwrap_or(0);
            for key in 0..=max + 2 {
                let got = branchless_lower_bound(&data, key, |&v| v);
                let want = data.partition_point(|&v| v < key);
                assert_eq!(got, want, "len={len} key={key}");
            }
        }
        let pairs = [(1u8, 'a'), (4, 'b'), (9, 'c')];
        assert_eq!(branchless_lower_bound(&pairs, 4u8, |&(k, _)| k), 1);
        assert_eq!(branchless_lower_bound(&pairs, 5u8, |&(k, _)| k), 2);
    }

    const SORTED: [(u32, u32); 12] = [
        (0x0000, 0x007F),
        (0x00A0, 0x00FF),
        (0x0100, 0x017F),
        (0x0370, 0x03FF),
        (0x0400, 0x04FF),
        (0x0590, 0x05FF),
        (0x0600, 0x06FF),
        (0x0900, 0x097F),
        (0x2000, 0x206F),
        (0x3000, 0x303F),
        (0xAC00, 0xD7AF),
        (0x10000, 0x10FFF),
    ];
    const TABLE: [(u32, u32); 12] = eytzinger_build(&SORTED);

    #[test]
    fn eytzinger_in_range_matches_linear_scan_for_all_codepoints() {
        for cp in 0..=0x10FFFFu32 {
            let want = SORTED.iter().any(|&(lo, hi)| lo <= cp && cp <= hi);
            assert_eq!(eytzinger_in_range(&TABLE, cp), want, "cp={cp:#x}");
        }
    }
}
