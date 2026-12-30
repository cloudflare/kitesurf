// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object cells are handed out page by page. A young collection then only has to sweep the
//! pages that were in use since the last one, and new objects lie close together.

use alloc::vec::Vec;

use super::bits::take_highest;
use super::trim::MIN_TRIM_BYTES;
use super::{
    ElementsArena, FLAG_CLEAN, FLAG_EXOTIC, FLAG_INLINE_TYPED, FLAG_INLINE_UPVALS,
    FLAG_SHARED_ELEMENTS, FLAG_TRACE, GRANULE_BYTES, Heap, ObjHeader, ObjectKind, PAGE_GRANULES,
    PAGE_SHIFT, SLAB_CLASSES, SlabClass, UpvalListId, checked_next_page_end, max_granules,
    upval_slab::UpvalSlab,
};
use crate::value::{DEAD_POISON_BITS, ElementsId, ObjectId, ShapeId, Value};

#[cfg(not(feature = "gc_zeal"))]
use super::{FLAG_CALLABLE, FLAG_EXTENSIBLE};

const PAGE_WORDS: usize = PAGE_GRANULES as usize / 64;
// Sentinel in `page_class` for a swept object page with zero live cells.
// Distinct from `SlabClass` and `PAGE_OF_BUFFERS`, so `is_live` and sweeps skip it.
const PAGE_EMPTY: u8 = 0xFD;
const PLAIN_SWEEP_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_CLOSURE: u64 = (ObjectKind::Closure as u64) << 16;
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;
const PLAIN_PROMISE: u64 = (ObjectKind::Promise as u64) << 16;
const PLAIN_NATIVE_FN: u64 = (ObjectKind::NativeFn as u64) << 16;
const PLAIN_TYPED_ARRAY: u64 = (ObjectKind::TypedArray as u64) << 16;
const PLAIN_DATE: u64 = (ObjectKind::Date as u64) << 16;

