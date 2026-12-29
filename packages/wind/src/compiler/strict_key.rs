// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::value::Value;

/// Returns the form that all numbers equal to this one share. NaN is not even equal to itself
/// and has none. Strings keep their id, although the same text can have another one.
pub(crate) fn strict_key(value: Value) -> Option<Value> {
    if !value.is_f64() {
        return Some(value);
    }
    let number = value.as_f64_unchecked();
    (!number.is_nan()).then(|| Value::from_number(number + 0.0))
}
