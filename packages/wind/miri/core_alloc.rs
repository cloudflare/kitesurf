// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Miri crate root wiring the shipped core allocator modules without copying them.
// `small_alloc` runs in its own target; test filters select `talc_heap` or `swap_alloc`.
#[allow(dead_code)]
mod small_alloc;
#[allow(dead_code)]
mod swap_alloc;
#[allow(dead_code)]
mod talc_heap;
