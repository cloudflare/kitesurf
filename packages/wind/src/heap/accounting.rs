// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Heap live-byte accounting across object cells, strings, and owned buffers.

#[path = "obj_probe.rs"]
pub(crate) mod obj_probe;

macro_rules! counts {
    ($heap:ident: $($arena:ident)*) => {
        vec![$((
            stringify!($arena),
            $heap.$arena.buffer_bytes(),
            $heap.$arena.recompute_bytes(),
        )),*]
    };
}

macro_rules! memory {
    ($heap:ident: $($arena:ident)*) => {
        0 $(+ $heap.$arena.capacity_bytes() + $heap.$arena.recompute_bytes())*
    };
}

impl super::Heap {
    pub(crate) fn memory_parts(
        &self,
        texts: &mut crate::vm::memory::Texts,
    ) -> crate::vm::memory::HeapParts {
        use super::{ElementsKind, GRANULE_BYTES, ObjectId, SparseElements};
        use crate::vm::memory::{HeapParts, list, table};
        use core::fmt::Write as _;

        let str_stats = self
            .strings
            .memory_parts(&mut |text| texts.add_source(text));
        let (short_cache, view_cache) = self.strings.cache_bytes();
        let literal_sites = self
            .literal_sites
            .as_deref()
            .map_or(0, |table| table.memory_bytes());
        let key_strings = table(
            self.key_strings.capacity(),
            size_of::<(crate::atom::Atom, crate::value::StringId)>(),
        );
        let shape_stats = self.shapes.memory_parts();
        let (empty_arrays, shared_arrays) = if texts.detailed {
            obj_probe::array_counts(self)
        } else {
            (0, 0)
        };

        let slot_bytes = size_of::<Option<ElementsKind>>();
        let elem_cap = self.elements.slots.slots_capacity();
        let elem_len = self.elements.slots.slots_len() as usize;
        let elem_live = self.elements.slots.live_len();
        let elem_free = elem_cap.saturating_sub(elem_live);
        let elem_meta_b = self.elements.slots.meta_bytes();
        let elem_spares_b = self.elements.spares_capacity_bytes();
        let elem_has_values_b = self.elements.has_values.capacity_bytes();
        let elem_slots_cap_b = elem_cap * slot_bytes;
        let elem_slots_free_b = elem_free * slot_bytes;
        let mut empty_n = 0usize;
        let mut inline_i32_n = 0usize;
        let mut inline_i32_len = 0usize;
        let mut inline_val_n = 0usize;
        let mut i32_n = 0usize;
        let mut i32_len = 0usize;
        let mut i32_cap = 0usize;
        let mut i32_b = 0usize;
        let mut f64_n = 0usize;
        let mut f64_len = 0usize;
        let mut f64_cap = 0usize;
        let mut f64_b = 0usize;
        let mut val_n = 0usize;
        let mut val_len = 0usize;
        let mut val_cap = 0usize;
        let mut val_b = 0usize;
        let mut sparse_n = 0usize;
        let mut sparse_len = 0usize;
        let mut sparse_cap = 0usize;
        let mut sparse_b = 0usize;
        let mut elem_buf_b = 0usize;
        for (_, kind) in self.elements.slots.iter_live() {
            match kind {
                ElementsKind::Empty => empty_n += 1,
                ElementsKind::InlineI32 { len, .. } => {
                    inline_i32_n += 1;
                    inline_i32_len += usize::from(*len);
                }
                ElementsKind::InlineValue(_) => {
                    inline_val_n += 1;
                }
                ElementsKind::PackedI32(data) => {
                    let bytes = data.capacity() * size_of::<i32>();
                    i32_n += 1;
                    i32_len += data.len();
                    i32_cap += data.capacity();
                    i32_b += bytes;
                    elem_buf_b += bytes;
                }
                ElementsKind::PackedF64(data) => {
                    let bytes = data.capacity() * size_of::<f64>();
                    f64_n += 1;
                    f64_len += data.len();
                    f64_cap += data.capacity();
                    f64_b += bytes;
                    elem_buf_b += bytes;
                }
                ElementsKind::PackedValues(data) => {
                    let bytes = data.capacity() * size_of::<crate::value::Value>();
                    val_n += 1;
                    val_len += data.len();
                    val_cap += data.capacity();
                    val_b += bytes;
                    elem_buf_b += bytes;
                }
                ElementsKind::Sparse(map) => {
                    let bytes = size_of::<SparseElements>()
                        + table(map.capacity(), size_of::<(u32, crate::value::Value)>());
                    sparse_n += 1;
                    sparse_len += map.len();
                    sparse_cap += map.capacity();
                    sparse_b += bytes;
                    elem_buf_b += bytes;
                }
            }
        }

        let mut extra = String::new();
        if texts.detailed {
            let _ = writeln!(
                extra,
                "NAMES\tELEMS\tslots_cap={} slots_len={} live={} free_slots={} slots_cap_b={} slots_free_b={} meta_b={} spares_b={} has_values_b={} empty_arrays={} shared_arrays={} empty={} inline_i32={}/{} inline_val={} i32={}/{}/{}/{} f64={}/{}/{}/{} val={}/{}/{}/{} sparse={}/{}/{}/{}",
                elem_cap,
                elem_len,
                elem_live,
                elem_free,
                elem_slots_cap_b,
                elem_slots_free_b,
                elem_meta_b,
                elem_spares_b,
                elem_has_values_b,
                empty_arrays,
                shared_arrays,
                empty_n,
                inline_i32_n,
                inline_i32_len,
                inline_val_n,
                i32_n,
                i32_len,
                i32_cap,
                i32_b,
                f64_n,
                f64_len,
                f64_cap,
                f64_b,
                val_n,
                val_len,
                val_cap,
                val_b,
                sparse_n,
                sparse_len,
                sparse_cap,
                sparse_b
            );
            let _ = writeln!(
                extra,
                "NAMES\tSTRINGS\tslots_cap={} slots_len={} live={} free_slots={} slots_cap_b={} slots_free_b={} meta_b={} lit_b={} ascii_inline={}/{} ascii_heap={}/{}/{} latin1={}/{}/{} utf16={}/{}/{} slice_gc={}/{} slice_shared={}/{} slice_buf={}/{} slice_wide={}/{} wide={}/{}/{}/{}/{} rope={}/{} chunk512k={}/{} shared_slots={}/{} buffers={}/{}/{}/{}",
                str_stats.slots_cap,
                str_stats.slots_len,
                str_stats.live,
                str_stats.free_slots,
                str_stats.slots_cap_b,
                str_stats.slots_free_b,
                str_stats.meta_b,
                str_stats.lit_b,
                str_stats.ascii_inline_n,
                str_stats.ascii_inline_units,
                str_stats.ascii_heap_n,
                str_stats.ascii_heap_units,
                str_stats.ascii_heap_b,
                str_stats.latin1_n,
                str_stats.latin1_units,
                str_stats.latin1_b,
                str_stats.utf16_n,
                str_stats.utf16_units,
                str_stats.utf16_b,
                str_stats.slice_gc_n,
                str_stats.slice_gc_units,
                str_stats.slice_shared_n,
                str_stats.slice_shared_units,
                str_stats.slice_buf_n,
                str_stats.slice_buf_units,
                str_stats.slice_wide_n,
                str_stats.slice_wide_units,
                str_stats.wide_n,
                str_stats.wide_narrow_b,
                str_stats.wide_wide_b,
                str_stats.wide_index_b,
                str_stats.wide_vec_b,
                str_stats.rope_n,
                str_stats.rope_units,
                str_stats.chunk512k_n,
                str_stats.chunk512k_b,
                str_stats.shared_slots_n,
                str_stats.shared_slots_cap_b,
                str_stats.buffers_n,
                str_stats.buffers_len,
                str_stats.buffers_cap,
                str_stats.buffers_vec_b
            );
            macro_rules! arena_line {
                ($out:expr, $name:literal, $arena:ident) => {{
                    let arena = &self.$arena;
                    let cap = arena.slots_capacity();
                    let live = arena.live_len();
                    let meta_b = arena.meta_bytes();
                    let total = arena.capacity_bytes();
                    let slots_cap_b = total.saturating_sub(meta_b);
                    let slot_b = slots_cap_b.checked_div(cap).unwrap_or(0);
                    let slots_free_b = cap.saturating_sub(live) * slot_b;
                    let buf_b = arena.recompute_bytes();
                    let _ = writeln!(
                        $out,
                        "NAMES\tARENAS\tname={} live={} cap={} slot_B={} slots_cap_b={} slots_free_b={} buf_B={} meta_b={}",
                        $name, live, cap, slot_b, slots_cap_b, slots_free_b, buf_b, meta_b
                    );
                }};
            }
            arena_line!(extra, "dicts", dicts);
            arena_line!(extra, "closures", closures);
            arena_line!(extra, "upvalues", upvalues);
            arena_line!(extra, "array_buffers", array_buffers);
            arena_line!(extra, "typed_arrays", typed_arrays);
            if self.array_buffers.live_len() > 0 {
                let b = self.array_buffers.size_buckets();
                let _ = writeln!(
                    extra,
                    "NAMES\tOBJ_BUFFERS\tb0={}:{} b1_64={}:{} b65_256={}:{} b257_1k={}:{} b1k_4k={}:{} b4k_64k={}:{} b64kp={}:{}",
                    b[0].0,
                    b[0].1,
                    b[1].0,
                    b[1].1,
                    b[2].0,
                    b[2].1,
                    b[3].0,
                    b[3].1,
                    b[4].0,
                    b[4].1,
                    b[5].0,
                    b[5].1,
                    b[6].0,
                    b[6].1
                );
            }
            arena_line!(extra, "maps", maps);
            arena_line!(extra, "sets", sets);
            arena_line!(extra, "weak_maps", weak_maps);
            arena_line!(extra, "weak_sets", weak_sets);
            arena_line!(extra, "promises", promises);
            arena_line!(extra, "native_slots", native_slots);
            {
                let arena = &self.bigints;
                let cap = arena.slots_capacity();
                let live = arena.live_len();
                let meta_b = arena.meta_bytes();
                let total = arena.capacity_bytes();
                let slots_cap_b = total.saturating_sub(meta_b);
                let slot_b = slots_cap_b.checked_div(cap).unwrap_or(0);
                let slots_free_b = cap.saturating_sub(live) * slot_b;
                let buf_b = arena.recompute_bytes();
                let mut inline = 0usize;
                let mut heap = 0usize;
                for (_, value) in self.bigints.iter_live() {
                    if value.magnitude().heap_limbs().is_some() {
                        heap += 1;
                    } else {
                        inline += 1;
                    }
                }
                let _ = writeln!(
                    extra,
                    "NAMES\tARENAS\tname=bigints live={} cap={} slot_B={} slots_cap_b={} slots_free_b={} buf_B={} meta_b={} inline={} heap={}",
                    live, cap, slot_b, slots_cap_b, slots_free_b, buf_b, meta_b, inline, heap
                );
            }
            arena_line!(extra, "symbols", symbols);
            arena_line!(extra, "generators", generators);
            arena_line!(extra, "arguments", arguments);
            arena_line!(extra, "proxies", proxies);
            arena_line!(extra, "weak_refs", weak_refs);
            arena_line!(extra, "finalization_registries", finalization_registries);
            arena_line!(extra, "stack_traces", stack_traces);
            let spare_live = self.spare_lists.list_count();
            let spare_buf_b = spare_live * 4 * size_of::<crate::value::UpvalId>();
            let spare_meta_b = self
                .spare_lists
                .capacity_bytes()
                .saturating_sub(spare_buf_b);
            let _ = writeln!(
                extra,
                "NAMES\tARENAS\tname=spare_lists live={} buf_B={} meta_b={}",
                spare_live, spare_buf_b, spare_meta_b
            );
            let _ = writeln!(
                extra,
                "NAMES\tSHAPES\tshapes_len={} shapes_cap={} shapes_b={} names_len={} names_cap={} names_vec_b={} names_inner_b={} symbols_len={} symbols_cap={} symbols_b={} trans_tables_count={} trans_tables_b={} lookups_count={} lookups_b={} total_B={}",
                shape_stats.shapes_len,
                shape_stats.shapes_cap,
                shape_stats.shapes_b,
                shape_stats.names_len,
                shape_stats.names_cap,
                shape_stats.names_vec_b,
                shape_stats.names_inner_b,
                shape_stats.symbols_len,
                shape_stats.symbols_cap,
                shape_stats.symbols_b,
                shape_stats.trans_tables_count,
                shape_stats.trans_tables_b,
                shape_stats.lookups_count,
                shape_stats.lookups_b,
                shape_stats.total_bytes
            );
            if extra.ends_with('\n') {
                extra.pop();
            }
        }

        let lists = self.marks.capacity_bytes()
            + list(&self.page_class)
            + list(&self.written)
            + self.pages.capacity_bytes()
            + self.roots.capacity_bytes()
            + list(&self.keep_during_job)
            + list(&self.pending_finalizations)
            + table(
                self.stack_trace_objects.capacity(),
                size_of::<(ObjectId, u32)>(),
            )
            + self.external.metadata_bytes()
            + self
                .unswept
                .as_deref()
                .map_or(0, super::unswept::Unswept::capacity_bytes);
        let parts = vec![
            ("objects", self.live_bytes),
            ("props", self.buffers.bytes),
            (
                "room",
                (self.cells.capacity() * GRANULE_BYTES)
                    .saturating_sub(self.live_bytes + self.buffers.bytes),
            ),
            ("strings", str_stats.total_bytes),
            (
                "arrays",
                self.elements.slots.capacity_bytes()
                    + elem_buf_b
                    + elem_spares_b
                    + elem_has_values_b,
            ),
            ("dicts", memory!(self: dicts)),
            (
                "closures",
                self.spare_lists.capacity_bytes() + memory!(self: closures upvalues),
            ),
            ("buffers", memory!(self: array_buffers typed_arrays)),
            ("maps", memory!(self: maps sets weak_maps weak_sets)),
            ("promises", memory!(self: promises native_slots)),
            ("shapes", shape_stats.total_bytes),
            (
                "rest",
                lists
                    + memory!(self: symbols bigints weak_refs finalization_registries proxies
                        generators arguments stack_traces),
            ),
        ];
        HeapParts {
            parts,
            extra,
            caches: (literal_sites, key_strings, short_cache, view_cache),
        }
    }

