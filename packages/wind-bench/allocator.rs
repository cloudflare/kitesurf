// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Core's Wasm allocator for wind_bench, compiled from the same source files.

// Core also uses the memory statistics and the code-swap hook, which a benchmark does not need.
#![allow(dead_code)]

#[path = "../core/src/small_alloc.rs"]
mod small_alloc;
#[path = "../core/src/talc_heap.rs"]
mod talc_heap;
#[path = "../core/src/swap_alloc.rs"]
mod swap_alloc;

pub use swap_alloc::SwapAlloc;

/// Registers core's zeroed ArrayBuffer backing-store allocator without a swap hook.
pub fn init() {
    wind::heap::set_zeroed_bytes_alloc(swap_alloc::try_alloc_zeroed_vec);
}
