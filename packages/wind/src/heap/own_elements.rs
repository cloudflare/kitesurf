// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element lists of arrays: the first write to a shared or missing list gives the array its own.

use super::elements::{ElementsArena, ElementsKind};
use crate::value::{ElementsId, Value};
#[cfg(not(feature = "gc_zeal"))]
use super::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
#[cfg(not(feature = "gc_zeal"))]
use crate::value::{ObjectId, ShapeId};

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
        let granule = self.take_granule(SlabClass::Class0);
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let elem_raw = elements.map_or(0, ElementsId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Array.as_u8()) << 16);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elem_raw)];
        self.cells[start + 1] = [0, word3];
        self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
        Value::from_object(ObjectId::from_raw(granule).expect("granted slab granule is nonzero"))
    }
}
