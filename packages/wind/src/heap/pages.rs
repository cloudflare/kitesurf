// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object cells are handed out page by page. A young collection then only has to sweep the
//! pages that were in use since the last one, and new objects lie close together.

use super::bits::take_highest;
use super::trim::MIN_TRIM_BYTES;
use super::{
    ElementsArena, FLAG_CLEAN, FLAG_EXOTIC, FLAG_SHARED_ELEMENTS, FLAG_TRACE, GRANULE_BYTES, Heap,
    ObjHeader, ObjectKind, PAGE_GRANULES, PAGE_SHIFT, SlabClass,
};
use crate::value::{DEAD_POISON_BITS, ElementsId, ObjectId, ShapeId, Value};

#[cfg(not(feature = "gc_zeal"))]
use super::{ElementsKind, FLAG_CALLABLE, FLAG_EXTENSIBLE};

const PAGE_WORDS: usize = PAGE_GRANULES as usize / 64;
const PLAIN_SWEEP_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_CLOSURE: u64 = (ObjectKind::Closure as u64) << 16;
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;
const PLAIN_PROMISE: u64 = (ObjectKind::Promise as u64) << 16;

/// The granules of a page that a cell starts at, one bit each, for every size class. With these
/// a sweep finds the cells without a mark and never reads any of the others.
static CELL_STARTS: [[u64; PAGE_WORDS]; 4] = [
    cell_starts(SlabClass::Class0),
    cell_starts(SlabClass::Class1),
    cell_starts(SlabClass::Class2),
    cell_starts(SlabClass::Class3),
];

const fn cell_starts(class: SlabClass) -> [u64; PAGE_WORDS] {
    let mut starts = [0; PAGE_WORDS];
    let stride = class.granules_per_cell();
    let mut granule = 0;
    while granule + stride <= PAGE_GRANULES {
        starts[(granule / 64) as usize] |= 1 << (granule % 64);
        granule += stride;
    }
    starts
}

#[inline(always)]
fn decode_header(word0: u64, word1: u64, word2: u64, word3: u64) -> ObjHeader {
    ObjHeader {
        shape: ShapeId(word0 as u32),
        proto: ObjectId::from_raw((word0 >> 32) as u32),
        elements: ElementsId::from_raw(word1 as u32),
        aux: (word1 >> 32) as u32,
        payload: word2,
        flags: word3 as u16 & !FLAG_CLEAN,
        kind: ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8),
        inline_cap: ((word3 >> 24) & 0xFF) as u8,
        aux_u32: (word3 >> 32) as u32,
    }
}

#[inline(always)]
fn fresh_header_words(class: SlabClass, header: &ObjHeader) -> ([u64; 2], [u64; 2]) {
    let proto = header.proto.map_or(0, ObjectId::raw);
    let elements = header.elements.map_or(0, ElementsId::raw);
    let word0 = u64::from(header.shape.0) | (u64::from(proto) << 32);
    let word1 = u64::from(elements) | (u64::from(header.aux) << 32);
    let word3 = u64::from(header.flags)
        | (u64::from(header.kind.as_u8()) << 16)
        | (u64::from(class.inline_slots()) << 24)
        | (u64::from(header.aux_u32) << 32);
    ([word0, word1], [header.payload, word3])
}

// Checks word 3 before words 0..2 and skips `dispose` for free, plain ordinary, plain
// closure, plain inline promise, and plain array cells with no complex cleanup.
#[inline(always)]
fn sweep_word_fast(
    cells: &mut [[u64; 2]],
    elements: &mut ElementsArena,
    absent: &mut u64,
    word_base: u32,
    free_word3: u64,
    head: &mut u32,
    swept: &mut Swept,
) -> Option<(u32, ObjHeader)> {
    while let Some(bit) = take_highest(absent) {
        let granule = word_base + bit;
        swept.cells += 1;
        let start = granule as usize;
        let Some([first, second]) = cells.get_mut(start..start + 2) else {
            continue;
        };
        let word3 = second[1];
        if (word3 & (0xFF << 16)) == 0 {
            first[0] = u64::from(*head);
            *head = granule;
            continue;
        }
        let word1 = first[1];
        let masked = word3 & PLAIN_SWEEP_MASK;
        if !cfg!(feature = "gc_zeal")
            && word1 == 0
            && (masked == PLAIN_ORDINARY
                || masked == PLAIN_CLOSURE
                || (masked == PLAIN_PROMISE && (word3 >> 32) != 0))
        {
            second[1] = free_word3;
            first[0] = u64::from(*head);
            *head = granule;
            swept.freed += 1;
            continue;
        }
        if !cfg!(feature = "gc_zeal") && masked == PLAIN_ARRAY && (word1 >> 32) == 0 {
            if word3 & u64::from(FLAG_SHARED_ELEMENTS) == 0
                && let Some(id) = ElementsId::from_raw(word1 as u32)
            {
                elements.free_owner(id);
            }
            second[1] = free_word3;
            first[0] = u64::from(*head);
            *head = granule;
            swept.freed += 1;
            continue;
        }
        let header = decode_header(first[0], word1, second[0], word3);
        return Some((granule, header));
    }
    None
}

