// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object cells are handed out page by page. A young collection then only has to sweep the
//! pages that were in use since the last one, and new objects lie close together.

use super::bits::take_highest;
use super::trim::MIN_TRIM_BYTES;
use super::{
    FLAG_EXOTIC, FLAG_TRACE, GRANULE_BYTES, Heap, ObjHeader, ObjectKind, PAGE_GRANULES, PAGE_SHIFT,
    SlabClass,
};
use crate::value::{DEAD_POISON_BITS, ElementsId, ObjectId};

const PAGE_WORDS: usize = PAGE_GRANULES as usize / 64;
const PLAIN_MASK: u64 = (0xFF << 16) | (FLAG_EXOTIC as u64) | (FLAG_TRACE as u64);
const PLAIN_ORDINARY: u64 = (ObjectKind::Ordinary as u64) << 16;
const PLAIN_ARRAY: u64 = (ObjectKind::Array as u64) << 16;
const PLAIN_CLOSURE: u64 = (ObjectKind::Closure as u64) << 16;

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

impl Swept {
    pub(super) fn cost(self) -> usize {
        1 + self.cells + self.freed
    }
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

    #[cold]
    #[inline(never)]
    fn take_from_next_page(&mut self, class: SlabClass) -> u32 {
        self.ask_for_look();
        let index = class.index();
        if self.unswept.is_some() {
            self.sweep_for_page(class);
        }
        if let Some(head) = self.pages.free[index].pop() {
            self.pages.used.push(head >> PAGE_SHIFT);
            self.free_heads[index] = self.cells[head as usize][0] as u32;
            return head;
        }
        if self.unswept.is_some()
            && self.cells.len() + PAGE_GRANULES as usize > self.cells.capacity()
        {
            self.complete_sweep();
            if let Some(head) = self.pages.free[index].pop() {
                self.pages.used.push(head >> PAGE_SHIFT);
                self.free_heads[index] = self.cells[head as usize][0] as u32;
                return head;
            }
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

    pub(crate) fn reset_active_pages_for_full_sweep(&mut self) {
        self.free_heads = [0; 4];
        self.bump_next = [0; 4];
        self.bump_end = [0; 4];
        self.pages.used.clear();
        self.pages.free = Default::default();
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

    // Frees one dead object before its page is swept; its cell stays unlinked until `sweep_page`.
    // When `sweep_page` later visits it, `ObjectKind::Free` prevents double-disposal.
    pub(super) fn free_early(
        &mut self,
        id: ObjectId,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) {
        if let Some(class) = self.class_of_granule(id.raw()) {
            let header = self.read_header_raw(id.raw());
            if header.kind == ObjectKind::Free {
                return;
            }
            dispose(self, id, &header);
            self.clear_cell(id.raw(), class);
            let bytes = class.cell_bytes() as usize;
            self.live_bytes = self.live_bytes.saturating_sub(bytes);
            self.freed_count += 1;
        }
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
        let mut head = 0;
        for at in (0..PAGE_WORDS).rev() {
            let marks = self.marks.word(page as usize * PAGE_WORDS + at);
            let mut absent = CELL_STARTS[class.index()][at] & !marks;
            while let Some(bit) = take_highest(&mut absent) {
                let granule = (page << PAGE_SHIFT) + at as u32 * 64 + bit;
                swept.cells += 1;
                swept.freed += usize::from(self.free_cell(granule, class, dispose));
                self.cells[granule as usize][0] = u64::from(head);
                head = granule;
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
    pub(super) fn sweep_page_eager(
        &mut self,
        page: u32,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> Swept {
        let mut swept = Swept::default();
        let class = self.page_class.get(page as usize).copied();
        let Some(class) = class.and_then(SlabClass::from_u8) else {
            return swept;
        };
        let mut head = 0;
        for at in (0..PAGE_WORDS).rev() {
            let marks = self.marks.word(page as usize * PAGE_WORDS + at);
            let mut absent = CELL_STARTS[class.index()][at] & !marks;
            while let Some(bit) = take_highest(&mut absent) {
                let granule = (page << PAGE_SHIFT) + at as u32 * 64 + bit;
                swept.cells += 1;
                let header = self.read_header_raw(granule);
                if header.kind != ObjectKind::Free
                    && let Some(id) = ObjectId::from_raw(granule)
                {
                    dispose(self, id, &header);
                    self.clear_cell(granule, class);
                    swept.freed += 1;
                }
                self.cells[granule as usize][0] = u64::from(head);
                head = granule;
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
    pub(super) fn sweep_lazy_page(&mut self, page: u32) -> Swept {
        let mut swept = Swept::default();
        let class = self.page_class.get(page as usize).copied();
        let Some(class) = class.and_then(SlabClass::from_u8) else {
            return swept;
        };
        let mut head = 0;
        for at in (0..PAGE_WORDS).rev() {
            let marks = self.marks.word(page as usize * PAGE_WORDS + at);
            let mut absent = CELL_STARTS[class.index()][at] & !marks;
            while let Some(bit) = take_highest(&mut absent) {
                let granule = (page << PAGE_SHIFT) + at as u32 * 64 + bit;
                swept.cells += 1;
                swept.freed += usize::from(self.free_cell_lazy(granule, class));
                self.cells[granule as usize][0] = u64::from(head);
                head = granule;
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

    fn free_cell_lazy(&mut self, granule: u32, class: SlabClass) -> bool {
        let index = granule as usize;
        let Some([first, second]) = self.cells.get(index..index + 2) else {
            return false;
        };
        let (word1, word3) = (first[1], second[1]);
        let kind_byte = ((word3 >> 16) & 0xFF) as u8;
        if kind_byte == ObjectKind::Free.as_u8() {
            return false;
        }
        if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_ORDINARY {
            self.clear_cell(granule, class);
            return true;
        }
        if word1 == 0 && (word3 & PLAIN_MASK) == PLAIN_CLOSURE {
            self.clear_cell(granule, class);
            return true;
        }
        if (word1 >> 32) == 0 && (word3 & PLAIN_MASK) == PLAIN_ARRAY {
            if let Some(elements) = ElementsId::from_raw(word1 as u32) {
                self.elements.free(elements);
            }
            self.clear_cell(granule, class);
            return true;
        }
        let Some(id) = ObjectId::from_raw(granule) else {
            return false;
        };
        let header = self.read_header_raw(granule);
        self.free_slots_lazy(id, &header);
        self.clear_cell(granule, class);
        true
    }

    /// Drops the pages behind the last live object, which only the marks of a full collection can
    /// tell. The lowest pages are filled first, so a burst of garbage is mostly behind it.
    pub(super) fn trim_pages(&mut self, at_once: bool) {
        let needed = core::mem::take(&mut self.pages.needed);
        let bytes = self.cells.capacity() * GRANULE_BYTES;
        if bytes < MIN_TRIM_BYTES || (!at_once && needed * 2 > bytes) {
            return;
        }
        let last = self.marks.last().unwrap_or(0) >> PAGE_SHIFT;
        let used = self.pages.used.iter().copied().max().unwrap_or(0);
        let last = last.max(used);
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
    fn clear_cell(&mut self, granule: u32, class: SlabClass) {
        let start = granule as usize;
        let end = start + class.granules_per_cell() as usize;
        if cfg!(feature = "gc_zeal") {
            self.cells[start..end].fill([DEAD_POISON_BITS; 2]);
        } else {
            self.cells[start..start + 2].fill([0; 2]);
        }
        let kind = u64::from(ObjectKind::Free.as_u8()) << 16;
        self.cells[start + 1][1] = kind | (u64::from(class.inline_slots()) << 24);
    }

    fn free_cell(
        &mut self,
        granule: u32,
        class: SlabClass,
        dispose: &mut impl FnMut(&mut Self, ObjectId, &ObjHeader),
    ) -> bool {
        let header = self.read_header_raw(granule);
        let Some(id) = ObjectId::from_raw(granule) else {
            return false;
        };
        if header.kind == ObjectKind::Free {
            return false;
        }
        dispose(self, id, &header);
        let start = granule as usize;
        let end = start + class.granules_per_cell() as usize;
        if cfg!(feature = "gc_zeal") {
            self.cells[start..end].fill([DEAD_POISON_BITS; 2]);
        } else {
            self.cells[start..start + 2].fill([0; 2]);
        }
        let kind = u64::from(ObjectKind::Free.as_u8()) << 16;
        self.cells[start + 1][1] = kind | (u64::from(class.inline_slots()) << 24);
        true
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
}
