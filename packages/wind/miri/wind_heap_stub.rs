// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Minimal `wind::heap` side-channel matching `packages/wind/src/platform{,/generic}.rs`.
// Keeps allocator Miri targets fast without compiling the full JS engine per target.
pub mod heap {
    use core::sync::atomic::{AtomicUsize, Ordering};

    pub static CELL_TABLE: AtomicUsize = AtomicUsize::new(0);
    static ROOM_PTR: AtomicUsize = AtomicUsize::new(0);
    static ROOM_OLD: AtomicUsize = AtomicUsize::new(0);
    static ROOM_NEW: AtomicUsize = AtomicUsize::new(0);

    pub fn cell_table_hint() -> usize {
        CELL_TABLE.load(Ordering::Relaxed)
    }

    pub fn clear_cell_table_hint() {
        CELL_TABLE.store(0, Ordering::Release);
    }

    pub fn set_room_request(ptr: usize, old_bytes: usize, new_bytes: usize) {
        ROOM_PTR.store(ptr, Ordering::Relaxed);
        ROOM_OLD.store(old_bytes, Ordering::Relaxed);
        ROOM_NEW.store(new_bytes, Ordering::Relaxed);
    }

    pub fn take_room_request() -> Option<(usize, usize, usize)> {
        let new_bytes = ROOM_NEW.swap(0, Ordering::Relaxed);
        if new_bytes == 0 {
            return None;
        }
        Some((
            ROOM_PTR.load(Ordering::Relaxed),
            ROOM_OLD.load(Ordering::Relaxed),
            new_bytes,
        ))
    }
}