/// The free cells of a page are linked through their first word. A page is in one of the lists
/// or in use, unless it is full.
#[derive(Clone, Debug, Default)]
pub(crate) struct Pages {
    free: [Vec<u32>; 4],
    used: Vec<u32>,
    /// The most bytes of cells there were at the start of a collection since the last full one.
    pub(super) needed: usize,
}

/// What a sweep of one page looked at and freed.
/// Cells that stay alive are not looked at, so they are not counted either.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Swept {
    pub(crate) cells: usize,
    pub(crate) freed: usize,
}

#[cfg(not(feature = "gc_zeal"))]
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
    /// Copies `inline` inline property slots from `source` to `dest` and updates `dest`'s shape
    /// with a single write-barrier check instead of one barrier per slot.
    pub(crate) fn copy_inline_and_shape(
        &mut self,
        dest: ObjectId,
        source: ObjectId,
        inline: u16,
        shape: ShapeId,
    ) {
        let granules = usize::from(inline).div_ceil(2);
        debug_assert!(usize::from(self.inline_cap(dest)) >= granules * 2);
        debug_assert!(usize::from(self.inline_cap(source)) >= granules * 2);
        self.note_write(dest);
        let src = source.raw() as usize;
        let dst = dest.raw() as usize;
        for index in 0..granules {
            let pair = self.cells[src + 2 + index];
            self.cells[dst + 2 + index] = pair;
        }
        let word0 = self.cells[dst][0];
        self.cells[dst][0] = (word0 & 0xFFFF_FFFF_0000_0000) | u64::from(shape.0);
    }

    /// Allocates a `Class0` array sharing `elements` with `owner` without decoding `ObjHeader`.
    /// Callers must ensure `elements` is already marked shared and `owner` stays live.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline]
    pub(crate) fn alloc_shared_class0(
        &mut self,
        owner: ObjectId,
        elements: ElementsId,
        proto: Option<ObjectId>,
    ) -> Value {
        let granule = self.take_granule(SlabClass::Class0);
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE | FLAG_SHARED_ELEMENTS)
            | (u64::from(ObjectKind::Array.as_u8()) << 16);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elements.raw())];
        self.cells[start + 1] = [u64::from(owner.raw()), word3];
        self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
        Value::from_object(ObjectId::from_raw(granule).expect("granted slab granule is nonzero"))
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    fn entry_header_words(proto: Option<ObjectId>) -> (u64, u64) {
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Array.as_u8()) << 16);
        (word0, word3)
    }

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    fn finish_entry_arrays(&mut self, total: usize) {
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        self.live_bytes += total * SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += total as u64;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(total as u32);
    }

    /// Allocates `[key, val]` pair arrays and their outer array directly as `Class0` cells.
    /// Uses pooled pre-sized buffers and direct slot writes to avoid allocator and unwind churn.
    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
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

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_entry_cell_slow(&mut self, elem_raw: u32, word0: u64, word3: u64) -> ObjectId {
        let granule = self.take_granule(SlabClass::Class0);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elem_raw)];
        self.cells[start + 1] = [0, word3];
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    /// Allocates a `Class1` object and fills both inline slots without dirtying the fresh cell.
    /// Skips the default `undefined` fill and `note_write` because new cells are never clean.
    #[inline]
    pub(crate) fn alloc_pair_object(
        &mut self,
        mut header: ObjHeader,
        first: Value,
        second: Value,
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        crate::gc::collect_before_allocation(self);
        debug_assert_eq!(header.flags & FLAG_CLEAN, 0);
        header.inline_cap = SlabClass::Class1.inline_slots();
        let granule = self.take_granule(SlabClass::Class1);
        let proto = header.proto.map_or(0, ObjectId::raw);
        let elements = header.elements.map_or(0, ElementsId::raw);
        let word0 = u64::from(header.shape.0) | (u64::from(proto) << 32);
        let word1 = u64::from(elements) | (u64::from(header.aux) << 32);
        let word3 = u64::from(header.flags)
            | (u64::from(header.kind.as_u8()) << 16)
            | (u64::from(header.inline_cap) << 24)
            | (u64::from(header.aux_u32) << 32);
        let start = granule as usize;
        let cells = &mut self.cells[start..start + SlabClass::Class1.granules_per_cell() as usize];
        cells[0] = [word0, word1];
        cells[1] = [header.payload, word3];
        cells[2] = [first.to_bits(), second.to_bits()];
        self.live_bytes += SlabClass::Class1.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[SlabClass::Class1.index()] =
            self.allocs_since_gc[SlabClass::Class1.index()].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    #[inline]
    pub(super) fn take_granule(&mut self, class: SlabClass) -> u32 {
        let index = class.index();
        let head = self.free_heads[index];
        if head != 0 {
            self.free_heads[index] = self.cells[head as usize][0] as u32;
            return head;
        }
        let granule = self.bump_next[index];
        let next = granule + class.granules_per_cell();
        if next > self.bump_end[index] {
            return self.take_from_next_page(class);
        }
        self.bump_next[index] = next;
        granule
    }

    #[inline]
    pub(crate) fn alloc_object_inline_array(
        &mut self,
        class: SlabClass,
        mut header: ObjHeader,
        vals: &[Value; 8],
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        crate::gc::collect_before_allocation(self);
        debug_assert_eq!(header.flags & FLAG_CLEAN, 0);
        header.inline_cap = class.inline_slots();
        let granule = self.take_granule(class);
        let proto = header.proto.map_or(0, ObjectId::raw);
        let elements = header.elements.map_or(0, ElementsId::raw);
        let word0 = u64::from(header.shape.0) | (u64::from(proto) << 32);
        let word1 = u64::from(elements) | (u64::from(header.aux) << 32);
        let word3 = u64::from(header.flags)
            | (u64::from(header.kind.as_u8()) << 16)
            | (u64::from(header.inline_cap) << 24)
            | (u64::from(header.aux_u32) << 32);
        let start = granule as usize;
        let cells = &mut self.cells[start..start + class.granules_per_cell() as usize];
        cells[0] = [word0, word1];
        cells[1] = [header.payload, word3];
        match class {
            SlabClass::Class0 => {}
            SlabClass::Class1 => cells[2] = [vals[0].0, vals[1].0],
            SlabClass::Class2 => {
                cells[2] = [vals[0].0, vals[1].0];
                cells[3] = [vals[2].0, vals[3].0];
            }
            SlabClass::Class3 => {
                cells[2] = [vals[0].0, vals[1].0];
                cells[3] = [vals[2].0, vals[3].0];
                cells[4] = [vals[4].0, vals[5].0];
                cells[5] = [vals[6].0, vals[7].0];
            }
        }
        self.live_bytes += class.cell_bytes() as usize;
        self.alloc_count += 1;
        let index = class.index();
        self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    /// Allocates a `Class1` or `Class2` closure cell with its final `payload` written once.
    /// Inlining removes the shadow-stack `ObjHeader` copy and dynamic class table lookups.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_closure_cell(
        &mut self,
        is_class1: bool,
        proto: Option<ObjectId>,
        payload: u64,
    ) -> Option<ObjectId> {
        let (class, index, stride, inline_slots, cell_bytes) = if is_class1 {
            (SlabClass::Class1, 1usize, 3u32, 2u8, 48usize)
        } else {
            (SlabClass::Class2, 2usize, 4u32, 4u8, 64usize)
        };
        let head = self.free_heads[index];
        let granule = if head != 0 {
            let next = self.cells.get(head as usize)?[0] as u32;
            self.free_heads[index] = next;
            head
        } else {
            let cur = self.bump_next[index];
            let next = cur + stride;
            if next > self.bump_end[index] {
                self.take_from_next_page(class)
            } else {
                self.bump_next[index] = next;
                cur
            }
        };
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE | FLAG_CALLABLE)
            | (u64::from(ObjectKind::Closure.as_u8()) << 16)
            | (u64::from(inline_slots) << 24);
        let start = granule as usize;
        let undef = [Value::UNDEFINED.to_bits(); 2];
        if is_class1 {
            let cells = self.cells.get_mut(start..start + 3)?;
            cells[0] = [word0, 0];
            cells[1] = [payload, word3];
            cells[2] = undef;
        } else {
            let cells = self.cells.get_mut(start..start + 4)?;
            cells[0] = [word0, 0];
            cells[1] = [payload, word3];
            cells[2] = undef;
            cells[3] = undef;
        }
        self.live_bytes += cell_bytes;
        self.alloc_count += 1;
        self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
        ObjectId::from_raw(granule)
    }

    /// Allocates a `Class2` cell with all four inline slots populated directly.
    /// Skips write barriers and redundant undefined fills for freshly born cells.
    #[inline]
    pub(crate) fn alloc_class2_inline4(
        &mut self,
        header: ObjHeader,
        v0: Value,
        v1: Value,
        v2: Value,
        v3: Value,
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        crate::gc::collect_before_allocation(self);
        debug_assert_eq!(header.flags & FLAG_CLEAN, 0);
        let granule = self.take_granule(SlabClass::Class2);
        let (first, second) = fresh_header_words(SlabClass::Class2, &header);
        let start = granule as usize;
        let cells = &mut self.cells[start..start + 4];
        cells[0] = first;
        cells[1] = second;
        cells[2] = [v0.0, v1.0];
        cells[3] = [v2.0, v3.0];
        self.live_bytes += SlabClass::Class2.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[SlabClass::Class2.index()] =
            self.allocs_since_gc[SlabClass::Class2.index()].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    /// Reads all four inline slots of a `Class2` cell under one slice check.
    /// Avoids separate bounds checks when stepping `for-in` state objects.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn inline_values4(&self, id: ObjectId) -> Option<(Value, Value, Value, Value)> {
        let pair = self
            .cells
            .get(id.raw() as usize + 2..)?
            .first_chunk::<2>()?;
        Some((
            Value(pair[0][0]),
            Value(pair[0][1]),
            Value(pair[1][0]),
            Value(pair[1][1]),
        ))
    }

    /// Writes inline slot `slot` on a freshly allocated or already-dirty cell.
    /// Callers must guarantee `FLAG_CLEAN` is clear on `id`.
    #[inline(always)]
    pub(crate) fn set_inline_fresh(&mut self, id: ObjectId, slot: u8, value: Value) {
        debug_assert_eq!(self.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        let index = id.raw() as usize + 2 + usize::from(slot >> 1);
        if let Some(cell) = self.cells.get_mut(index) {
            cell[usize::from(slot & 1)] = value.0;
        }
    }

    /// Writes `ObjHeader::shape` on a young or write-admitted cell without `note_write`.
    /// Callers must guarantee `FLAG_CLEAN` is clear on `id`.
    #[inline(always)]
    pub(crate) fn set_shape_admitted(&mut self, id: ObjectId, shape: ShapeId) {
        debug_assert_eq!(self.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        if let Some(cell) = self.cells.get_mut(id.raw() as usize) {
            cell[0] = (cell[0] & 0xFFFF_FFFF_0000_0000) | u64::from(shape.0);
        }
    }

    /// Writes `ObjHeader::payload` on a freshly allocated cell without `note_write`.
    /// Callers must guarantee `FLAG_CLEAN` is clear on `id`.
    #[cfg(any(feature = "gc_zeal", test))]
    #[inline(always)]
    pub(crate) fn set_payload_fresh(&mut self, id: ObjectId, payload: u64) {
        debug_assert_eq!(self.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        if let Some(cell) = self.cells.get_mut(id.raw() as usize + 1) {
            cell[0] = payload;
        }
    }

    #[cold]
    #[inline(never)]
    fn take_from_next_page(&mut self, class: SlabClass) -> u32 {
        self.ask_for_look();
        self.ensure_arena_room();
        let index = class.index();
        if let Some(head) = self.pages.free[index].pop() {
            self.pages.used.push(head >> PAGE_SHIFT);
            self.free_heads[index] = self.cells[head as usize][0] as u32;
            return head;
        }
        if self.unswept.is_some()
            && self.sweep_for_page(class)
            && let Some(head) = self.pages.free[index].pop()
        {
            self.pages.used.push(head >> PAGE_SHIFT);
            self.free_heads[index] = self.cells[head as usize][0] as u32;
            return head;
        }
        let start = self.cells.len() as u32;
        self.reserve_granules(PAGE_GRANULES as usize);
        self.cells
            .resize(start as usize + PAGE_GRANULES as usize, [0u64; 2]);
        self.page_class.push(class as u8);
        self.pages.used.push(start >> PAGE_SHIFT);
        let stride = class.granules_per_cell();
        self.bump_next[index] = start + stride;
        self.bump_end[index] = start + PAGE_GRANULES / stride * stride;
        start
    }

    /// Takes all pages out of use that have to be swept, which puts them back into the lists.
    /// The rest of a page that was never handed out joins its free cells there.
    pub(crate) fn pages_to_sweep(&mut self, full: bool) -> Vec<u32> {
        self.free_heads = [0; 4];
        self.bump_next = [0; 4];
        self.bump_end = [0; 4];
        let used = core::mem::take(&mut self.pages.used);
        if !full {
            return used;
        }
        self.pages.free = Default::default();
        (1..self.page_class.len() as u32).collect()
    }

    /// Frees the cells of `page` without a mark. `dispose` has to free what they own first.
    pub(crate) fn sweep_page(
        &mut self,
        page: u32,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> Swept {
        let mut swept = Swept::default();
        let class = self.page_class.get(page as usize).copied();
        let Some(class) = class.and_then(SlabClass::from_u8) else {
            return swept;
        };
        let free_word3 =
            (u64::from(ObjectKind::Free.as_u8()) << 16) | (u64::from(class.inline_slots()) << 24);
        let starts = &CELL_STARTS[class.index()];
        let page_base = page << PAGE_SHIFT;
        let mark_base = page as usize * PAGE_WORDS;
        let mut head = 0u32;
        for at in (0..PAGE_WORDS).rev() {
            let marks = self.marks.word(mark_base + at);
            let mut absent = starts[at] & !marks;
            let word_base = page_base + at as u32 * 64;
            while absent != 0 {
                let Self {
                    cells, elements, ..
                } = self;
                let Some((granule, header)) = sweep_word_fast(
                    cells.as_mut_slice(),
                    elements,
                    &mut absent,
                    word_base,
                    free_word3,
                    &mut head,
                    &mut swept,
                ) else {
                    break;
                };
                if let Some(id) = ObjectId::from_raw(granule) {
                    dispose(self, id, &header);
                }
                self.clear_swept_cell(granule, class, free_word3, head);
                head = granule;
                swept.freed += 1;
            }
        }
        if head != 0 {
            self.pages.free[class.index()].push(head);
        }
        let bytes = swept.freed * class.cell_bytes() as usize;
        self.live_bytes = self.live_bytes.saturating_sub(bytes);
        self.freed_count += swept.freed as u64;
        swept
    }
    #[cold]
    #[inline(never)]
    pub(super) fn reset_active_pages_for_full_sweep(&mut self) {
        self.free_heads = [0; 4];
        self.bump_next = [0; 4];
        self.bump_end = [0; 4];
        self.pages.used.clear();
        self.pages.free = Default::default();
    }
    #[cold]
    #[inline(never)]
    pub(super) fn sweep_lazy_page(&mut self, page: u32) -> Swept {
        self.sweep_page(page, &mut |h, i, d| h.free_slots_lazy(i, d))
    }
    /// Drops the pages behind the last live object, which only the marks of a full collection can
    /// tell. The lowest pages are filled first, so a burst of garbage is mostly behind it.
    pub(super) fn trim_pages(&mut self, at_once: bool) {
        let needed = core::mem::take(&mut self.pages.needed);
        let bytes = self.cells.capacity() * GRANULE_BYTES;
        if bytes < MIN_TRIM_BYTES || (!at_once && needed * 2 > bytes) {
            return;
        }
        let last = (self.marks.last().unwrap_or(0) >> PAGE_SHIFT)
            .max(self.pages.used.iter().copied().max().unwrap_or(0));
        let len_for = |last: u32| (last as usize + 1) * PAGE_GRANULES as usize;
        if len_for(last) * 2 > self.cells.capacity() {
            return;
        }
        // Only the objects have marks. Their other properties can be in a page behind them all.
        let last = last.max(self.last_page_with_a_buffer());
        let len = len_for(last);
        if len * 2 > self.cells.capacity() {
            return;
        }
        self.forget_buffers_from(len);
        self.cells.truncate(len);
        self.cells.shrink_to_fit();
        self.marks.truncate(len);
        self.page_class.truncate(last as usize + 1);
        for heads in &mut self.pages.free {
            heads.retain(|head| head >> PAGE_SHIFT <= last);
        }
    }

    #[inline(always)]
    fn clear_swept_cell(&mut self, granule: u32, class: SlabClass, free_word3: u64, head: u32) {
        let start = granule as usize;
        if cfg!(feature = "gc_zeal") {
            let end = start + class.granules_per_cell() as usize;
            self.cells[start..end].fill([DEAD_POISON_BITS; 2]);
        }
        self.cells[start + 1][1] = free_word3;
        self.cells[start][0] = u64::from(head);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_starts_agree_with_the_layout_of_a_page() {
        for raw in 0..4 {
            let class = SlabClass::from_u8(raw).expect("class");
            let stride = class.granules_per_cell();
            for granule in 0..PAGE_GRANULES {
                let word = CELL_STARTS[class.index()][granule as usize / 64];
                let starts = granule % stride == 0 && granule + stride <= PAGE_GRANULES;
                assert_eq!(
                    (word >> (granule % 64)) & 1 != 0,
                    starts,
                    "{class:?} {granule}"
                );
            }
        }
    }

    #[test]
    fn sweep_page_fast_paths_handle_plain_closure_array_and_complex_cells() {
        let mut heap = Heap::new();
        let mut hooks = crate::host::NoopHostHooks;
        let (
            kept,
            dead_plain,
            dead_closure,
            closure_raw,
            dead_array,
            arr_elems,
            dead_complex,
            complex_elems,
        ) = {
            let mut scope = crate::gc::RootScope::new(&mut heap);
            let kept = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(kept);
            let dead_plain = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(dead_plain);
            let dead_closure = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Closure));
            scope.root_obj(dead_closure);
            let closure_raw = scope
                .heap_mut()
                .alloc_closure(crate::heap::ClosureData::default());
            scope
                .heap_mut()
                .set_payload(dead_closure, u64::from(closure_raw));
            let dead_array = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Array));
            scope.root_obj(dead_array);
            let arr_elems = scope
                .heap_mut()
                .alloc_elements(crate::heap::ElementsKind::PackedI32(vec![1, 2, 3]));
            let mut arr_header = scope.heap().header(dead_array);
            arr_header.elements = Some(arr_elems);
            scope.heap_mut().set_header(dead_array, &arr_header);
            let dead_complex = scope
                .heap_mut()
                .alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
            scope.root_obj(dead_complex);
            let complex_elems = scope
                .heap_mut()
                .alloc_elements(crate::heap::ElementsKind::PackedI32(vec![4, 5]));
            let mut complex_header = scope.heap().header(dead_complex);
            complex_header.elements = Some(complex_elems);
            scope.heap_mut().set_header(dead_complex, &complex_header);
            (
                kept,
                dead_plain,
                dead_closure,
                closure_raw,
                dead_array,
                arr_elems,
                dead_complex,
                complex_elems,
            )
        };
        let roots = [crate::value::Value::from_object(kept)];
        let stats = crate::gc::collect(&mut heap, &roots, &mut hooks);
        assert_eq!(stats.objects_freed, 4);
        assert_eq!(stats.closures_freed, 1);
        assert!(heap.is_live(kept));
        for dead in [dead_plain, dead_closure, dead_array, dead_complex] {
            assert!(!heap.is_live(dead));
            assert_eq!(heap.kind_of(dead), ObjectKind::Free);
            assert_eq!(heap.inline_cap(dead), SlabClass::Class1.inline_slots());
        }
        if cfg!(feature = "gc_zeal") {
            assert_eq!(
                heap.get_inline(dead_plain, 0),
                Some(crate::value::Value::DEAD_POISON)
            );
        }
        assert!(heap.elements.get(arr_elems).is_none());
        assert!(heap.elements.get(complex_elems).is_none());
        assert!(heap.closures.get_raw(closure_raw).is_none());
        assert_eq!(heap.miscounted(), []);
        let second = crate::gc::collect(&mut heap, &roots, &mut hooks);
        assert_eq!(second.objects_freed, 0);
        assert!(heap.is_live(kept));
    }

    #[test]
    fn sweep_page_fast_path_frees_dead_inline_and_spilled_promises() {
        let mut heap = Heap::new();
        let mut hooks = crate::host::NoopHostHooks;
        let (kept, dead_pending, dead_fulfilled, dead_spilled, prom_raw) = {
            let mut scope = crate::gc::RootScope::new(&mut heap);
            let kept = scope.heap_mut().alloc_object(
                SlabClass::Class0,
                ObjHeader {
                    aux_u32: super::super::promise::PROMISE_INLINE_FULFILLED,
                    ..ObjHeader::new(ObjectKind::Promise)
                },
            );
            scope.root_obj(kept);
            let dead_pending = scope.heap_mut().alloc_object(
                SlabClass::Class0,
                ObjHeader {
                    aux_u32: super::super::promise::PROMISE_INLINE_PENDING,
                    ..ObjHeader::new(ObjectKind::Promise)
                },
            );
            scope.root_obj(dead_pending);
            let dead_fulfilled = scope.heap_mut().alloc_object(
                SlabClass::Class0,
                ObjHeader {
                    aux_u32: super::super::promise::PROMISE_INLINE_FULFILLED,
                    payload: Value::from_i32(7).to_bits(),
                    ..ObjHeader::new(ObjectKind::Promise)
                },
            );
            scope.root_obj(dead_fulfilled);
            let prom_raw = scope
                .heap_mut()
                .promises
                .alloc_raw(crate::heap::PromiseData::default());
            let dead_spilled = scope.heap_mut().alloc_object(
                SlabClass::Class0,
                ObjHeader {
                    payload: u64::from(prom_raw),
                    ..ObjHeader::new(ObjectKind::Promise)
                },
            );
            scope.root_obj(dead_spilled);
            (kept, dead_pending, dead_fulfilled, dead_spilled, prom_raw)
        };
        let roots = [crate::value::Value::from_object(kept)];
        let stats = crate::gc::collect(&mut heap, &roots, &mut hooks);
        assert_eq!(stats.objects_freed, 3);
        assert!(heap.is_live(kept));
        for dead in [dead_pending, dead_fulfilled, dead_spilled] {
            assert!(!heap.is_live(dead));
            assert_eq!(heap.kind_of(dead), ObjectKind::Free);
        }
        assert!(heap.promises.get_raw(prom_raw).is_none());
        assert!(heap.miscounted().is_empty());
    }

    #[test]
    fn fresh_alloc_and_write_helpers_populate_slots_and_leave_clean_clear() {
        let mut heap = Heap::new();
        let id = heap.alloc_class2_inline4(
            ObjHeader::new(ObjectKind::Ordinary),
            Value::from_i32(10),
            Value::from_i32(20),
            Value::from_i32(30),
            Value::from_i32(40),
        );
        assert_eq!(
            heap.inline_values4(id),
            Some((
                Value::from_i32(10),
                Value::from_i32(20),
                Value::from_i32(30),
                Value::from_i32(40)
            ))
        );
        assert_eq!(heap.inline_value(id, 3), Value::from_i32(40));
        assert_eq!(heap.header(id).inline_cap, 4);
        assert_eq!(heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        heap.set_inline_fresh(id, 2, Value::from_i32(99));
        heap.set_shape_admitted(id, ShapeId::DENSE_ARRAY);
        assert_eq!(heap.inline_value(id, 2), Value::from_i32(99));
        assert_eq!(heap.shape_of(id), ShapeId::DENSE_ARRAY);
        heap.set_payload_fresh(id, 0x0003_0000_0000_0007);
        assert_eq!(heap.header(id).payload, 0x0003_0000_0000_0007);
    }
}
