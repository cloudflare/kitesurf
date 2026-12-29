// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[path = "../src/value.rs"]
mod value;

use value::{CANON_NAN, TAG_DEAD, TAG_SPECIAL, Value};

const NEG_CANON_NAN: u64 = CANON_NAN | (1u64 << 63);
const EXP_MASK: u64 = 0x7FF0_0000_0000_0000;
const MANT_MASK: u64 = 0x000F_FFFF_FFFF_FFFF;

fn is_allowed_f64_bits(bits: u64) -> bool {
    let is_nan = (bits & EXP_MASK) == EXP_MASK && (bits & MANT_MASK) != 0;
    !is_nan || bits == CANON_NAN || bits == NEG_CANON_NAN
}

/// Proves every non-NaN double and both x86-64 preferred quiet NaNs stay below TAG_SPECIAL,
/// classify solely as f64 numbers, and preserve the UpvalueCell TAG_DEAD niche.
#[kani::proof]
fn prove_preferred_nan_tag_safety() {
    let bits: u64 = kani::any();
    kani::assume(is_allowed_f64_bits(bits));
    let v = Value::from_bits(bits);
    assert!(bits < TAG_SPECIAL);
    assert!(v.is_f64());
    assert!(v.is_number());
    assert!(!v.is_i32());
    assert!(!v.is_gc_managed());
    assert!(!v.is_object());
    assert!(!v.is_string());
    assert!(!v.is_symbol());
    assert!(!v.is_bigint());
    assert!(!v.is_nullish());
    assert!(!v.is_loosely_nullish());
    assert!(!v.is_bool());
    assert!(!v.is_empty());
    assert!(!v.is_dead_poison());
    assert!((bits ^ TAG_DEAD) >= (1u64 << 48));
    kani::cover!(bits == CANON_NAN);
    kani::cover!(bits == NEG_CANON_NAN);
    kani::cover!((bits & EXP_MASK) != EXP_MASK);
}

/// Proves Value::same_value and Value::same_value_zero treat both x86-64 preferred quiet NaN
/// patterns (0x7FF8 and 0xFFF8) as equivalent to each other and distinct from other values.
#[kani::proof]
fn prove_preferred_nan_equivalence() {
    let a_bits: u64 = kani::any();
    let b_bits: u64 = kani::any();
    kani::assume(a_bits == CANON_NAN || a_bits == NEG_CANON_NAN);
    kani::assume(is_allowed_f64_bits(b_bits));
    let a = Value::from_bits(a_bits);
    let b = Value::from_bits(b_bits);
    let b_is_nan = b_bits == CANON_NAN || b_bits == NEG_CANON_NAN;
    assert_eq!(Value::same_value(a, b), b_is_nan);
    assert_eq!(Value::same_value(b, a), b_is_nan);
    assert_eq!(Value::same_value_zero(a, b), b_is_nan);
    assert_eq!(Value::same_value_zero(b, a), b_is_nan);
    let int_val = Value::from_i32(kani::any());
    assert!(!Value::same_value(a, int_val));
    assert!(!Value::same_value_zero(a, int_val));
    kani::cover!(a_bits == CANON_NAN && b_bits == NEG_CANON_NAN);
    kani::cover!(a_bits == NEG_CANON_NAN && b_bits == CANON_NAN);
    kani::cover!(!b_is_nan);
}

#[allow(dead_code)]
fn main() {}
