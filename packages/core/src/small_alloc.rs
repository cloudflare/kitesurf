// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size-class pages for small allocations. dlmalloc gives every chunk a header and rounds it to
//! 8 bytes (a 16-byte request takes 24), and a page holds a million small objects at a time.
//! Here a slot is the class size with no header: `dealloc` gets the `Layout` back, so the class
//! is known, and the page header sits at the page-aligned address below the slot.

use std::alloc::Layout;
#[cfg(test)]
use std::alloc::{GlobalAlloc, System};
use std::ptr::{NonNull, null_mut};

/// Page size and alignment; a page header is found by masking a slot's address.
pub(crate) const PAGE: usize = 4 * 1024;
/// Largest request served from pages; anything larger goes to `System`.
pub(crate) const MAX_SMALL: usize = 256;
/// Largest alignment a slot guarantees: page-aligned pages, an 8-byte header, and the classes
/// used for 8-aligned requests are multiples of 8.
const MAX_ALIGN: usize = 8;

/// Every 4 bytes up to 48, where most live objects are, then every 8: rounding a struct up to
/// the next class wastes at most 7 bytes, and each class strands at most one partial page.
/// Padded to 256 so a class index from the `u8` table needs no bounds check.
const CLASSES: [u16; 256] = classes();

/// The number of real classes in `CLASSES`.
const CLASS_COUNT: usize = 38;
/// The last class before the step doubles to 8.
const ALIGN4_CLASS_MAX: u16 = 48;

const fn classes() -> [u16; 256] {
    let mut classes = [0u16; 256];
    let mut i = 0;
    let mut size = 4;
    while size <= ALIGN4_CLASS_MAX {
        classes[i] = size;
        size += 4;
        i += 1;
    }
    while i < CLASS_COUNT {
        classes[i] = classes[i - 1] + 8;
        i += 1;
    }
    classes
}

const _: () = assert!(CLASSES[CLASS_COUNT - 1] as usize == MAX_SMALL);

/// Class index for a size, by `size.div_ceil(4)`: the smallest class that fits.
const CLASS_BY_SIZE4: [u8; MAX_SMALL / 4 + 1] = class_table(4);
/// The same for 8-aligned requests: the smallest class that fits and is a multiple of 8.
const CLASS_BY_SIZE4_ALIGN8: [u8; MAX_SMALL / 4 + 1] = class_table(8);

const fn class_table(align: u16) -> [u8; MAX_SMALL / 4 + 1] {
    let mut table = [0u8; MAX_SMALL / 4 + 1];
    let mut size4 = 0;
    while size4 <= MAX_SMALL / 4 {
        // A free slot holds a link, which is wider on native test hosts than on wasm32.
        // Account for it in the tables so allocation and deallocation stay branch-free.
        let size = (size4 * 4) as u16;
        let mut class = 0;
        while CLASSES[class] < size
            || CLASSES[class] < size_of::<FreeSlot>() as u16
            || !CLASSES[class].is_multiple_of(align)
        {
            class += 1;
        }
        table[size4] = class as u8;
        size4 += 1;
    }
    table
}

/// Whether `layout` is served from size-class pages.
#[inline]
pub(crate) fn is_small(layout: Layout) -> bool {
    let requested = layout.size();
    requested != 0 && requested <= MAX_SMALL && layout.align() <= MAX_ALIGN
}

/// The class serving `layout`, or `None` when it goes to `System`.
#[inline]
pub(crate) fn class_of(layout: Layout) -> Option<usize> {
    if !is_small(layout) {
        return None;
    }
    let size4 = layout.size().div_ceil(4);
    let table = if layout.align() > 4 {
        &CLASS_BY_SIZE4_ALIGN8
    } else {
        &CLASS_BY_SIZE4
    };
    Some(table[size4] as usize)
}

/// A free slot, linked through its first word.
struct FreeSlot {
    next: Option<NonNull<FreeSlot>>,
}

/// The start of every page. Pages with a free slot are on their class's list.
#[repr(C, align(8))]
struct Page {
    prev: Option<NonNull<Page>>,
    next: Option<NonNull<Page>>,
    free: Option<NonNull<FreeSlot>>,
    /// Offset of the first slot never handed out; slots past it need no free-list entry.
    bump: u32,
    used: u32,
    listed: bool,
}

