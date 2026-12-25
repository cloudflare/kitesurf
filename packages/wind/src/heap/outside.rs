// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Values of properties that do not fit in the cell of their object. Their buffers lie among the
//! cells, so the header of the object leads to a value without another table in between.

use super::{GRANULE_BYTES, Heap, ObjHeader, PAGE_GRANULES, PAGE_SHIFT};
#[cfg(test)]
use super::{ObjectKind, SlabClass};
use crate::shape::MAX_NAMED_SHAPE_PROPS;
use crate::value::{DEAD_POISON_BITS, ObjectId, OverflowId, ShapeId, Value};

/// Stands in `page_class` for a page of buffers. No size of object has this number, so a sweep
/// passes over the page, and each buffer is freed together with the object that owns it.
const PAGE_OF_BUFFERS: u8 = 0xFE;
/// Sixteen granule-aligned slot counts fit in the low four bits of `OverflowId`.
/// All nine powers of two from 2 to 512 are included so binary halving never leaves slivers.
const SIZES: usize = 16;
const LARGEST: usize = SIZES - 1;
const ROOMS: [u16; SIZES] = [
    2, 4, 6, 8, 10, 12, 16, 24, 28, 32, 40, 50, 64, 128, 256, 512,
];
/// Maps `granules.trailing_zeros()` for power-of-two granule counts `1..=256` into `ROOMS`.
/// Keeps binary halving in `take_buffer` O(1) without scanning the size table.
const POW2_SIZES: [u8; 9] = [0, 1, 3, 6, 9, 12, 13, 14, 15];
const MAX_GRANULES: usize = 1 << 28;

const _: () = assert!(ROOMS[LARGEST] >= MAX_NAMED_SHAPE_PROPS);
const _: () = assert!(granules_of(LARGEST) * 4 == PAGE_GRANULES as usize);
const _: () = {
    let mut i = 0;
    while i < POW2_SIZES.len() {
        assert!(granules_of(POW2_SIZES[i] as usize) == 1 << i);
        i += 1;
    }
};

#[inline(always)]
const fn granules_of(size: usize) -> usize {
    (ROOMS[size] as usize) / 2
}

#[inline(always)]
const fn pow2_size(granules: usize) -> usize {
    POW2_SIZES[granules.trailing_zeros() as usize] as usize
}

/// Power-of-two sizes starting at 4 slots for objects whose final property count is unknown.
/// Keeps the copy count of property-by-property growth identical to doubling.
fn size_doubling(count: usize) -> Option<usize> {
    let shift = count.div_ceil(4).next_power_of_two().trailing_zeros() as usize;
    (shift < 8).then(|| POW2_SIZES[shift + 1] as usize)
}

/// Smallest class in `ROOMS` holding `count` values, for sites that know the final count.
/// Avoids wasting power-of-two slack on warmed constructors, JSON objects, and copies.
fn size_exact(count: usize) -> Option<usize> {
    ROOMS.iter().position(|&room| usize::from(room) >= count)
}

impl OverflowId {
    fn at(granule: u32, size: usize) -> Option<Self> {
        Self::from_raw((granule << 4) | size as u32)
    }

    fn granule(self) -> usize {
        (self.raw() >> 4) as usize
    }

    /// The word index of the first value (`granule * 2`). Because all four low bits now carry
    /// the size class, bit three can be set and must be cleared before scaling.
    #[inline(always)]
    pub(super) fn first(self) -> usize {
        ((self.raw() >> 4) as usize) << 1
    }

    #[inline(always)]
    fn size(self) -> usize {
        (self.raw() & 15) as usize
    }

    #[inline(always)]
    pub(crate) fn room(self) -> usize {
        usize::from(ROOMS[self.size()])
    }
}

/// The first free buffer of each size. The others are linked through their first word, so that
/// free buffers need no memory of their own.
#[derive(Clone, Debug, Default)]
pub(crate) struct Buffers {
    free: [u32; SIZES],
    pub(crate) bytes: usize,
}

impl Heap {
    #[inline(always)]
    fn buffer_of(&self, id: ObjectId) -> Option<OverflowId> {
        let cell = self.cells.get(id.raw() as usize)?;
        OverflowId::from_raw((cell[1] >> 32) as u32)
    }

