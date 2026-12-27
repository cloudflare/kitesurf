// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element lists of arrays: the first write to a shared or missing list gives the array its own.

use super::arena::BufferBytes;
use super::elements::{ElementsArena, ElementsKind};
use crate::value::{ElementsId, Value};
#[cfg(not(feature = "gc_zeal"))]
use super::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
#[cfg(not(feature = "gc_zeal"))]
use crate::value::{ObjectId, ShapeId};
use super::spare_elements::{SPARE_I32_CAP, SPARE_PAIR_CAP, SPARE_QUAD_CAP};
#[cfg(not(feature = "gc_zeal"))]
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
    #[cfg(not(feature = "gc_zeal"))]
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
    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    /// Clones the inline slots and shape of `source` into a fresh object.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(never)]
    pub(crate) fn alloc_cloned_inline_fast(
        &mut self,
        class: SlabClass,
        proto: Option<ObjectId>,
        source: ObjectId,
        inline: u16,
        shape: ShapeId,
    ) -> Value {
        let id = self.alloc_ordinary_empty(class, proto);
        self.copy_inline_and_shape(id, source, inline, shape);
        Value::from_object(id)
    }

    /// Allocates a dense `[a, b]` array using `InlineI32` or a pooled pair buffer.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline]
    pub(crate) fn alloc_pair_array(
        &mut self,
        first: Value,
        second: Value,
        proto: Option<ObjectId>,
    ) -> Value {
        let elem_raw = if first.is_i32() && second.is_i32() {
            self.alloc_inline_i32_slot(2, first.as_i32_unchecked(), second.as_i32_unchecked(), 0)
        } else {
            let pair_vec = self.elements.spares.take_pair_with(first, second);
            let raw = self.alloc_packed_values_slot(pair_vec);
            if self.elements.slots.has_grown() {
                self.ask_for_look();
            }
            raw
        };
        self.alloc_dense_array_cell_raw(elem_raw, proto)
    }

    /// Allocates an array of [key, value] pairs for `Object.entries`-style builtins.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(never)]
    pub(crate) fn alloc_entry_arrays(
        &mut self,
        keys: &[Value],
        vals: &[Value],
        proto: Option<ObjectId>,
    ) -> Value {
        debug_assert!(keys.len() <= 8 && keys.len() == vals.len());
        let len = keys.len().min(8);
        let mut pairs = [Value::UNDEFINED; 8];
        for index in 0..len {
            let pair_vec = self
                .elements
                .spares
                .take_pair_with(keys[index], vals[index]);
            let pair_elems = self.alloc_packed_values_slot(pair_vec);
            pairs[index] = self.alloc_dense_array_cell_raw(pair_elems, proto);
        }
        let outer_elems = if len == 1 {
            self.alloc_inline_value_slot(pairs[0])
        } else {
            let outer = self.elements.spares.take_values_from(&pairs[..len]);
            self.alloc_packed_values_slot(outer)
        };
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        self.alloc_dense_array_cell_raw(outer_elems, proto)
    }

    /// Reads the entry keys and values from an existing array cell into `alloc_entry_arrays`.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(never)]
    pub(crate) fn alloc_entry_arrays_inline(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        len: usize,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        if len == 0 || len > 8 {
            return None;
        }
        let mut keys = [Value::UNDEFINED; 8];
        match self.elements.get(key_elems) {
            Some(ElementsKind::PackedValues(slice)) if slice.len() == len => {
                keys[..len].copy_from_slice(slice);
            }
            Some(ElementsKind::InlineValue(key)) if len == 1 => keys[0] = *key,
            _ => return None,
        }
        let start = id.raw() as usize + 2;
        let cells = self.cells.get(start..start + len.div_ceil(2))?;
        let mut vals = [Value::UNDEFINED; 8];
        for (slot, value) in vals.iter_mut().take(len).enumerate() {
            *value = Value(cells[slot >> 1][slot & 1]);
        }
        Some(self.alloc_entry_arrays(&keys[..len], &vals[..len], proto))
    }

    /// Allocates an `InlineI32` elements slot without `ElementsKind` shadow-stack copies or `Drop`.
    /// Keeps `has_values` and `has_grown` accounting identical to `Heap::alloc_elements`.
    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    /// Allocates a single-value `InlineValue` array out of line to keep `ext::fast_step` small.
    /// Caller must ensure `value` is not `Value::EMPTY` (not an array hole).
    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

#[cfg(not(feature = "gc_zeal"))]
enum ConcatI32 {
    Inline(u8, [i32; 3]),
    Packed(Vec<i32>),
    OutOfFuel,
}

#[cfg(not(feature = "gc_zeal"))]
#[inline(always)]
fn build_concat_i32(
    spares: &mut super::spare_elements::SpareElements,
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
    #[cfg(not(feature = "gc_zeal"))]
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
            ConcatI32::Inline(len, data) => self
                .heap
                .alloc_inline_i32_slot(len, data[0], data[1], data[2]),
            ConcatI32::Packed(out) => {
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
}
