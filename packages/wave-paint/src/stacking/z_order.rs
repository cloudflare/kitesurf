// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stable z-index ordering for stacking context buckets.
use super::buckets::ContextItem;

/// Buckets at least this long sort by an 8-bit LSD radix pass per byte that actually varies.
const RADIX_MIN_ITEMS: usize = 64;

/// Order a z-index bucket stably, so equal z-indexes keep their tree order in either path.
pub(super) fn sort_z_index(items: &mut Vec<ContextItem>, buffer: &mut Vec<ContextItem>) {
    let len = items.len();
    if len < RADIX_MIN_ITEMS {
        items.sort_by_key(|item| item.z_index);
        return;
    }
    let key = |item: &ContextItem| (item.z_index as u32) ^ 0x8000_0000;
    let (mut any, mut all) = (0u32, !0u32);
    for item in items.iter() {
        let bits = key(item);
        any |= bits;
        all &= bits;
    }
    let varying = any ^ all;
    if varying == 0 {
        return;
    }
    buffer.clear();
    buffer.extend_from_slice(items);
    let mut counts = [0u32; 256];
    for shift in (0..u32::BITS).step_by(8) {
        if (varying >> shift) & 0xff == 0 {
            continue;
        }
        counts.fill(0);
        for item in items.iter() {
            counts[((key(item) >> shift) & 0xff) as usize] += 1;
        }
        let mut total = 0u32;
        for count in counts.iter_mut() {
            let bucket = *count;
            *count = total;
            total += bucket;
        }
        for item in items.iter() {
            let byte = ((key(item) >> shift) & 0xff) as usize;
            let slot = counts[byte] as usize;
            counts[byte] += 1;
            if let Some(out) = buffer.get_mut(slot) {
                *out = *item;
            }
        }
        // Each pass writes into `buffer` and swaps, so the sorted data stays in `items`.
        std::mem::swap(items, buffer);
    }
    buffer.clear();
}