    #[inline(always)]
    pub(crate) fn overflow_granule_range(
        page_class: &[u8],
        aux: u32,
    ) -> Option<core::ops::Range<usize>> {
        if aux == 0 {
            return None;
        }
        let start = (aux >> 4) as usize;
        if page_class.get(start >> PAGE_SHIFT) != Some(&PAGE_OF_BUFFERS) {
            return None;
        }
        Some(start..start + granules_of((aux & 15) as usize))
    }

    /// Reads value number `index` of those that `id` has outside its cell. An object always has
    /// a buffer with room for every property of its shape, so this only checks it in tests.
    #[inline(always)]
    pub(crate) fn outside_value(&self, id: ObjectId, index: u32) -> Option<Value> {
        let buffer = self.buffer_of(id)?;
        debug_assert!((index as usize) < buffer.room());
        let words = self.cells.as_flattened();
        words
            .get(buffer.first() + index as usize)
            .map(|&bits| Value(bits))
    }

    #[inline(always)]
    pub(crate) fn outside_value_at(&self, buffer: OverflowId, index: u32) -> Value {
        debug_assert!((index as usize) < buffer.room());
        self.cells
            .as_flattened()
            .get(buffer.first() + index as usize)
            .map_or(Value::EMPTY, |&bits| Value(bits))
    }

    #[inline(always)]
    pub(crate) fn set_outside_at(&mut self, buffer: OverflowId, index: u32, value: Value) -> bool {
        debug_assert!((index as usize) < buffer.room());
        let Some(slot) = self
            .cells
            .as_flattened_mut()
            .get_mut(buffer.first() + index as usize)
        else {
            return false;
        };
        *slot = value.0;
        true
    }

    /// Every value that is stored outside a cell goes through here. The collector reads a buffer
    /// together with the object that has it, so that is the one it has to hear about.
    #[inline(always)]
    pub(crate) fn set_outside_value(&mut self, id: ObjectId, index: u32, value: Value) -> bool {
        self.note_write(id);
        self.set_outside_admitted(id, index, value)
    }

    /// Only for the fast path of an assignment, which has asked `admit_write` already. It tests
    /// one more flag in the same step, so another test here would be for nothing.
    #[inline(always)]
    pub(crate) fn set_outside_admitted(&mut self, id: ObjectId, index: u32, value: Value) -> bool {
        let Some(buffer) = self.buffer_of(id) else {
            return false;
        };
        debug_assert!((index as usize) < buffer.room());
        let words = self.cells.as_flattened_mut();
        let Some(slot) = words.get_mut(buffer.first() + index as usize) else {
            return false;
        };
        *slot = value.0;
        true
    }

    #[inline]
    pub(crate) fn outside_room(&self, id: ObjectId) -> usize {
        self.buffer_of(id).map_or(0, OverflowId::room)
    }

    /// Makes room for `count` values using power-of-two doubling (`4..=512`), keeping existing
    /// values. Used when an object is still growing and its final property count is unknown.
    #[inline(never)]
    pub(crate) fn reserve_outside(&mut self, id: ObjectId, count: usize) -> Option<OverflowId> {
        self.reserve_outside_with(id, count, size_doubling)
    }

    /// Makes room for `count` values using the finest class in `ROOMS` (`2..=512`), keeping
    /// existing values. Used when the final property count is known from a prototype or copy.
    #[inline(never)]
    pub(crate) fn reserve_outside_exact(
        &mut self,
        id: ObjectId,
        count: usize,
    ) -> Option<OverflowId> {
        self.reserve_outside_with(id, count, size_exact)
    }

    fn reserve_outside_with(
        &mut self,
        id: ObjectId,
        count: usize,
        size_of: fn(usize) -> Option<usize>,
    ) -> Option<OverflowId> {
        let old = self.buffer_of(id);
        if let Some(old) = old
            && old.room() >= count
        {
            return Some(old);
        }
        let size = size_of(count)?;
        let buffer = self.take_buffer(size);
        let start = buffer.granule();
        let mut kept = 0;
        if let Some(old) = old {
            kept = granules_of(old.size());
            let from = old.granule();
            self.cells.copy_within(from..from + kept, start);
            self.free_overflow(old);
        }
        let unused = start + kept..start + granules_of(size);
        self.cells[unused].fill([Value::UNDEFINED.to_bits(); 2]);
        let cell = self.cells.get_mut(id.raw() as usize)?;
        cell[1] = u64::from(cell[1] as u32) | (u64::from(buffer.raw()) << 32);
        Some(buffer)
    }