const HEADER: usize = size_of::<Page>().next_multiple_of(MAX_ALIGN);

/// Per-class lists of pages with free slots. Not thread-safe: the global instance is only
/// used on single-threaded wasm32.
pub(crate) struct Slabs {
    partial: [Option<NonNull<Page>>; CLASSES.len()],
    /// Pages in use by some class.
    pages: usize,
    /// Empty pages any class may take, linked through `Page::next`.
    free_pages: Option<NonNull<Page>>,
    /// The unused tail of the newest chunk.
    chunk_next: *mut u8,
    chunk_end: *mut u8,
    chunk_bytes: usize,
    next_chunk: usize,
}

/// Pages come from the heap in geometrically growing chunks: a page-aligned request costs the heap
/// up to a page of alignment slack, which a lone page would pay every time.
pub(crate) const CHUNK_MIN: usize = 32 * PAGE;
pub(crate) const CHUNK_MAX: usize = 128 * PAGE;

impl Slabs {
    pub(crate) const fn new() -> Self {
        Slabs {
            partial: [None; CLASSES.len()],
            pages: 0,
            free_pages: None,
            chunk_next: null_mut(),
            chunk_end: null_mut(),
            chunk_bytes: 0,
            next_chunk: CHUNK_MIN,
        }
    }

    /// Bytes taken from `System` for pages, used or not.
    pub(crate) fn page_bytes(&self) -> usize {
        self.chunk_bytes
    }

    /// Reports an upcoming permanent slab chunk when free pages are empty and at most two pages
    /// remain in the current chunk, so `Heap::ensure_arena_room` reserves room below `Heap::cells`.
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn imminent_chunk_room(&self) -> Option<(usize, usize)> {
        if self.free_pages.is_some() {
            return None;
        }
        let remaining = (self.chunk_end as usize).saturating_sub(self.chunk_next as usize);
        if remaining > 2 * PAGE {
            return None;
        }
        Some((self.chunk_bytes | 2, self.next_chunk + PAGE))
    }

    #[cfg(test)]
    // SAFETY: `self` must not be used concurrently.
    // Returns a slot of `class`, or null when no page can be had.
    pub(crate) unsafe fn alloc(&mut self, class: usize) -> *mut u8 {
        // SAFETY: `self` is exclusively borrowed and the system chunk function is valid.
        // The returned slot belongs to these slabs and is freed with the same layout.
        unsafe { self.alloc_with(class, alloc_system_chunk) }
    }

    // SAFETY: `self` must not be used concurrently and `get_chunk` returns a live chunk of its size.
    // Returns a slot of `class`, or null when no page can be had.
    #[inline]
    pub(crate) unsafe fn alloc_with(
        &mut self,
        class: usize,
        get_chunk: unsafe fn(usize) -> *mut u8,
    ) -> *mut u8 {
        let Some(mut page_ptr) =
            self.partial[class].or_else(|| unsafe { self.alloc_new_page(class, get_chunk) })
        else {
            return null_mut();
        };
        // SAFETY: both sources yield a listed page with space for at least one slot.
        // Exclusive access to the slabs keeps the header unique while we take it.
        let page = unsafe { page_ptr.as_mut() };
        if let Some(entry) = page.free {
            // SAFETY: free-list entries are slots of this page holding a `FreeSlot`, 4-aligned
            // only, which is a pointer's alignment on wasm32 but not on native test hosts.
            page.free = unsafe { entry.read_unaligned().next };
            page.used += 1;
            if page.free.is_none() {
                let size = CLASSES[class] as usize;
                if page.bump as usize + size > PAGE {
                    unsafe { self.unlink_full_page(class, page_ptr) };
                }
            }
            return entry.cast::<u8>().as_ptr();
        }
        let size = CLASSES[class] as usize;
        let slot = unsafe { page_ptr.cast::<u8>().add(page.bump as usize).as_ptr() };
        page.bump += size as u32;
        page.used += 1;
        if page.bump as usize + size > PAGE {
            unsafe { self.unlink_full_page(class, page_ptr) };
        }
        slot
    }

