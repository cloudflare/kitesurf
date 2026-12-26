// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element lists of arrays: the first write to a shared or missing list gives the array its own.

use super::arena::BufferBytes;
use super::elements::{ElementsArena, ElementsKind};
use crate::value::{ElementsId, Value};
use super::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
use crate::value::{ObjectId, ShapeId};
const SPARE_PAIR_CAP: usize = 2;
const SPARE_QUAD_CAP: usize = 4;
const SPARE_I32_CAP: usize = 8;
const MAX_SPARE_PAIRS: usize = 12288;
const MAX_SPARE_QUADS: usize = 4096;
const MAX_SPARE_I32S: usize = 16384;

/// Reusable small element buffers left behind by swept arrays, mirroring `SpareLists`.
/// Avoids allocator churn for `Object.entries` pairs and short `slice`/`concat` arrays.
#[derive(Debug, Default)]
pub(super) struct SpareElements {
    pub(super) pairs: Vec<Vec<Value>>,
    pub(super) quads: Vec<Vec<Value>>,
    i32s: Vec<Vec<i32>>,
    pub(super) pairs_taken: u32,
    pub(super) quads_taken: u32,
    i32s_taken: u32,
    pairs_limit: u32,
    quads_limit: u32,
    i32s_limit: u32,
}
impl Clone for SpareElements {
    fn clone(&self) -> Self {
        Self::default()
    }
}
#[inline(always)]
fn copy_small_i32(dst: &mut [i32], src: &[i32]) {
    match (dst, src) {
        ([d0, d1, d2, d3], &[s0, s1, s2, s3]) => (*d0, *d1, *d2, *d3) = (s0, s1, s2, s3),
        ([d0, d1, d2], &[s0, s1, s2]) => (*d0, *d1, *d2) = (s0, s1, s2),
        ([d0, d1], &[s0, s1]) => (*d0, *d1) = (s0, s1),
        ([d0], &[s0]) => *d0 = s0,
        (dst, src) => dst.copy_from_slice(src),
    }
}
impl SpareElements {
    #[inline(always)]
    pub(super) fn take_pair_with(&mut self, first: Value, second: Value) -> Vec<Value> {
        self.pairs_taken = self.pairs_taken.saturating_add(1);
        if let Some(mut list) = self.pairs.pop() {
            if let [a, b] = list.as_mut_slice() {
                *a = first;
                *b = second;
                return list;
            }
            return Self::refill_pair_cold(list, first, second);
        }
        Self::alloc_pair_cold(first, second)
    }
    #[cold]
    #[inline(never)]
    fn refill_pair_cold(mut list: Vec<Value>, first: Value, second: Value) -> Vec<Value> {
        list.clear();
        list.push(first);
        list.push(second);
        list
    }
    #[cold]
    #[inline(never)]
    fn alloc_pair_cold(first: Value, second: Value) -> Vec<Value> {
        vec![first, second]
    }
    #[inline(always)]
    pub(super) fn take_values_from(&mut self, src: &[Value]) -> Vec<Value> {
        if src.len() == SPARE_PAIR_CAP {
            return self.take_pair_with(src[0], src[1]);
        }
        if src.len() <= SPARE_QUAD_CAP {
            self.quads_taken = self.quads_taken.saturating_add(1);
            if let Some(mut list) = self.quads.pop() {
                if let Some(dst) = list.get_mut(..src.len()) {
                    dst.copy_from_slice(src);
                    list.truncate(src.len());
                    return list;
                }
                return Self::refill_values_cold(list, src);
            }
            return Self::alloc_quad_cold(src);
        }
        Self::alloc_values_cold(src)
    }
    #[cold]
    #[inline(never)]
    fn refill_values_cold(mut list: Vec<Value>, src: &[Value]) -> Vec<Value> {
        list.clear();
        list.extend_from_slice(src);
        list
    }
    #[cold]
    #[inline(never)]
    fn alloc_quad_cold(src: &[Value]) -> Vec<Value> {
        let mut v = Vec::with_capacity(SPARE_QUAD_CAP);
        v.extend_from_slice(src);
        v
    }
    #[cold]
    #[inline(never)]
    fn alloc_values_cold(src: &[Value]) -> Vec<Value> {
        src.to_vec()
    }
    #[inline(always)]
    pub(super) fn take_i32_slice(&mut self, src: &[i32]) -> Vec<i32> {
        if src.len() <= SPARE_I32_CAP {
            self.i32s_taken = self.i32s_taken.saturating_add(1);
            if let Some(mut list) = self.i32s.pop() {
                if let Some(dst) = list.get_mut(..src.len()) {
                    copy_small_i32(dst, src);
                    list.truncate(src.len());
                    return list;
                }
                return Self::refill_i32_slice_cold(list, src);
            }
            return Self::alloc_i32_slice_cold(src);
        }
        Self::alloc_i32_large_cold(src)
    }
    #[cold]
    #[inline(never)]
    fn refill_i32_slice_cold(mut list: Vec<i32>, src: &[i32]) -> Vec<i32> {
        list.clear();
        list.extend_from_slice(src);
        list
    }
    #[cold]
    #[inline(never)]
    fn alloc_i32_slice_cold(src: &[i32]) -> Vec<i32> {
        let mut v = Vec::with_capacity(SPARE_I32_CAP);
        v.extend_from_slice(src);
        v
    }
    #[cold]
    #[inline(never)]
    fn alloc_i32_large_cold(src: &[i32]) -> Vec<i32> {
        src.to_vec()
    }
    #[inline(always)]
    pub(super) fn take_i32_concat(&mut self, left: &[i32], right: &[i32]) -> Vec<i32> {
        let total = left.len() + right.len();
        if total <= SPARE_I32_CAP {
            self.i32s_taken = self.i32s_taken.saturating_add(1);
            if let Some(mut list) = self.i32s.pop() {
                if let Some(dst) = list.get_mut(..total) {
                    let (a, b) = dst.split_at_mut(left.len());
                    copy_small_i32(a, left);
                    copy_small_i32(b, right);
                    list.truncate(total);
                    return list;
                }
                return Self::refill_i32_concat_cold(list, left, right);
            }
            return Self::alloc_i32_concat_cold(left, right, SPARE_I32_CAP);
        }
        Self::alloc_i32_concat_cold(left, right, total)
    }
    #[cold]
    #[inline(never)]
    fn refill_i32_concat_cold(mut list: Vec<i32>, left: &[i32], right: &[i32]) -> Vec<i32> {
        list.clear();
        list.extend_from_slice(left);
        list.extend_from_slice(right);
        list
    }
    #[cold]
    #[inline(never)]
    fn alloc_i32_concat_cold(left: &[i32], right: &[i32], cap: usize) -> Vec<i32> {
        let mut v = Vec::with_capacity(cap);
        v.extend_from_slice(left);
        v.extend_from_slice(right);
        v
    }
    #[inline(always)]
    pub(super) fn wants_pair(&self, len: usize) -> bool {
        len == SPARE_PAIR_CAP && self.pairs.len() < self.pairs_limit as usize
    }
    #[inline(always)]
    pub(super) fn wants_quad(&self, len: usize) -> bool {
        len >= 3 && self.quads.len() < self.quads_limit as usize
    }
    #[inline(always)]
    pub(super) fn wants_i32(&self, len: usize) -> bool {
        len >= 4 && self.i32s.len() < self.i32s_limit as usize
    }
    fn update_pool<T>(pool: &mut Vec<Vec<T>>, taken: &mut u32, limit: &mut u32, max: usize) {
        let want = (*taken as usize).min(max);
        *taken = 0;
        *limit = want as u32;
        if want == 0 {
            if pool.capacity() > 0 {
                *pool = Vec::new();
            }
            return;
        }
        if pool.len() > want {
            pool.truncate(want);
        }
        if pool.capacity() > want.saturating_mul(2).max(64) {
            pool.shrink_to_fit();
        }
    }
    #[inline(never)]
    pub(super) fn begin_sweep(&mut self) {
        Self::update_pool(
            &mut self.pairs,
            &mut self.pairs_taken,
            &mut self.pairs_limit,
            MAX_SPARE_PAIRS,
        );
        Self::update_pool(
            &mut self.quads,
            &mut self.quads_taken,
            &mut self.quads_limit,
            MAX_SPARE_QUADS,
        );
        Self::update_pool(
            &mut self.i32s,
            &mut self.i32s_taken,
            &mut self.i32s_limit,
            MAX_SPARE_I32S,
        );
    }
    #[inline(always)]
    pub(super) fn keep_pair(&mut self, list: Vec<Value>) {
        if self.pairs.len() < self.pairs.capacity() {
            self.pairs.push(list);
            return;
        }
        self.keep_pair_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_pair_grow(&mut self, list: Vec<Value>) {
        let limit = self.pairs_limit as usize;
        if self.pairs.len() >= limit {
            return;
        }
        let next = (self.pairs.capacity().max(8) * 2).min(limit);
        self.pairs.reserve_exact(next - self.pairs.len());
        self.pairs.push(list);
    }
    #[inline(always)]
    pub(super) fn keep_quad(&mut self, list: Vec<Value>) {
        if self.quads.len() < self.quads.capacity() {
            self.quads.push(list);
            return;
        }
        self.keep_quad_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_quad_grow(&mut self, list: Vec<Value>) {
        let limit = self.quads_limit as usize;
        if self.quads.len() >= limit {
            return;
        }
        let next = (self.quads.capacity().max(8) * 2).min(limit);
        self.quads.reserve_exact(next - self.quads.len());
        self.quads.push(list);
    }
    #[inline(always)]
    pub(super) fn keep_i32(&mut self, list: Vec<i32>) {
        if self.i32s.len() < self.i32s.capacity() {
            self.i32s.push(list);
            return;
        }
        self.keep_i32_grow(list);
    }
    #[cold]
    #[inline(never)]
    fn keep_i32_grow(&mut self, list: Vec<i32>) {
        let limit = self.i32s_limit as usize;
        if self.i32s.len() >= limit {
            return;
        }
        let next = (self.i32s.capacity().max(8) * 2).min(limit);
        self.i32s.reserve_exact(next - self.i32s.len());
        self.i32s.push(list);
    }
    pub(super) fn trim(&mut self) {
        let pair_keep = (self.pairs_limit as usize).min(1024);
        self.pairs.truncate(pair_keep);
        self.pairs.shrink_to_fit();
        let quad_keep = (self.quads_limit as usize).min(512);
        self.quads.truncate(quad_keep);
        self.quads.shrink_to_fit();
        let i32_keep = (self.i32s_limit as usize).min(512);
        self.i32s.truncate(i32_keep);
        self.i32s.shrink_to_fit();
    }
    #[cfg(test)]
    pub(super) fn capacity_bytes(&self) -> usize {
        self.pairs.capacity() * size_of::<Vec<Value>>()
            + self.pairs.len() * SPARE_PAIR_CAP * size_of::<Value>()
            + self.quads.capacity() * size_of::<Vec<Value>>()
            + self.quads.len() * SPARE_QUAD_CAP * size_of::<Value>()
            + self.i32s.capacity() * size_of::<Vec<i32>>()
            + self.i32s.len() * SPARE_I32_CAP * size_of::<i32>()
    }
}
#[inline(always)]
fn packed_i32_slice(kind: Option<&ElementsKind>) -> Option<&[i32]> {
    match kind {
        Some(ElementsKind::PackedI32(data)) => Some(data),
        Some(ElementsKind::InlineI32 { len, data }) => {
            Some(ElementsKind::inline_i32_slice(*len, data))
        }
        _ => None,
    }
}
impl ElementsKind {
    #[inline(always)]
    pub(crate) fn may_hold_values(&self) -> bool {
        matches!(
            self,
            Self::PackedValues(_) | Self::Sparse(_) | Self::InlineValue(_)
        )
    }
}
impl ElementsArena {
    #[cold]
    #[inline(never)]
    pub(super) fn note_has_values(&mut self, raw: u32, has_values: bool) {
        if has_values {
            self.has_values.set_bit(raw);
        } else {
            self.has_values.remove(raw);
        }
    }
    #[inline(always)]
    pub(super) fn mark_has_values(&mut self, raw: u32) {
        if !self.has_values.contains(raw) {
            self.note_has_values(raw, true);
        }
    }
    #[inline(always)]
    pub(crate) fn mark_parts(&mut self) -> (&mut [u64], &[u64], &[Option<ElementsKind>]) {
        let (clean, slots) = self.slots.mark_parts();
        (clean, self.has_values.words(), slots)
    }
    pub(crate) fn trim_has_values(&mut self) {
        if !self.has_values.is_empty() {
            self.has_values.truncate(self.slots.slots_len() as usize);
        }
    }
    #[inline(always)]
    pub(super) fn free_owner_inner(&mut self, raw: u32) {
        let Self { slots, spares, .. } = self;
        let Some(slot) = slots.slot_option_mut(raw) else {
            return;
        };
        let Some(kind) = slot.as_mut() else {
            return;
        };
        let bytes = match kind {
            ElementsKind::Empty | ElementsKind::InlineI32 { .. } | ElementsKind::InlineValue(_) => {
                *slot = None;
                0
            }
            ElementsKind::PackedValues(data) => {
                let cap = data.capacity();
                let bytes = cap * size_of::<Value>();
                if cap == SPARE_PAIR_CAP && spares.wants_pair(data.len()) {
                    spares.keep_pair(core::mem::take(data));
                } else if cap == SPARE_QUAD_CAP && spares.wants_quad(data.len()) {
                    spares.keep_quad(core::mem::take(data));
                }
                *slot = None;
                bytes
            }
            ElementsKind::PackedI32(data) => {
                let cap = data.capacity();
                let bytes = cap * size_of::<i32>();
                if cap == SPARE_I32_CAP && spares.wants_i32(data.len()) {
                    spares.keep_i32(core::mem::take(data));
                }
                *slot = None;
                bytes
            }
            other => {
                let bytes = other.buffer_bytes();
                *slot = None;
                bytes
            }
        };
        slots.record_freed_raw(raw, bytes);
    }

    pub(crate) fn begin_sweep(&mut self) {
        self.spares.begin_sweep();
    }

    pub(crate) fn trim_spares(&mut self) {
        self.spares.trim();
    }

    #[cfg(test)]
    pub(crate) fn spares_capacity_bytes(&self) -> usize {
        self.spares.capacity_bytes()
    }

    #[inline(always)]
    pub(crate) fn with_mut<R>(
        &mut self,
        id: ElementsId,
        mutate: impl FnOnce(&mut ElementsKind) -> R,
    ) -> Option<R> {
        self.assert_mutable(id);
        let raw = id.raw();
        let (out, holds) = {
            let mut kind = self.slots.get_raw_mut(raw)?;
            let out = mutate(&mut kind);
            (out, kind.may_hold_values())
        };
        if self.has_values.contains(raw) != holds {
            self.note_has_values(raw, holds);
        }
        self.bump_layout_epoch();
        Some(out)
    }

    #[inline(always)]
    pub(crate) fn with_mut_at<R>(
        &mut self,
        id: ElementsId,
        index: u32,
        mutate: impl FnOnce(&mut ElementsKind) -> R,
    ) -> Option<R> {
        self.assert_mutable(id);
        let raw = id.raw();
        let (out, holds) = {
            let mut kind = self.slots.get_raw_mut_at(raw, index as usize)?;
            let out = mutate(&mut kind);
            (out, kind.may_hold_values())
        };
        if self.has_values.contains(raw) != holds {
            self.note_has_values(raw, holds);
        }
        self.bump_layout_epoch();
        Some(out)
    }
}

impl super::Heap {
    /// Returns an exclusively owned `ElementsId` for `id`, copying shared storage on first write.
    /// Never allocates an object, so callers need no extra roots even under `gc_zeal`.
    #[inline]
    pub(crate) fn own_elements(&mut self, id: crate::value::ObjectId) -> Option<ElementsId> {
        let header = self.header(id);
        let elements = header.elements?;
        if header.flags & super::FLAG_SHARED_ELEMENTS != 0 {
            return Some(self.unshare_elements(id, header, elements));
        }
        Some(elements)
    }

    /// Reports whether storing `value` over `current` leaves the slot observably unchanged,
    /// matching `Object.is` across `i32`/`f64` forms while keeping `+0` and `-0.0` distinct.
    #[inline]
    pub(crate) fn same_element_value(current: Value, value: Value) -> bool {
        if current.to_bits() == value.to_bits() {
            return true;
        }
        if current.is_i32() && value.is_f64() {
            return f64::from(current.as_i32_unchecked()).to_bits() == value.to_bits();
        }
        if current.is_f64() && value.is_i32() {
            return current.to_bits() == f64::from(value.as_i32_unchecked()).to_bits();
        }
        false
    }

    /// Overwrites an existing element of a plain `FLAG_SHARED_ELEMENTS` array, skipping cloning
    /// when `value` matches the stored element; holes and appends return `None` for the full path.
    #[inline(never)]
    pub(crate) fn overwrite_shared_element(
        &mut self,
        id: crate::value::ObjectId,
        elements: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<bool> {
        let current = self.elements.get_elem(elements, index)?;
        if current.is_empty() {
            return None;
        }
        if Self::same_element_value(current, value) {
            return Some(true);
        }
        let header = self.header(id);
        let owned = self.unshare_elements(id, header, elements);
        self.elements.set_elem(owned, index, value);
        Some(true)
    }

    #[cold]
    #[inline(never)]
    fn unshare_elements(
        &mut self,
        id: crate::value::ObjectId,
        mut header: super::ObjHeader,
        shared: ElementsId,
    ) -> ElementsId {
        let copy = self
            .elements
            .get(shared)
            .cloned()
            .unwrap_or(ElementsKind::Empty);
        let owned = self.alloc_elements(copy);
        header.elements = Some(owned);
        header.flags &= !super::FLAG_SHARED_ELEMENTS;
        header.payload = 0;
        self.set_header(id, &header);
        owned
    }

    /// Allocates a list holding `value` and attaches it to an empty array.
    /// Allocates no object cell and records the write barrier via `set_header`.
    #[cold]
    #[inline(never)]
    pub(crate) fn attach_first_element(&mut self, id: crate::value::ObjectId, value: Value) {
        let kind = if value.is_i32() {
            ElementsKind::InlineI32 {
                len: 1,
                data: [value.as_i32_unchecked(), 0, 0],
            }
        } else if !value.is_empty() {
            ElementsKind::InlineValue(value)
        } else {
            let mut data = Vec::with_capacity(4);
            data.push(value);
            ElementsKind::PackedValues(data)
        };
        let elements = self.alloc_elements(kind);
        let mut header = self.header(id);
        header.elements = Some(elements);
        self.set_header(id, &header);
    }

    /// Allocates a plain dense `Class0` array cell directly without encoding `ObjHeader`.
    /// Keeps `new_array` off the general 4-class `alloc_object` path on non-zeal builds.
    #[inline(always)]
    pub(crate) fn alloc_dense_array_cell(
        &mut self,
        elements: Option<ElementsId>,
        proto: Option<ObjectId>,
    ) -> Value {
        self.alloc_dense_array_cell_raw(elements.map_or(0, ElementsId::raw), proto)
    }

    /// Allocates a plain dense `Class0` array cell directly from `free_heads[0]` when available.
    /// Uses one 2-granule slice lookup for both free-list pop and header writes, avoiding panics.
    #[inline(always)]
    pub(crate) fn alloc_dense_array_cell_raw(
        &mut self,
        elem_raw: u32,
        proto: Option<ObjectId>,
    ) -> Value {
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Array.as_u8()) << 16);
        let head = self.free_heads[0];
        if let Some(id) = ObjectId::from_raw(head) {
            let start = head as usize;
            if let Some([g0, g1]) = self.cells.get_mut(start..start + 2) {
                self.free_heads[0] = g0[0] as u32;
                *g0 = [word0, u64::from(elem_raw)];
                *g1 = [0, word3];
                self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
                self.alloc_count += 1;
                self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
                return Value::from_object(id);
            }
        }
        self.alloc_dense_array_cell_slow(elem_raw, word0, word3)
    }

    #[cold]
    #[inline(never)]
    fn alloc_dense_array_cell_slow(&mut self, elem_raw: u32, word0: u64, word3: u64) -> Value {
        let granule = self.take_granule(SlabClass::Class0);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elem_raw)];
        self.cells[start + 1] = [0, word3];
        self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
        Value::from_object(ObjectId::from_raw(granule).expect("granted slab granule is nonzero"))
    }

    /// Allocates an `InlineI32` elements slot without `ElementsKind` shadow-stack copies or `Drop`.
    /// Keeps `has_values` and `has_grown` accounting identical to `Heap::alloc_elements`.
    #[inline(always)]
    pub(crate) fn alloc_inline_i32_slot(&mut self, len: u8, d0: i32, d1: i32, d2: i32) -> u32 {
        if let Some(raw) = self
            .elements
            .slots
            .alloc_free_zero_bytes(|| ElementsKind::InlineI32 {
                len,
                data: [d0, d1, d2],
            })
        {
            if self.elements.has_values.contains(raw) {
                self.elements.note_has_values(raw, false);
            }
            raw
        } else {
            self.alloc_inline_i32_slot_slow(len, d0, d1, d2)
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_inline_i32_slot_slow(&mut self, len: u8, d0: i32, d1: i32, d2: i32) -> u32 {
        if self.elements.slots.at_capacity_for_room() {
            self.ensure_elements_slot_room();
        }
        let raw = self.elements.slots.alloc_raw_with_bytes(
            ElementsKind::InlineI32 {
                len,
                data: [d0, d1, d2],
            },
            0,
        );
        if self.elements.has_values.contains(raw) {
            self.elements.note_has_values(raw, false);
        }
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        raw
    }

    #[inline(always)]
    pub(super) fn alloc_inline_value_slot(&mut self, value: Value) -> u32 {
        if let Some(raw) = self
            .elements
            .slots
            .alloc_free_zero_bytes(|| ElementsKind::InlineValue(value))
        {
            if !self.elements.has_values.contains(raw) {
                self.elements.note_has_values(raw, true);
            }
            raw
        } else {
            self.alloc_inline_value_slot_slow(value)
        }
    }

    /// Allocates a single-value `InlineValue` array out of line to keep `loop_ops::run` small.
    /// Caller must ensure `value` is not `Value::EMPTY` (not an array hole).
    #[inline(never)]
    pub(crate) fn alloc_inline_value_array(
        &mut self,
        value: Value,
        proto: Option<ObjectId>,
    ) -> Value {
        debug_assert!(!value.is_empty());
        let elem_raw = self.alloc_inline_value_slot(value);
        self.alloc_dense_array_cell_raw(elem_raw, proto)
    }

    #[cold]
    #[inline(never)]
    fn alloc_inline_value_slot_slow(&mut self, value: Value) -> u32 {
        if self.elements.slots.at_capacity_for_room() {
            self.ensure_elements_slot_room();
        }
        let raw = self
            .elements
            .slots
            .alloc_raw_with_bytes(ElementsKind::InlineValue(value), 0);
        if !self.elements.has_values.contains(raw) {
            self.elements.note_has_values(raw, true);
        }
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        raw
    }

    #[inline(always)]
    pub(super) fn alloc_packed_values_slot(&mut self, data: Vec<Value>) -> u32 {
        let bytes = data.capacity() * size_of::<Value>();
        let kind = ElementsKind::PackedValues(data);
        match self.elements.slots.try_alloc_free_with_bytes(kind, bytes) {
            Ok(raw) => {
                if !self.elements.has_values.contains(raw) {
                    self.elements.note_has_values(raw, true);
                }
                raw
            }
            Err(kind) => self.alloc_packed_values_slot_slow(kind, bytes),
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_packed_values_slot_slow(&mut self, kind: ElementsKind, bytes: usize) -> u32 {
        if self.elements.slots.at_capacity_for_room() {
            self.ensure_elements_slot_room();
        }
        let raw = self.elements.slots.alloc_raw_with_bytes(kind, bytes);
        if !self.elements.has_values.contains(raw) {
            self.elements.note_has_values(raw, true);
        }
        raw
    }

    #[inline(always)]
    pub(super) fn alloc_packed_i32_slot(&mut self, data: Vec<i32>) -> u32 {
        let bytes = data.capacity() * size_of::<i32>();
        let kind = ElementsKind::PackedI32(data);
        match self.elements.slots.try_alloc_free_with_bytes(kind, bytes) {
            Ok(raw) => {
                if self.elements.has_values.contains(raw) {
                    self.elements.note_has_values(raw, false);
                }
                raw
            }
            Err(kind) => self.alloc_packed_i32_slot_slow(kind, bytes),
        }
    }

    #[cold]
    #[inline(never)]
    fn alloc_packed_i32_slot_slow(&mut self, kind: ElementsKind, bytes: usize) -> u32 {
        if self.elements.slots.at_capacity_for_room() {
            self.ensure_elements_slot_room();
        }
        let raw = self.elements.slots.alloc_raw_with_bytes(kind, bytes);
        if self.elements.has_values.contains(raw) {
            self.elements.note_has_values(raw, false);
        }
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        raw
    }

    #[inline(never)]
    pub(crate) fn alloc_sliced_i32_slot(&mut self, id: ElementsId, lo: usize, hi: usize) -> u32 {
        let out = {
            let ElementsArena { slots, spares, .. } = &mut self.elements;
            let Some(slice) = packed_i32_slice(slots.get_raw(id.raw())) else {
                return 0;
            };
            let Some(sub) = slice.get(lo..hi) else {
                return 0;
            };
            spares.take_i32_slice(sub)
        };
        let large = hi - lo > SPARE_I32_CAP;
        let raw = self.alloc_packed_i32_slot(out);
        if large && self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        raw
    }
}

enum ConcatI32 {
    Inline(u8, [i32; 3]),
    Packed(Vec<i32>),
    OutOfFuel,
}

#[inline(always)]
fn build_concat_i32(
    spares: &mut SpareElements,
    left: &[i32],
    right: &[i32],
    total: usize,
) -> ConcatI32 {
    if total <= 3 {
        let mut data = [0i32; 3];
        for (at, &v) in left.iter().chain(right.iter()).enumerate() {
            data[at] = v;
        }
        ConcatI32::Inline(total as u8, data)
    } else {
        ConcatI32::Packed(spares.take_i32_concat(left, right))
    }
}

impl crate::vm::Vm {
    /// Joins two dense `i32` element lists into a fresh array with one arena lookup each.
    /// Returns `None` for non-`i32` or empty inputs, and `Some(Value::EMPTY)` on fuel exhaustion.
    #[inline(always)]
    pub(crate) fn concat_i32_arrays_vm(
        &mut self,
        left_id: ElementsId,
        right_id: ElementsId,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        let plan = {
            let ElementsArena { slots, spares, .. } = &mut self.heap.elements;
            let left = packed_i32_slice(slots.get_raw(left_id.raw()))?;
            let right = if right_id == left_id {
                left
            } else {
                packed_i32_slice(slots.get_raw(right_id.raw()))?
            };
            let total = left.len() + right.len();
            if total == 0 || total > crate::builtins::MAX_DENSE_ARRAY_LEN as usize {
                return None;
            }
            if self.fuel != u64::MAX {
                let sum = self.work_remainder.saturating_add(total as u64);
                let steps = sum / crate::vm::NATIVE_WORK_PER_STEP;
                if self.fuel <= steps {
                    ConcatI32::OutOfFuel
                } else {
                    self.work_remainder = sum % crate::vm::NATIVE_WORK_PER_STEP;
                    self.fuel -= steps;
                    build_concat_i32(spares, left, right, total)
                }
            } else {
                build_concat_i32(spares, left, right, total)
            }
        };
        let elem_raw = match plan {
            ConcatI32::OutOfFuel => {
                let _ = self.exhaust_fuel();
                return Some(Value::EMPTY);
            }
            ConcatI32::Inline(len, data) => {
                self.zeal_collect_with(&[]);
                self.heap
                    .alloc_inline_i32_slot(len, data[0], data[1], data[2])
            }
            ConcatI32::Packed(out) => {
                self.zeal_collect_with(&[]);
                let large = out.capacity() > SPARE_I32_CAP;
                let raw = self.heap.alloc_packed_i32_slot(out);
                if large && self.heap.elements.slots.has_grown() {
                    self.heap.ask_for_look();
                }
                raw
            }
        };
        Some(self.heap.alloc_dense_array_cell_raw(elem_raw, proto))
    }

    /// Overwrites a dense array element, fills a `PackedValues` hole, or appends to a `PackedF64`
    /// array with spare capacity when `Array.prototype` is verified free of index names.
    #[inline(always)]
    pub(crate) fn overwrite_or_fill_array_slot(
        &mut self,
        id: crate::value::ObjectId,
        elements: ElementsId,
        index: u32,
        value: Value,
    ) -> Option<()> {
        self.heap.elements.assert_mutable(elements);
        let position = index as usize;
        let mut structural = false;
        match self.heap.elements.slots.slot_mut(elements.raw())? {
            ElementsKind::PackedF64(data) => {
                let number = value.as_f64()?;
                if let Some(slot) = data.get_mut(position) {
                    *slot = number;
                } else if position == data.len()
                    && position < crate::builtins::MAX_DENSE_ARRAY_LEN as usize
                    && Self::plain_array_hole_clear(&self.heap.cells, &self.heap.shapes, id)
                    && data.len() < data.capacity()
                {
                    data.push(number);
                    structural = true;
                } else {
                    return None;
                }
            }
            ElementsKind::PackedI32(data) => *data.get_mut(position)? = value.as_i32()?,
            ElementsKind::PackedValues(data) => {
                let slot = data.get_mut(position)?;
                let was_empty = slot.is_empty();
                if was_empty
                    && !Self::plain_array_hole_clear(&self.heap.cells, &self.heap.shapes, id)
                {
                    return None;
                }
                *slot = value;
                if value.is_gc_managed() {
                    self.heap
                        .elements
                        .slots
                        .note_write_at(elements.raw(), position);
                }
                structural = was_empty;
            }
            _ => return None,
        }
        if structural {
            self.heap.elements.bump_layout_epoch();
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spare_elements_recycle_trim_clone_and_slice_concat_i32() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "var l4 = [1, 2, 3, 4];
                 var l6 = [1, 2, 3, 4, 5, 6];
                 var l10 = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
                 for (var i = 0; i < 32; i++) {
                     l4.concat(l4);
                     l6.slice(1, 5);
                 }",
            )
            .expect("burst");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        let out = engine
            .eval_script(
                "[
                     l4.concat(l4).join(','),
                     l6.slice(1, 5).join(','),
                     l4.slice(1).join(','),
                     l4.slice(1, 3).join(','),
                     l4.slice(2, 3).join(','),
                     l4.slice(3, 1).length,
                     [1, 2].concat([3]).join(','),
                     [1, 2, 3, 4, 5].concat([6, 7, 8, 9, 10]).join(','),
                     l10.slice(1, 10).join(','),
                 ].join('|')",
            )
            .expect("slice concat");
        assert_eq!(
            out,
            "1,2,3,4,1,2,3,4|2,3,4,5|2,3,4|2,3|3|0|1,2,3|\
             1,2,3,4,5,6,7,8,9,10|2,3,4,5,6,7,8,9,10"
        );
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        let cloned = engine.realm().vm.heap.clone();
        assert_eq!(cloned.elements.spares_capacity_bytes(), 0);
        engine.realm_mut().vm.heap.trim(true);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
        engine
            .eval_script("var big = []; for (var i = 0; i < 600; i++) big.push(i);")
            .expect("big setup");
        engine.realm_mut().vm.reset_fuel(1);
        let err = engine.eval_script("big.concat(big)").unwrap_err();
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
        assert_eq!(engine.realm().vm.fuel, 0);
    }

    #[test]
    fn fast_element_array_and_spread_paths_survive_gc() {
        let mut engine = crate::Engine::new().expect("engine");
        let out = engine
            .eval_script(
                "(() => {
    const k = \"v\" + 1, o0 = {}, o1 = { a: k };
    const o2 = { a: 1, b: { t: k } }, o3 = { a: 1, b: k, c: { t: 3 } };
    const o4 = { a: 1, b: 2, c: 3, d: k }, s1 = { ...o1 }, s2 = { ...o2 };
    const s3 = { ...o3 }, s4 = { ...o4 }, s0 = { ...o0 }, sn = { ...null };
    const a0 = [], a1i = [7], a1v = [o1], a2 = [1, 2], a3 = [1, 2, 3];
    const j3 = JSON.parse(\"[4,5,6]\"), sl = [10, 20, 30, 40, 50].slice(1, 5);
    const cc = [1, 2, 3, 4].concat([5, 6]);
    const m = new Map([[o1, k], [2, 3]]), mp = [];
    for (const pair of m) mp.push(pair[1]);
    return [Object.entries(o0).length, Object.entries(o1)[0][1],
        Object.entries(o2)[1][1].t, Object.entries(o3)[2][1].t,
        Object.entries(o4)[3][1], s1.a, s2.b.t, s3.c.t, s4.d,
        Object.keys(s0).length, Object.keys(sn).length,
        a0.length, a1i[0], a1v[0].a, a2[1], a3[2],
        j3.join(\",\"), sl.join(\",\"), cc.join(\",\"), mp.join(\",\")].join(\"|\");
})()",
            )
            .expect("fast paths");
        assert_eq!(
            out,
            "0|v1|v1|3|v1|v1|v1|3|v1|0|0|0|7|v1|2|3|4,5,6|20,30,40,50|1,2,3,4,5,6|v1,3"
        );
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert!(engine.realm().vm.heap.miscounted().is_empty());
    }
}
