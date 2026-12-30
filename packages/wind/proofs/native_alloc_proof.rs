// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Proves production size-class/chunk arithmetic and each allocator unsafe
//! operation on a 128-byte, 2-page, 2-block bound; Miri covers real layout threads.

#![allow(dead_code, unused_imports)]

mod native_alloc {
    include!(env!("WIND_NATIVE_ALLOC"));
}

use core::alloc::{GlobalAlloc, Layout};
use core::cell::Cell;
use core::ptr::{NonNull, null_mut, without_provenance_mut};
use core::sync::atomic::{AtomicPtr, Ordering};
use native_alloc::*;
use std::alloc::System;

const TOP_CLASS: usize = CLASS_COUNT - 1;

#[repr(align(128))]
struct PageBuf([u8; 128]);

#[repr(align(128))]
struct ChunkBuf([u8; 384]);

#[repr(align(512))]
struct Page512Buf([u8; 512]);

#[repr(align(512))]
struct ChunkStorage([u8; 4080]);

#[repr(align(128))]
struct TinyChunkStorage([u8; 384]);

#[repr(align(8))]
struct HeapStorage([u8; 512]);

#[repr(align(16))]
struct LargeStorage([u8; 2048]);

#[repr(align(16))]
struct DstStorage([u8; 2048]);

static mut CHUNK_STORAGE: ChunkStorage = ChunkStorage([0; 4080]);
static mut TINY_CHUNK_STORAGE: TinyChunkStorage = TinyChunkStorage([0; 384]);
static mut HEAP_STORAGE: HeapStorage = HeapStorage([0; 512]);
static mut LARGE_STORAGE: LargeStorage = LargeStorage([0; 2048]);
static mut DST_STORAGE: DstStorage = DstStorage([0; 2048]);
static mut STUB_DEALLOCS: usize = 0;

fn stub_alloc(layout: Layout) -> *mut u8 {
    let size = layout.size();
    // SAFETY: proof stubs return fixed aligned static buffers sized for the
    // requested proof allocation; no concurrent access occurs.
    unsafe {
        if size == Layout::new::<ProdHeap>().size() {
            (&raw mut HEAP_STORAGE.0) as *mut u8
        } else if size == chunk_raw_bytes::<PAGE, CHUNK_PAGES>() {
            (&raw mut CHUNK_STORAGE.0) as *mut u8
        } else if size == chunk_raw_bytes::<128, 2>() {
            (&raw mut TINY_CHUNK_STORAGE.0) as *mut u8
        } else if size <= 2048 {
            (&raw mut LARGE_STORAGE.0) as *mut u8
        } else {
            null_mut()
        }
    }
}

fn stub_dealloc(_ptr: *mut u8, _layout: Layout) {
    // SAFETY: proof stubs run single-threaded; the counter is only a marker
    // that the allocator reached its deallocation call.
    unsafe {
        STUB_DEALLOCS += 1;
    }
}

fn stub_realloc(ptr: *mut u8, _layout: Layout, _new_size: usize) -> *mut u8 {
    ptr
}

fn stub_register_dtor(heap_ptr: *mut ProdHeap) -> bool {
    // SAFETY: alloc_slow initializes a fresh heap with no remote pages before
    // registering its destructor, so the remote flag is false on this path.
    unsafe {
        kani::assume(!(*heap_ptr).has_remote.load(Ordering::Acquire));
    }
    true
}

fn stub_lock(this: &SpinLock) -> SpinGuard<'_> {
    SpinGuard(this)
}

fn stub_alloc_heap(layout: Layout) -> *mut u8 {
    assert_eq!(layout.size(), Layout::new::<ProdHeap>().size());
    let fail: bool = kani::any();
    if fail {
        return null_mut();
    }
    // SAFETY: the proof storage is a fixed aligned heap-sized buffer.
    // No concurrent access occurs.
    unsafe { (&raw mut HEAP_STORAGE.0) as *mut u8 }
}

fn stub_alloc_class_global<const P: usize, const N: usize>(
    this: *mut LocalHeap<P, N>,
    class: usize,
    owner: *mut LocalHeap<P, N>,
) -> *mut u8 {
    // SAFETY: the global heap is the live static heap accessed by alloc_global.
    // The stub only inspects its identity and returns a writable block.
    unsafe {
        assert_eq!(P, PAGE);
        assert_eq!(N, CHUNK_PAGES);
        assert_eq!(this.addr(), GLOBAL_HEAP.0.get().addr());
        assert_eq!(owner.addr(), GLOBAL_OWNER_ADDR);
        assert_eq!(class, TOP_CLASS);
        (&raw mut LARGE_STORAGE.0) as *mut u8
    }
}