    /// Allocates a buffer with `values` for an object whose header is about to be written. The
    /// caller knows that some shape has that many properties.
    pub fn alloc_overflow(&mut self, values: &[Value]) -> OverflowId {
        let size = size_doubling(values.len()).expect("no shape has more properties");
        let buffer = self.take_buffer(size);
        let first = buffer.first();
        let words = &mut self.cells.as_flattened_mut()[first..first + buffer.room()];
        words.fill(Value::UNDEFINED.to_bits());
        for (word, value) in words.iter_mut().zip(values) {
            *word = value.0;
        }
        buffer
    }

    /// Allocates an exact-sized overflow buffer whose first `count` slots are filled immediately.
    /// Initializes only trailing slack words above `count` to `undefined`.
    #[cfg(not(feature = "gc_zeal"))]
    pub(crate) fn alloc_overflow_exact_tail(&mut self, count: usize) -> Option<OverflowId> {
        let size = size_exact(count)?;
        let buffer = self.take_buffer(size);
        let room = buffer.room();
        if count < room {
            let first = buffer.first();
            self.cells.as_flattened_mut()[first + count..first + room]
                .fill(Value::UNDEFINED.to_bits());
        }
        Some(buffer)
    }

    /// Takes back the buffer of an object that is dead or has got another one. The caller makes
    /// sure that no header leads to it any more, because the next object may get it.
    pub(crate) fn free_overflow(&mut self, buffer: OverflowId) {
        let (start, size) = (buffer.granule(), buffer.size());
        if cfg!(feature = "gc_zeal") {
            self.cells[start..start + granules_of(size)].fill([DEAD_POISON_BITS; 2]);
        }
        let bytes = granules_of(size) * GRANULE_BYTES;
        self.buffers.bytes = self.buffers.bytes.saturating_sub(bytes);
        self.keep_buffer(start, size);
    }

    fn keep_buffer(&mut self, granule: usize, size: usize) {
        self.cells[granule][0] = u64::from(self.buffers.free[size]);
        self.buffers.free[size] = granule as u32;
    }
    pub(super) fn has_free_buffer(&self, size: usize) -> bool {
        (size..SIZES).any(|s| self.buffers.free[s] != 0)
    }
    /// Prefers a larger free buffer to a new page. Power-of-two requests halve cleanly, while
    /// non-power-of-two sizes carve a full run of matching blocks so tiny slivers do not pile up.
    fn take_buffer(&mut self, size: usize) -> OverflowId {
        #[cfg(test)]
        crate::counters::count(crate::counters::Event::Buffer);
        let need = granules_of(size);
        let found = (size..SIZES).find(|&s| self.buffers.free[s] != 0);
        let found = found.unwrap_or_else(|| self.open_buffer_page(size));
        let granule = self.buffers.free[found];
        self.buffers.free[found] = self.cells[granule as usize][0] as u32;
        let mut avail = granules_of(found);
        if need.is_power_of_two() {
            while avail.is_power_of_two() && avail > need {
                avail /= 2;
                self.keep_buffer(granule as usize + avail, pow2_size(avail));
            }
            self.keep_remainder(granule as usize + need, avail - need, found);
        } else {
            let count = avail / need;
            for k in (1..count).rev() {
                self.keep_buffer(granule as usize + k * need, size);
            }
            self.keep_remainder(granule as usize + count * need, avail - count * need, found);
        }
        self.buffers.bytes += need * GRANULE_BYTES;
        OverflowId::at(granule, size).expect("page zero has no buffers")
    }

    fn keep_remainder(&mut self, mut tail: usize, mut rem: usize, mut part: usize) {
        while rem > 0 {
            while granules_of(part) > rem {
                part -= 1;
            }
            self.keep_buffer(tail, part);
            tail += granules_of(part);
            rem -= granules_of(part);
        }
    }

