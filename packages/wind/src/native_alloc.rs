// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native small-block chunk slab allocator for Wind outside WebAssembly.
//! Thread-local 512-byte pages pack into plain 16-aligned 4 KiB System chunks.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::{Cell, UnsafeCell};
use core::ptr::{NonNull, copy_nonoverlapping, null_mut, without_provenance_mut};
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::alloc::System;

pub(crate) const PAGE: usize = 512;
pub(crate) const CHUNK_PAGES: usize = 7;
pub(crate) const MAX_SMALL: usize = 96;
pub(crate) const MAX_ALIGN: usize = 8;
pub(crate) const CHUNK_RAW_ALIGN: usize = 16;
pub(crate) const CLASS_COUNT: usize = 12;

pub(crate) const CLASSES: [u16; CLASS_COUNT] = [8, 16, 24, 32, 40, 48, 56, 64, 72, 80, 88, 96];

#[inline(always)]
pub(crate) fn is_small(layout: Layout) -> bool {
    let size = layout.size();
    size != 0 && size <= MAX_SMALL && layout.align() <= MAX_ALIGN
}

#[inline(always)]
pub(crate) fn class_of(layout: Layout) -> Option<usize> {
    if !is_small(layout) {
        return None;
    }
    Some((layout.size() - 1) >> 3)
}

pub(crate) const fn page_header<const P: usize, const N: usize>() -> usize {
    size_of::<Page<P, N>>().next_multiple_of(MAX_ALIGN)
}

pub(crate) const fn page0_header<const P: usize, const N: usize>() -> usize {
    (page_header::<P, N>() + size_of::<Chunk>()).next_multiple_of(MAX_ALIGN)
}

pub(crate) const fn chunk_raw_bytes<const P: usize, const N: usize>() -> usize {
    (N + 1) * P - 16
}

pub(crate) const fn all_free_mask<const N: usize>() -> u8 {
    (1u8 << N) - 1
}

pub(crate) const ABANDONED_ADDR: usize = 1;
pub(crate) const GLOBAL_OWNER_ADDR: usize = 2;
pub(crate) const INITING_ADDR: usize = 3;
pub(crate) const DESTROYED_ADDR: usize = 4;

pub(crate) const ABANDONED: *mut ProdHeap = without_provenance_mut(ABANDONED_ADDR);
pub(crate) const GLOBAL_OWNER: *mut ProdHeap = without_provenance_mut(GLOBAL_OWNER_ADDR);
pub(crate) const INITING: *mut ProdHeap = without_provenance_mut(INITING_ADDR);
pub(crate) const DESTROYED: *mut ProdHeap = without_provenance_mut(DESTROYED_ADDR);

#[repr(C, align(8))]
pub(crate) struct FreeSlot {
    pub(crate) next: Option<NonNull<FreeSlot>>,
}

#[repr(C, align(8))]
pub(crate) struct Page<const P: usize, const N: usize> {
    pub(crate) owner: AtomicPtr<LocalHeap<P, N>>,
    pub(crate) local_free: Option<NonNull<FreeSlot>>,
    pub(crate) prev: Option<NonNull<Page<P, N>>>,
    pub(crate) next: Option<NonNull<Page<P, N>>>,
    pub(crate) chunk: NonNull<Chunk>,
    pub(crate) bump: u16,
    pub(crate) used: u16,
    pub(crate) class: u8,
    pub(crate) page_idx: u8,
    pub(crate) listed: bool,
    pub(crate) in_remote_list: bool,
    pub(crate) remote_free: Option<NonNull<FreeSlot>>,
    pub(crate) remote_next: Option<NonNull<Page<P, N>>>,
}

#[repr(C, align(8))]
pub(crate) struct Chunk {
    pub(crate) raw: NonNull<u8>,
    pub(crate) aligned: NonNull<u8>,
    pub(crate) prev: Option<NonNull<Chunk>>,
    pub(crate) next: Option<NonNull<Chunk>>,
    pub(crate) free_mask: u8,
    pub(crate) free_count: u8,
}

pub(crate) type ProdPage = Page<PAGE, CHUNK_PAGES>;
pub(crate) type ProdHeap = LocalHeap<PAGE, CHUNK_PAGES>;

const _: () = assert!(size_of::<FreeSlot>() <= CLASSES[0] as usize);
const _: () = assert!(CHUNK_PAGES == 7);
const _: () = assert!(CLASS_COUNT == MAX_SMALL / 8);
const _: () = assert!(CLASSES[CLASS_COUNT - 1] as usize == MAX_SMALL);
const _: () = assert!(size_of::<ProdPage>() <= 64);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ProdPage>() == 64);
const _: () = assert!(page_header::<PAGE, CHUNK_PAGES>().is_multiple_of(MAX_ALIGN));
const _: () = assert!(page0_header::<PAGE, CHUNK_PAGES>().is_multiple_of(MAX_ALIGN));
const _: () = assert!(page0_header::<PAGE, CHUNK_PAGES>() + 2 * MAX_SMALL <= PAGE);
const _: () = assert!(
    (PAGE - CHUNK_RAW_ALIGN) + CHUNK_PAGES * PAGE <= chunk_raw_bytes::<PAGE, CHUNK_PAGES>()
);
const _: () = assert!(align_of::<ProdHeap>() >= 8);

#[repr(align(8))]
pub(crate) struct LocalHeap<const P: usize, const N: usize> {
    pub(crate) partial: [Option<NonNull<Page<P, N>>>; CLASS_COUNT],
    pub(crate) avail_chunks: [Option<NonNull<Chunk>>; N],
    pub(crate) full_chunks: Option<NonNull<Chunk>>,
    pub(crate) chunk_count: usize,
    pub(crate) avail_mask: u8,
    pub(crate) has_remote: AtomicBool,
    pub(crate) remote_pages: Option<NonNull<Page<P, N>>>,
    pub(crate) is_global: bool,
}

pub(crate) struct SpinLock(AtomicBool);

pub(crate) struct SpinGuard<'a>(pub(crate) &'a SpinLock);

impl SpinLock {
    const fn new() -> Self {
        Self(AtomicBool::new(false))
    }

    fn lock(&self) -> SpinGuard<'_> {
        while self.0.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        SpinGuard(self)
    }
}

impl Drop for SpinGuard<'_> {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

static REMOTE_LOCK: SpinLock = SpinLock::new();

pub(crate) struct GlobalHeapCell(pub(crate) UnsafeCell<ProdHeap>);

// SAFETY: all access to the global heap goes through `REMOTE_LOCK`, which
// serializes allocation, remote frees, and teardown of its pages.
unsafe impl Sync for GlobalHeapCell {}