fn stub_alloc_class_local<const P: usize, const N: usize>(
    this: *mut LocalHeap<P, N>,
    class: usize,
    owner: *mut LocalHeap<P, N>,
) -> *mut u8 {
    // SAFETY: the stub checks that alloc_slow published this heap before the
    // class allocation and returns a writable static block for the top class.
    unsafe {
        assert_eq!(P, PAGE);
        assert_eq!(N, CHUNK_PAGES);
        assert_eq!(this.addr(), FAST_HEAP.get().addr());
        assert_eq!(owner.addr(), this.addr());
        assert_eq!(class, TOP_CLASS);
        (&raw mut LARGE_STORAGE.0) as *mut u8
    }
}

fn stub_alloc_global(class: usize) -> *mut u8 {
    assert_eq!(class, TOP_CLASS);
    // SAFETY: the proof storage is a fixed aligned writable buffer.
    // No concurrent access occurs.
    unsafe { (&raw mut LARGE_STORAGE.0) as *mut u8 }
}

fn stub_dealloc_remote_with_prod<const P: usize, const N: usize>(
    slot: *mut u8,
    page_ptr: NonNull<Page<P, N>>,
    global: Option<*mut LocalHeap<P, N>>,
) {
    // SAFETY: the wrapper passes the production page pointer and global heap
    // option; the stub checks those arguments and the slot page offset.
    unsafe {
        assert_eq!(P, PAGE);
        assert_eq!(N, CHUNK_PAGES);
        assert_eq!(
            global.map(|heap| heap.addr()),
            Some(GLOBAL_HEAP.0.get().addr())
        );
        assert_eq!(
            slot.addr(),
            page_ptr.as_ptr().addr() + page0_header::<P, N>()
        );
    }
}

fn stub_alloc_slow_zeroed(class: usize) -> *mut u8 {
    assert_eq!(class, 0);
    // SAFETY: the proof storage is a fixed aligned writable buffer.
    // No concurrent access occurs.
    unsafe { (&raw mut LARGE_STORAGE.0) as *mut u8 }
}

fn stub_alloc_slow_alloc(class: usize) -> *mut u8 {
    assert_eq!(class, 0);
    // SAFETY: the proof storage is a fixed aligned writable buffer.
    // No concurrent access occurs.
    unsafe { (&raw mut LARGE_STORAGE.0) as *mut u8 }
}

fn stub_small_alloc_realloc(_this: &SmallAlloc, layout: Layout) -> *mut u8 {
    assert!(layout.size() == 8 || layout.size() == 512);
    // SAFETY: the proof storage is a fixed aligned writable destination buffer.
    // No concurrent access occurs.
    unsafe { (&raw mut DST_STORAGE.0) as *mut u8 }
}

fn stub_small_dealloc_realloc(_this: &SmallAlloc, ptr: *mut u8, _layout: Layout) {
    // SAFETY: the stub checks that realloc_move frees the source buffer rather
    // than the destination buffer.
    unsafe {
        assert_ne!(ptr.addr(), (&raw mut DST_STORAGE.0) as *mut u8 as usize);
    }
}

fn page_of<const P: usize, const N: usize>(slot: *mut u8) -> NonNull<Page<P, N>> {
    // SAFETY: `slot` points into a live page of a `LocalHeap<P, N>` allocation,
    // so masking its address yields the aligned page header.
    unsafe {
        NonNull::new_unchecked(
            slot.map_addr(|addr| addr & !LocalHeap::<P, N>::PAGE_MASK)
                .cast::<Page<P, N>>(),
        )
    }
}

fn dummy_chunk(free_mask: u8, free_count: u8) -> Chunk {
    // SAFETY: dummy chunk pointers are non-null placeholders never dereferenced
    // by the tiny harnesses that only read mask and count fields.
    let placeholder = unsafe { NonNull::new_unchecked(1 as *mut u8) };
    Chunk {
        raw: placeholder,
        aligned: placeholder,
        prev: None,
        next: None,
        free_mask,
        free_count,
    }
}