/// The granules of a page that a cell starts at, one bit each, for every size class. With these
/// a sweep finds the cells without a mark and never reads any of the others.
static CELL_STARTS: [[u64; PAGE_WORDS]; SLAB_CLASSES] = [
    cell_starts(SlabClass::Class0),
    cell_starts(SlabClass::Class1),
    cell_starts(SlabClass::Class2),
    cell_starts(SlabClass::Class3),
    cell_starts(SlabClass::Class4),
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

// Checks word 3 before words 0..2 and skips `dispose` for free, plain ordinary, plain
// closure, plain inline promise, and plain array cells with no complex cleanup.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn sweep_word_fast(
    cells: &mut [[u64; 2]],
    elements: &mut ElementsArena,
    upval_lists: &mut UpvalSlab,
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
                || (masked == PLAIN_PROMISE && (word3 >> 32) != 0)
                || masked == PLAIN_NATIVE_FN
                || (masked == PLAIN_TYPED_ARRAY && (word3 & u64::from(FLAG_INLINE_TYPED)) != 0)
                || masked == PLAIN_DATE)
        {
            if masked == PLAIN_CLOSURE
                && word3 & u64::from(FLAG_INLINE_UPVALS) != 0
                && word3 & u64::from(crate::builtins::function::FLAG_BOUND) == 0
                && let Some(id) = UpvalListId::from_raw(second[0] as u32)
            {
                upval_lists.free(id);
            }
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
    free: [Vec<u32>; SLAB_CLASSES],
    used: Vec<u32>,
    pub(super) empty: Vec<(u32, u8)>,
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
        self.note_write(dest);
        let Some(&[dst_w0, _]) = self.cells.get(dest.raw() as usize) else {
            return;
        };
        self.copy_inline_and_shape_admitted(dest, source, dst_w0, inline, shape);
    }

    /// Copies `inline` inline property slots from `source` to an already write-admitted `dest`.
    /// Specializes 1- and 2-granule copies with single-slice lookups and pre-fetched `dst_w0`.
    #[inline(always)]
    pub(crate) fn copy_inline_and_shape_admitted(
        &mut self,
        dest: ObjectId,
        source: ObjectId,
        dst_w0: u64,
        inline: u16,
        shape: ShapeId,
    ) {
        debug_assert_eq!(self.get_word(dest.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        let granules = usize::from(inline).div_ceil(2);
        let src = source.raw() as usize;
        let dst = dest.raw() as usize;
        let new_w0 = (dst_w0 & 0xFFFF_FFFF_0000_0000) | u64::from(shape.0);
        match granules {
            1 => {
                let Some(&pair0) = self.cells.get(src + 2) else {
                    return;
                };
                let Some(cell) = self.cells.get_mut(dst..dst + 3) else {
                    return;
                };
                cell[0][0] = new_w0;
                cell[2] = pair0;
            }
            2 => {
                let Some(&[pair0, pair1]) = self
                    .cells
                    .get(src + 2..)
                    .and_then(|slice| slice.first_chunk::<2>())
                else {
                    return;
                };
                let Some(cell) = self.cells.get_mut(dst..dst + 4) else {
                    return;
                };
                cell[0][0] = new_w0;
                cell[2] = pair0;
                cell[3] = pair1;
            }
            _ => self.copy_inline_and_shape_many(dest, source, new_w0, granules),
        }
    }

    #[cold]
    #[inline(never)]
    fn copy_inline_and_shape_many(
        &mut self,
        dest: ObjectId,
        source: ObjectId,
        new_w0: u64,
        granules: usize,
    ) {
        let src = source.raw() as usize;
        let dst = dest.raw() as usize;
        for index in 0..granules {
            let pair = self.cells[src + 2 + index];
            self.cells[dst + 2 + index] = pair;
        }
        self.cells[dst][0] = new_w0;
    }

    /// Allocates an empty ordinary cell directly from `free_heads[class]` in one slice lookup.
    /// Avoids duplicate bounds checks, `slice_index_fail`, and `expect_failed` in `vm::new_object`.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_ordinary_empty_fast(
        &mut self,
        class: SlabClass,
        proto: Option<ObjectId>,
    ) -> ObjectId {
        let index = class.index();
        let head = self.free_heads[index];
        if let Some(id) = ObjectId::from_raw(head) {
            let start = head as usize;
            let granules = class.granules_per_cell() as usize;
            if let Some(cells) = self.cells.get_mut(start..start + granules) {
                let proto_raw = proto.map_or(0, ObjectId::raw);
                let word0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto_raw) << 32);
                let word3 = u64::from(FLAG_EXTENSIBLE)
                    | (u64::from(ObjectKind::Ordinary as u8) << 16)
                    | (u64::from(class.inline_slots()) << 24);
                let undef = [Value::UNDEFINED.to_bits(); 2];
                match cells {
                    [g0, g1] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                    }
                    [g0, g1, g2] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = undef;
                    }
                    [g0, g1, g2, g3] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = undef;
                        *g3 = undef;
                    }
                    [g0, g1, g2, g3, g4] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = undef;
                        *g3 = undef;
                        *g4 = undef;
                    }
                    [g0, g1, g2, g3, g4, g5] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = undef;
                        *g3 = undef;
                        *g4 = undef;
                        *g5 = undef;
                    }
                    _ => return self.alloc_ordinary_empty_slow(class, proto),
                }
                self.live_bytes += class.cell_bytes() as usize;
                self.alloc_count += 1;
                self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
                return id;
            }
        }
        self.alloc_ordinary_empty_slow(class, proto)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_ordinary_empty_slow(&mut self, class: SlabClass, proto: Option<ObjectId>) -> ObjectId {
        self.alloc_ordinary_empty(class, proto)
    }
    /// Allocates an ordinary cell with a final shape and its first two inline slots.
    /// Callers keep `proto`, `v0`, and `v1` rooted because the cold fallback can grow pages.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_ordinary_pair_fast(
        &mut self,
        class: SlabClass,
        shape: ShapeId,
        proto: Option<ObjectId>,
        v0: Value,
        v1: Value,
    ) -> ObjectId {
        let index = class.index();
        let head = self.free_heads[index];
        if let Some(id) = ObjectId::from_raw(head) {
            let start = head as usize;
            let granules = class.granules_per_cell() as usize;
            if let Some(cells) = self.cells.get_mut(start..start + granules) {
                let proto_raw = proto.map_or(0, ObjectId::raw);
                let word0 = u64::from(shape.0) | (u64::from(proto_raw) << 32);
                let word3 = u64::from(FLAG_EXTENSIBLE)
                    | (u64::from(ObjectKind::Ordinary as u8) << 16)
                    | (u64::from(class.inline_slots()) << 24);
                let pair = [v0.0, v1.0];
                let undef = [Value::UNDEFINED.to_bits(); 2];
                match cells {
                    [g0, g1, g2] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = pair;
                    }
                    [g0, g1, g2, g3] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = pair;
                        *g3 = undef;
                    }
                    [g0, g1, g2, g3, g4] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = pair;
                        *g3 = undef;
                        *g4 = undef;
                    }
                    [g0, g1, g2, g3, g4, g5] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = pair;
                        *g3 = undef;
                        *g4 = undef;
                        *g5 = undef;
                    }
                    _ => return self.alloc_ordinary_pair_slow(class, shape, proto, v0, v1),
                }
                self.live_bytes += class.cell_bytes() as usize;
                self.alloc_count += 1;
                self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
                return id;
            }
        }
        self.alloc_ordinary_pair_slow(class, shape, proto, v0, v1)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_ordinary_pair_slow(
        &mut self,
        class: SlabClass,
        shape: ShapeId,
        proto: Option<ObjectId>,
        v0: Value,
        v1: Value,
    ) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape;
        header.proto = proto;
        let vals = [
            v0,
            v1,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
            Value::UNDEFINED,
        ];
        self.alloc_object_inline_array(class, header, &vals)
    }

    /// Allocates an ordinary cell with a final shape and all inline slots from `vals`.
    /// Callers keep `proto` and `vals` rooted because the cold fallback can grow pages.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_ordinary_flat_fast(
        &mut self,
        class: SlabClass,
        shape: ShapeId,
        proto: Option<ObjectId>,
        vals: &[Value; 8],
    ) -> ObjectId {
        let index = class.index();
        let head = self.free_heads[index];
        if let Some(id) = ObjectId::from_raw(head) {
            let start = head as usize;
            let granules = class.granules_per_cell() as usize;
            if let Some(cells) = self.cells.get_mut(start..start + granules) {
                let proto_raw = proto.map_or(0, ObjectId::raw);
                let word0 = u64::from(shape.0) | (u64::from(proto_raw) << 32);
                let word3 = u64::from(FLAG_EXTENSIBLE)
                    | (u64::from(ObjectKind::Ordinary as u8) << 16)
                    | (u64::from(class.inline_slots()) << 24);
                match cells {
                    [g0, g1, g2, g3] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = [vals[0].0, vals[1].0];
                        *g3 = [vals[2].0, vals[3].0];
                    }
                    [g0, g1, g2, g3, g4] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = [vals[0].0, vals[1].0];
                        *g3 = [vals[2].0, vals[3].0];
                        *g4 = [vals[4].0, vals[5].0];
                    }
                    [g0, g1, g2, g3, g4, g5] => {
                        self.free_heads[index] = g0[0] as u32;
                        *g0 = [word0, 0];
                        *g1 = [0, word3];
                        *g2 = [vals[0].0, vals[1].0];
                        *g3 = [vals[2].0, vals[3].0];
                        *g4 = [vals[4].0, vals[5].0];
                        *g5 = [vals[6].0, vals[7].0];
                    }
                    _ => return self.alloc_ordinary_flat_slow(class, shape, proto, vals),
                }
                self.live_bytes += class.cell_bytes() as usize;
                self.alloc_count += 1;
                self.allocs_since_gc[index] = self.allocs_since_gc[index].saturating_add(1);
                return id;
            }
        }
        self.alloc_ordinary_flat_slow(class, shape, proto, vals)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_ordinary_flat_slow(
        &mut self,
        class: SlabClass,
        shape: ShapeId,
        proto: Option<ObjectId>,
        vals: &[Value; 8],
    ) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Ordinary);
        header.shape = shape;
        header.proto = proto;
        self.alloc_object_inline_array(class, header, vals)
    }
    /// Allocates an empty `Class0` cell from `free_heads[0]` without copying an `ObjHeader`.
    /// Callers must keep `proto` rooted because the cold fallback can grow slab pages.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_empty_class0_fast(
        &mut self,
        kind: ObjectKind,
        shape: ShapeId,
        proto: Option<ObjectId>,
    ) -> ObjectId {
        let head = self.free_heads[0];
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1]) = self.cells.get_mut(head as usize..head as usize + 2)
        {
            let word0 = u64::from(shape.0) | (u64::from(proto.map_or(0, ObjectId::raw)) << 32);
            let word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(kind.as_u8()) << 16);
            self.free_heads[0] = g0[0] as u32;
            *g0 = [word0, 0];
            *g1 = [0, word3];
            self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
            return id;
        }
        self.alloc_c0_slow(kind, shape, proto)
    }
    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_c0_slow(&mut self, k: ObjectKind, s: ShapeId, p: Option<ObjectId>) -> ObjectId {
        let mut header = ObjHeader::new(k);
        header.shape = s;
        header.proto = p;
        self.alloc_object(SlabClass::Class0, header)
    }
    /// Allocates a `Class0` array sharing `elements` with `owner` from `free_heads[0]`.
    /// Callers must ensure `elements` is already marked shared and `owner` stays live.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_shared_class0(
        &mut self,
        owner: ObjectId,
        elements: ElementsId,
        proto: Option<ObjectId>,
    ) -> Value {
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(proto_raw) << 32);
        let word3 = u64::from(FLAG_EXTENSIBLE | FLAG_SHARED_ELEMENTS)
            | (u64::from(ObjectKind::Array.as_u8()) << 16);
        let head = self.free_heads[0];
        if let Some(id) = ObjectId::from_raw(head) {
            let start = head as usize;
            if let Some([g0, g1]) = self.cells.get_mut(start..start + 2) {
                self.free_heads[0] = g0[0] as u32;
                *g0 = [word0, u64::from(elements.raw())];
                *g1 = [u64::from(owner.raw()), word3];
                self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
                self.alloc_count += 1;
                self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
                return Value::from_object(id);
            }
        }
        self.alloc_shared_class0_slow(owner, elements, word0, word3)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_shared_class0_slow(
        &mut self,
        owner: ObjectId,
        elements: ElementsId,
        word0: u64,
        word3: u64,
    ) -> Value {
        let granule = self.take_granule(SlabClass::Class0);
        let start = granule as usize;
        self.cells[start] = [word0, u64::from(elements.raw())];
        self.cells[start + 1] = [u64::from(owner.raw()), word3];
        self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
        Value::from_object(ObjectId::from_raw(granule).expect("granted slab granule is nonzero"))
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
            }
            SlabClass::Class4 => {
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

    /// Allocates a `Class0` closure cell with its final `payload` written once.
    /// Most closures never gain own properties; rare property writes use overflow buffers.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_closure_cell(
        &mut self,
        proto: Option<ObjectId>,
        payload: u64,
        inline_upvals: bool,
    ) -> Option<ObjectId> {
        let head = self.free_heads[0];
        let granule = if head != 0 {
            let next = self.cells.get(head as usize)?[0] as u32;
            self.free_heads[0] = next;
            head
        } else {
            let cur = self.bump_next[0];
            let next = cur + 2;
            if next > self.bump_end[0] {
                self.take_from_next_page(SlabClass::Class0)
            } else {
                self.bump_next[0] = next;
                cur
            }
        };
        let proto_raw = proto.map_or(0, ObjectId::raw);
        let word0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto_raw) << 32);
        let flags =
            FLAG_EXTENSIBLE | FLAG_CALLABLE | if inline_upvals { FLAG_INLINE_UPVALS } else { 0 };
        let word3 = u64::from(flags) | (u64::from(ObjectKind::Closure.as_u8()) << 16);
        let start = granule as usize;
        let [g0, g1] = self.cells.get_mut(start..start + 2)? else {
            return None;
        };
        *g0 = [word0, 0];
        *g1 = [payload, word3];
        self.live_bytes += SlabClass::Class0.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
        ObjectId::from_raw(granule)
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
        if let Some(start) = self.take_empty_page_for_class(class) {
            return start;
        }
        let start = self.cells.len();
        let end = checked_next_page_end(start, max_granules());
        let start = super::budget::checked_next_page_start(start);
        self.reserve_granules(PAGE_GRANULES as usize);
        self.cells.resize(end, [0u64; 2]);
        self.page_class.push(class as u8);
        self.pages.used.push(start >> PAGE_SHIFT);
        let stride = class.granules_per_cell();
        self.bump_next[index] = start + stride;
        self.bump_end[index] = start + PAGE_GRANULES / stride * stride;
        start
    }

    pub(super) fn page_has_no_marks(&self, page: u32) -> bool {
        let base = page as usize * PAGE_WORDS;
        (0..PAGE_WORDS).all(|at| self.marks.word(base + at) == 0)
    }

    fn push_empty_page(&mut self, page: u32, prev_class: u8) {
        self.page_class[page as usize] = PAGE_EMPTY;
        self.pages.empty.push((page, prev_class));
    }

    pub(super) fn take_empty_page(&mut self, next_class: u8) -> Option<(u32, u8)> {
        if self.pages.empty.is_empty() && self.unswept.is_some() {
            self.sweep_empty_unswept_page();
        }
        let popped = self.pages.empty.pop()?;
        self.page_class[popped.0 as usize] = next_class;
        Some(popped)
    }

    // Links recycled empty pages into `free_heads` so `alloc_ordinary_empty_fast` and
    // `alloc_empty_class0_fast` stay on their inline fast paths instead of bumping cold.
    pub(super) fn take_empty_page_for_class(&mut self, class: SlabClass) -> Option<u32> {
        let (page, prev) = self.take_empty_page(class as u8)?;
        let index = class.index();
        let start = page << PAGE_SHIFT;
        let stride = class.granules_per_cell();
        if prev != class as u8 {
            let at = start as usize;
            self.cells[at..at + PAGE_GRANULES as usize].fill([0u64; 2]);
            let end = start + PAGE_GRANULES / stride * stride;
            let mut g = start + stride;
            while g + stride < end {
                self.cells[g as usize][0] = u64::from(g + stride);
                g += stride;
            }
            self.free_heads[index] = start + stride;
        } else {
            self.free_heads[index] = self.cells[start as usize][0] as u32;
        }
        self.pages.used.push(page);
        Some(start)
    }

    /// Takes all pages out of use that have to be swept, which puts them back into the lists.
    /// The rest of a page that was never handed out joins its free cells there.
    pub(crate) fn pages_to_sweep(&mut self, full: bool) -> Vec<u32> {
        self.free_heads = [0; SLAB_CLASSES];
        self.bump_next = [0; SLAB_CLASSES];
        self.bump_end = [0; SLAB_CLASSES];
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
        let mut any_marked = 0u64;
        for at in (0..PAGE_WORDS).rev() {
            let marks = self.marks.word(mark_base + at);
            any_marked |= marks;
            let mut absent = starts[at] & !marks;
            let word_base = page_base + at as u32 * 64;
            while absent != 0 {
                let Self {
                    cells,
                    elements,
                    upval_lists,
                    ..
                } = self;
                let Some((granule, header)) = sweep_word_fast(
                    cells.as_mut_slice(),
                    elements,
                    upval_lists,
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
        if any_marked == 0 {
            self.push_empty_page(page, class as u8);
        } else if head != 0 {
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
        self.free_heads = [0; SLAB_CLASSES];
        self.bump_next = [0; SLAB_CLASSES];
        self.bump_end = [0; SLAB_CLASSES];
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
        if self.pages.empty.len() > 1 {
            crate::cold_sort::cold_sort_pages_desc(&mut self.pages.empty);
        }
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
        self.pages.empty.retain(|&(page, _)| page <= last);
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
#[path = "pages_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "page_pool_tests.rs"]
mod pool_tests;