    #[cold]
    #[inline(never)]
    fn open_buffer_page(&mut self, size: usize) -> usize {
        // Free buffers are in memory already, so only a new page makes the heap larger.
        self.ask_for_look();
        if self.unswept.is_some() {
            self.sweep_for_buffer(size);
            if let Some(found) = (size..SIZES).find(|&s| self.buffers.free[s] != 0) {
                return found;
            }
        }
        let start = self.cells.len();
        let end = start + PAGE_GRANULES as usize;
        assert!(end <= MAX_GRANULES, "the heap is too large for a buffer");
        self.reserve_granules(PAGE_GRANULES as usize);
        self.cells.resize(end, [0; 2]);
        self.page_class.push(PAGE_OF_BUFFERS);
        for granule in (start..end).step_by(granules_of(LARGEST)).rev() {
            self.keep_buffer(granule, LARGEST);
        }
        LARGEST
    }

    /// Returns the buffer that an object with this header owns. It keeps the buffer when it
    /// loses properties, so the number of those it has now says nothing.
    #[inline]
    pub(crate) fn overflow_of(&self, header: &ObjHeader) -> Option<OverflowId> {
        let buffer = OverflowId::from_raw(header.aux)?;
        if header.shape == ShapeId::DICT {
            return None;
        }
        let page = buffer.granule() >> PAGE_SHIFT;
        (self.page_class.get(page) == Some(&PAGE_OF_BUFFERS)).then_some(buffer)
    }

    #[inline]
    pub(super) fn outside_values(&self, header: &ObjHeader) -> impl Iterator<Item = Value> {
        let buffer = self.overflow_of(header);
        let words = buffer.and_then(|buffer| {
            let first = buffer.first();
            let words = self.cells.as_flattened();
            words.get(first..first + buffer.room())
        });
        words.unwrap_or(&[]).iter().map(|&bits| Value(bits))
    }

    /// The last page that has a buffer in use. Buffers have no marks, but whatever is not free by
    /// the end of a sweep belongs to an object.
    pub(super) fn last_page_with_a_buffer(&self) -> u32 {
        let mut unused = vec![0; self.page_class.len()];
        for (size, &head) in self.buffers.free.iter().enumerate() {
            let mut next = head as usize;
            while next != 0 {
                unused[next >> PAGE_SHIFT] += granules_of(size);
                next = self.cells[next][0] as u32 as usize;
            }
        }
        let pages = self.page_class.iter().zip(unused);
        let mut pages = pages.enumerate().rev();
        let in_use = pages.find(|&(_, (&class, unused))| {
            class == PAGE_OF_BUFFERS && unused < PAGE_GRANULES as usize
        });
        in_use.map_or(0, |(page, _)| page as u32)
    }

    /// Takes the free buffers from granule `end` on out of the lists, because their pages are
    /// about to go away. The others stay in the same order.
    pub(super) fn forget_buffers_from(&mut self, end: usize) {
        for size in 0..SIZES {
            let mut kept = Vec::new();
            let mut next = core::mem::take(&mut self.buffers.free[size]) as usize;
            while next != 0 {
                if next < end {
                    kept.push(next);
                }
                next = self.cells[next][0] as u32 as usize;
            }
            for granule in kept.into_iter().rev() {
                self.keep_buffer(granule, size);
            }
        }
    }

    /// Counts the bytes in use from the pages and the free buffers. A buffer that was lost or
    /// freed twice makes this differ from the running total.
    pub(super) fn recompute_buffer_bytes(&self) -> usize {
        let is_ours = |class: &&u8| **class == PAGE_OF_BUFFERS;
        let pages = self.page_class.iter().filter(is_ours).count();
        let mut granules = pages * PAGE_GRANULES as usize;
        for (size, &head) in self.buffers.free.iter().enumerate() {
            let mut next = head as usize;
            while next != 0 {
                granules -= granules_of(size);
                next = self.cells[next][0] as u32 as usize;
            }
        }
        granules * GRANULE_BYTES
    }
}