#[kani::proof]
#[kani::solver(cadical)]
fn prove_class_and_real_chunk_arithmetic() {
    assert_eq!(PAGE, 512);
    assert_eq!(CHUNK_PAGES, 7);
    assert_eq!(chunk_raw_bytes::<PAGE, CHUNK_PAGES>(), 4080);
    assert_eq!(all_free_mask::<CHUNK_PAGES>(), 0x7F);
    assert_eq!(MAX_SMALL, 96);
    assert_eq!(CLASS_COUNT, 12);
    assert_eq!(MAX_ALIGN, 8);

    let size: usize = kani::any();
    let align_index: u8 = kani::any();
    kani::assume(align_index < 6);
    let align = 1usize << align_index;
    let Ok(layout) = Layout::from_size_align(size, align) else {
        return;
    };
    let expected = size >= 1 && size <= MAX_SMALL && align <= MAX_ALIGN;
    let got = class_of(layout);
    assert_eq!(got.is_some(), expected);
    if let Some(class) = got {
        assert!(class < CLASS_COUNT);
        assert!(CLASSES[class] as usize >= size);
        assert!(CLASSES[class] as usize >= size_of::<FreeSlot>());
        assert!((CLASSES[class] as usize) % align == 0);
    }

    let raw_addr: usize = kani::any();
    kani::assume(raw_addr % CHUNK_RAW_ALIGN == 0);
    kani::assume(raw_addr <= usize::MAX - (CHUNK_PAGES + 1) * PAGE);
    let page_mask = PAGE - 1;
    let aligned = (raw_addr + page_mask) & !page_mask;
    assert_eq!(aligned % PAGE, 0);
    assert!(aligned >= raw_addr);
    assert!(aligned - raw_addr <= PAGE - CHUNK_RAW_ALIGN);
    assert!(aligned + CHUNK_PAGES * PAGE <= raw_addr + chunk_raw_bytes::<PAGE, CHUNK_PAGES>());

    let page_idx: usize = kani::any();
    kani::assume(page_idx < CHUNK_PAGES);
    let class: usize = kani::any();
    kani::assume(class < CLASS_COUNT);
    assert_eq!(class.min(CLASS_COUNT - 1), class);
    let slot_idx: usize = kani::any();
    let header = if page_idx == 0 {
        page0_header::<PAGE, CHUNK_PAGES>()
    } else {
        page_header::<PAGE, CHUNK_PAGES>()
    };
    let slot_size = CLASSES[class] as usize;
    kani::assume(slot_idx < PAGE / slot_size);
    kani::assume(header + (slot_idx + 1) * slot_size <= PAGE);
    let page_addr = aligned + page_idx * PAGE;
    let slot_addr = page_addr + header + slot_idx * slot_size;
    assert_eq!(slot_addr % MAX_ALIGN, 0);
    assert!(slot_addr + slot_size <= page_addr + PAGE);
    assert_eq!(slot_addr & !page_mask, page_addr);
    assert!(slot_addr >= page_addr + page_header::<PAGE, CHUNK_PAGES>());
    if page_idx == 0 {
        assert!(slot_addr >= aligned + page0_header::<PAGE, CHUNK_PAGES>());
    }
    assert!(page_header::<PAGE, CHUNK_PAGES>() + 2 * MAX_SMALL <= PAGE);
    assert!(page0_header::<PAGE, CHUNK_PAGES>() + 2 * MAX_SMALL <= PAGE);
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(4)]
fn prove_free_list_push_pop() {
    // SAFETY: bound is one 128-byte page with two 32-byte blocks, one chunk
    // header, and a directly initialized free list; no other allocation exists.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let mut chunk = dummy_chunk(0b01, 1);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut buf = PageBuf([0; 128]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<Page<128, 2>>());
        let slot0 = NonNull::new_unchecked(base.add(64).cast::<FreeSlot>());
        let slot1 = NonNull::new_unchecked(base.add(96).cast::<FreeSlot>());
        (*slot0.as_ptr()).next = Some(slot1);
        (*slot1.as_ptr()).next = None;
        page_ptr.as_ptr().write(Page {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: Some(slot0),
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 128,
            used: 0,
            class: 3,
            page_idx: 1,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        heap.partial[3] = Some(page_ptr);
        heap.chunk_count = 1;
        let first = LocalHeap::<128, 2>::alloc_from_page(&raw mut heap, 3, page_ptr);
        let second = LocalHeap::<128, 2>::alloc_from_page(&raw mut heap, 3, page_ptr);
        assert_eq!(first, base.add(64));
        assert_eq!(second, base.add(96));
        assert_eq!((*page_ptr.as_ptr()).used, 2);
        assert!(!(*page_ptr.as_ptr()).listed);
        let swap: bool = kani::any();
        let free_first = if swap { second } else { first };
        let free_second = if swap { first } else { second };
        dealloc_local_with::<128, 2>(&raw mut heap, free_first, page_ptr);
        dealloc_local_with::<128, 2>(&raw mut heap, free_second, page_ptr);
        assert_eq!((*page_ptr.as_ptr()).used, 0);
        assert!((*page_ptr.as_ptr()).listed);
        let expected_head = if swap { slot0 } else { slot1 };
        assert_eq!((*page_ptr.as_ptr()).local_free, Some(expected_head));
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(4)]
fn prove_bump_to_page_end() {
    // SAFETY: bound is one 128-byte page with two 32-byte blocks and one chunk
    // header; the symbolic bit chooses the first or second block offset.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let mut chunk = dummy_chunk(0b01, 1);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut buf = PageBuf([0; 128]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<Page<128, 2>>());
        let high: bool = kani::any();
        let bump = if high { 96 } else { 64 };
        page_ptr.as_ptr().write(Page {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump,
            used: 0,
            class: 3,
            page_idx: 1,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        heap.partial[3] = Some(page_ptr);
        let slot = LocalHeap::<128, 2>::alloc_from_page(&raw mut heap, 3, page_ptr);
        assert_eq!(slot, base.add(bump as usize));
        assert_eq!((*page_ptr.as_ptr()).bump, bump + 32);
        assert_eq!((*page_ptr.as_ptr()).used, 1);
        assert_eq!((*page_ptr.as_ptr()).listed, !high);
        assert_eq!(heap.partial[3].is_some(), !high);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(4)]
fn prove_alloc_class_dispatch() {
    // SAFETY: bound is one 128-byte page with two 8-byte blocks and one chunk
    // header; `partial[0]` is directly initialized before the dispatch call.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let mut chunk = dummy_chunk(0b01, 1);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut buf = PageBuf([0; 128]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<Page<128, 2>>());
        page_ptr.as_ptr().write(Page {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 104,
            used: 0,
            class: 0,
            page_idx: 0,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        heap.partial[0] = Some(page_ptr);
        let slot = LocalHeap::<128, 2>::alloc_class(&raw mut heap, 0, &raw mut heap);
        assert_eq!(slot, base.add(104));
        assert_eq!((*page_ptr.as_ptr()).bump, 112);
        assert_eq!((*page_ptr.as_ptr()).used, 1);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(4)]
fn prove_alloc_from_new_page() {
    // SAFETY: bound is one chunk of two 128-byte pages and one chunk header;
    // the chunk starts with both pages free and is directly linked into a bucket.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let mut buf = ChunkBuf([0; 384]);
        let base = (&raw mut buf.0) as *mut u8;
        let aligned = NonNull::new_unchecked(base);
        let chunk_ptr = NonNull::new_unchecked(base.add(64).cast::<Chunk>());
        chunk_ptr.as_ptr().write(Chunk {
            raw: aligned,
            aligned,
            prev: None,
            next: None,
            free_mask: 0b11,
            free_count: 2,
        });
        heap.avail_chunks[1] = Some(chunk_ptr);
        heap.avail_mask = 0b10;
        heap.chunk_count = 1;
        let slot = LocalHeap::<128, 2>::alloc_from_new_page(&raw mut heap, 0, &raw mut heap);
        assert_eq!(slot, base.add(104));
        assert_eq!((*chunk_ptr.as_ptr()).free_mask, 0b10);
        assert_eq!((*chunk_ptr.as_ptr()).free_count, 1);
        assert_eq!(heap.avail_mask, 0b01);
        assert_eq!(heap.avail_chunks[0], Some(chunk_ptr));
        assert_eq!(heap.partial[0], Some(page_of::<128, 2>(slot)));
        assert_eq!((*page_of::<128, 2>(slot).as_ptr()).used, 1);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_alloc, crate::stub_alloc)]
#[kani::unwind(4)]
fn prove_alloc_chunk_system() {
    // SAFETY: bound is one 128-byte-page chunk requested from the static stub
    // storage; the heap starts empty and receives only that one chunk.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let chunk_ptr = LocalHeap::<128, 2>::alloc_chunk(&raw mut heap).unwrap();
        let chunk = chunk_ptr.as_ptr();
        assert_eq!((*chunk).free_mask, 0b11);
        assert_eq!((*chunk).free_count, 2);
        assert_eq!(heap.chunk_count, 1);
        assert_eq!(heap.avail_mask, 0b10);
        assert_eq!(heap.avail_chunks[1], Some(chunk_ptr));
        assert_eq!((*chunk).raw.as_ptr().addr() % 16, 0);
        assert_eq!((*chunk).aligned.as_ptr().addr() % 128, 0);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(2)]
#[kani::stub(native_alloc::SpinLock::lock, crate::stub_lock)]
fn prove_remote_push_and_drain() {
    // SAFETY: bound is one 128-byte page with one live block and one chunk
    // header; the page owner is the live stack heap and the remote list starts empty.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let mut chunk = dummy_chunk(0b01, 1);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut buf = PageBuf([0; 128]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<Page<128, 2>>());
        let slot = base.add(64);
        page_ptr.as_ptr().write(Page {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 128,
            used: 1,
            class: 3,
            page_idx: 1,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        heap.partial[3] = Some(page_ptr);
        heap.chunk_count = 1;
        dealloc_remote_with::<128, 2>(slot, page_ptr, None);
        assert!((*page_ptr.as_ptr()).in_remote_list);
        assert!((*page_ptr.as_ptr()).remote_free.is_some());
        assert_eq!(heap.remote_pages, Some(page_ptr));
        assert!(heap.has_remote.load(Ordering::Acquire));
        LocalHeap::<128, 2>::drain_remote(&raw mut heap);
        assert!(!(*page_ptr.as_ptr()).in_remote_list);
        assert!((*page_ptr.as_ptr()).remote_free.is_none());
        assert!((*page_ptr.as_ptr()).local_free.is_some());
        assert_eq!((*page_ptr.as_ptr()).used, 0);
        assert_eq!(heap.remote_pages, None);
        assert!(!heap.has_remote.load(Ordering::Acquire));
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_dealloc, crate::stub_dealloc)]
#[kani::unwind(4)]
fn prove_release_empty_page() {
    // SAFETY: bound is one chunk of two 128-byte pages with one page header;
    // the symbolic bit chooses whether the other page is free or allocated.
    unsafe {
        let mut heap = LocalHeap::<128, 2>::new(false);
        let mut chunk = dummy_chunk(0, 0);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut page = Page::<128, 2> {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 64,
            used: 0,
            class: 3,
            page_idx: 1,
            listed: false,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        };
        let page_ptr = NonNull::new_unchecked(&raw mut page);
        let other_free: bool = kani::any();
        if other_free {
            (*chunk_ptr.as_ptr()).free_mask = 0b01;
            (*chunk_ptr.as_ptr()).free_count = 1;
            heap.avail_chunks[0] = Some(chunk_ptr);
            heap.avail_mask = 0b01;
        } else {
            (*chunk_ptr.as_ptr()).free_mask = 0;
            (*chunk_ptr.as_ptr()).free_count = 0;
            heap.full_chunks = Some(chunk_ptr);
        }
        heap.chunk_count = 1;
        LocalHeap::<128, 2>::release_page(&raw mut heap, page_ptr);
        if other_free {
            assert_eq!((*chunk_ptr.as_ptr()).free_mask, 0b11);
            assert_eq!(heap.chunk_count, 0);
            assert_eq!(heap.avail_mask, 0);
            assert_eq!(heap.avail_chunks[0], None);
        } else {
            assert_eq!((*chunk_ptr.as_ptr()).free_mask, 0b10);
            assert_eq!((*chunk_ptr.as_ptr()).free_count, 1);
            assert_eq!(heap.chunk_count, 1);
            assert_eq!(heap.full_chunks, None);
            assert_eq!(heap.avail_chunks[0], Some(chunk_ptr));
            assert_eq!(heap.avail_mask, 0b01);
        }
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(2)]
fn prove_should_release_empty_policy() {
    // SAFETY: bound is one stack heap and one stack page header with symbolic
    // list links and counts; `should_release_empty` only reads header fields.
    unsafe {
        let is_global: bool = kani::any();
        let has_prev: bool = kani::any();
        let has_next: bool = kani::any();
        let used: u16 = kani::any();
        let chunk_count: usize = kani::any();
        kani::assume(chunk_count <= 3);
        let mut heap = LocalHeap::<128, 2>::new(is_global);
        heap.chunk_count = chunk_count;
        let mut chunk = dummy_chunk(0b01, 1);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut sibling = Page::<128, 2> {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 64,
            used: 1,
            class: 0,
            page_idx: 0,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        };
        let sib_ptr = NonNull::new_unchecked(&raw mut sibling);
        let mut page = Page::<128, 2> {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: has_prev.then_some(sib_ptr),
            next: has_next.then_some(sib_ptr),
            chunk: chunk_ptr,
            bump: 64,
            used,
            class: 0,
            page_idx: 1,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        };
        let got = LocalHeap::<128, 2>::should_release_empty(&raw mut heap, &raw mut page);
        let expected = used == 0 && (is_global || has_prev || has_next || chunk_count > 1);
        assert_eq!(got, expected);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_dealloc, crate::stub_dealloc)]
#[kani::stub(native_alloc::SpinLock::lock, crate::stub_lock)]
#[kani::unwind(3)]
fn prove_abandon_heap_empty() {
    // SAFETY: bound is an empty 128-byte, 2-page heap with no chunks or remote
    // pages; abandoning it only frees the stack heap through the stub.
    unsafe {
        STUB_DEALLOCS = 0;
        let mut heap = LocalHeap::<128, 2>::new(false);
        abandon_heap::<128, 2>(&raw mut heap);
        assert_eq!(STUB_DEALLOCS, 1);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_dealloc, crate::stub_dealloc)]
#[kani::stub(native_alloc::SpinLock::lock, crate::stub_lock)]
#[kani::unwind(3)]
fn prove_abandon_chunk_and_abandoned_free() {
    // SAFETY: bound is one chunk of two 128-byte pages with two headers and one
    // live slot; system deallocation is stubbed and the chunk list is one node.
    unsafe {
        STUB_DEALLOCS = 0;
        let mut buf = ChunkBuf([0; 384]);
        let base = (&raw mut buf.0) as *mut u8;
        let aligned = NonNull::new_unchecked(base);
        let chunk_ptr = NonNull::new_unchecked(base.add(64).cast::<Chunk>());
        let page0 = NonNull::new_unchecked(base.cast::<Page<128, 2>>());
        let page1 = NonNull::new_unchecked(base.add(128).cast::<Page<128, 2>>());
        let live_slot = base.add(192);
        page0.as_ptr().write(Page {
            owner: AtomicPtr::new(without_provenance_mut(9)),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 128,
            used: 0,
            class: 3,
            page_idx: 0,
            listed: false,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        page1.as_ptr().write(Page {
            owner: AtomicPtr::new(without_provenance_mut(9)),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 192,
            used: 1,
            class: 3,
            page_idx: 1,
            listed: false,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        chunk_ptr.as_ptr().write(Chunk {
            raw: aligned,
            aligned,
            prev: None,
            next: None,
            free_mask: 0,
            free_count: 0,
        });
        abandon_chunk_list::<128, 2>(Some(chunk_ptr));
        assert_eq!((*chunk_ptr.as_ptr()).free_mask, 0b01);
        assert_eq!((*page1.as_ptr()).owner.load(Ordering::Acquire).addr(), 1);
        dealloc_remote_with::<128, 2>(live_slot, page1, None);
        assert_eq!((*page1.as_ptr()).used, 0);
        assert_eq!((*chunk_ptr.as_ptr()).free_mask, 0b11);
        assert_eq!(STUB_DEALLOCS, 1);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_dealloc, crate::stub_dealloc)]
#[kani::stub(native_alloc::SpinLock::lock, crate::stub_lock)]
#[kani::unwind(4)]
fn prove_global_owner_remote_free() {
    // SAFETY: bound is one 128-byte page with one live block and one chunk;
    // the tiny stack heap is marked global and owns the page.
    unsafe {
        let mut global_heap = LocalHeap::<128, 2>::new(true);
        let mut chunk = dummy_chunk(0b01, 1);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut buf = PageBuf([0; 128]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<Page<128, 2>>());
        let slot = base.add(64);
        page_ptr.as_ptr().write(Page {
            owner: AtomicPtr::new(without_provenance_mut(GLOBAL_OWNER_ADDR)),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: 128,
            used: 1,
            class: 3,
            page_idx: 1,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        global_heap.partial[3] = Some(page_ptr);
        global_heap.avail_chunks[0] = Some(chunk_ptr);
        global_heap.avail_mask = 0b01;
        global_heap.chunk_count = 1;
        dealloc_remote_with::<128, 2>(slot, page_ptr, Some(&raw mut global_heap));
        assert_eq!((*page_ptr.as_ptr()).used, 0);
        assert!((*page_ptr.as_ptr()).local_free.is_some());
        assert_eq!((*chunk_ptr.as_ptr()).free_mask, 0b11);
        assert_eq!(global_heap.chunk_count, 0);
        assert_eq!(global_heap.avail_mask, 0);
        assert_eq!(global_heap.partial[3], None);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::SpinLock::lock, crate::stub_lock)]
#[kani::stub(
    native_alloc::LocalHeap::<512, 7>::alloc_class,
    crate::stub_alloc_class_global
)]
#[kani::unwind(2)]
fn prove_global_heap_alloc() {
    // SAFETY: alloc_global locks the remote lock and calls the global heap's
    // class allocator with GLOBAL_OWNER; the class allocator is stubbed.
    unsafe {
        let slot = alloc_global(TOP_CLASS);
        assert_eq!(slot, (&raw mut LARGE_STORAGE.0) as *mut u8);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(
    native_alloc::dealloc_remote_with::<512, 7>,
    crate::stub_dealloc_remote_with_prod
)]
#[kani::unwind(2)]
fn prove_dealloc_remote_wrapper() {
    // SAFETY: the wrapper masks a slot to its page and calls the generic remote
    // free with the live global heap; the generic function is stubbed.
    unsafe {
        let mut buf = Page512Buf([0; 512]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<ProdPage>());
        let slot = base.add(page0_header::<PAGE, CHUNK_PAGES>());
        dealloc_remote(slot, page_ptr);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_alloc, crate::stub_alloc_heap)]
#[kani::stub(native_alloc::system_dealloc, crate::stub_dealloc)]
#[kani::stub(native_alloc::register_heap_dtor, crate::stub_register_dtor)]
#[kani::stub(native_alloc::alloc_global, crate::stub_alloc_global)]
#[kani::stub(
    native_alloc::LocalHeap::<512, 7>::alloc_class,
    crate::stub_alloc_class_local
)]
#[kani::unwind(2)]
fn prove_alloc_slow() {
    // SAFETY: bound is one production heap allocation from the static stub and
    // one stubbed class allocation; the sentinel branch is also exercised.
    unsafe {
        let old = FAST_HEAP.get();
        let sentinel: bool = kani::any();
        if sentinel {
            FAST_HEAP.set(INITING);
        }
        let slot = alloc_slow(TOP_CLASS);
        if FAST_HEAP.get().addr() == INITING_ADDR {
            assert_eq!(slot, (&raw mut LARGE_STORAGE.0) as *mut u8);
        } else if slot.is_null() {
            assert_eq!(FAST_HEAP.get().addr(), 0);
        } else {
            assert_eq!(slot, (&raw mut LARGE_STORAGE.0) as *mut u8);
            assert_eq!(FAST_HEAP.get().addr() % 8, 0);
        }
        FAST_HEAP.set(old);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::alloc_slow, crate::stub_alloc_slow_alloc)]
#[kani::unwind(2)]
fn prove_small_alloc_method() {
    // SAFETY: SmallAlloc::alloc routes a small layout to the stubbed class
    // allocator and returns its writable block without touching TLS state.
    unsafe {
        let layout = Layout::from_size_align(8, 8).unwrap();
        let slot = SmallAlloc.alloc(layout);
        assert_eq!(slot, (&raw mut LARGE_STORAGE.0) as *mut u8);
        slot.write(0x5a);
        assert_eq!(slot.read(), 0x5a);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(4)]
fn prove_small_dealloc_method() {
    // SAFETY: bound is one production page with one live 96-byte slot and one
    // chunk; the thread-local heap is set to the stack heap for the call.
    unsafe {
        let old = FAST_HEAP.get();
        let mut heap = LocalHeap::<PAGE, CHUNK_PAGES>::new(false);
        let mut chunk = dummy_chunk(0x7e, 6);
        let chunk_ptr = NonNull::new_unchecked(&raw mut chunk);
        let mut buf = Page512Buf([0; 512]);
        let base = (&raw mut buf.0) as *mut u8;
        let page_ptr = NonNull::new_unchecked(base.cast::<ProdPage>());
        let slot = base.add(page0_header::<PAGE, CHUNK_PAGES>());
        page_ptr.as_ptr().write(Page {
            owner: AtomicPtr::new(&raw mut heap),
            local_free: None,
            prev: None,
            next: None,
            chunk: chunk_ptr,
            bump: (page0_header::<PAGE, CHUNK_PAGES>() + MAX_SMALL) as u16,
            used: 1,
            class: TOP_CLASS as u8,
            page_idx: 0,
            listed: true,
            in_remote_list: false,
            remote_free: None,
            remote_next: None,
        });
        heap.partial[TOP_CLASS] = Some(page_ptr);
        heap.chunk_count = 1;
        FAST_HEAP.set(&raw mut heap);
        SmallAlloc.dealloc(slot, Layout::from_size_align(MAX_SMALL, 8).unwrap());
        assert_eq!((*page_ptr.as_ptr()).used, 0);
        assert!((*page_ptr.as_ptr()).local_free.is_some());
        FAST_HEAP.set(old);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::alloc_slow, crate::stub_alloc_slow_zeroed)]
#[kani::unwind(2)]
fn prove_small_alloc_zeroed_method() {
    // SAFETY: the class allocator is stubbed to a writable static block, and
    // the harness checks every byte of the eight-byte zeroing.
    unsafe {
        let layout = Layout::from_size_align(8, 8).unwrap();
        let base = (&raw mut LARGE_STORAGE.0) as *mut u8;
        base.write_bytes(0xff, 8);
        let slot = SmallAlloc.alloc_zeroed(layout);
        assert_eq!(slot, base);
        assert_eq!(slot.read(), 0);
        assert_eq!(slot.add(1).read(), 0);
        assert_eq!(slot.add(2).read(), 0);
        assert_eq!(slot.add(3).read(), 0);
        assert_eq!(slot.add(4).read(), 0);
        assert_eq!(slot.add(5).read(), 0);
        assert_eq!(slot.add(6).read(), 0);
        assert_eq!(slot.add(7).read(), 0);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(
    <native_alloc::SmallAlloc as core::alloc::GlobalAlloc>::alloc,
    crate::stub_small_alloc_realloc
)]
#[kani::stub(
    <native_alloc::SmallAlloc as core::alloc::GlobalAlloc>::dealloc,
    crate::stub_small_dealloc_realloc
)]
#[kani::stub(native_alloc::system_realloc, crate::stub_realloc)]
#[kani::unwind(2)]
fn prove_small_realloc_method() {
    // SAFETY: the allocation and deallocation parts are stubbed to static
    // buffers; the harness checks copy lengths and all four realloc branches.
    unsafe {
        let src = (&raw mut LARGE_STORAGE.0) as *mut u8;
        let dst = (&raw mut DST_STORAGE.0) as *mut u8;
        let small = Layout::from_size_align(8, 8).unwrap();
        let large = Layout::from_size_align(512, 8).unwrap();
        src.write_bytes(0x2a, 8);
        let same = SmallAlloc.realloc(src, small, 8);
        assert_eq!(same, src);
        dst.write_bytes(0xee, 16);
        let grown = SmallAlloc.realloc(src, small, 512);
        assert_eq!(grown, dst);
        assert_eq!(dst.add(0).read(), 0x2a);
        assert_eq!(dst.add(1).read(), 0x2a);
        assert_eq!(dst.add(2).read(), 0x2a);
        assert_eq!(dst.add(3).read(), 0x2a);
        assert_eq!(dst.add(4).read(), 0x2a);
        assert_eq!(dst.add(5).read(), 0x2a);
        assert_eq!(dst.add(6).read(), 0x2a);
        assert_eq!(dst.add(7).read(), 0x2a);
        assert_eq!(dst.add(8).read(), 0xee);
        src.write_bytes(0x33, 512);
        dst.write_bytes(0xdd, 16);
        let shrunk = SmallAlloc.realloc(src, large, 8);
        assert_eq!(shrunk, dst);
        assert_eq!(dst.add(0).read(), 0x33);
        assert_eq!(dst.add(1).read(), 0x33);
        assert_eq!(dst.add(2).read(), 0x33);
        assert_eq!(dst.add(3).read(), 0x33);
        assert_eq!(dst.add(4).read(), 0x33);
        assert_eq!(dst.add(5).read(), 0x33);
        assert_eq!(dst.add(6).read(), 0x33);
        assert_eq!(dst.add(7).read(), 0x33);
        assert_eq!(dst.add(8).read(), 0xdd);
        let unchanged = SmallAlloc.realloc(src, large, 1024);
        assert_eq!(unchanged, src);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::stub(native_alloc::system_dealloc, crate::stub_dealloc)]
#[kani::unwind(10)]
fn prove_heap_dtor_drop() {
    // SAFETY: bound is an empty production heap on the stack; the destructor
    // marks the thread-local heap destroyed and frees through the stub.
    unsafe {
        let old = FAST_HEAP.get();
        let mut heap = LocalHeap::<PAGE, CHUNK_PAGES>::new(false);
        let dtor = HeapDtor(Cell::new(&raw mut heap));
        drop(dtor);
        assert_eq!(FAST_HEAP.get().addr(), DESTROYED_ADDR);
        FAST_HEAP.set(old);
    }
}

#[kani::proof]
#[kani::solver(cadical)]
#[kani::unwind(2)]
fn prove_system_wrappers() {
    // SAFETY: bound is one small and one medium system allocation; each pointer
    // is freed with the layout used to allocate it.
    unsafe {
        let small = Layout::from_size_align(8, 8).unwrap();
        let ptr = system_alloc(small);
        assert!(!ptr.is_null());
        ptr.write(0x11);
        assert_eq!(ptr.read(), 0x11);
        system_dealloc(ptr, small);

        let medium = Layout::from_size_align(16, 8).unwrap();
        let zero = system_alloc_zeroed(medium);
        assert!(!zero.is_null());
        assert_eq!(zero.read(), 0);
        assert_eq!(zero.add(15).read(), 0);
        system_dealloc(zero, medium);

        let grown = Layout::from_size_align(32, 8).unwrap();
        let old = system_alloc(medium);
        assert!(!old.is_null());
        old.write(0x22);
        let resized = system_realloc(old, medium, 32);
        assert!(!resized.is_null());
        assert_eq!(resized.read(), 0x22);
        system_dealloc(resized, grown);
    }
}