    #[cold]
    #[inline(never)]
    unsafe fn alloc_new_page(
        &mut self,
        class: usize,
        get_chunk: unsafe fn(usize) -> *mut u8,
    ) -> Option<NonNull<Page>> {
        let page_ptr = unsafe { self.new_page(get_chunk)? };
        unsafe { self.push(class, page_ptr) };
        Some(page_ptr)
    }

    #[cold]
    #[inline(never)]
    unsafe fn unlink_full_page(&mut self, class: usize, page_ptr: NonNull<Page>) {
        unsafe { self.unlink(class, page_ptr) };
    }

    /// # Safety
    /// Non-null slots must be live allocations of `class_of(layout)` from these slabs.
    #[inline]
    pub(crate) unsafe fn dealloc(&mut self, slot: *mut u8, layout: Layout) {
        let Some(entry) = NonNull::new(slot.cast::<FreeSlot>()) else {
            return;
        };
        // SAFETY: a live slot and its page header share the same non-null chunk.
        // Mask only the address so the header retains the chunk's provenance.
        let base = slot.map_addr(|addr| addr & !(PAGE - 1));
        let mut page_ptr = unsafe { NonNull::new_unchecked(base.cast::<Page>()) };
        let page = unsafe { page_ptr.as_mut() };
        // SAFETY: class selection reserves a link even for the smallest request.
        // Native hosts can require more than the four-byte slot alignment.
        unsafe { entry.write_unaligned(FreeSlot { next: page.free }) };
        page.free = Some(entry);
        page.used -= 1;
        if !page.listed || page.used == 0 {
            unsafe { self.dealloc_cold(layout, page_ptr) };
        }
    }

    #[cold]
    #[inline(never)]
    unsafe fn dealloc_cold(&mut self, layout: Layout, mut page_ptr: NonNull<Page>) {
        let Some(class) = class_of(layout) else {
            return;
        };
        if !unsafe { page_ptr.as_ref().listed } {
            unsafe { self.push(class, page_ptr) };
        }
        let page = unsafe { page_ptr.as_ref() };
        // Keep a class's last page even when empty, so a class hovering at a page boundary
        // does not take and give back a page on every allocation.
        if page.used == 0 && (page.prev.is_some() || page.next.is_some()) {
            unsafe {
                self.unlink(class, page_ptr);
                page_ptr.as_mut().next = self.free_pages;
            }
            self.free_pages = Some(page_ptr);
            self.pages -= 1;
        }
    }

    // Cold and out of line so the slab fast path is a bump or a freelist pop, with no page
    // setup or chunk arithmetic in its frame.
    #[cold]
    #[inline(never)]
    unsafe fn new_page(&mut self, get_chunk: unsafe fn(usize) -> *mut u8) -> Option<NonNull<Page>> {
        let page = if let Some(page) = self.free_pages {
            self.free_pages = unsafe { page.as_ref().next };
            page
        } else {
            if self.chunk_next == self.chunk_end {
                let size = self.next_chunk;
                // SAFETY: `get_chunk` returns a live, page-aligned chunk of `size` bytes.
                // The chunk is owned by these slabs until the allocator is torn down.
                let chunk = NonNull::new(unsafe { get_chunk(size) })?;
                self.chunk_next = chunk.as_ptr();
                self.chunk_end = unsafe { chunk.as_ptr().add(size) };
                self.chunk_bytes += size;
                self.next_chunk = (size * 2).min(CHUNK_MAX);
            }
            // SAFETY: the chunk contains a whole number of pages. Only the last
            // increment reaches the one-past pointer, which is never dereferenced.
            let page = NonNull::new(self.chunk_next.cast::<Page>())?;
            self.chunk_next = unsafe { self.chunk_next.add(PAGE) };
            page
        };
        self.pages += 1;
        unsafe {
            page.write(Page {
                prev: None,
                next: None,
                free: None,
                bump: HEADER as u32,
                used: 0,
                listed: false,
            })
        };
        Some(page)
    }

    unsafe fn push(&mut self, class: usize, mut page: NonNull<Page>) {
        let head = self.partial[class].replace(page);
        // SAFETY: the newly listed page is distinct from the previous head.
        // Both headers remain live in chunks owned by this slab allocator.
        unsafe {
            let header = page.as_mut();
            header.prev = None;
            header.next = head;
            header.listed = true;
            if let Some(mut head) = head {
                head.as_mut().prev = Some(page);
            }
        }
    }