pub(crate) static GLOBAL_HEAP: GlobalHeapCell =
    GlobalHeapCell(UnsafeCell::new(LocalHeap::new(true)));

pub(crate) struct HeapDtor(pub(crate) Cell<*mut ProdHeap>);

impl Drop for HeapDtor {
    fn drop(&mut self) {
        let heap = self.0.replace(null_mut());
        if !heap.is_null() {
            FAST_HEAP.set(DESTROYED);
            // SAFETY: `heap` was created for this thread and `FAST_HEAP` no longer
            // points to it, so this teardown has exclusive local ownership.
            unsafe { abandon_heap(heap) };
        }
    }
}

std::thread_local! {
    pub(crate) static FAST_HEAP: Cell<*mut ProdHeap> = const { Cell::new(null_mut()) };
    static HEAP_DTOR: HeapDtor = const { HeapDtor(Cell::new(null_mut())) };
}

fn register_heap_dtor(heap_ptr: *mut ProdHeap) -> bool {
    HEAP_DTOR.try_with(|dtor| dtor.0.set(heap_ptr)).is_ok()
}

impl<const P: usize, const N: usize> LocalHeap<P, N> {
    pub(crate) const PAGE_MASK: usize = P - 1;
    pub(crate) const PAGE_LIMIT: u16 = P as u16;
    pub(crate) const ALL_FREE: u8 = all_free_mask::<N>();
    pub(crate) const CHUNK_RAW_BYTES: usize = chunk_raw_bytes::<P, N>();
    pub(crate) const CHUNK_LAYOUT: Layout =
        match Layout::from_size_align(Self::CHUNK_RAW_BYTES, CHUNK_RAW_ALIGN) {
            Ok(layout) => layout,
            Err(_) => panic!("valid chunk layout"),
        };
    pub(crate) const PAGE_HEADER: usize = page_header::<P, N>();
    pub(crate) const PAGE0_HEADER: usize = page0_header::<P, N>();

    pub(crate) const fn new(is_global: bool) -> Self {
        Self {
            partial: [None; CLASS_COUNT],
            avail_chunks: [None; N],
            full_chunks: None,
            chunk_count: 0,
            avail_mask: 0,
            has_remote: AtomicBool::new(false),
            remote_pages: None,
            is_global,
        }
    }

    // SAFETY: `self` is a live heap, `class` is masked below `CLASS_COUNT`, and
    // `owner` is this heap or a valid owner sentinel; allocation returns a live slot.
    #[inline(always)]
    pub(crate) unsafe fn alloc_class(
        this: *mut Self,
        class: usize,
        owner: *mut LocalHeap<P, N>,
    ) -> *mut u8 {
        // SAFETY: `self` is exclusively borrowed and its partial pages and chunk
        // lists are valid; `idx` is masked below `CLASS_COUNT`.
        unsafe {
            let idx = class.min(CLASS_COUNT - 1);
            let Some(page_ptr) = (*this).partial[idx] else {
                return Self::alloc_from_new_page(this, idx, owner);
            };
            Self::alloc_from_page(this, idx, page_ptr)
        }
    }

    // SAFETY: `page_ptr` is a live listed page of `self` with class index `idx`
    // and at least one free slot; the returned slot stays owned by this heap.
    #[inline(always)]
    pub(crate) unsafe fn alloc_from_page(
        this: *mut Self,
        idx: usize,
        page_ptr: NonNull<Page<P, N>>,
    ) -> *mut u8 {
        // SAFETY: the page header, free-list nodes, and bump pointer are valid and
        // owned by `self`; every returned slot lies inside the page allocation.
        unsafe {
            let page = page_ptr.as_ptr();
            if let Some(entry) = (*page).local_free {
                let next = (*entry.as_ptr()).next;
                (*page).local_free = next;
                (*page).used += 1;
                let slot = entry.cast::<u8>().as_ptr();
                if next.is_none() && (*page).bump + CLASSES[idx] > Self::PAGE_LIMIT {
                    return Self::unlink_full_page(this, idx, page_ptr, slot);
                }
                return slot;
            }
            let size = CLASSES[idx];
            let bump = (*page).bump;
            let slot = page_ptr.cast::<u8>().as_ptr().add(bump as usize);
            let next_bump = bump + size;
            (*page).bump = next_bump;
            (*page).used += 1;
            if next_bump + size > Self::PAGE_LIMIT {
                return Self::unlink_full_page(this, idx, page_ptr, slot);
            }
            slot
        }
    }

