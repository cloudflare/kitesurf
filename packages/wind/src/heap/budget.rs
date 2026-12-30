// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 32-bit handle exhaustion guards.

use super::PAGE_GRANULES;

pub const MAX_ARENA_SLOTS: usize = u32::MAX as usize;
pub const MAX_SLAB_GRANULES: usize = (u32::MAX - PAGE_GRANULES) as usize;
pub const MAX_UPVAL_LIST_INDEX: usize = (u32::MAX >> 3) as usize;

#[inline(always)]
pub(crate) fn checked_arena_slot(index: usize) -> u32 {
    assert!(
        index > 0 && index < MAX_ARENA_SLOTS,
        "arena slot overflow at {index}"
    );
    index as u32
}

#[inline(always)]
pub(crate) fn checked_next_page_start(cells_len: usize) -> u32 {
    assert!(
        cells_len >= PAGE_GRANULES as usize && cells_len <= MAX_SLAB_GRANULES,
        "slab granule overflow at {cells_len}"
    );
    cells_len as u32
}
