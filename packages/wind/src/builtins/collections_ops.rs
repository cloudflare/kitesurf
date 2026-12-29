// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SameValueZero hashing and equality of `Map` and `Set` keys. They live together because
//! a key is only found when both agree on every representation of its value.

use core::hash::{Hash, Hasher};
#[cfg(test)]
use std::thread_local;

use crate::hash::{
    SeededHasher, U32_ODD_HALVES, U32_SECRET0, U32_SECRET1, hash_u32, hash_u32_keyed,
    hash_u32_mixed, hash_u64, u32_keys,
};
use crate::heap::Heap;
use crate::value::{BigIntId, CANON_NAN, TAG_INT32, Value};

const DOMAIN_INT: u64 = U32_SECRET0 ^ TAG_INT32;
const INT_KEY1: u64 = DOMAIN_INT ^ U32_SECRET1;
const DOMAIN_OBJ: u64 = 0x5555_5555_a5a5_a5a5;
const DOMAIN_NUMBER: u64 = 0x243f_6a88_85a3_08d3;
const DOMAIN_BIGINT: u64 = 0x1319_8a2e_0370_7344;
const DOMAIN_RAW: u64 = 0xa409_3822_299f_31d0;

#[cfg(test)]
thread_local! {
    pub(crate) static COMPARISONS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// Every pair that `same_value_zero` accepts must hash alike, whatever its representation.
pub fn hash_value(value: Value, heap: &mut Heap) -> u32 {
    hash_parts(value, &mut heap.strings, &heap.bigints)
}

#[inline(always)]
pub(crate) fn hash_parts(
    value: Value,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    hash_parts_with_seed(strings.seed(), value, strings, bigints)
}

/// Hashes a NaN-boxed `i32` value directly without stripping its tag or adding an offset.
/// `DOMAIN_INT` cancels `U32_SECRET0 ^ TAG_INT32` so this matches `hash_i32_keyed` bit for bit.
#[inline(always)]
pub(crate) const fn hash_i32_value(seed: u64, value: Value) -> u32 {
    hash_u32_mixed(value.to_bits() ^ seed, (seed ^ INT_KEY1) | U32_ODD_HALVES)
}

/// Hashes any key already known not to be an inline `i32`.
/// Avoids a redundant `i32` branch on collection fast paths and keeps string hashing inline.
#[inline(always)]
pub(crate) fn hash_non_i32(
    value: Value,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    if value.is_object() {
        return hash_u32(strings.seed() ^ DOMAIN_OBJ, value.to_bits() as u32);
    }
    if let Some(id) = value.as_string() {
        let seed = strings.seed();
        return strings.hash_text(id, seed);
    }
    hash_parts_slow(strings.seed(), value, bigints)
}

#[inline(always)]
pub(crate) fn hash_parts_with_seed(
    seed: u64,
    value: Value,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    if value.is_i32() {
        return hash_i32_value(seed, value);
    }
    if value.is_object() {
        return hash_u32(seed ^ DOMAIN_OBJ, value.to_bits() as u32);
    }
    if let Some(id) = value.as_string() {
        return strings.hash_text(id, seed);
    }
    hash_parts_slow(seed, value, bigints)
}

/// Derives `(k0, k1)` once for bulk `i32` set fills using the integer hash domain.
/// Guarantees bulk integer hashes stay identical to `hash_parts_with_seed`.
#[inline(always)]
pub(crate) const fn i32_hash_keys(seed: u64) -> (u64, u64) {
    u32_keys(seed ^ DOMAIN_INT)
}

/// Hashes an `i32` with pre-derived domain keys from `i32_hash_keys`.
/// Matches `hash_parts_with_seed` bit-for-bit without re-deriving keys per item.
#[inline(always)]
pub(crate) const fn hash_i32_keyed(k0: u64, k1: u64, item: i32) -> u32 {
    hash_u32_keyed(k0, k1, item as u32)
}

#[cold]
#[inline(never)]
fn hash_parts_slow(
    seed: u64,
    value: Value,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    if value.is_f64() {
        let number = value.as_f64_unchecked();
        let int = number as i32;
        if f64::from(int) == number {
            return hash_i32_value(seed, Value::from_i32(int));
        }
        let bits = if number.is_nan() {
            CANON_NAN
        } else {
            number.to_bits()
        };
        let hash = hash_u64(seed ^ DOMAIN_NUMBER, bits);
        return (hash ^ (hash >> 32)) as u32;
    }
    if let Some(id) = value.as_bigint() {
        let mut hasher = SeededHasher::new(seed ^ DOMAIN_BIGINT);
        hash_bigint_in(&mut hasher, bigints, id);
        let hash = hasher.finish();
        return (hash ^ (hash >> 32)) as u32;
    }
    let hash = hash_u64(seed ^ DOMAIN_RAW, value.to_bits());
    (hash ^ (hash >> 32)) as u32
}

/// Objects, symbols, booleans, `null`, and `undefined` only match identical bit patterns.
/// Their top tags are the even offsets `0, 2, 4` from `0xFFF9`, so one test covers all.
#[inline(always)]
fn is_bit_unique(key: Value) -> bool {
    let d = ((key.to_bits() >> 48) as u32).wrapping_sub(0xFFF9);
    d <= 4 && (d & 1) == 0
}

/// Compares a stored key against a bit-exact probe while keeping test comparison counts.
/// Sound on `OrderedTable` keys because `canonical_key` normalizes integer doubles to `i32`.
#[inline(always)]
pub(crate) fn key_bits_eq(left: Value, right: Value) -> bool {
    #[cfg(test)]
    COMPARISONS.set(COMPARISONS.get() + 1);
    left.to_bits() == right.to_bits()
}

/// Compares `left` and `right` with ECMAScript `SameValueZero`.
pub fn same_value_zero(left: Value, right: Value, heap: &Heap) -> bool {
    same_value_zero_parts(left, right, &heap.strings, &heap.bigints)
}

#[inline(always)]
pub(crate) fn same_value_zero_parts(
    left: Value,
    right: Value,
    strings: &crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> bool {
    #[cfg(test)]
    COMPARISONS.set(COMPARISONS.get() + 1);
    if left.to_bits() == right.to_bits() {
        return true;
    }
    if is_bit_unique(right) || Value::both_i32(left, right) {
        return false;
    }
    same_value_zero_slow(left, right, strings, bigints)
}

#[inline(never)]
fn same_value_zero_slow(
    left: Value,
    right: Value,
    strings: &crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> bool {
    if Value::both_number(left, right) {
        return Value::same_value_zero(left, right);
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return strings.same_text(a, b);
    }
    if let (Some(a), Some(b)) = (left.as_bigint(), right.as_bigint()) {
        return bigint_eq_in(bigints, a, b);
    }
    false
}

fn hash_bigint_in(
    hasher: &mut SeededHasher,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
    id: BigIntId,
) {
    match bigints.get_raw(id.raw()) {
        Some(value) => value.hash(hasher),
        None => hasher.write_u32(id.raw()),
    }
}

fn bigint_eq_in(
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
    left: BigIntId,
    right: BigIntId,
) -> bool {
    match (bigints.get_raw(left.raw()), bigints.get_raw(right.raw())) {
        (Some(a), Some(b)) => a == b,
        _ => left == right,
    }
}

#[cfg(test)]
mod tests {
    use crate::bigint::BigInt;
    use crate::value::StringId;

    use super::*;
    use alloc::format;
    use alloc::vec::Vec;
    use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};

    fn latin1_id(heap: &mut Heap, text: &str) -> Value {
        Value::from_string(heap.strings.intern_latin1(text.as_bytes()))
    }

    fn utf16_id(heap: &mut Heap, units: &[u16]) -> Value {
        Value::from_string(heap.strings.intern_utf16(units))
    }

    fn bigint_value(heap: &mut Heap, value: i64) -> Value {
        Value::from_bigint(heap.alloc_bigint(BigInt::from(value)))
    }

    fn object_value(heap: &mut Heap) -> Value {
        let id = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        Value::from_object(id)
    }

    fn int(value: i32) -> Value {
        Value::from_i32(value)
    }

    #[test]
    fn numbers_hash_and_compare_under_same_value_zero() {
        let mut heap = Heap::new();
        let int_zero = int(0);
        let pos_zero = Value::from_f64(0.0);
        let neg_zero = Value::from_f64(-0.0);
        let nan = Value::from_f64(f64::NAN);
        let int_one = int(1);
        let float_one = Value::from_f64(1.0);
        assert!(same_value_zero(int_zero, pos_zero, &heap));
        assert!(same_value_zero(pos_zero, neg_zero, &heap));
        assert_eq!(
            hash_value(int_zero, &mut heap),
            hash_value(pos_zero, &mut heap)
        );
        assert_eq!(
            hash_value(pos_zero, &mut heap),
            hash_value(neg_zero, &mut heap)
        );
        assert!(same_value_zero(nan, nan, &heap));
        assert_eq!(hash_value(nan, &mut heap), hash_value(nan, &mut heap));
        assert!(same_value_zero(int_one, float_one, &heap));
        assert_eq!(
            hash_value(int_one, &mut heap),
            hash_value(float_one, &mut heap)
        );
        assert!(!same_value_zero(int_one, int(2), &heap));
    }

    #[test]
    fn strings_hash_and_compare_by_content() {
        let mut heap = Heap::new();
        let first = latin1_id(&mut heap, "hello");
        let second = latin1_id(&mut heap, "hello");
        assert_ne!(first.to_bits(), second.to_bits());
        assert!(same_value_zero(first, second, &heap));
        assert_eq!(hash_value(first, &mut heap), hash_value(second, &mut heap));
        let world = latin1_id(&mut heap, "world");
        assert!(!same_value_zero(first, world, &heap));
        let wide = utf16_id(&mut heap, &[0x61, 0x0100]);
        let wide_copy = utf16_id(&mut heap, &[0x61, 0x0100]);
        assert!(same_value_zero(wide, wide_copy, &heap));
        assert_eq!(
            hash_value(wide, &mut heap),
            hash_value(wide_copy, &mut heap)
        );
        let static_a = Value::from_string(StringId(98));
        let base = heap.strings.intern_latin1(b"az");
        let dynamic_a = Value::from_string(heap.strings.slice_view(base, 0, 1));
        assert!(same_value_zero(static_a, dynamic_a, &heap));
        assert_eq!(
            hash_value(static_a, &mut heap),
            hash_value(dynamic_a, &mut heap)
        );
    }

    #[test]
    fn bigints_objects_and_symbols_follow_same_value_zero() {
        let mut heap = Heap::new();
        let first = bigint_value(&mut heap, 42);
        let second = bigint_value(&mut heap, 42);
        let other = bigint_value(&mut heap, 43);
        assert_ne!(first.to_bits(), second.to_bits());
        assert!(same_value_zero(first, second, &heap));
        assert_eq!(hash_value(first, &mut heap), hash_value(second, &mut heap));
        assert!(!same_value_zero(first, other, &heap));
        let first_object = object_value(&mut heap);
        heap.roots.push(first_object);
        let second_object = object_value(&mut heap);
        heap.roots.pop();
        assert!(same_value_zero(first_object, first_object, &heap));
        assert!(!same_value_zero(first_object, second_object, &heap));
        assert_ne!(
            hash_value(first_object, &mut heap),
            hash_value(second_object, &mut heap)
        );
        let first_symbol = Value::from_symbol(heap.alloc_symbol(None, false));
        let second_symbol = Value::from_symbol(heap.alloc_symbol(None, false));
        assert!(same_value_zero(first_symbol, first_symbol, &heap));
        assert!(!same_value_zero(first_symbol, second_symbol, &heap));
        assert!(!same_value_zero(Value::TRUE, Value::FALSE, &heap));
    }
    #[test]
    fn short_string_hash_matches_across_all_representations_and_lengths() {
        let source = "abcdefghijklm";
        let mut heap = Heap::new();
        for len in 0..=source.len() {
            let text = &source[..len];
            let mut values = Vec::new();
            let direct = heap.strings.intern_str(text);
            values.push(Value::from_string(direct));
            let known = heap.strings.intern_known_ascii(text.as_bytes());
            values.push(Value::from_string(known));
            let padded = format!("xx{text}yy");
            let base = heap.strings.intern_str(&padded);
            let slice = heap.strings.slice_view(base, 2, len as u32);
            values.push(Value::from_string(slice));
            if len >= 2 {
                let mid = len / 2;
                let left = heap.strings.intern_str(&text[..mid]);
                let right = heap.strings.intern_str(&text[mid..]);
                let rope = heap.strings.rope(left, right);
                values.push(Value::from_string(rope));
            }
            let units: Vec<u16> = text.bytes().map(u16::from).collect();
            let utf16 = heap.strings.intern_utf16(&units);
            values.push(Value::from_string(utf16));
            if len <= 1 {
                let static_id = if len == 0 {
                    StringId::EMPTY
                } else {
                    StringId(u32::from(b'a') + 1)
                };
                values.push(Value::from_string(static_id));
            }
            let different = (len > 0).then(|| {
                let other = "z".repeat(len);
                Value::from_string(heap.strings.intern_str(&other))
            });
            let hashes: Vec<u32> = values
                .iter()
                .map(|&value| hash_value(value, &mut heap))
                .collect();
            for i in 0..values.len() {
                for j in 0..values.len() {
                    assert_eq!(hashes[i], hashes[j], "len {len}: {i} vs {j}");
                    assert!(
                        same_value_zero(values[i], values[j], &heap),
                        "len {len}: {i} vs {j}"
                    );
                }
            }
            if let Some(other) = different {
                for &value in &values {
                    assert!(!same_value_zero(value, other, &heap), "len {len}");
                }
            }
        }
    }

    #[test]
    fn seeded_collection_hashes_vary_across_seeds_and_avoid_xor_float_collisions() {
        let mut heap = Heap::new();
        let key_str = latin1_id(&mut heap, "attacker_key");
        let key_int = int(123_456);
        let key_float = Value::from_f64(1.5);
        let key_bigint = bigint_value(&mut heap, 987_654_321);
        let key_obj = object_value(&mut heap);
        let hash_with =
            |s: u64, v: Value, h: &mut Heap| hash_parts_with_seed(s, v, &mut h.strings, &h.bigints);

        let seed_a = 0x1111_2222_3333_4444;
        let seed_b = 0xaaaa_bbbb_cccc_dddd;
        for key in [key_str, key_int, key_float, key_bigint, key_obj] {
            let ha = hash_with(seed_a, key, &mut heap);
            let hb = hash_with(seed_b, key, &mut heap);
            assert_eq!(ha, hash_with(seed_a, key, &mut heap));
            assert_ne!(ha, hb);
        }

        // Distinct doubles whose high/low halves share an XOR delta must not collide.
        let base_bits = 1.5f64.to_bits();
        let colliding_bits = base_bits ^ 0x0000_0001_0000_0001;
        let left = Value::from_f64(f64::from_bits(base_bits));
        let right = Value::from_f64(f64::from_bits(colliding_bits));
        assert!(!same_value_zero(left, right, &heap));
        assert_ne!(
            hash_with(seed_a, left, &mut heap),
            hash_with(seed_a, right, &mut heap)
        );
        // SameValueZero equality remains preserved for arbitrary seeds.
        assert_eq!(
            hash_with(seed_a, int(0), &mut heap),
            hash_with(seed_a, Value::from_f64(-0.0), &mut heap)
        );
    }

    #[test]
    fn flat_slice_and_rope_text_share_one_map_key_and_long_slices_hash_in_place() {
        let mut heap = Heap::new();
        for text in ["short_key", "a_long_map_key_that_does_not_fit_inline"] {
            let padded = format!("xx{text}yy");
            let parent = heap.strings.intern_latin1(padded.as_bytes());
            let slice = heap.strings.slice(parent, 2, text.len() as u32);
            let mid = text.len() / 2;
            let left = heap.strings.intern_latin1(&text.as_bytes()[..mid]);
            let right = heap.strings.intern_latin1(&text.as_bytes()[mid..]);
            let rope = heap.strings.rope(left, right);
            let flat = Value::from_string(heap.strings.intern_latin1(text.as_bytes()));
            let expected = hash_value(flat, &mut heap);
            for value in [flat, Value::from_string(slice), Value::from_string(rope)] {
                assert_eq!(hash_value(value, &mut heap), expected, "{text}");
                assert!(same_value_zero(flat, value, &heap), "{text}");
            }
            assert!(!heap.strings.needs_flatten(rope), "{text}");
        }
        let long = "x".repeat(200);
        let parent = heap.strings.intern_latin1(long.as_bytes());
        let slice = heap.strings.slice(parent, 5, 150);
        let before = heap.strings.live_bytes();
        let _ = hash_value(Value::from_string(slice), &mut heap);
        assert_eq!(heap.strings.live_bytes(), before);
    }

    #[test]
    fn i32_hash_paths_agree_bit_for_bit() {
        let mut heap = Heap::new();
        for seed in [0x1111_2222_3333_4444u64, 0xaaaa_bbbb_cccc_dddd, 1, u64::MAX] {
            let (k0, k1) = i32_hash_keys(seed);
            for n in [0, 1, -1, 42, 123_456, i32::MIN, i32::MAX] {
                let direct = hash_i32_value(seed, Value::from_i32(n));
                let keyed = hash_i32_keyed(k0, k1, n);
                let from_int = hash_parts_with_seed(
                    seed,
                    Value::from_i32(n),
                    &mut heap.strings,
                    &heap.bigints,
                );
                let from_f64 = hash_parts_with_seed(
                    seed,
                    Value::from_f64(f64::from(n)),
                    &mut heap.strings,
                    &heap.bigints,
                );
                assert_eq!(direct, keyed, "seed={seed:#x} n={n}");
                assert_eq!(direct, from_int, "seed={seed:#x} n={n}");
                assert_eq!(direct, from_f64, "seed={seed:#x} n={n}");
            }
        }
    }
}
