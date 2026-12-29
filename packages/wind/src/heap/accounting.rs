// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heap live-byte accounting across object cells, strings, and owned buffers.

impl super::Heap {
            | self.bigints.has_grown()
            | self.weak_maps.has_grown()
            | self.weak_sets.has_grown()
            | self.finalization_registries.has_grown()
            | self.promises.has_grown()
            | self.generators.has_grown()
            | self.arguments.has_grown()
            | self.stack_traces.has_grown();
        self.weak_maps.expect_growth();
        self.weak_sets.expect_growth();
        self.finalization_registries.expect_growth();
        self.promises.expect_growth();
        self.generators.expect_growth();
        self.arguments.expect_growth();
        self.stack_traces.expect_growth();
    /// Returns live object cell bytes, arena slots, owned buffers, shapes and the host memory
    /// that wrappers keep alive.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
            + self.shapes.held_bytes()
            + self.external.bytes()
    }

    }
}
