// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heap live-byte accounting across object cells, strings, and owned buffers.

impl super::Heap {
    /// Returns live object cell bytes, owned buffers and the host memory that wrappers keep alive.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
            + self.strings.live_bytes()
            + self.elements.buffer_bytes()
            + self.overflows.buffer_bytes()
            + self.dicts.buffer_bytes()
            + self.closures.buffer_bytes()
            + self.upvalues.buffer_bytes()
            + self.array_buffers.buffer_bytes()
            + self.typed_arrays.buffer_bytes()
            + self.maps.buffer_bytes()
            + self.sets.buffer_bytes()
            + self.weak_maps.buffer_bytes()
            + self.weak_sets.buffer_bytes()
            + self.weak_refs.buffer_bytes()
            + self.finalization_registries.buffer_bytes()
            + self.proxies.buffer_bytes()
            + self.regexps.buffer_bytes()
            + self.promises.buffer_bytes()
            + self.native_slots.buffer_bytes()
            + self.generators.buffer_bytes()
            + self.arguments.buffer_bytes()
            + self.stack_traces.buffer_bytes()
            + self.symbols.buffer_bytes()
            + self.bigints.buffer_bytes()
            + self.external.bytes()
    }

    /// Returns `true` when every arena's tracked buffer total matches its live slots.
    pub fn accounting_exact(&self) -> bool {
        self.elements.accounting_exact()
            && self.overflows.accounting_exact()
            && self.dicts.accounting_exact()
            && self.closures.accounting_exact()
            && self.upvalues.accounting_exact()
            && self.array_buffers.accounting_exact()
            && self.typed_arrays.accounting_exact()
            && self.maps.accounting_exact()
            && self.sets.accounting_exact()
            && self.weak_maps.accounting_exact()
            && self.weak_sets.accounting_exact()
            && self.weak_refs.accounting_exact()
            && self.finalization_registries.accounting_exact()
            && self.proxies.accounting_exact()
            && self.regexps.accounting_exact()
            && self.promises.accounting_exact()
            && self.native_slots.accounting_exact()
            && self.generators.accounting_exact()
            && self.arguments.accounting_exact()
            && self.stack_traces.accounting_exact()
            && self.symbols.accounting_exact()
            && self.bigints.accounting_exact()
            && self.external.accounting_exact()
            && self.strings.dynamic.accounting_exact()
    }
}
