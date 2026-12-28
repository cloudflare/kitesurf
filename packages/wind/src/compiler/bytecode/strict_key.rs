// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canonical constant-key normalization for `CmpConstJmp` and `Switch` case tables.
//! Shared by `compiler/case_table.rs`, `compiler/verify/const_arrays.rs`, and Kani proofs.

use crate::value::Value;

/// Returns the form that all numbers equal to this one share; NaN is not equal to itself.
/// Strings keep their id, although the same text can have another one.
pub(crate) fn strict_key(value: Value) -> Option<Value> {
    if !value.is_f64() {
        return Some(value);
    }
    let number = value.as_f64_unchecked();
    (!number.is_nan()).then(|| Value::from_number(number + 0.0))
}

#[cfg(test)]
mod tests {
    use super::strict_key;
    use crate::value::Value;

    #[test]
    fn normalizes_numbers_and_rejects_nan() {
        assert_eq!(strict_key(Value::from_f64(f64::NAN)), None);
        assert_eq!(strict_key(Value::from_f64(-0.0)), Some(Value::ZERO));
        assert_eq!(strict_key(Value::from_f64(0.0)), Some(Value::ZERO));
        assert_eq!(strict_key(Value::from_f64(2.0)), Some(Value::from_i32(2)));
        assert_eq!(strict_key(Value::from_f64(1.5)), Some(Value::from_f64(1.5)));
        assert_eq!(
            strict_key(Value::from_f64(f64::INFINITY)),
            Some(Value::from_f64(f64::INFINITY))
        );
        assert_eq!(strict_key(Value::from_i32(-7)), Some(Value::from_i32(-7)));
        assert_eq!(strict_key(Value::UNDEFINED), Some(Value::UNDEFINED));
        assert_eq!(strict_key(Value::NULL), Some(Value::NULL));
        assert_eq!(strict_key(Value::TRUE), Some(Value::TRUE));
    }
}