    /// How deep the stack may be for a call in the fast path, or zero after the heap has grown. A
    /// function without a loop has no other place where it could notice that.
    #[inline(always)]
    pub(crate) fn call_limit(&self) -> usize {
        self.strings.call_limit
    }

    /// Makes the next call take a slower path, which finds out whether a collection is due. Asking
    /// too often costs little, so nobody has to add up the size of the heap for this.
    #[inline]
    pub(crate) fn ask_for_look(&mut self) {
        self.strings.call_limit = 0;
    }

    /// For everyone who adds one of these. A few of them can be as large as thousands of objects,
    /// whose cells already ask once per page.
    #[inline]
    pub(crate) fn notice_buffers(&mut self) {
        let grown = self.dicts.has_grown()
            | self.maps.has_grown()
            | self.sets.has_grown()
            | self.array_buffers.has_grown()
            | self.bigints.has_grown();
        if grown {
            self.ask_for_look();
        }
    }

    pub(super) fn expect_growth(&mut self) {
        self.strings.dynamic.expect_growth();
        self.elements.slots.expect_growth();
        self.dicts.expect_growth();
        self.maps.expect_growth();
        self.sets.expect_growth();
        self.array_buffers.expect_growth();
        self.bigints.expect_growth();
    }

    #[inline(always)]
    pub(crate) fn buffer_bytes(&self) -> usize {
        self.array_buffers.buffer_bytes() + self.external.buffer_bytes()
    }