#[cfg(test)]
impl Heap {
    /// Fails when two objects have the same buffer, or one has a buffer that is free. Either
    /// happens when an old copy of a header is written back after the object got more room.
    pub(crate) fn check_buffer_owners(&self) {
        let mut buffers = Vec::new();
        for (size, &head) in self.buffers.free.iter().enumerate() {
            let mut next = head as usize;
            while next != 0 {
                buffers.push((next, size, None));
                next = self.cells[next][0] as u32 as usize;
            }
        }
        for (page, &class) in self.page_class.iter().enumerate() {
            let Some(class) = SlabClass::from_u8(class) else {
                continue;
            };
            let stride = class.granules_per_cell();
            let first = (page as u32) << PAGE_SHIFT;
            for at in 0..PAGE_GRANULES / stride {
                let owner = first + at * stride;
                let header = self.read_header_raw(owner);
                let buffer = self.overflow_of(&header);
                if let Some(buffer) = buffer.filter(|_| header.kind != ObjectKind::Free) {
                    buffers.push((buffer.granule(), buffer.size(), ObjectId::from_raw(owner)));
                }
            }
        }
        buffers.sort_unstable_by_key(|&(start, _, _)| start);
        for pair in buffers.windows(2) {
            let ((start, size, owner), (next, _, other)) = (pair[0], pair[1]);
            assert!(
                start + granules_of(size) <= next,
                "{owner:?} and {other:?} have one buffer, where None stands for a free one"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::NoopHostHooks;

    fn object(heap: &mut Heap) -> ObjectId {
        let id = heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
        heap.roots.push(Value::from_object(id));
        id
    }

    fn values(heap: &Heap, id: ObjectId) -> Vec<Value> {
        heap.outside_values(&heap.header(id)).collect()
    }

    #[test]
    fn a_buffer_has_the_smallest_size_that_is_large_enough() {
        for (count, room) in [(0, 4), (1, 4), (4, 4), (5, 8), (8, 8), (9, 16), (512, 512)] {
            let size = size_doubling(count).expect("size");
            assert_eq!(usize::from(ROOMS[size]), room, "{count}");
        }
        assert_eq!(size_doubling(513), None);
        let mut heap = Heap::new();
        let id = object(&mut heap);
        assert_eq!(heap.outside_room(id), 0);
        assert_eq!(heap.outside_value(id, 0), None);
        assert!(!heap.set_outside_value(id, 0, Value::TRUE));
        assert!(heap.reserve_outside(id, 513).is_none());
        for (count, room) in [(1, 4), (4, 4), (5, 8), (3, 8), (100, 128), (512, 512)] {
            let buffer = heap.reserve_outside(id, count).expect("buffer");
            assert_eq!((buffer.room(), heap.outside_room(id)), (room, room));
        }
        assert_eq!(heap.miscounted(), []);
    }

    /// Changes many objects at random and compares each with a plain list. Two buffers that
    /// share a word, or a word that a copy forgot, would show up in one of them.
    #[test]
    fn buffers_keep_their_values_and_stay_apart() {
        let mut heap = Heap::new();
        let mut state = 0x1234_5678_9ABC_DEF1_u64;
        let mut next = |below: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (state >> 33) as usize % below
        };
        let ids: Vec<ObjectId> = (0..24).map(|_| object(&mut heap)).collect();
        let mut expected = vec![Vec::new(); ids.len()];
        for step in 0..4000 {
            let at = next(ids.len());
            let (id, model) = (ids[at], &mut expected[at]);
            let bits = 1 + next(9);
            let count = 1 + next(1 << bits);
            if next(20) == 0 {
                let mut header = heap.header(id);
                if let Some(buffer) = heap.overflow_of(&header) {
                    heap.free_overflow(buffer);
                }
                header.aux = 0;
                heap.set_header(id, &header);
                model.clear();
                continue;
            }
            let room = heap.reserve_outside(id, count).expect("buffer").room();
            model.resize(room, Value::UNDEFINED);
            let value = Value::from_i32(step);
            assert!(heap.set_outside_value(id, count as u32 - 1, value));
            model[count - 1] = value;
        }
        for (&id, model) in ids.iter().zip(&expected) {
            assert_eq!(&values(&heap, id), model);
        }
        assert_eq!(heap.miscounted(), []);
    }

    #[test]
    fn a_collection_reads_buffers_and_frees_them_with_their_object() {
        let mut heap = Heap::new();
        let roots = heap.roots.len();
        let owner = object(&mut heap);
        let child = object(&mut heap);
        heap.reserve_outside(owner, 9);
        heap.set_outside_value(owner, 8, Value::from_object(child));
        let kept = [Value::from_object(owner)];
        heap.roots.truncate(roots);
        crate::gc::collect(&mut heap, &kept, &mut NoopHostHooks);
        assert!(heap.is_live(child));
        assert_eq!(heap.buffers.bytes, 16 * 8);
        crate::gc::collect(&mut heap, &[], &mut NoopHostHooks);
        assert!(!heap.is_live(owner) && !heap.is_live(child));
        assert_eq!((heap.buffers.bytes, heap.live_bytes()), (0, 0));
        assert_eq!(heap.miscounted(), []);
    }

    /// A buffer has no mark of its own. It is as old as its owner, whenever it was allocated, and
    /// only values that were stored in it are news to the collector.
    #[test]
    fn a_young_collection_reads_and_frees_buffers_by_their_owner() {
        let mut heap = Heap::new();
        let hooks = &mut NoopHostHooks;
        let roots = heap.roots.len();
        let owner = object(&mut heap);
        heap.reserve_outside(owner, 4);
        crate::gc::collect(&mut heap, &[], hooks);
        assert!(heap.reserve_outside(owner, 5).is_some());
        assert!(heap.written.is_empty());
        let mut kept = Vec::new();
        for index in [2, 7] {
            let young = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
            for _ in 0..2 {
                assert!(heap.set_outside_value(owner, index, Value::from_object(young)));
                assert_eq!(heap.written, [owner]);
            }
            kept.push(young);
            crate::gc::collect_young(&mut heap, &[], hooks);
            assert!(kept.iter().all(|&id| heap.is_live(id)), "{index}");
        }
        let in_use = heap.buffers.bytes;
        let lost = heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary));
        heap.reserve_outside(lost, 100);
        assert!(heap.buffers.bytes > in_use);
        crate::gc::collect_young(&mut heap, &[], hooks);
        assert!(!heap.is_live(lost));
        assert_eq!(heap.buffers.bytes, in_use);
        heap.roots.truncate(roots);
        crate::gc::collect_young(&mut heap, &[], hooks);
        assert!(heap.is_live(owner) && heap.buffers.bytes == in_use);
        crate::gc::collect(&mut heap, &[], hooks);
        assert_eq!((heap.buffers.bytes, heap.live_bytes()), (0, 0));
        assert_eq!(heap.miscounted(), []);
    }

