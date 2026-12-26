// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object.entries allocates one array per pair and one around them. Making them together
//! updates the counters of the heap once and keeps the free list in a register.

use super::{ElementsKind, FLAG_EXTENSIBLE, Heap, ObjectKind, SlabClass};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

#[inline(always)]
fn pop_entry_cell(
    cells: &mut [[u64; 2]],
    head: &mut u32,
    elem_raw: u32,
    word0: u64,
    word3: u64,
) -> Option<ObjectId> {
    let id = ObjectId::from_raw(*head)?;
    let start = *head as usize;
    let [g0, g1] = cells.get_mut(start..start + 2)? else {
        return None;
    };
    *head = g0[0] as u32;
    *g0 = [word0, u64::from(elem_raw)];
    *g1 = [0, word3];
    Some(id)
}

impl Heap {
    #[inline(always)]
    fn entry_header_words(proto: Option<ObjectId>) -> (u64, u64) {
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Array.as_u8()) << 16);
        (word0, word3)
    }

    #[inline(always)]
    fn alloc_entry_pair(
        &mut self,
        head: &mut u32,
        key: Value,
        val: Value,
        word0: u64,
        word3: u64,
    ) -> Value {
        let pair_vec = self.elements.spares.take_pair_with(key, val);
        let pair_elems = self.alloc_packed_values_slot(pair_vec);
        let pair = self.alloc_entry_cell_with_head(head, pair_elems, word0, word3);
        Value::from_object(pair)
    }

    #[inline(always)]
    fn finish_entry_arrays(&mut self, total: usize) {
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        self.live_bytes += total * SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += total as u64;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(total as u32);
    }

    /// Allocates a dense `[a, b]` array using `InlineI32` or a pooled pair buffer.
    /// Never runs GC on non-zeal builds, so callers skip temporary root scopes.
    #[inline(never)]
    pub(crate) fn alloc_pair_array(
        &mut self,
        a: Value,
        b: Value,
        proto: Option<ObjectId>,
    ) -> Value {
        let elem_raw = if a.is_i32() && b.is_i32() {
            self.alloc_inline_i32_slot(2, a.as_i32_unchecked(), b.as_i32_unchecked(), 0)
        } else {
            let pair_vec = self.elements.spares.take_pair_with(a, b);
            let raw = self.alloc_packed_values_slot(pair_vec);
            if self.elements.slots.has_grown() {
                self.ask_for_look();
            }
            raw
        };
        self.alloc_dense_array_cell_raw(elem_raw, proto)
    }

    /// Allocates `[key, val]` pair arrays and their outer array directly as `Class0` cells.
    /// Uses pooled pre-sized buffers and direct slot writes to avoid allocator and unwind churn.
    pub(crate) fn alloc_entry_arrays(
        &mut self,
        keys: &[Value],
        vals: &[Value],
        proto: Option<ObjectId>,
    ) -> Value {
        debug_assert!(keys.len() <= 8 && keys.len() == vals.len());
        let (word0, word3) = Self::entry_header_words(proto);
        let len = keys.len().min(8);
        let mut head = self.free_heads[0];
        let outer_elems = if len == 1 {
            let pair_vec = self.elements.spares.take_pair_with(keys[0], vals[0]);
            let pair_elems = self.alloc_packed_values_slot(pair_vec);
            let pair = self.alloc_entry_cell_with_head(&mut head, pair_elems, word0, word3);
            self.alloc_inline_value_slot(Value::from_object(pair))
        } else {
            let mut pairs = [Value::UNDEFINED; 8];
            for index in 0..len {
                pairs[index] =
                    self.alloc_entry_pair(&mut head, keys[index], vals[index], word0, word3);
            }
            let outer = self.elements.spares.take_values_from(&pairs[..len]);
            self.alloc_packed_values_slot(outer)
        };
        let outer_id = self.alloc_entry_cell_with_head(&mut head, outer_elems, word0, word3);
        self.free_heads[0] = head;
        self.finish_entry_arrays(len + 1);
        Value::from_object(outer_id)
    }

    #[inline(never)]
    pub(crate) fn alloc_entry_arrays_inline(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        len: usize,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        if len == 3 {
            return self.alloc_entry_arrays_three(id, key_elems, proto);
        }
        if len == 2 || len == 4 {
            return self.alloc_entry_arrays_short(id, key_elems, len, proto);
        }
        let mut keys = [Value::UNDEFINED; 8];
        match self.elements.get(key_elems) {
            Some(ElementsKind::PackedValues(slice)) if slice.len() == len => {
                keys[..len].copy_from_slice(slice);
            }
            Some(ElementsKind::InlineValue(key)) if len == 1 => {
                keys[0] = *key;
            }
            _ => return None,
        }
        let start = id.raw() as usize + 2;
        let cells = self.cells.get(start..start + len.div_ceil(2))?;
        let mut vals = [Value::UNDEFINED; 8];
        for (slot, dst) in vals.iter_mut().take(len).enumerate() {
            *dst = Value(cells[slot >> 1][slot & 1]);
        }
        Some(self.alloc_entry_arrays(&keys[..len], &vals[..len], proto))
    }

    #[inline(never)]
    fn alloc_entry_arrays_three(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        let (k0, k1, k2) = match self.elements.get(key_elems) {
            Some(ElementsKind::PackedValues(slice)) if slice.len() == 3 => {
                (slice[0], slice[1], slice[2])
            }
            _ => return None,
        };
        let start = id.raw() as usize + 2;
        let cells = self.cells.get(start..start + 2)?;
        let (v0, v1, v2) = (Value(cells[0][0]), Value(cells[0][1]), Value(cells[1][0]));
        let (word0, word3) = Self::entry_header_words(proto);
        let mut head = self.free_heads[0];
        let pair0 = self.alloc_entry_pair(&mut head, k0, v0, word0, word3);
        let pair1 = self.alloc_entry_pair(&mut head, k1, v1, word0, word3);
        let pair2 = self.alloc_entry_pair(&mut head, k2, v2, word0, word3);
        let pairs = [pair0, pair1, pair2];
        let outer_vec = self.elements.spares.take_values_from(&pairs);
        let outer_elems = self.alloc_packed_values_slot(outer_vec);
        let outer_id = self.alloc_entry_cell_with_head(&mut head, outer_elems, word0, word3);
        self.free_heads[0] = head;
        self.finish_entry_arrays(4);
        Some(Value::from_object(outer_id))
    }

    #[inline(never)]
    fn alloc_entry_arrays_short(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        len: usize,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        let keys = {
            let slice = match self.elements.get(key_elems) {
                Some(ElementsKind::PackedValues(slice)) if slice.len() == len => slice,
                _ => return None,
            };
            let mut keys = [Value::UNDEFINED; 4];
            keys[..len].copy_from_slice(slice);
            keys
        };
        let vals = {
            let start = id.raw() as usize + 2;
            let cells = self.cells.get(start..start + len.div_ceil(2))?;
            let mut vals = [Value::UNDEFINED; 4];
            for (slot, dst) in vals.iter_mut().take(len).enumerate() {
                *dst = Value(cells[slot >> 1][slot & 1]);
            }
            vals
        };
        let (word0, word3) = Self::entry_header_words(proto);
        let mut head = self.free_heads[0];
        let mut pairs = [Value::UNDEFINED; 4];
        for index in 0..len {
            pairs[index] = self.alloc_entry_pair(&mut head, keys[index], vals[index], word0, word3);
        }
        let outer_vec = self.elements.spares.take_values_from(&pairs[..len]);
        let outer_elems = self.alloc_packed_values_slot(outer_vec);
        let outer_id = self.alloc_entry_cell_with_head(&mut head, outer_elems, word0, word3);
        self.free_heads[0] = head;
        self.finish_entry_arrays(len + 1);
        Some(Value::from_object(outer_id))
    }

    #[inline(always)]
    fn alloc_entry_cell_with_head(
        &mut self,
        head: &mut u32,
        elem_raw: u32,
        word0: u64,
        word3: u64,
    ) -> ObjectId {
        if let Some(id) = pop_entry_cell(&mut self.cells, head, elem_raw, word0, word3) {
            return id;
        }
        self.free_heads[0] = *head;
        let id = self.alloc_entry_cell_slow(elem_raw, word0, word3);
        *head = self.free_heads[0];
        id
    }

    /// Allocates a fresh cell of `class` with `shape` and `inline` slots copied from `source`.
    /// Writes the final header and slots in one lookup, skipping `ShapeId::EMPTY` and `undefined`.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_cloned_inline_fast(
        &mut self,
        class: SlabClass,
        proto: Option<ObjectId>,
        source: ObjectId,
        inline: u16,
        shape: ShapeId,
    ) -> Value {
        let granules = usize::from(inline).div_ceil(2);
        let src = source.raw() as usize;
        let index = class.index();
        let head = self.free_heads[index];
        let cell_granules = class.granules_per_cell() as usize;
        if let Some(id) = ObjectId::from_raw(head) {
            let dst = head as usize;
            let proto_raw = proto.map_or(0, ObjectId::raw);
            let word0 = u64::from(shape.0) | (u64::from(proto_raw) << 32);
            let word3 = u64::from(FLAG_EXTENSIBLE)
                | (u64::from(ObjectKind::Ordinary as u8) << 16)
                | (u64::from(class.inline_slots()) << 24);
            let undef = [Value::UNDEFINED.to_bits(); 2];
            if granules == 2 && cell_granules == 4 {
                if let Some(&[p0, p1]) =
                    self.cells.get(src + 2..).and_then(|s| s.first_chunk::<2>())
                    && let Some([g0, g1, g2, g3]) = self.cells.get_mut(dst..dst + 4)
                {
                    self.free_heads[index] = g0[0] as u32;
                    *g0 = [word0, 0];
                    *g1 = [0, word3];
                    *g2 = p0;
                    *g3 = p1;
                    self.live_bytes += SlabClass::Class2.cell_bytes() as usize;
                    self.alloc_count += 1;
                    self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
                    return Value::from_object(id);
                }
            } else if granules == 1
                && cell_granules == 4
                && let Some(&p0) = self.cells.get(src + 2)
                && let Some([g0, g1, g2, g3]) = self.cells.get_mut(dst..dst + 4)
            {
                self.free_heads[index] = g0[0] as u32;
                *g0 = [word0, 0];
                *g1 = [0, word3];
                *g2 = p0;
                *g3 = undef;
                self.live_bytes += SlabClass::Class2.cell_bytes() as usize;
                self.alloc_count += 1;
                self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
                return Value::from_object(id);
            }
        }
        self.alloc_cloned_inline_slow(class, proto, source, inline, shape)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_cloned_inline_slow(
        &mut self,
        class: SlabClass,
        proto: Option<ObjectId>,
        source: ObjectId,
        inline: u16,
        shape: ShapeId,
    ) -> Value {
        let id = self.alloc_ordinary_empty(class, proto);
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let dst_w0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto_raw) << 32);
        self.copy_inline_and_shape_admitted(id, source, dst_w0, inline, shape);
        Value::from_object(id)
    }

    #[cold]
    #[inline(never)]
    fn alloc_entry_cell_slow(&mut self, elem_raw: u32, word0: u64, word3: u64) -> ObjectId {
        let granule = self.take_granule(SlabClass::Class0);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elem_raw)];
        self.cells[start + 1] = [0, word3];
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }
}