    // SAFETY: `self` is live, `class` is a masked class index, and `owner` is a
    // valid owner sentinel or heap pointer; a new or drained page is returned.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn alloc_from_new_page(
        this: *mut Self,
        class: usize,
        owner: *mut LocalHeap<P, N>,
    ) -> *mut u8 {
        // SAFETY: remote draining preserves the partial list; the new page is
        // initialized before publication and its first bump slot always fits.
        unsafe {
            if !(*this).is_global && (*this).has_remote.load(Ordering::Acquire) {
                Self::drain_remote(this);
                if let Some(page_ptr) = (*this).partial[class] {
                    return Self::alloc_from_page(this, class, page_ptr);
                }
            }
            let Some(page_ptr) = Self::new_page(this, class, owner) else {
                return null_mut();
            };
            Self::push_partial(this, class, page_ptr);
            let page = page_ptr.as_ptr();
            let bump = (*page).bump;
            let slot = page_ptr.cast::<u8>().as_ptr().add(bump as usize);
            (*page).bump = bump + CLASSES[class];
            (*page).used = 1;
            slot
        }
    }

    // SAFETY: `self` is live, `class < CLASS_COUNT`, and `owner` is a valid owner
    // pointer; the returned page lies inside a chunk owned by this heap.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn new_page(
        this: *mut Self,
        class: usize,
        owner: *mut LocalHeap<P, N>,
    ) -> Option<NonNull<Page<P, N>>> {
        // SAFETY: the selected chunk has a free page bit, the page address lies
        // inside the chunk allocation, and the write initializes a fresh header.
        unsafe {
            let chunk_ptr = if (*this).avail_mask != 0 {
                let bucket = (*this).avail_mask.trailing_zeros() as usize;
                match (*this).avail_chunks.get(bucket).and_then(|slot| *slot) {
                    Some(chunk) => chunk,
                    None => Self::alloc_chunk(this)?,
                }
            } else {
                Self::alloc_chunk(this)?
            };
            let chunk = chunk_ptr.as_ptr();
            let old_count = (*chunk).free_count;
            Self::unlink_chunk(this, chunk_ptr, old_count);
            let idx = (*chunk).free_mask.trailing_zeros() as usize;
            let mask = (*chunk).free_mask & !(1u8 << idx);
            (*chunk).free_mask = mask;
            let new_count = old_count - 1;
            Self::push_chunk(this, chunk_ptr, new_count);
            let aligned = (*chunk).aligned.as_ptr();
            let page_addr = aligned.add(idx * P);
            let page_ptr = NonNull::new_unchecked(page_addr.cast::<Page<P, N>>());
            let bump = if idx == 0 {
                Self::PAGE0_HEADER
            } else {
                Self::PAGE_HEADER
            } as u16;
            page_ptr.as_ptr().write(Page {
                owner: AtomicPtr::new(owner),
                local_free: None,
                prev: None,
                next: None,
                chunk: chunk_ptr,
                bump,
                used: 0,
                class: class as u8,
                page_idx: idx as u8,
                listed: false,
                in_remote_list: false,
                remote_free: None,
                remote_next: None,
            });
            Some(page_ptr)
        }
    }

    // SAFETY: `self` is live and `CHUNK_LAYOUT` is valid; a new chunk header is
    // written inside the returned allocation and pushed onto `self`'s chunk list.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn alloc_chunk(this: *mut Self) -> Option<NonNull<Chunk>> {
        // SAFETY: the raw allocation is 16-aligned, the aligned pointer stays
        // inside the allocation by the compile-time assertion, and the header fits.
        unsafe {
            let raw = system_alloc(Self::CHUNK_LAYOUT);
            let raw_ptr = NonNull::new(raw)?;
            let aligned = raw.map_addr(|addr| (addr + Self::PAGE_MASK) & !Self::PAGE_MASK);
            let aligned_ptr = NonNull::new(aligned)?;
            let chunk_ptr = NonNull::new_unchecked(aligned.add(Self::PAGE_HEADER).cast::<Chunk>());
            chunk_ptr.as_ptr().write(Chunk {
                raw: raw_ptr,
                aligned: aligned_ptr,
                prev: None,
                next: None,
                free_mask: Self::ALL_FREE,
                free_count: N as u8,
            });
            (*this).chunk_count += 1;
            Self::push_chunk(this, chunk_ptr, N as u8);
            Some(chunk_ptr)
        }
    }

    // SAFETY: `page_ptr` is a live page of `self`, its chunk header is valid, and
    // `page_idx < N`; releasing frees the chunk at most once when all pages are free.
    pub(crate) unsafe fn release_page(this: *mut Self, page_ptr: NonNull<Page<P, N>>) {
        let page = page_ptr.as_ptr();
        // SAFETY: `page` is a live page header owned by this heap; its chunk pointer
        // refers to the chunk containing that page.
        let chunk_ptr = unsafe { (*page).chunk };
        let chunk = chunk_ptr.as_ptr();
        // SAFETY: the chunk header is live and its `free_count` matches the list it
        // is currently linked into.
        let old_count = unsafe { (*chunk).free_count };
        // SAFETY: the chunk is on the list selected by `old_count`, and unlinking it
        // only rewires this heap's chunk list.
        unsafe { Self::unlink_chunk(this, chunk_ptr, old_count) };
        // SAFETY: `page` is live and `page_idx < N`; the page bit indexes its chunk
        // mask without shifting past `N`.
        let bit = 1u8 << unsafe { (*page).page_idx };
        // SAFETY: the chunk mask is a live field and `bit` marks this page's slot
        // inside the chunk's `N`-bit free mask.
        let mask = unsafe { (*chunk).free_mask } | bit;
        // SAFETY: the chunk header is live and owned by this heap, so updating the
        // mask preserves the invariant before the list transition.
        unsafe { (*chunk).free_mask = mask };
        let new_count = old_count + 1;
        if mask == Self::ALL_FREE {
            // SAFETY: `this` is the live heap and `chunk_count` tracks the chunk
            // lists; this chunk is being removed from the heap exactly once.
            unsafe {
                (*this).chunk_count -= 1;
            }
            // SAFETY: the chunk is fully free and its raw allocation pointer is the
            // pointer originally returned by `System.alloc(CHUNK_LAYOUT)`.
            let raw = unsafe { (*chunk).raw.as_ptr() };
            // SAFETY: the raw pointer and layout match the original allocation and
            // the chunk is unlinked, so it is freed exactly once.
            unsafe { system_dealloc(raw, Self::CHUNK_LAYOUT) };
        } else {
            // SAFETY: the chunk is unlinked and `new_count` matches its new free
            // page count, so pushing it into that bucket preserves list membership.
            unsafe { Self::push_chunk(this, chunk_ptr, new_count) };
        }
    }

    // SAFETY: `this` is a live heap and `page` is its live page header; local
    // heaps release every empty page once more than one chunk is live.
    pub(crate) unsafe fn should_release_empty(this: *mut Self, page: *mut Page<P, N>) -> bool {
        // SAFETY: `page` is a live header owned by this heap; reading `used` decides
        // whether release is needed without touching another thread's pages.
        if unsafe { (*page).used != 0 } {
            return false;
        }
        // SAFETY: `this` and `page` are live and locally owned; releasing empty
        // pages whenever another chunk exists avoids cross-class chunk deadlocks.
        unsafe {
            (*this).is_global
                || (*page).prev.is_some()
                || (*page).next.is_some()
                || (*this).chunk_count > 1
        }
    }

    // SAFETY: `page_ptr` is a live page of `self` and its class index is valid;
    // partial-list membership is repaired before any empty page is released.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn finish_page_free(this: *mut Self, page_ptr: NonNull<Page<P, N>>) {
        // SAFETY: the page and its neighbors are live list nodes; releasing an
        // empty page only touches this heap's lists and its chunk's allocation.
        unsafe {
            let page = page_ptr.as_ptr();
            let class = ((*page).class as usize).min(CLASS_COUNT - 1);
            if !(*page).listed {
                Self::push_partial(this, class, page_ptr);
            }
            if Self::should_release_empty(this, page) {
                Self::unlink_partial(this, class, page_ptr);
                Self::release_page(this, page_ptr);
            }
        }
    }

    // SAFETY: `self` is a live non-global heap; `REMOTE_LOCK` serializes remote
    // list mutation, and remote slots belong to pages in `remote_pages`.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn drain_remote(this: *mut Self) {
        // SAFETY: the lock is held, the remote lists are valid linked lists, and
        // `used` counts the drained slots before `finish_page_free` repairs lists.
        unsafe {
            let _guard = REMOTE_LOCK.lock();
            (*this).has_remote.store(false, Ordering::Relaxed);
            let mut cur = (*this).remote_pages.take();
            while let Some(page_ptr) = cur {
                let page = page_ptr.as_ptr();
                cur = (*page).remote_next.take();
                (*page).in_remote_list = false;
                let mut drained = 0u16;
                let mut entry = (*page).remote_free.take();
                while let Some(slot) = entry {
                    let next = (*slot.as_ptr()).next;
                    (*slot.as_ptr()).next = (*page).local_free;
                    (*page).local_free = Some(slot);
                    drained += 1;
                    entry = next;
                }
                (*page).used -= drained;
                Self::finish_page_free(this, page_ptr);
            }
        }
    }

    // SAFETY: `page_ptr` is a live page listed in `partial[class]`; unlinking
    // leaves it unlisted but reachable through its chunk, and returns `slot`.
    #[cold]
    #[inline(never)]
    pub(crate) unsafe fn unlink_full_page(
        this: *mut Self,
        class: usize,
        page_ptr: NonNull<Page<P, N>>,
        slot: *mut u8,
    ) -> *mut u8 {
        // SAFETY: `class` is masked below `CLASS_COUNT` and `page_ptr` is a live
        // partial-list node with valid neighbors.
        unsafe {
            Self::unlink_partial(this, class, page_ptr);
            slot
        }
    }

    // SAFETY: `page_ptr` is a live unlisted page of `self`, `class` is masked,
    // and `partial[class]` is a valid list head that does not contain `page_ptr`.
    pub(crate) unsafe fn push_partial(
        this: *mut Self,
        class: usize,
        page_ptr: NonNull<Page<P, N>>,
    ) {
        // SAFETY: the page and previous head are live page headers; updating links
        // keeps the doubly linked partial list consistent.
        unsafe {
            let class = class.min(CLASS_COUNT - 1);
            let head = (*this).partial[class].replace(page_ptr);
            let page = page_ptr.as_ptr();
            (*page).prev = None;
            (*page).next = head;
            (*page).listed = true;
            if let Some(h) = head {
                (*h.as_ptr()).prev = Some(page_ptr);
            }
        }
    }

    // SAFETY: `page_ptr` is a live page listed in `partial[class]`, with valid
    // `prev`/`next` neighbors; unlinking only rewires this heap's partial list.
    pub(crate) unsafe fn unlink_partial(
        this: *mut Self,
        class: usize,
        page_ptr: NonNull<Page<P, N>>,
    ) {
        // SAFETY: the page and its neighbors are live page headers; taking links
        // and updating the head and neighbor pointers preserves the list invariant.
        unsafe {
            let class = class.min(CLASS_COUNT - 1);
            let page = page_ptr.as_ptr();
            let prev = (*page).prev.take();
            let next = (*page).next.take();
            (*page).listed = false;
            if let Some(p) = prev {
                (*p.as_ptr()).next = next;
            } else {
                (*this).partial[class] = next;
            }
            if let Some(n) = next {
                (*n.as_ptr()).prev = prev;
            }
        }
    }

    // SAFETY: `chunk_ptr` is a live chunk of `self`, `free_count <= N`, and the
    // selected bucket or full list does not already contain the chunk.
    pub(crate) unsafe fn push_chunk(this: *mut Self, chunk_ptr: NonNull<Chunk>, free_count: u8) {
        // SAFETY: the chunk header and previous list head are live; setting links
        // and the bucket mask keeps the chunk list consistent with `free_count`.
        unsafe {
            let chunk = chunk_ptr.as_ptr();
            (*chunk).free_count = free_count;
            let head = if free_count == 0 {
                (*this).full_chunks.replace(chunk_ptr)
            } else {
                let bucket = (free_count - 1) as usize;
                let Some(slot) = (*this).avail_chunks.get_mut(bucket) else {
                    return;
                };
                let head = slot.replace(chunk_ptr);
                (*this).avail_mask |= 1u8 << bucket;
                head
            };
            (*chunk).prev = None;
            (*chunk).next = head;
            if let Some(h) = head {
                (*h.as_ptr()).prev = Some(chunk_ptr);
            }
        }
    }

    // SAFETY: `chunk_ptr` is a live chunk on the list selected by `free_count`,
    // with valid `prev`/`next` links; unlinking only rewires this heap's chunk list.
    pub(crate) unsafe fn unlink_chunk(this: *mut Self, chunk_ptr: NonNull<Chunk>, free_count: u8) {
        // SAFETY: the chunk and its neighbors are live chunk headers; taking links
        // and updating the bucket head and mask preserves the list invariant.
        unsafe {
            let chunk = chunk_ptr.as_ptr();
            let prev = (*chunk).prev.take();
            let next = (*chunk).next.take();
            if free_count == 0 {
                if let Some(p) = prev {
                    (*p.as_ptr()).next = next;
                } else {
                    (*this).full_chunks = next;
                }
                if let Some(n) = next {
                    (*n.as_ptr()).prev = prev;
                }
                return;
            }
            let bucket = (free_count - 1) as usize;
            let Some(slot) = (*this).avail_chunks.get_mut(bucket) else {
                return;
            };
            if let Some(p) = prev {
                (*p.as_ptr()).next = next;
            } else {
                *slot = next;
                if next.is_none() {
                    (*this).avail_mask &= !(1u8 << bucket);
                }
            }
            if let Some(n) = next {
                (*n.as_ptr()).prev = prev;
            }
        }
    }
}

