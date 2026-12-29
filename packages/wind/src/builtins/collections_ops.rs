// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use core::hash::{Hash, Hasher};

use crate::heap::Heap;

const DOMAIN_OBJ: u64 = 0x5555_5555_a5a5_a5a5;
const DOMAIN_NUMBER: u64 = 0x243f_6a88_85a3_08d3;
const DOMAIN_BIGINT: u64 = 0x1319_8a2e_0370_7344;
const DOMAIN_RAW: u64 = 0xa409_3822_299f_31d0;


pub(crate) fn hash_parts(
    value: Value,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    seed: u64,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
        return hash_u32(seed ^ DOMAIN_OBJ, value.to_bits() as u32);
    seed: u64,
        let hash = hash_u64(seed ^ DOMAIN_NUMBER, bits);
        return (hash ^ (hash >> 32)) as u32;
        let mut hasher = SeededHasher::new(seed ^ DOMAIN_BIGINT);
    }
    let hash = hash_u64(seed ^ DOMAIN_RAW, value.to_bits());
    (hash ^ (hash >> 32)) as u32
}

/// Compares `left` and `right` with ECMAScript `SameValueZero`.
pub fn same_value_zero(left: Value, right: Value, heap: &Heap) -> bool {
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
    if left.to_bits() == right.to_bits() {
        return true;
    }
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
    if Value::both_number(left, right) {
        return Value::same_value_zero(left, right);
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
    }
    if let (Some(a), Some(b)) = (left.as_bigint(), right.as_bigint()) {
    }
    false
}

    hasher: &mut SeededHasher,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
        Some(value) => value.hash(hasher),
        None => hasher.write_u32(id.raw()),
    }
}

    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
        (Some(a), Some(b)) => a == b,
        _ => left == right,
    }
}

#[cfg(test)]
mod tests {
    use crate::bigint::BigInt;

    use super::*;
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
        let int_zero = int(0);
        let pos_zero = Value::from_f64(0.0);
        let neg_zero = Value::from_f64(-0.0);
        let nan = Value::from_f64(f64::NAN);
        let int_one = int(1);
        let float_one = Value::from_f64(1.0);
        assert!(same_value_zero(int_zero, pos_zero, &heap));
        assert!(same_value_zero(pos_zero, neg_zero, &heap));
        assert!(same_value_zero(nan, nan, &heap));
        assert!(same_value_zero(int_one, float_one, &heap));
        assert!(!same_value_zero(int_one, int(2), &heap));
    }

    #[test]
        let mut heap = Heap::new();
        let first = latin1_id(&mut heap, "hello");
        let second = latin1_id(&mut heap, "hello");
        assert_ne!(first.to_bits(), second.to_bits());
        assert!(same_value_zero(first, second, &heap));
        let world = latin1_id(&mut heap, "world");
        assert!(!same_value_zero(first, world, &heap));
        let wide = utf16_id(&mut heap, &[0x61, 0x0100]);
        let wide_copy = utf16_id(&mut heap, &[0x61, 0x0100]);
        assert!(same_value_zero(wide, wide_copy, &heap));
        let static_a = Value::from_string(StringId(98));
        let base = heap.strings.intern_latin1(b"az");
        assert!(same_value_zero(static_a, dynamic_a, &heap));
    }

    #[test]
    fn bigints_objects_and_symbols_follow_same_value_zero() {
        let mut heap = Heap::new();
        let first = bigint_value(&mut heap, 42);
        let second = bigint_value(&mut heap, 42);
        let other = bigint_value(&mut heap, 43);
        assert_ne!(first.to_bits(), second.to_bits());
        assert!(same_value_zero(first, second, &heap));
        assert!(!same_value_zero(first, other, &heap));
        let first_object = object_value(&mut heap);
        heap.roots.push(first_object);
        let second_object = object_value(&mut heap);
        heap.roots.pop();
        assert!(same_value_zero(first_object, first_object, &heap));
        assert!(!same_value_zero(first_object, second_object, &heap));
        assert_ne!(
        );
        let first_symbol = Value::from_symbol(heap.alloc_symbol(None, false));
        let second_symbol = Value::from_symbol(heap.alloc_symbol(None, false));
        assert!(same_value_zero(first_symbol, first_symbol, &heap));
        assert!(!same_value_zero(first_symbol, second_symbol, &heap));
        assert!(!same_value_zero(Value::TRUE, Value::FALSE, &heap));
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
}
