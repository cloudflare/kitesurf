// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sorts whose comparator is erased to a trait object. A unique closure type
//! monomorphizes `slice::sort_by` once per closure; `&mut dyn FnMut` shares
//! one instantiation per element type instead.

use core::cmp::Ordering;

pub fn stable_by<T>(slice: &mut [T], compare: &mut dyn FnMut(&T, &T) -> Ordering) {
    slice.sort_by(compare);
}
