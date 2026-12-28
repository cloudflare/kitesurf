// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared u64-keyed sort so the standard library's sort compiles once per crate.

/// Item positions ordered by key; equal keys keep their input order.
#[inline(never)]
fn sorted_positions(mut keys: Vec<(u64, u32)>) -> Vec<(u64, u32)> {
    keys.sort_unstable();
    keys
}

/// Stable sort by a u64 key. Every caller shares one compiled sort.
pub(crate) fn sort_by_u64_key<T: Clone>(items: &mut Vec<T>, key: impl Fn(&T) -> u64) {
    if items.len() < 2 {
        return;
    }
    let mut keys = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        keys.push((key(item), index as u32));
    }
    let ordered = sorted_positions(keys);
    let mut sorted = Vec::with_capacity(items.len());
    for (_, index) in ordered {
        sorted.push(items[index as usize].clone());
    }
    *items = sorted;
}

#[cfg(test)]
mod tests {
    use super::sort_by_u64_key;
    use std::cmp::Reverse;
    fn check<T: Clone + PartialEq + std::fmt::Debug, K: Ord>(
        input: &[T],
        key: impl Fn(&T) -> u64,
        original: impl Fn(&T) -> K,
    ) {
        let mut got = input.to_vec();
        sort_by_u64_key(&mut got, key);
        let mut want = input.to_vec();
        want.sort_by_key(original);
        assert_eq!(got, want);
    }
    #[test]
    fn stable_order_with_extremes_and_short_inputs() {
        let mut items = vec![5u32, 1, 2, 0, 4];
        sort_by_u64_key(&mut items, |&v| if v == 1 { 0 } else { u64::MAX });
        assert_eq!(items, vec![1, 5, 2, 0, 4]);
        let mut empty: Vec<u8> = Vec::new();
        sort_by_u64_key(&mut empty, |_| 0);
        assert!(empty.is_empty());
        let mut single = vec![9u8];
        sort_by_u64_key(&mut single, |_| u64::MAX);
        assert_eq!(single, vec![9]);
    }
    #[test]
    fn packed_key_forms_match_original_sorts() {
        let loops = [(0usize, 3usize), (0, 5), (1, 4), (1, 4), (2, 2)];
        check(
            &loops,
            |&(s, e)| ((s as u64) << 32) | u64::from(u32::MAX - e as u32),
            |&(s, e)| (s, Reverse(e)),
        );
        check(&loops, |&(s, e)| (e - s) as u64, |&(s, e)| e - s);
        let starts = [3usize, 1, 2, 1];
        check(&starts, |&s| u64::MAX - s as u64, |&s| Reverse(s));
        let intervals = [Some(2usize), None, Some(1), Some(2), None];
        check(&intervals, |&iv| iv.map_or(0, |s| s as u64 + 1), |&iv| iv);
        let op_bits = [(4u32, 1u32), (1, 0), (4, 2), (1, 3)];
        check(&op_bits, |&(op, _)| u64::from(op), |&(op, _)| op);
        let inserts = [(3usize, 7u8), (1, 2), (3, 4), (1, 5)];
        check(&inserts, |&(at, _)| at as u64, |&(at, _)| at);
        let inits = [(4u16, 1.0f32), (1, 2.0), (4, 3.0), (0, 4.0)];
        check(&inits, |&(r, _)| u64::from(r), |&(r, _)| r);
        let pack = [(1u32, 3u32), (2, 4), (1, 4), (2, 4), (3, 1)];
        check(
            &pack,
            |&(rows, cols)| (u64::from(u32::MAX - cols) << 32) | u64::from(u32::MAX - rows),
            |&(rows, cols)| (Reverse(cols), Reverse(rows)),
        );
        let inactive = [(9u32, 5u32), (3, 5), (7, 4), (1, 5)];
        check(
            &inactive,
            |&(id, last_use)| (u64::from(last_use) << 32) | u64::from(id),
            |&(id, last_use)| (last_use, id),
        );
    }
}
