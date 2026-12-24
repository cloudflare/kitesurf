// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Element lists of arrays: the first write to a shared or missing list gives the array its own.

use super::elements::ElementsKind;
use crate::value::{ElementsId, Value};
#[cfg(not(feature = "gc_zeal"))]
use super::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
#[cfg(not(feature = "gc_zeal"))]
use crate::value::{ObjectId, ShapeId};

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
