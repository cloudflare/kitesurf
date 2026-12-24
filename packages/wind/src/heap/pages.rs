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
use crate::atom::Atom;
use crate::value::{DEAD_POISON_BITS, ElementsId, ObjectId, ShapeId, Value};

const PAGE_WORDS: usize = PAGE_GRANULES as usize / 64;
const PLAIN_SWEEP_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_CLOSURE: u64 = (ObjectKind::Closure as u64) << 16;
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;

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
// closure, and plain array cells whose cleanup needs no complex header decoding.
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
            && (masked == PLAIN_ORDINARY || masked == PLAIN_CLOSURE)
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

impl Heap {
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

    /// Allocates a `Class2` cell with three inline slots populated directly.
    /// Skips write barriers and redundant undefined fills for freshly born cells.
    #[inline]
    pub(crate) fn alloc_class2_inline3(
        &mut self,
        header: ObjHeader,
        v0: Value,
        v1: Value,
        v2: Value,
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
        cells[3] = [v2.0, Value::UNDEFINED.to_bits()];
        self.live_bytes += SlabClass::Class2.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[SlabClass::Class2.index()] =
            self.allocs_since_gc[SlabClass::Class2.index()].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    /// Allocates an object cell and populates leading inline slots from `(Atom, Value)` pairs.
    /// Skips write barriers and fills only trailing unused slots with `undefined`.
    #[inline]
    pub(crate) fn alloc_object_filled_pairs(
        &mut self,
        class: SlabClass,
        header: ObjHeader,
        entries: &[(Atom, Value)],
    ) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        crate::gc::collect_before_allocation(self);
        debug_assert_eq!(header.flags & FLAG_CLEAN, 0);
        debug_assert!(entries.len() <= usize::from(class.inline_slots()));
        let granule = self.take_granule(class);
        let (first, second) = fresh_header_words(class, &header);
        let start = granule as usize;
        let granules = class.granules_per_cell() as usize;
        let cells = &mut self.cells[start..start + granules];
        cells[0] = first;
        cells[1] = second;
        let undef = Value::UNDEFINED.to_bits();
        let inline_words = cells[2..].as_flattened_mut();
        for (slot, &(_, value)) in inline_words.iter_mut().zip(entries) {
            *slot = value.0;
        }
        for slot in &mut inline_words[entries.len()..] {
            *slot = undef;
        }
        self.live_bytes += class.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[class.index()] = self.allocs_since_gc[class.index()].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    /// Reads the first three inline slots of a `Class2` cell under one slice check.
    /// Avoids three separate bounds checks when stepping `for-in` state objects.
    #[inline(always)]
    pub(crate) fn inline_values3(&self, id: ObjectId) -> Option<(Value, Value, Value)> {
        let pair = self
            .cells
            .get(id.raw() as usize + 2..)?
            .first_chunk::<2>()?;
        Some((Value(pair[0][0]), Value(pair[0][1]), Value(pair[1][0])))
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

    /// Writes `ObjHeader::elements` on a freshly allocated cell without `note_write`.
    /// Callers must guarantee `FLAG_CLEAN` is clear on `id`.
    #[inline(always)]
    pub(crate) fn set_elements_fresh(&mut self, id: ObjectId, elements: ElementsId) {
        debug_assert_eq!(self.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        if let Some(cell) = self.cells.get_mut(id.raw() as usize) {
            cell[1] = (cell[1] & 0xFFFF_FFFF_0000_0000) | u64::from(elements.raw());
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
    fn fresh_alloc_and_write_helpers_populate_slots_and_leave_clean_clear() {
        let mut heap = Heap::new();
        let id = heap.alloc_class2_inline3(
            ObjHeader::new(ObjectKind::Ordinary),
            Value::from_i32(10),
            Value::from_i32(20),
            Value::from_i32(30),
        );
        assert_eq!(
            heap.inline_values3(id),
            Some((
                Value::from_i32(10),
                Value::from_i32(20),
                Value::from_i32(30)
            ))
        );
        assert_eq!(heap.inline_value(id, 3), Value::UNDEFINED);
        assert_eq!(heap.header(id).inline_cap, 4);
        assert_eq!(heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        let id = heap.alloc_object_filled_pairs(
            SlabClass::Class3,
            ObjHeader::new(ObjectKind::Ordinary),
            &[(Atom::VALUE, Value::from_i32(7)), (Atom::DONE, Value::TRUE)],
        );
        assert_eq!(heap.inline_value(id, 0), Value::from_i32(7));
        assert_eq!(heap.inline_value(id, 1), Value::TRUE);
        for slot in 2..8 {
            assert_eq!(heap.inline_value(id, slot), Value::UNDEFINED);
        }
        assert_eq!(heap.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN), 0);
        heap.set_inline_fresh(id, 2, Value::from_i32(99));
        heap.set_shape_admitted(id, ShapeId::DENSE_ARRAY);
        let elements_id = heap.alloc_elements(crate::heap::ElementsKind::PackedI32(vec![1, 2]));
        heap.set_elements_fresh(id, elements_id);
        assert_eq!(heap.inline_value(id, 2), Value::from_i32(99));
        assert_eq!(heap.shape_of(id), ShapeId::DENSE_ARRAY);
        assert_eq!(heap.elements_of(id), Some(elements_id));
    }
}
