// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![allow(dead_code, unused_imports, unused_variables)]

extern crate alloc;

#[path = "../../src/value.rs"]
pub mod value;

pub mod host {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct HostHandle(u32);

    impl HostHandle {
        pub const fn new(raw: u32) -> Self {
            Self(raw)
        }
    }
}

pub mod shape {
    impl crate::value::ShapeId {
        pub const EMPTY: Self = Self(0);
    }
}

// Verify real class_of_granule against exact 1024-granule production constants.
// Uses a minimal Heap struct so CBMC checks all 25 class pairs in a few seconds.
#[path = "../../src/heap"]
pub mod heap {
    use alloc::vec;
    use alloc::vec::Vec;
    use crate::value::{ElementsId, ObjectId, ShapeId, Value};

    pub(crate) mod header {
        include!(env!("WIND_HEADER_SRC"));
    }

    pub use header::{FLAG_EXTENSIBLE, ObjHeader, ObjectKind};
    pub(crate) use header::FLAG_CLEAN;

    include!(env!("WIND_SLAB_HEAP_SRC"));

    pub struct Heap {
        pub(crate) cells: Vec<[u64; 2]>,
        pub(crate) page_class: Vec<u8>,
        pub(crate) allocs_since_gc: [u32; SLAB_CLASSES],
        pub(crate) live_bytes: usize,
        pub(crate) alloc_count: u64,
    }

    impl Heap {
        pub(crate) fn new_two_page(class: SlabClass) -> Self {
            Self {
                cells: vec![[0u64; 2]; 2 * PAGE_GRANULES as usize],
                page_class: vec![PAGE_RESERVED, class as u8],
                allocs_since_gc: [0; SLAB_CLASSES],
                live_bytes: 0,
                alloc_count: 0,
            }
        }

        pub(crate) fn is_condemned(&self, _id: ObjectId) -> bool {
            false
        }

        pub(super) fn take_granule(&mut self, _class: SlabClass) -> u32 {
            PAGE_GRANULES
        }
    }

    pub mod proof {
        use super::{Heap, PAGE_GRANULES, SlabClass};

        #[kani::proof]
        #[kani::unwind(6)]
        fn prove_slab_class_alignment_1024() {
            let old_class_u8: u8 = kani::any();
            let new_class_u8: u8 = kani::any();
            kani::assume(old_class_u8 < 5 && new_class_u8 < 5);
            let old_class = SlabClass::from_u8(old_class_u8).unwrap();
            let new_class = SlabClass::from_u8(new_class_u8).unwrap();
            let new_stride = new_class.granules_per_cell();
            let old_stride = old_class.granules_per_cell();

            let mut heap = Heap::new_two_page(new_class);
            let live_offset: u32 = kani::any();
            kani::assume(live_offset <= PAGE_GRANULES - new_stride);
            kani::assume(live_offset.is_multiple_of(new_stride));
            let live_raw = PAGE_GRANULES + live_offset;

            let cand: u32 = kani::any();
            kani::assume(cand < 2 * PAGE_GRANULES + 16);
            let got = heap.class_of_granule(cand);

            if cand < PAGE_GRANULES || cand >= 2 * PAGE_GRANULES {
                assert_eq!(got, None, "reserved or out-of-bounds granule accepted");
            } else if cand == live_raw {
                assert_eq!(got, Some(new_class), "aligned live start rejected");
            } else if cand > live_raw && cand < live_raw + new_stride {
                assert_eq!(got, None, "interior granule of live cell accepted");
            }

            heap.page_class[1] = 0xFD;
            assert_eq!(
                heap.class_of_granule(cand),
                None,
                "PAGE_EMPTY granule accepted"
            );

            let stale_in_interior = cand > live_raw
                && cand < live_raw + new_stride
                && (cand - PAGE_GRANULES).is_multiple_of(old_stride);
            kani::cover!(
                old_class == SlabClass::Class0
                    && new_class == SlabClass::Class2
                    && cand == live_raw + 2
                    && stale_in_interior,
                "stale Class0 interior granule rejected on 1024-granule page"
            );
            kani::cover!(
                old_class == SlabClass::Class1
                    && new_class == SlabClass::Class4
                    && stale_in_interior,
                "stale Class1 interior granule rejected on 1024-granule page"
            );
            kani::cover!(
                cand == live_raw,
                "aligned live start accepted on 1024-granule page"
            );
        }
    }
}

#[allow(dead_code)]
fn main() {}