// SAFETY: `REMOTE_LOCK` is held so the global heap is exclusive; `class` is a
// masked class index and `GLOBAL_OWNER` is a valid owner sentinel.
#[cold]
#[inline(never)]
pub(crate) unsafe fn alloc_global(class: usize) -> *mut u8 {
    // SAFETY: the global heap is live and exclusively accessed under the remote
    // lock; allocation only mutates its own lists and chunks.
    unsafe {
        let _guard = REMOTE_LOCK.lock();
        let heap = GLOBAL_HEAP.0.get();
        ProdHeap::alloc_class(heap, class, GLOBAL_OWNER)
    }
}

// SAFETY: `FAST_HEAP` is either null, a valid thread-local heap pointer, or a
// sentinel; this thread creates and publishes the heap only after initialization.
#[cold]
#[inline(never)]
pub(crate) unsafe fn alloc_slow(class: usize) -> *mut u8 {
    // SAFETY: `FAST_HEAP` transitions are serialized on this thread; the new heap
    // is initialized before publication and freed on destructor registration failure.
    unsafe {
        let cur = FAST_HEAP.get();
        if cur.addr() == INITING_ADDR || cur.addr() == DESTROYED_ADDR {
            return alloc_global(class);
        }
        FAST_HEAP.set(INITING);
        let layout = Layout::new::<ProdHeap>();
        let heap_ptr = system_alloc(layout).cast::<ProdHeap>();
        if heap_ptr.is_null() {
            FAST_HEAP.set(null_mut());
            return null_mut();
        }
        heap_ptr.write(LocalHeap::new(false));
        let ok = register_heap_dtor(heap_ptr);
        if !ok {
            system_dealloc(heap_ptr.cast::<u8>(), layout);
            FAST_HEAP.set(DESTROYED);
            return alloc_global(class);
        }
        FAST_HEAP.set(heap_ptr);
        ProdHeap::alloc_class(heap_ptr, class, heap_ptr)
    }
}