    /// A buffer can be in use behind the last object that is alive, and free ones can be in pages
    /// that go away. The gc_zeal build would take minutes for so many objects.
    #[cfg(not(feature = "gc_zeal"))]
    #[test]
    fn a_heap_that_gets_smaller_keeps_the_buffers_in_use() {
        let mut heap = Heap::new();
        let first = object(&mut heap);
        (0..400).for_each(|_| _ = object(&mut heap));
        assert!(heap.reserve_outside(first, 100).is_some());
        for index in 0..100 {
            assert!(heap.set_outside_value(first, index, Value::from_i32(index as i32)));
        }
        for _ in 0..8 {
            (0..300).for_each(|_| _ = object(&mut heap));
            let id = object(&mut heap);
            assert!(heap.reserve_outside(id, 512).is_some());
        }
        let pages = heap.page_class.len();
        heap.roots.truncate(1);
        crate::gc::collect(&mut heap, &[], &mut NoopHostHooks);
        let left = heap.page_class.len();
        assert!(left * 2 < pages && heap.last_page_with_a_buffer() as usize == left - 1);
        assert_eq!(heap.cells.len(), left * PAGE_GRANULES as usize);
        for room in [512, 512, 512, 512, 4] {
            let id = object(&mut heap);
            assert!(heap.reserve_outside(id, room).is_some());
            assert!(heap.set_outside_value(id, 0, Value::TRUE));
        }
        let expected = (0..100).map(Value::from_i32);
        assert!(values(&heap, first).into_iter().take(100).eq(expected));
        heap.check_buffer_owners();
        assert_eq!(heap.miscounted(), []);
        heap.roots.truncate(0);
        crate::gc::collect(&mut heap, &[], &mut NoopHostHooks);
        assert_eq!((heap.buffers.bytes, heap.miscounted()), (0, vec![]));
    }