    #[inline(always)]
    pub(crate) fn unmarked_bytes(&self) -> usize {
        self.external.bytes() + self.array_buffers.buffer_bytes()
    }

    /// Returns live object cell bytes, arena slots, owned buffers, shapes and the host memory
    /// that wrappers keep alive.
    #[inline(always)]
    pub fn live_bytes(&self) -> usize {
        self.live_bytes
            + self.strings.dynamic.held_bytes()
            + self.elements.held_bytes()
            + self.shapes.held_bytes()
            + self.buffers.bytes
            + self.dicts.held_bytes()
            + self.closures.held_bytes()
            + self.upvalues.held_bytes()
            + self.array_buffers.held_bytes()
            + self.typed_arrays.held_bytes()
            + self.maps.held_bytes()
            + self.sets.held_bytes()
            + self.weak_maps.held_bytes()
            + self.weak_sets.held_bytes()
            + self.weak_refs.held_bytes()
            + self.finalization_registries.held_bytes()
            + self.proxies.held_bytes()
            + self.promises.held_bytes()
            + self.native_slots.held_bytes()
            + self.generators.held_bytes()
            + self.arguments.held_bytes()
            + self.stack_traces.held_bytes()
            + self.symbols.held_bytes()
            + self.bigints.held_bytes()
            + self.external.bytes()
            + self.external.wrapper_bytes()
    }

    /// Lists the arenas whose counted bytes are not those of their contents, with both numbers.
    /// Knowing only that some count is off would leave two dozen arenas to search.
    pub fn miscounted(&self) -> Vec<(&'static str, usize, usize)> {
        let mut counts = counts!(self: elements dicts closures upvalues array_buffers
            typed_arrays maps sets weak_maps weak_sets weak_refs finalization_registries proxies
            promises native_slots generators arguments stack_traces symbols bigints);
        let outside = self.recompute_buffer_bytes();
        counts.push(("buffers", self.buffers.bytes, outside));
        let external = &self.external;
        counts.push(("external", external.bytes(), external.recompute_bytes()));
        let text = self.strings.dynamic.recompute_bytes();
        counts.push(("strings", self.strings.live_bytes(), text));
        counts.retain(|(_, counted, held)| counted != held);
        counts
    }
}