// SAFETY: `heap_ptr` is the live local heap matched by the page owner, `slot` is
// a live allocation, and `page_ptr` is the live page containing that slot.
#[inline(always)]
pub(crate) unsafe fn dealloc_local_with<const P: usize, const N: usize>(
    heap_ptr: *mut LocalHeap<P, N>,
    slot: *mut u8,
    page_ptr: NonNull<Page<P, N>>,
) {
    // SAFETY: the page belongs to the live heap, and the slot is not freed twice;
    // updating the free list and count keeps the page header valid.
    unsafe {
        let page = page_ptr.as_ptr();
        let entry = NonNull::new_unchecked(slot.cast::<FreeSlot>());
        (*entry.as_ptr()).next = (*page).local_free;
        (*page).local_free = Some(entry);
        (*page).used -= 1;
        if !(*page).listed || (*page).used == 0 {
            LocalHeap::finish_page_free(heap_ptr, page_ptr);
        }
    }
}

// SAFETY: `slot` is a live allocation of `page_ptr`, `page_ptr` is a live page,
// and `global` is `Some` of the live global heap when `GLOBAL_OWNER` is used.
#[cold]
#[inline(never)]
pub(crate) unsafe fn dealloc_remote_with<const P: usize, const N: usize>(
    slot: *mut u8,
    page_ptr: NonNull<Page<P, N>>,
    global: Option<*mut LocalHeap<P, N>>,
) {
    // SAFETY: `REMOTE_LOCK` serializes page owner and remote list access; owner
    // sentinels are disjoint and each branch updates counts and links once.
    unsafe {
        let _guard = REMOTE_LOCK.lock();
        let page = page_ptr.as_ptr();
        let owner = (*page).owner.load(Ordering::Acquire);
        if owner.addr() == GLOBAL_OWNER_ADDR {
            let entry = NonNull::new_unchecked(slot.cast::<FreeSlot>());
            (*entry.as_ptr()).next = (*page).local_free;
            (*page).local_free = Some(entry);
            (*page).used -= 1;
            if let Some(global) = global {
                LocalHeap::<P, N>::finish_page_free(global, page_ptr);
            }
            return;
        }
        if owner.addr() == ABANDONED_ADDR {
            let used = (*page).used - 1;
            (*page).used = used;
            if used == 0 {
                let chunk_ptr = (*page).chunk;
                let chunk = chunk_ptr.as_ptr();
                let mask = (*chunk).free_mask | (1u8 << (*page).page_idx);
                (*chunk).free_mask = mask;
                if mask == LocalHeap::<P, N>::ALL_FREE {
                    let raw = (*chunk).raw.as_ptr();
                    system_dealloc(raw, LocalHeap::<P, N>::CHUNK_LAYOUT);
                }
            }
            return;
        }
        let entry = NonNull::new_unchecked(slot.cast::<FreeSlot>());
        (*entry.as_ptr()).next = (*page).remote_free;
        (*page).remote_free = Some(entry);
        if !(*page).in_remote_list {
            (*page).in_remote_list = true;
            (*page).remote_next = (*owner).remote_pages;
            (*owner).remote_pages = Some(page_ptr);
            (*owner).has_remote.store(true, Ordering::Release);
        }
    }
}

// SAFETY: `slot` is a live allocation of `page_ptr` and `page_ptr` is a live
// page; production always supplies the live global heap pointer.
#[cold]
#[inline(never)]
pub(crate) unsafe fn dealloc_remote(slot: *mut u8, page_ptr: NonNull<ProdPage>) {
    // SAFETY: the page, slot, and global heap satisfy the generic remote-free
    // contract for the production layout.
    unsafe {
        dealloc_remote_with::<PAGE, CHUNK_PAGES>(slot, page_ptr, Some(GLOBAL_HEAP.0.get()));
    }
}

// SAFETY: `heap` is the exiting thread's live heap, `FAST_HEAP` is DESTROYED,
// and `REMOTE_LOCK` makes remote frees and teardown mutually exclusive.
#[cold]
#[inline(never)]
pub(crate) unsafe fn abandon_heap<const P: usize, const N: usize>(heap: *mut LocalHeap<P, N>) {
    // SAFETY: the lock is held, `heap` is exclusive, and the remote/chunk lists
    // are live; abandoned pages remain reachable until their chunks are freed.
    unsafe {
        let guard = REMOTE_LOCK.lock();
        let mut cur = (*heap).remote_pages.take();
        while let Some(page_ptr) = cur {
            let page = page_ptr.as_ptr();
            cur = (*page).remote_next.take();
            (*page).in_remote_list = false;
            let mut drained = 0u16;
            let mut entry = (*page).remote_free.take();
            while let Some(slot) = entry {
                entry = (*slot.as_ptr()).next;
                drained += 1;
            }
            (*page).used -= drained;
        }
        let mut bucket = 0usize;
        while bucket < N {
            let head = (*heap).avail_chunks[bucket].take();
            abandon_chunk_list::<P, N>(head);
            bucket += 1;
        }
        let full = (*heap).full_chunks.take();
        abandon_chunk_list::<P, N>(full);
        drop(guard);
        system_dealloc(heap.cast::<u8>(), Layout::new::<LocalHeap<P, N>>());
    }
}

// SAFETY: `chunk_opt` is a live chunk list of an abandoned heap; each chunk is
// visited once, with `next` saved before `abandon_chunk` may free it.
#[cold]
#[inline(never)]
pub(crate) unsafe fn abandon_chunk_list<const P: usize, const N: usize>(
    mut chunk_opt: Option<NonNull<Chunk>>,
) {
    // SAFETY: the saved next pointer is a live chunk or null, and abandoning each
    // chunk updates page owners or frees the chunk's raw allocation.
    unsafe {
        while let Some(chunk_ptr) = chunk_opt {
            let chunk = chunk_ptr.as_ptr();
            chunk_opt = (*chunk).next.take();
            abandon_chunk::<P, N>(chunk_ptr);
        }
    }
}