    #[test]
    #[should_panic(expected = "have one buffer")]
    fn a_header_that_brings_back_an_old_buffer_is_noticed() {
        let mut heap = Heap::new();
        let id = object(&mut heap);
        heap.reserve_outside(id, 4);
        let before = heap.header(id);
        heap.reserve_outside(id, 5);
        heap.set_header(id, &before);
        heap.check_buffer_owners();
    }

    #[test]
    fn freed_buffers_serve_later_objects_without_another_page() {
        let mut heap = Heap::new();
        let id = object(&mut heap);
        heap.reserve_outside(id, 512);
        let pages = heap.page_class.len();
        for round in 0..200 {
            let mut header = heap.header(id);
            let buffer = heap.overflow_of(&header).expect("buffer");
            heap.free_overflow(buffer);
            header.aux = 0;
            heap.set_header(id, &header);
            heap.reserve_outside(id, 1 << (round % 10)).expect("buffer");
        }
        assert_eq!(heap.page_class.len(), pages);
        assert_eq!(heap.miscounted(), []);
    }

    /// Exact sizes carve non-power-of-two runs and return small remainders without losing or
    /// overlapping granules, including when a power-of-two request later pops a carved block.
    #[test]
    fn exact_sizes_carve_without_miscounting_or_overlap() {
        for (count, room) in [
            (0, 2),
            (1, 2),
            (2, 2),
            (3, 4),
            (5, 6),
            (6, 6),
            (7, 8),
            (9, 10),
            (11, 12),
            (13, 16),
            (17, 24),
            (25, 28),
            (29, 32),
            (33, 40),
            (41, 50),
            (51, 64),
            (65, 128),
            (129, 256),
            (257, 512),
        ] {
            let size = size_exact(count).expect("size");
            assert_eq!(usize::from(ROOMS[size]), room, "{count}");
        }
        assert_eq!(size_exact(513), None);

        let mut heap = Heap::new();
        let ids: Vec<ObjectId> = (0..120).map(|_| object(&mut heap)).collect();
        for (i, &id) in ids.iter().enumerate() {
            let buf = heap.reserve_outside_exact(id, 5).expect("exact 6-slot");
            assert_eq!((buf.room(), heap.outside_room(id)), (6, 6));
            for slot in 0..5u32 {
                let v = Value::from_i32((i as i32) * 10 + slot as i32);
                assert!(heap.set_outside_value(id, slot, v));
            }
        }
        let buf_pages = heap
            .page_class
            .iter()
            .filter(|&&c| c == PAGE_OF_BUFFERS)
            .count();
        assert_eq!(buf_pages, 1);
        heap.check_buffer_owners();
        assert_eq!(heap.miscounted(), []);

        for &id in ids.iter().step_by(2) {
            let mut header = heap.header(id);
            let buf = heap.overflow_of(&header).expect("buffer");
            heap.free_overflow(buf);
            header.aux = 0;
            heap.set_header(id, &header);
        }
        for _ in 0..30 {
            let id = object(&mut heap);
            assert_eq!(heap.reserve_outside(id, 4).expect("4-slot").room(), 4);
            assert!(heap.set_outside_value(id, 3, Value::TRUE));
        }
        for _ in 0..30 {
            let id = object(&mut heap);
            assert_eq!(
                heap.reserve_outside_exact(id, 9).expect("10-slot").room(),
                10
            );
            assert!(heap.set_outside_value(id, 8, Value::FALSE));
        }
        for (i, &id) in ids.iter().enumerate().skip(1).step_by(2) {
            for slot in 0..5u32 {
                let expected = Value::from_i32((i as i32) * 10 + slot as i32);
                assert_eq!(heap.outside_value(id, slot), Some(expected));
            }
        }
        heap.check_buffer_owners();
        assert_eq!(heap.miscounted(), []);
        heap.roots.truncate(0);
        crate::gc::collect(&mut heap, &[], &mut NoopHostHooks);
        assert_eq!((heap.buffers.bytes, heap.live_bytes()), (0, 0));
        assert_eq!(heap.miscounted(), []);
    }
}