    unsafe fn unlink(&mut self, class: usize, mut page: NonNull<Page>) {
        // SAFETY: a listed page's neighbours are distinct live pages of its class.
        // Removing a page never releases the backing chunk.
        unsafe {
            let header = page.as_mut();
            let prev = header.prev.take();
            let next = header.next.take();
            header.listed = false;
            if let Some(mut prev) = prev {
                prev.as_mut().next = next;
            } else {
                self.partial[class] = next;
            }
            if let Some(mut next) = next {
                next.as_mut().prev = prev;
            }
        }
    }
}

pub(crate) fn chunk_layout(bytes: usize) -> Layout {
    Layout::from_size_align(bytes, PAGE).expect("PAGE is a power of two")
}

#[cfg(test)]
// SAFETY: tests call this on one thread with a valid chunk layout.
// The system allocator returns a live chunk of that size or null.
unsafe fn alloc_system_chunk(bytes: usize) -> *mut u8 {
    // SAFETY: `chunk_layout` is a valid nonzero layout and System is the host allocator.
    // The returned chunk stays live until the test process ends.
    unsafe { System.alloc(chunk_layout(bytes)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    fn slots_per_page(class: usize) -> usize {
        (PAGE - HEADER) / CLASSES[class] as usize
    }

    /// Three full pages plus part of a fourth, so page reuse has pages to reuse.
    fn slots_spanning_four_pages(class: usize) -> usize {
        slots_per_page(class) * 3 + 5
    }

    fn alloc_slots(slabs: &mut Slabs, class: usize, count: usize) -> Vec<*mut u8> {
        (0..count)
            .map(|_| {
                let slot = unsafe { slabs.alloc(class) };
                assert!(!slot.is_null());
                slot
            })
            .collect()
    }

    #[test]
    fn classes_fit_and_keep_alignment() {
        for size in 1..=MAX_SMALL {
            for align in [1, 2, 4, 8] {
                let class = class_of(layout(size, align)).unwrap();
                let slot = CLASSES[class] as usize;
                assert!(
                    slot >= size.max(size_of::<FreeSlot>()),
                    "{size}/{align} -> {slot}"
                );
                assert!(
                    slot.is_multiple_of(align.clamp(4, 8)),
                    "{size}/{align} -> {slot}"
                );
                if class > 0 {
                    let smaller = CLASSES[class - 1] as usize;
                    let need = size.max(size_of::<FreeSlot>());
                    assert!(
                        smaller < need || !smaller.is_multiple_of(align),
                        "{size}/{align}"
                    );
                }
            }
        }
        assert_eq!(class_of(layout(MAX_SMALL + 1, 8)), None);
        assert_eq!(class_of(layout(16, 16)), None);
        assert_eq!(HEADER % MAX_ALIGN, 0);
    }

    #[test]
    fn slots_are_distinct_and_aligned() {
        let mut slabs = Slabs::new();
        let class = class_of(layout(24, 8)).unwrap();
        let slots = alloc_slots(&mut slabs, class, slots_spanning_four_pages(class));

        let mut distinct = slots.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(distinct.len(), slots.len());
        assert!(slots.iter().all(|&s| (s as usize).is_multiple_of(8)));
        assert_eq!(slabs.pages, 4);
    }

    #[test]
    fn every_slot_holds_its_own_value() {
        // A slot overlapping a page header or a neighbour would lose this write.
        let mut slabs = Slabs::new();
        let class = class_of(layout(24, 8)).unwrap();
        let slots = alloc_slots(&mut slabs, class, slots_spanning_four_pages(class));

        for (i, &s) in slots.iter().enumerate() {
            unsafe { s.cast::<u64>().write(i as u64) };
        }
        for (i, &s) in slots.iter().enumerate() {
            assert_eq!(unsafe { s.cast::<u64>().read() }, i as u64);
        }
    }

    #[test]
    fn four_byte_aligned_links_survive_chunk_rollover() {
        let mut slabs = Slabs::new();
        let layout = layout(44, 4);
        let class = class_of(layout).unwrap();
        let slots = alloc_slots(
            &mut slabs,
            class,
            slots_per_page(class) * (CHUNK_MIN / PAGE + 1),
        );
        assert_eq!(slabs.page_bytes(), CHUNK_MIN + CHUNK_MIN * 2);

        for page in slots.chunks_exact(slots_per_page(class)) {
            unsafe {
                slabs.dealloc(page[1], layout);
                slabs.dealloc(page[2], layout);
                assert_eq!(slabs.alloc(class), page[2]);
                assert_eq!(slabs.alloc(class), page[1]);
            }
        }
        for slot in slots {
            unsafe { slabs.dealloc(slot, layout) };
        }
        assert_eq!(slabs.pages, 1);
    }

    #[test]
    fn a_freed_slot_is_reused_first() {
        let mut slabs = Slabs::new();
        let class = class_of(layout(24, 8)).unwrap();
        let slots = alloc_slots(&mut slabs, class, slots_spanning_four_pages(class));

        let freed = slots[7];
        unsafe { slabs.dealloc(freed, layout(24, 8)) };
        assert_eq!(unsafe { slabs.alloc(class) }, freed);
    }

    #[test]
    fn empty_pages_return_to_the_chunk_and_another_class_reuses_them() {
        let mut slabs = Slabs::new();
        let class = class_of(layout(24, 8)).unwrap();
        let slots = alloc_slots(&mut slabs, class, slots_spanning_four_pages(class));
        for &s in &slots {
            unsafe { slabs.dealloc(s, layout(24, 8)) };
        }

        // Empty pages go back, except the class's last one.
        assert_eq!(slabs.pages, 1);
        let again = unsafe { slabs.alloc(class) };
        assert!(!again.is_null());
        unsafe { slabs.dealloc(again, layout(24, 8)) };
        assert_eq!(slabs.pages, 1);

        // Another class takes the pages given back instead of a new chunk.
        let other = class_of(layout(100, 4)).unwrap();
        let bump = slabs.chunk_next;
        let more = alloc_slots(&mut slabs, other, slots_per_page(other) * 3);
        assert_eq!(slabs.pages, 4);
        assert_eq!(slabs.chunk_next, bump, "the three freed pages are reused");
        assert_eq!(slabs.page_bytes(), CHUNK_MIN);
        for &s in &more {
            unsafe { slabs.dealloc(s, layout(100, 4)) };
        }
    }

    #[test]
    fn a_full_page_rejoins_its_list_when_a_slot_frees() {
        let mut slabs = Slabs::new();
        let class = class_of(layout(256, 8)).unwrap();
        let first = alloc_slots(&mut slabs, class, slots_per_page(class));
        assert!(
            slabs.partial[class].is_none(),
            "a full page leaves the list"
        );
        unsafe { slabs.dealloc(first[3], layout(256, 8)) };
        assert_eq!(unsafe { slabs.alloc(class) }, first[3]);
        assert_eq!(slabs.pages, 1);
        for &s in &first {
            unsafe { slabs.dealloc(s, layout(256, 8)) };
        }
    }

    #[test]
    fn chunks_grow_from_128k_to_512k_and_keep_size_on_null() {
        unsafe fn null_chunk(_bytes: usize) -> *mut u8 {
            null_mut()
        }
        let mut slabs = Slabs::new();
        let class = class_of(layout(256, 8)).unwrap();
        let null_slot = unsafe { slabs.alloc_with(class, null_chunk) };
        assert!(null_slot.is_null());
        assert_eq!(slabs.page_bytes(), 0);
        assert_eq!(slabs.next_chunk, CHUNK_MIN);

        let per_page = slots_per_page(class);
        let mut slots = alloc_slots(&mut slabs, class, per_page * 32);
        assert_eq!(slabs.page_bytes(), 128 * 1024);
        slots.extend(alloc_slots(&mut slabs, class, 1));
        assert_eq!(slabs.page_bytes(), 384 * 1024);
        slots.extend(alloc_slots(&mut slabs, class, per_page * 64));
        assert_eq!(slabs.page_bytes(), 896 * 1024);
        slots.extend(alloc_slots(&mut slabs, class, per_page * 128));
        assert_eq!(slabs.page_bytes(), 1408 * 1024);
        for slot in slots {
            unsafe { slabs.dealloc(slot, layout(256, 8)) };
        }
    }
}
