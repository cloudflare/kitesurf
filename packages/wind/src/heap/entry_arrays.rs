// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object.entries allocates one array per pair and one around them. Making them together
//! updates the counters of the heap once and keeps the free list in a register.

use super::{ElementsKind, FLAG_EXTENSIBLE, FLAG_INLINE_ELEMENTS, Heap, ObjectKind, SlabClass};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
#[inline(always)]
fn inline_array_word0(proto: Option<ObjectId>) -> u64 {
    let proto_raw = proto.map_or(0, ObjectId::raw);
    u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32)
}
#[inline(always)]
fn inline_array_word3(class: SlabClass, len: u32) -> u64 {
    u64::from(FLAG_EXTENSIBLE | FLAG_INLINE_ELEMENTS)
        | (u64::from(ObjectKind::Array.as_u8()) << 16)
        | (u64::from(class.inline_slots()) << 24)
        | (u64::from(len) << 32)
}
#[inline(always)]
fn peek_three_free_c1(cells: &[[u64; 2]], head: u32) -> Option<([ObjectId; 3], u32)> {
    let id0 = ObjectId::from_raw(head)?;
    let n1 = cells.get(head as usize)?[0] as u32;
    let id1 = ObjectId::from_raw(n1)?;
    let n2 = cells.get(n1 as usize)?[0] as u32;
    let id2 = ObjectId::from_raw(n2)?;
    let next = cells.get(n2 as usize)?[0] as u32;
    let ok = (head as usize) + 2 < cells.len()
        && (n1 as usize) + 2 < cells.len()
        && (n2 as usize) + 2 < cells.len();
    ok.then_some(([id0, id1, id2], next))
}
#[inline(always)]
fn peek_one_free_c2(cells: &[[u64; 2]], head: u32) -> Option<(ObjectId, u32)> {
    let id = ObjectId::from_raw(head)?;
    let next = cells.get(head as usize)?[0] as u32;
    ((head as usize) + 3 < cells.len()).then_some((id, next))
}
impl Heap {
    #[inline(always)]
    fn alloc_inline(&mut self, c: SlabClass, l: u32, v: [Value; 4], p: Option<ObjectId>) -> Value {
        let idx = c.index();
        let head = self.free_heads[idx];
        let start = head as usize;
        let granules = 2 + usize::from(c.inline_slots()) / 2;
        if let Some(id) = ObjectId::from_raw(head)
            && let Some(cell) = self.cells.get_mut(start..start + granules)
        {
            let w0 = inline_array_word0(p);
            let w3 = inline_array_word3(c, l);
            self.free_heads[idx] = cell[0][0] as u32;
            cell[0] = [w0, 0];
            cell[1] = [0, w3];
            for i in 2..granules {
                cell[i] = [v[(i - 2) * 2].0, v[(i - 2) * 2 + 1].0];
            }
            self.live_bytes += c.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[idx] = self.allocs_since_gc[idx].saturating_add(1);
            return Value::from_object(id);
        }
        if c == SlabClass::Class1 {
            self.alloc_inline_c1_slow(l, v[0], v[1], p)
        } else {
            self.alloc_inline_c2_slow(l, v[0], v[1], v[2], v[3], p)
        }
    }
    #[cold]
    #[inline(never)]
    fn alloc_inline_slow(
        &mut self,
        c: SlabClass,
        l: u32,
        v: [Value; 4],
        p: Option<ObjectId>,
    ) -> Value {
        let granule = self.take_granule(c);
        let start = granule as usize;
        let w0 = inline_array_word0(p);
        let w3 = inline_array_word3(c, l);
        self.cells[start] = [w0, 0];
        self.cells[start + 1] = [0, w3];
        for i in 2..2 + usize::from(c.inline_slots()) / 2 {
            self.cells[start + i] = [v[(i - 2) * 2].0, v[(i - 2) * 2 + 1].0];
        }
        let idx = c.index();
        self.live_bytes += c.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[idx] = self.allocs_since_gc[idx].saturating_add(1);
        Value::from_object(ObjectId::from_raw(granule).expect("granted slab granule is nonzero"))
    }
    /// Allocates a `Class2` unmapped arguments object with its cached shape and 3 inline slots.
    /// Avoids full `ObjHeader` encoding and write-barrier traffic on brand-new young cells.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_unmapped_arguments_cell(
        &mut self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        elem_raw: u32,
        length: Value,
        callee: Value,
        array_iter: Value,
    ) -> Value {
        let idx = SlabClass::Class2.index();
        let head = self.free_heads[idx];
        let start = head as usize;
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(shape.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE)
            | (u64::from(ObjectKind::Ordinary.as_u8()) << 16)
            | (u64::from(SlabClass::Class2.inline_slots()) << 24);
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1, g2, g3]) = self.cells.get_mut(start..start + 4)
        {
            self.free_heads[idx] = g0[0] as u32;
            *g0 = [word0, u64::from(elem_raw)];
            *g1 = [0, word3];
            *g2 = [length.0, callee.0];
            *g3 = [array_iter.0, Value::EMPTY.0];
            self.live_bytes += SlabClass::Class2.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[idx] = self.allocs_since_gc[idx].saturating_add(1);
            return Value::from_object(id);
        }
        self.alloc_unmapped_arguments_slow(word0, elem_raw, word3, length, callee, array_iter)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_unmapped_arguments_slow(
        &mut self,
        word0: u64,
        elem_raw: u32,
        word3: u64,
        length: Value,
        callee: Value,
        array_iter: Value,
    ) -> Value {
        let granule = self.take_granule(SlabClass::Class2);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elem_raw)];
        self.cells[start + 1] = [0, word3];
        self.cells[start + 2] = [length.0, callee.0];
        self.cells[start + 3] = [array_iter.0, Value::EMPTY.0];
        let idx = SlabClass::Class2.index();
        self.live_bytes += SlabClass::Class2.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[idx] = self.allocs_since_gc[idx].saturating_add(1);
        Value::from_object(ObjectId::from_raw(granule).expect("granted slab granule is nonzero"))
    }

    #[inline(always)]
    pub(crate) fn alloc_inline_c1(
        &mut self,
        l: u32,
        a: Value,
        b: Value,
        p: Option<ObjectId>,
    ) -> Value {
        self.alloc_inline(SlabClass::Class1, l, [a, b, Value::EMPTY, Value::EMPTY], p)
    }
    #[cold]
    #[inline(never)]
    fn alloc_inline_c1_slow(&mut self, l: u32, a: Value, b: Value, p: Option<ObjectId>) -> Value {
        self.alloc_inline_slow(SlabClass::Class1, l, [a, b, Value::EMPTY, Value::EMPTY], p)
    }
    #[inline(always)]
    pub(crate) fn alloc_inline_c2(
        &mut self,
        l: u32,
        a: Value,
        b: Value,
        c: Value,
        d: Value,
        p: Option<ObjectId>,
    ) -> Value {
        self.alloc_inline(SlabClass::Class2, l, [a, b, c, d], p)
    }
    #[cold]
    #[inline(never)]
    fn alloc_inline_c2_slow(
        &mut self,
        l: u32,
        a: Value,
        b: Value,
        c: Value,
        d: Value,
        p: Option<ObjectId>,
    ) -> Value {
        self.alloc_inline_slow(SlabClass::Class2, l, [a, b, c, d], p)
    }
    #[inline(never)]
    pub(crate) fn alloc_pair_array(
        &mut self,
        a: Value,
        b: Value,
        proto: Option<ObjectId>,
    ) -> Value {
        self.alloc_inline_c1(2, a, b, proto)
    }
    pub(crate) fn alloc_entry_outer(&mut self, pairs: &[Value], proto: Option<ObjectId>) -> Value {
        match pairs {
            [p0] => self.alloc_inline_c1(1, *p0, Value::EMPTY, proto),
            [p0, p1] => self.alloc_inline_c1(2, *p0, *p1, proto),
            [p0, p1, p2] => self.alloc_inline_c2(3, *p0, *p1, *p2, Value::EMPTY, proto),
            [p0, p1, p2, p3] => self.alloc_inline_c2(4, *p0, *p1, *p2, *p3, proto),
            _ => {
                let outer_vec = self.elements.spares.take_values_from(pairs);
                let elem_raw = self.alloc_packed_values_slot(outer_vec);
                if self.elements.slots.has_grown() {
                    self.ask_for_look();
                }
                self.alloc_dense_array_cell_raw(elem_raw, proto)
            }
        }
    }
    pub(crate) fn alloc_entry_arrays(
        &mut self,
        keys: &[Value],
        vals: &[Value],
        proto: Option<ObjectId>,
    ) -> Value {
        debug_assert!(keys.len() <= 8 && keys.len() == vals.len());
        let len = keys.len().min(8);
        let mut pairs = [Value::UNDEFINED; 8];
        for i in 0..len {
            pairs[i] = self.alloc_inline_c1(2, keys[i], vals[i], proto);
        }
        self.alloc_entry_outer(&pairs[..len], proto)
    }
    #[inline(never)]
    pub(crate) fn alloc_entry_arrays_inline(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        len: usize,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        if len == 2 || len == 4 {
            return self.alloc_entry_arrays_short(id, key_elems, len, proto);
        }
        let mut keys = [Value::UNDEFINED; 8];
        match self.elements.get(key_elems) {
            Some(ElementsKind::PackedValues(s)) if s.len() == len => keys[..len].copy_from_slice(s),
            Some(ElementsKind::InlineValue(key)) if len == 1 => keys[0] = *key,
            _ => return None,
        }
        let st = id.raw() as usize + 2;
        let cells = self.cells.get(st..st + len.div_ceil(2))?;
        let mut vals = [Value::EMPTY; 8];
        for i in 0..len {
            vals[i] = Value(cells[i >> 1][i & 1]);
        }
        Some(self.alloc_entry_arrays(&keys[..len], &vals[..len], proto))
    }
    #[inline(never)]
    pub(crate) fn alloc_entry_arrays_three(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        let Some(ElementsKind::PackedValues(s)) = self.elements.get(key_elems) else {
            return None;
        };
        if s.len() != 3 {
            return None;
        }
        let (k0, k1, k2) = (s[0], s[1], s[2]);
        let start = id.raw() as usize + 2;
        let cells = self.cells.get(start..start + 2)?;
        let (v0, v1, v2) = (Value(cells[0][0]), Value(cells[0][1]), Value(cells[1][0]));
        if let Some(([p0, p1, p2], next_c1)) = peek_three_free_c1(&self.cells, self.free_heads[1])
            && let Some((outer, next_c2)) = peek_one_free_c2(&self.cells, self.free_heads[2])
        {
            self.free_heads[1] = next_c1;
            self.free_heads[2] = next_c2;
            let w0 = inline_array_word0(proto);
            let w1 = inline_array_word3(SlabClass::Class1, 2);
            let w2 = inline_array_word3(SlabClass::Class2, 3);
            let t = self.cells.as_mut_slice();
            for (cell_id, key, val) in [(p0, k0, v0), (p1, k1, v1), (p2, k2, v2)] {
                let at = cell_id.raw() as usize;
                if let Some([g0, g1, g2]) = t.get_mut(at..at + 3) {
                    *g0 = [w0, 0];
                    *g1 = [0, w1];
                    *g2 = [key.0, val.0];
                }
            }
            let at = outer.raw() as usize;
            if let Some([g0, g1, g2, g3]) = t.get_mut(at..at + 4) {
                *g0 = [w0, 0];
                *g1 = [0, w2];
                *g2 = [Value::from_object(p0).0, Value::from_object(p1).0];
                *g3 = [Value::from_object(p2).0, Value::EMPTY.0];
            }
            self.live_bytes += 3 * 48 + 64;
            self.alloc_count += 4;
            self.allocs_since_gc[1] = self.allocs_since_gc[1].saturating_add(3);
            self.allocs_since_gc[2] = self.allocs_since_gc[2].saturating_add(1);
            return Some(Value::from_object(outer));
        }
        let p = [
            self.alloc_inline_c1(2, k0, v0, proto),
            self.alloc_inline_c1(2, k1, v1, proto),
            self.alloc_inline_c1(2, k2, v2, proto),
        ];
        Some(self.alloc_inline_c2(3, p[0], p[1], p[2], Value::EMPTY, proto))
    }
    #[inline(never)]
    fn alloc_entry_arrays_short(
        &mut self,
        id: ObjectId,
        key_elems: ElementsId,
        len: usize,
        proto: Option<ObjectId>,
    ) -> Option<Value> {
        let Some(ElementsKind::PackedValues(s)) = self.elements.get(key_elems) else {
            return None;
        };
        if s.len() != len {
            return None;
        }
        let mut k = [Value::UNDEFINED; 4];
        k[..len].copy_from_slice(s);
        let start = id.raw() as usize + 2;
        let cells = self.cells.get(start..start + len / 2)?;
        let mut vals = [Value::EMPTY; 4];
        for i in 0..len {
            vals[i] = Value(cells[i >> 1][i & 1]);
        }
        let mut pairs = [Value::UNDEFINED; 4];
        for i in 0..len {
            pairs[i] = self.alloc_inline_c1(2, k[i], vals[i], proto);
        }
        Some(self.alloc_entry_outer(&pairs[..len], proto))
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
}