// SAFETY: `chunk_ptr` is a live chunk of an abandoned heap, its aligned pointer
// covers N pages inside the raw allocation, and its page headers are valid.
#[cold]
#[inline(never)]
unsafe fn abandon_chunk<const P: usize, const N: usize>(chunk_ptr: NonNull<Chunk>) {
    // SAFETY: the chunk mask and aligned pointer describe its pages; empty pages
    // are reclaimed and live pages are marked abandoned before the chunk is freed.
    unsafe {
        let chunk = chunk_ptr.as_ptr();
        let raw = (*chunk).raw.as_ptr();
        let aligned = (*chunk).aligned.as_ptr();
        let mut mask = (*chunk).free_mask;
        let mut idx = 0usize;
        while idx < N {
            let bit = 1u8 << idx;
            if (mask & bit) == 0 {
                let page = aligned.add(idx * P).cast::<Page<P, N>>();
                if (*page).used == 0 {
                    mask |= bit;
                } else {
                    (*page)
                        .owner
                        .store(ABANDONED.cast::<LocalHeap<P, N>>(), Ordering::Release);
                    (*page).in_remote_list = false;
                }
            }
            idx += 1;
        }
        (*chunk).free_mask = mask;
        if mask == LocalHeap::<P, N>::ALL_FREE {
            system_dealloc(raw, LocalHeap::<P, N>::CHUNK_LAYOUT);
        }
    }
}

// SAFETY: `layout` is valid and the caller treats the returned pointer under the
// `GlobalAlloc` allocation contract; null is returned on failure.
#[cold]
#[inline(never)]
pub(crate) unsafe fn system_alloc(layout: Layout) -> *mut u8 {
    // SAFETY: `layout` is a valid layout and `System` is the host allocator.
    // The caller keeps the returned allocation under the `GlobalAlloc` contract.
    unsafe { System.alloc(layout) }
}

// SAFETY: `layout` is valid and the caller treats the returned pointer under the
// `GlobalAlloc` zeroed-allocation contract; null is returned on failure.
#[cold]
#[inline(never)]
pub(crate) unsafe fn system_alloc_zeroed(layout: Layout) -> *mut u8 {
    // SAFETY: `layout` is a valid layout and `System` is the host allocator.
    // The caller keeps the returned allocation under the `GlobalAlloc` contract.
    unsafe { System.alloc_zeroed(layout) }
}

// SAFETY: `ptr` was allocated by `System` with `layout` and is no longer live;
// the matching layout preserves the allocator contract.
#[cold]
#[inline(never)]
pub(crate) unsafe fn system_dealloc(ptr: *mut u8, layout: Layout) {
    // SAFETY: `ptr` came from `System` with `layout` and is no longer accessed.
    // The matching layout satisfies the allocator deallocation contract.
    unsafe { System.dealloc(ptr, layout) }
}

// SAFETY: `ptr` was allocated by `System` with `layout`, and `new_size` is a
// valid non-zero size for the same alignment.
#[cold]
#[inline(never)]
pub(crate) unsafe fn system_realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: `ptr` and `layout` come from `System` and `new_size` is valid.
    // The returned pointer follows the system reallocation contract.
    unsafe { System.realloc(ptr, layout, new_size) }
}

// SAFETY: `ptr` is live under `layout`, `new_size` yields a valid layout, and the
// caller expects the old pointer to remain live when allocation returns null.
#[cold]
#[inline(never)]
pub(crate) unsafe fn realloc_move(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
    // SAFETY: the new allocation is live and distinct from `ptr`, so the copy
    // stays in bounds and the old allocation is freed only after copying.
    unsafe {
        let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
        let new_ptr = SmallAlloc.alloc(new_layout);
        if new_ptr.is_null() {
            return null_mut();
        }
        let copy_size = layout.size().min(new_size);
        copy_nonoverlapping(ptr, new_ptr, copy_size);
        SmallAlloc.dealloc(ptr, layout);
        new_ptr
    }
}

/// Native size-class slab allocator in front of the system allocator for
/// embedders running Wind outside WebAssembly.
pub struct SmallAlloc;

