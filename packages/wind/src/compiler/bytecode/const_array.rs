// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Packed primitive constant arrays stored on chunks and copied on evaluation.
//! Shared by the compiler, verifier, collector and Kani proof crate.

use alloc::boxed::Box;

use crate::value::Value;

/// Packed primitive array literal stored on a chunk and copied on each evaluation.
/// `Values` holds numbers, null, booleans, undefined and strings. Every string is also in the
/// chunk's constants, so the collector marks it there and swap keeps it as a root.
#[derive(Clone, Debug)]
pub enum ConstArray {
    I32(Box<[i32]>),
    F64(Box<[f64]>),
    Values(Box<[Value]>),
}

impl ConstArray {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::I32(items) => items.len(),
            Self::F64(items) => items.len(),
            Self::Values(items) => items.len(),
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::I32(items) => items.len() * core::mem::size_of::<i32>(),
            Self::F64(items) => items.len() * core::mem::size_of::<f64>(),
            Self::Values(items) => items.len() * core::mem::size_of::<Value>(),
        }
    }

    #[inline]
    pub(crate) fn is_primitive_value(value: Value) -> bool {
        if value.is_f64() {
            return !value.as_f64_unchecked().is_nan()
                || value.to_bits() == crate::value::CANON_NAN;
        }
        if value.is_string() {
            return value.to_bits() >> 32 == crate::value::TAG_STRING >> 32;
        }
        value.is_i32() || value.is_null() || value.is_undefined() || value.is_bool()
    }
}
