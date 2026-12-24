// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SameValueZero hashing and equality of `Map` and `Set` keys. They live together because
//! a key is only found when both agree on every representation of its value.

use core::hash::{Hash, Hasher};

use rustc_hash::FxHasher;

use crate::heap::Heap;
use crate::string::StringKind;
use crate::value::{BigIntId, CANON_NAN, StringId, Value};

const DOMAIN_NUMBER: u8 = 1;
const DOMAIN_STRING: u8 = 2;
const DOMAIN_BIGINT: u8 = 3;
const DOMAIN_RAW: u8 = 4;

#[cfg(test)]
thread_local! {
    pub(crate) static COMPARISONS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

/// Every pair that `same_value_zero` accepts must hash alike, whatever its representation.
/// Objects and symbols hash their id, which is stable because the collector never moves them.
pub fn hash_value(value: Value, heap: &mut Heap) -> u32 {
    hash_parts(value, &mut heap.strings, &heap.bigints)
}

/// Fold high IEEE-754 exponent and mantissa bits into the low half before multiplying.
/// Small integers stored as doubles have 45+ trailing zero bits and would otherwise cluster.
#[inline(always)]
fn mix64(domain: u8, bits: u64) -> u32 {
    let folded = (bits ^ (bits >> 32)).wrapping_add(u64::from(domain));
    let mixed = folded.wrapping_mul(0x517c_c1b7_2722_0a95);
    (mixed ^ (mixed >> 32)) as u32
}

#[inline(always)]
fn mix32(value: u32) -> u32 {
    let mixed = value.wrapping_mul(0x9e37_79b1);
    mixed ^ (mixed >> 16)
}

#[inline(always)]
pub(crate) fn hash_parts(
    value: Value,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    if value.is_i32() {
        return mix32((value.to_bits() as u32).wrapping_add(1));
    }
    if value.is_object() {
        return mix32((value.to_bits() as u32) ^ 0x5555_5555);
    }
    hash_parts_slow(value, strings, bigints)
}

#[inline(never)]
fn hash_parts_slow(
    value: Value,
    strings: &mut crate::string::StringArena,
    bigints: &crate::heap::Arena<crate::bigint::BigInt>,
) -> u32 {
    if value.is_f64() {
        let number = value.as_f64_unchecked();
        let int = number as i32;
        if f64::from(int) == number {
            return mix32((int as u32).wrapping_add(1));
        }
        if number.is_nan() {
            return hash_nan();
        }
        return mix64(DOMAIN_NUMBER, number.to_bits());
    }
    if let Some(id) = value.as_string() {
        return mix64(DOMAIN_STRING, u64::from(strings.hash_of(id)));
    }
    if let Some(id) = value.as_bigint() {
        return hash_bigint_cold(bigints, id);
    }
    mix64(DOMAIN_RAW, value.to_bits())
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn hash_nan() -> u32 {
    mix64(DOMAIN_NUMBER, CANON_NAN)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn hash_bigint_cold(bigints: &crate::heap::Arena<crate::bigint::BigInt>, id: BigIntId) -> u32 {
    let mut hasher = FxHasher::default();
    hasher.write_u8(DOMAIN_BIGINT);
    match bigints.get_raw(id.raw()) {
        Some(value) => value.hash(&mut hasher),
        None => hasher.write_u32(id.raw()),
    }
    let hash = hasher.finish();
    (hash ^ (hash >> 32)) as u32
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
    if Value::both_i32(left, right) {
        return false;
    }
    if let Some(a) = left.as_string()
        && let Some(b) = right.as_string()
    {
        let len = strings.len(a);
        if len != strings.len(b) {
            return false;
        }
        return string_eq_in(strings, a, b, len);
    }
    if Value::both_number(left, right) {
        return Value::same_value_zero(left, right);
    }
    if let Some(a) = left.as_bigint()
        && let Some(b) = right.as_bigint()
    {
        return bigint_eq_in(bigints, a, b);
    }
    false
}

#[cold]
#[inline(never)]
#[optimize(size)]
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

fn string_eq_in(
    strings: &crate::string::StringArena,
    left: StringId,
    right: StringId,
    len: u32,
) -> bool {
    if len == 0 {
        return true;
    }
    if !left.is_gc_managed() && !right.is_gc_managed() {
        return false;
    }
    if !left.is_gc_managed() || !right.is_gc_managed() {
        return strings.same_text(left, right);
    }
    let Some(left_data) = strings.get(left) else {
        return false;
    };
    let Some(right_data) = strings.get(right) else {
        return false;
    };
    match (&left_data.kind, &right_data.kind) {
        (StringKind::Ascii(a), StringKind::Ascii(b)) => a == b,
        (StringKind::Ascii(a), StringKind::Latin1(b)) => a.as_bytes() == b.as_ref(),
        (StringKind::Latin1(a), StringKind::Ascii(b)) => a.as_ref() == b.as_bytes(),
        (StringKind::Latin1(a), StringKind::Latin1(b)) => a == b,
        (StringKind::Utf16(a), StringKind::Utf16(b)) => a == b,
        _ => string_eq_fallback(strings, left, right),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn string_eq_fallback(
    strings: &crate::string::StringArena,
    left: StringId,
    right: StringId,
) -> bool {
    strings.same_text(left, right)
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
}