// SAFETY: every method preserves `GlobalAlloc` layout and ownership rules; keeping
// the methods out of line avoids duplicating the slab fast path across LTO callsites.
unsafe impl GlobalAlloc for SmallAlloc {
    // SAFETY: `layout` is a valid caller layout; the thread heap or global heap
    // owns every returned slot, and non-small layouts go to `System`.
    #[inline(never)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `FAST_HEAP` is a live local heap or sentinel, and `class_of`
        // yields a class index for slab layouts; every branch returns live or null.
        unsafe {
            let Some(class) = class_of(layout) else {
                return system_alloc(layout);
            };
            let heap = FAST_HEAP.get();
            if heap.addr() >= 8 {
                return ProdHeap::alloc_class(heap, class, heap);
            }
            alloc_slow(class)
        }
    }

    // SAFETY: `layout` is a valid caller layout; zeroed slab slots are cleared
    // and non-small or over-aligned layouts go to `System.alloc_zeroed`.
    #[inline(never)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: `FAST_HEAP` is a live local heap or sentinel; a non-null slab
        // slot is writable for `layout.size()` bytes before being returned.
        unsafe {
            let Some(class) = class_of(layout) else {
                return system_alloc_zeroed(layout);
            };
            let heap = FAST_HEAP.get();
            let slot = if heap.addr() >= 8 {
                ProdHeap::alloc_class(heap, class, heap)
            } else {
                alloc_slow(class)
            };
            if !slot.is_null() {
                slot.write_bytes(0, layout.size());
            }
            slot
        }
    }

    // SAFETY: `ptr` was allocated with `layout` by this allocator and is live;
    // page masking finds its header, and owner/heap sentinels are disjoint.
    #[inline(never)]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the page header and slot are live; local deallocation updates
        // the page under local ownership, and remote deallocation locks the lists.
        unsafe {
            if !is_small(layout) {
                system_dealloc(ptr, layout);
                return;
            }
            let page_addr = ptr.map_addr(|addr| addr & !ProdHeap::PAGE_MASK);
            let page_ptr = NonNull::new_unchecked(page_addr.cast::<ProdPage>());
            let page = page_ptr.as_ptr();
            let heap = FAST_HEAP.get();
            let owner = (*page).owner.load(Ordering::Relaxed);
            if owner.addr() != heap.addr() {
                dealloc_remote(ptr, page_ptr);
                return;
            }
            dealloc_local_with::<PAGE, CHUNK_PAGES>(heap, ptr, page_ptr);
        }
    }

    // SAFETY: `ptr` is live under `layout`, `new_size` is valid for its alignment,
    // and each branch preserves the `GlobalAlloc::realloc` ownership contract.
    #[inline(never)]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: same-class growth returns the same allocation; large-to-large
        // forwards to `System`; all other transitions move through `realloc_move`.
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            match (class_of(layout), class_of(new_layout)) {
                (Some(old), Some(new)) if old == new => ptr,
                (None, None) => system_realloc(ptr, layout, new_size),
                _ => realloc_move(ptr, layout, new_size),
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn test_exercise_global_heap() {
    // SAFETY: `alloc_global` and `SmallAlloc.dealloc` operate on the live global
    // heap under `REMOTE_LOCK`, and the test frees the slot with the same layout.
    unsafe {
        let layout = Layout::from_size_align(MAX_SMALL, 8).unwrap();
        let class = class_of(layout).expect("small class");
        let ptr = alloc_global(class);
        assert!(!ptr.is_null());
        ptr.write_bytes(0x5a, layout.size());
        assert_eq!(ptr.add(MAX_SMALL - 1).read(), 0x5a);
        SmallAlloc.dealloc(ptr, layout);
    }
}

#[cfg(test)]
pub(crate) fn test_exercise_post_dtor() {
    // SAFETY: the test saves and restores `FAST_HEAP`, routes two allocations
    // through the global heap sentinels, and frees each slot with its layout.
    unsafe {
        let old = FAST_HEAP.get();
        let layout = Layout::from_size_align(64, 8).unwrap();
        FAST_HEAP.set(INITING);
        let first = SmallAlloc.alloc(layout);
        assert!(!first.is_null());
        first.write_bytes(0x3c, layout.size());
        SmallAlloc.dealloc(first, layout);
        FAST_HEAP.set(DESTROYED);
        let second = SmallAlloc.alloc(layout);
        assert!(!second.is_null());
        second.write_bytes(0xc3, layout.size());
        SmallAlloc.dealloc(second, layout);
        FAST_HEAP.set(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::vec::Vec;

    #[derive(Clone, Copy)]
    struct SendPtr(*mut u8);

    // SAFETY: tests join the receiving thread before the allocation is freed, so
    // moving the pointer across threads keeps it live and uniquely owned.
    unsafe impl Send for SendPtr {}

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    fn alloc(layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is valid and the returned allocation is freed with the
        // same layout; tests keep every pointer live until its deallocation.
        unsafe { SmallAlloc.alloc(layout) }
    }

    fn alloc_zeroed(layout: Layout) -> *mut u8 {
        // SAFETY: `layout` is valid and the returned allocation is freed with the
        // same layout; tests keep every pointer live until its deallocation.
        unsafe { SmallAlloc.alloc_zeroed(layout) }
    }

    fn dealloc(ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `SmallAlloc` with this exact `layout` and is no
        // longer accessed after this call; tests uphold the deallocation contract.
        unsafe { SmallAlloc.dealloc(ptr, layout) }
    }

    fn realloc(ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr` is live with `layout`, `new_size` is valid for its alignment,
        // and the returned pointer is checked and freed with the new layout.
        unsafe { SmallAlloc.realloc(ptr, layout, new_size) }
    }

    fn fill(ptr: *mut u8, len: usize, value: u8) {
        // SAFETY: `ptr` points to `len` live bytes of a test allocation.
        // The write stays inside that allocation for the test's lifetime.
        unsafe { ptr.write_bytes(value, len) }
    }

    fn all_equal(ptr: *mut u8, len: usize, value: u8) -> bool {
        // SAFETY: `ptr` points to `len` live bytes of a test allocation.
        // The shared slice only reads those initialized bytes during the call.
        unsafe {
            core::slice::from_raw_parts(ptr, len)
                .iter()
                .all(|&byte| byte == value)
        }
    }

    fn chunk_count() -> usize {
        // SAFETY: the test runs on the thread that owns `FAST_HEAP` and has
        // already allocated from it, so the heap pointer is live.
        unsafe { (*FAST_HEAP.get()).chunk_count }
    }

    #[test]
    fn classes_fit_and_keep_alignment() {
        for size in 1..=MAX_SMALL {
            for align in [1usize, 2, 4, 8] {
                let l = layout(size, align);
                let class = class_of(l).expect("small layout");
                assert!(class < CLASS_COUNT);
                assert!(CLASSES[class] as usize >= size);
                assert!(CLASSES[class] as usize >= size_of::<FreeSlot>());
                assert_eq!(CLASSES[class] as usize % align, 0);
            }
        }
        assert_eq!(class_of(layout(0, 8)), None);
        assert_eq!(class_of(layout(MAX_SMALL + 1, 8)), None);
        assert_eq!(class_of(layout(16, 16)), None);
    }

    #[test]
    fn alloc_dealloc_all_classes_and_alignment() {
        let mut seen = HashSet::new();
        let mut live = Vec::new();
        for (class, &class_size) in CLASSES.iter().enumerate() {
            let size = class_size as usize;
            for align in [1usize, 4, 8] {
                let l = layout(size, align);
                assert_eq!(class_of(l), Some(class));
                let per_page = (PAGE - page_header::<PAGE, CHUNK_PAGES>()) / size;
                let count = per_page * 2 + 3;
                let mut batch = Vec::with_capacity(count);
                for i in 0..count {
                    let ptr = alloc(l);
                    assert!(!ptr.is_null());
                    assert_eq!(ptr.addr() % align, 0);
                    assert!(seen.insert(ptr.addr()));
                    let tag = ((class * 17 + align * 5 + i) & 0xff) as u8;
                    fill(ptr, size, tag);
                    batch.push((ptr, tag));
                }
                let mut intervals: Vec<(usize, usize)> = batch
                    .iter()
                    .map(|&(ptr, _)| (ptr.addr(), ptr.addr() + size))
                    .collect();
                intervals.sort_unstable();
                for pair in intervals.windows(2) {
                    assert!(pair[0].1 <= pair[1].0);
                }
                for &(ptr, tag) in &batch {
                    assert!(all_equal(ptr, size, tag));
                    live.push((ptr, l, tag));
                }
            }
        }
        for (ptr, l, tag) in live {
            assert!(all_equal(ptr, l.size(), tag));
            dealloc(ptr, l);
        }
    }

    #[test]
    fn alloc_zeroed_small_and_large() {
        let small = layout(64, 8);
        let dirty = alloc(small);
        assert!(!dirty.is_null());
        fill(dirty, 64, 0xff);
        dealloc(dirty, small);
        let zeroed = alloc_zeroed(small);
        assert!(!zeroed.is_null());
        assert!(all_equal(zeroed, 64, 0));
        dealloc(zeroed, small);

        let large = layout(512, 8);
        let big = alloc_zeroed(large);
        assert!(!big.is_null());
        assert!(all_equal(big, 512, 0));
        fill(big, 512, 0x7f);
        dealloc(big, large);

        let over = layout(64, 16);
        let aligned = alloc_zeroed(over);
        assert!(!aligned.is_null());
        assert_eq!(aligned.addr() % 16, 0);
        assert!(all_equal(aligned, 64, 0));
        dealloc(aligned, over);
    }

    #[test]
    fn realloc_all_transitions() {
        let l17 = layout(17, 8);
        let first = alloc(l17);
        assert!(!first.is_null());
        fill(first, 17, 0x11);
        let same = realloc(first, l17, 24);
        assert_eq!(same, first);
        let l24 = layout(24, 8);
        fill(same, 24, 0x11);
        let grown = realloc(same, l24, 64);
        assert!(!grown.is_null());
        assert!(all_equal(grown, 24, 0x11));
        let l64 = layout(64, 8);
        fill(grown, 64, 0x11);
        let shrunk = realloc(grown, l64, 32);
        assert!(!shrunk.is_null());
        assert!(all_equal(shrunk, 32, 0x11));
        let l32 = layout(32, 8);
        fill(shrunk, 32, 0x22);
        let large = realloc(shrunk, l32, 512);
        assert!(!large.is_null());
        assert!(all_equal(large, 32, 0x22));
        let l512 = layout(512, 8);
        fill(large, 512, 0x33);
        let small_again = realloc(large, l512, 32);
        assert!(!small_again.is_null());
        assert!(all_equal(small_again, 32, 0x33));
        let l32b = layout(32, 8);
        fill(small_again, 32, 0x44);
        let large_again = realloc(small_again, l32b, 512);
        assert!(!large_again.is_null());
        assert!(all_equal(large_again, 32, 0x44));
        let l512b = layout(512, 8);
        fill(large_again, 512, 0x55);
        let huge = realloc(large_again, l512b, 1024);
        assert!(!huge.is_null());
        assert!(all_equal(huge, 512, 0x55));
        dealloc(huge, layout(1024, 8));
    }

    #[test]
    fn fullest_chunk_packing_and_empty_chunk_return() {
        let handle = thread::spawn(|| {
            let l = layout(MAX_SMALL, 8);
            let mut slots = Vec::new();
            for _ in 0..100 {
                let ptr = alloc(l);
                assert!(!ptr.is_null());
                fill(ptr, MAX_SMALL, 0x5a);
                slots.push(ptr);
            }
            assert!(chunk_count() >= 3);
            for (i, &ptr) in slots.iter().enumerate() {
                if i != 0 && i != 98 {
                    dealloc(ptr, l);
                }
            }
            assert_eq!(chunk_count(), 2);
            assert!(all_equal(slots[0], MAX_SMALL, 0x5a));
            assert!(all_equal(slots[98], MAX_SMALL, 0x5a));
            dealloc(slots[98], l);
            assert_eq!(chunk_count(), 1);
            dealloc(slots[0], l);
            assert_eq!(chunk_count(), 1);
        });
        handle.join().unwrap();
    }

    #[test]
    fn multiclass_empty_chunk_return() {
        let handle = thread::spawn(|| {
            let lmax = layout(MAX_SMALL, MAX_ALIGN);
            let per_page = (PAGE - page_header::<PAGE, CHUNK_PAGES>()) / MAX_SMALL;
            let per_chunk = per_page * CHUNK_PAGES;
            let mut slots = Vec::new();
            for _ in 0..per_chunk * 2 {
                let ptr = alloc(lmax);
                assert!(!ptr.is_null());
                fill(ptr, MAX_SMALL, 0x5a);
                slots.push(ptr);
            }
            assert!(chunk_count() >= 2);
            let l64 = layout(64, MAX_ALIGN);
            let l80 = layout(80, MAX_ALIGN);
            let p64 = alloc(l64);
            let p80 = alloc(l80);
            assert!(!p64.is_null());
            assert!(!p80.is_null());
            fill(p64, 64, 0x64);
            fill(p80, 80, 0x80);
            let before_free = chunk_count();
            assert!(before_free >= 3);
            dealloc(p64, l64);
            dealloc(p80, l80);
            assert_eq!(chunk_count(), before_free - 1);
            for &ptr in &slots {
                assert!(all_equal(ptr, MAX_SMALL, 0x5a));
                dealloc(ptr, lmax);
            }
            assert_eq!(chunk_count(), 1);
        });
        handle.join().unwrap();
    }

    #[test]
    fn cross_thread_free_and_drain() {
        let handle = thread::spawn(|| {
            let l = layout(MAX_SMALL, 8);
            let mut slots = Vec::new();
            for _ in 0..56 {
                let ptr = alloc(l);
                assert!(!ptr.is_null());
                fill(ptr, MAX_SMALL, 0x6b);
                slots.push(SendPtr(ptr));
            }
            let worker_b: Vec<SendPtr> = slots[8..32].to_vec();
            let worker_c: Vec<SendPtr> = slots[32..56].to_vec();
            let barrier = Arc::new(Barrier::new(2));
            let barrier_b = barrier.clone();
            let b = thread::spawn(move || {
                barrier_b.wait();
                for ptr in worker_b {
                    dealloc(ptr.0, l);
                }
            });
            let barrier_c = barrier.clone();
            let c = thread::spawn(move || {
                barrier_c.wait();
                for ptr in worker_c {
                    dealloc(ptr.0, l);
                }
            });
            b.join().unwrap();
            c.join().unwrap();
            let mut extra = Vec::new();
            for _ in 0..8 {
                let ptr = alloc(l);
                assert!(!ptr.is_null());
                fill(ptr, MAX_SMALL, 0x7c);
                extra.push(ptr);
            }
            for &ptr in &slots[0..8] {
                assert!(all_equal(ptr.0, MAX_SMALL, 0x6b));
                dealloc(ptr.0, l);
            }
            for ptr in extra {
                assert!(all_equal(ptr, MAX_SMALL, 0x7c));
                dealloc(ptr, l);
            }
        });
        handle.join().unwrap();
    }

    #[test]
    fn abandon_on_exit_and_free_from_fresh_thread() {
        let live = thread::spawn(|| {
            let l = layout(MAX_SMALL, 8);
            let mut slots = Vec::new();
            for i in 0..60 {
                let ptr = alloc(l);
                assert!(!ptr.is_null());
                let tag = (i as u8) | 1;
                fill(ptr, MAX_SMALL, tag);
                slots.push((SendPtr(ptr), tag));
            }
            for &(ptr, _) in &slots[0..10] {
                dealloc(ptr.0, l);
            }
            slots[10..].to_vec()
        })
        .join()
        .unwrap();
        let handle = thread::spawn(move || {
            let l = layout(MAX_SMALL, 8);
            for (ptr, tag) in live {
                assert!(all_equal(ptr.0, MAX_SMALL, tag));
                dealloc(ptr.0, l);
            }
        });
        handle.join().unwrap();
    }

    #[test]
    fn global_heap_and_post_dtor_paths() {
        test_exercise_global_heap();
        test_exercise_post_dtor();
    }
}
