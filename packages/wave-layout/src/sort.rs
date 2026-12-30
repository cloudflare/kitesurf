// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sorts whose comparator is erased to a trait object. A unique closure type
//! monomorphizes `slice::sort_by` once per closure; `&mut dyn FnMut` shares
//! one instantiation per element type instead.

use core::cmp::Ordering;
use smallvec::SmallVec;

pub fn stable_by<T>(slice: &mut [T], compare: &mut dyn FnMut(&T, &T) -> Ordering) {
    slice.sort_by(compare);
}

/// Order a signed value so unsigned comparison matches signed comparison.
pub fn ordered_i32(value: i32) -> usize {
    ((value as u32) ^ 0x8000_0000) as usize
}

/// Order an `f32` so unsigned comparison matches `f32::total_cmp`.
pub fn ordered_f32(value: f32) -> usize {
    let bits = value.to_bits();
    let ordered = if bits & 0x8000_0000 == 0 {
        bits ^ 0x8000_0000
    } else {
        !bits
    };
    ordered as usize
}

/// Invert an unsigned key, for a descending order.
pub fn reverse_u32(value: u32) -> usize {
    (!value) as usize
}

/// A primary, secondary and original-position key for the shared key sort.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    primary: usize,
    secondary: usize,
    index: u32,
}

const APPLIED: u32 = 0x8000_0000;

/// Sort `slice` stably by `(primary, secondary)`. Only `Key`s are sorted, so
/// every call site and element type in the crate shares one sort instantiation.
pub fn sort_keyed<T>(slice: &mut [T], key: &mut dyn FnMut(&T) -> (usize, usize)) {
    let len = slice.len();
    if len < 2 {
        return;
    }
    if len == 2 {
        if key(&slice[1]) < key(&slice[0]) {
            slice.swap(0, 1);
        }
        return;
    }
    debug_assert!(len < APPLIED as usize);
    let mut keys: SmallVec<[Key; 16]> = SmallVec::with_capacity(len);
    for (index, item) in slice.iter().enumerate() {
        let (primary, secondary) = key(item);
        keys.push(Key {
            primary,
            secondary,
            index: index as u32,
        });
    }
    keys.sort_unstable();
    apply_keys(slice, &mut keys);
}

/// Reorder `slice` so position `i` holds the element that `keys[i].index` named.
fn apply_keys<T>(slice: &mut [T], keys: &mut [Key]) {
    let len = keys.len();
    for i in 0..len {
        if keys[i].index & APPLIED != 0 {
            continue;
        }
        let (mut at, mut carry) = (i, keys[i].index as usize);
        loop {
            let next = keys[carry].index as usize;
            keys[carry].index = at as u32 | APPLIED;
            at = carry;
            carry = next;
            if at == i {
                break;
            }
        }
    }
    for i in 0..len {
        loop {
            let j = (keys[i].index & !APPLIED) as usize;
            if j == i {
                break;
            }
            slice.swap(i, j);
            keys.swap(i, j);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_stability_and_tie_breaks() {
        let mut items = vec![(2u32, 1u32, 'a'), (1, 2, 'b'), (2, 1, 'c'), (1, 1, 'd')];
        sort_keyed(&mut items, &mut |item| (item.0 as usize, item.1 as usize));
        let order: Vec<char> = items.iter().map(|item| item.2).collect();
        assert_eq!(order, vec!['d', 'b', 'a', 'c']);
    }

    #[test]
    fn handles_edge_sizes_and_duplicates() {
        let mut empty: Vec<u32> = Vec::new();
        sort_keyed(&mut empty, &mut |value| (*value as usize, 0));
        assert!(empty.is_empty());
        let mut one = vec![7u32];
        sort_keyed(&mut one, &mut |value| (*value as usize, 0));
        assert_eq!(one, vec![7]);
        let mut sorted = vec![1u32, 2, 3, 4];
        sort_keyed(&mut sorted, &mut |value| (*value as usize, 0));
        assert_eq!(sorted, vec![1, 2, 3, 4]);
        let mut reverse = vec![4u32, 3, 2, 1];
        sort_keyed(&mut reverse, &mut |value| (*value as usize, 0));
        assert_eq!(reverse, vec![1, 2, 3, 4]);
        let mut duplicates = vec![3u32, 1, 3, 1, 3];
        sort_keyed(&mut duplicates, &mut |value| (*value as usize, 0));
        assert_eq!(duplicates, vec![1, 1, 3, 3, 3]);
    }

    #[test]
    fn f32_keys_match_total_cmp() {
        let values = [
            f32::NAN,
            1.0,
            -0.0,
            0.0,
            f32::NEG_INFINITY,
            f32::INFINITY,
            -2.5,
            2.5,
        ];
        let mut by_key = values.to_vec();
        sort_keyed(&mut by_key, &mut |value| (ordered_f32(*value), 0));
        let mut expected = values.to_vec();
        expected.sort_by(|a, b| a.total_cmp(b));
        assert_eq!(by_key.len(), expected.len());
        for (got, want) in by_key.iter().zip(&expected) {
            assert_eq!(ordered_f32(*got), ordered_f32(*want));
        }
    }

    #[test]
    fn signed_and_reverse_keys_order_as_documented() {
        assert!(ordered_i32(i32::MIN) < ordered_i32(-1));
        assert!(ordered_i32(-1) < ordered_i32(0));
        assert!(ordered_i32(0) < ordered_i32(i32::MAX));
        let mut ranks = vec![1u32, 3, 2];
        sort_keyed(&mut ranks, &mut |rank| (reverse_u32(*rank), 0));
        assert_eq!(ranks, vec![3, 2, 1]);
    }
}
