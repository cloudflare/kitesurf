// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![allow(dead_code, unused_imports, unused_variables)]

mod slab_vec;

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

pub mod string {
    use crate::value::StringId;

    #[derive(Default)]
    pub struct StringArena;

    impl StringArena {
        pub fn raw_id(id: StringId) -> Option<u32> {
            id.is_gc_managed().then_some(id.0)
        }

        pub fn get(&self, _id: StringId) -> Option<&()> {
            None
        }
    }
}

// Bind real slab header, class, liveness, and page-reuse items with stack-backed Vec.
// Removing dynamic Vec reallocations keeps page-recycling and mutant proofs fast in CBMC.
#[path = "../../src/heap"]
pub mod heap {
    use crate::slab_vec::{CellVec, Vec};
    use crate::slab_vec_lit as vec;
    use crate::value::{BigIntId, DEAD_POISON_BITS, ElementsId, ObjectId, ShapeId, SymbolId, Value};

    pub(crate) mod bits {
        include!(env!("WIND_BITS_SRC"));
    }

    pub mod budget;

    pub(crate) mod header {
        include!(env!("WIND_HEADER_SRC"));
    }

    pub use header::{
        FLAG_CALLABLE, FLAG_CTOR, FLAG_DYNAMIC_CTOR, FLAG_ERROR, FLAG_EXOTIC, FLAG_EXTENSIBLE,
        FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, FLAG_TRACE, ObjHeader, ObjectKind,
    };
    pub(crate) use header::{FLAG_CLEAN, FLAG_INLINE_UPVALS, FLAG_SHARED_ELEMENTS, FLAG_VAR_OBJECT};

    pub struct ElementsArena;

    impl ElementsArena {
        pub(crate) fn free_owner(&mut self, _id: ElementsId) {}
    }

    pub(crate) mod upval_slab {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub struct UpvalListId(u32);

        impl UpvalListId {
            pub fn from_raw(raw: u32) -> Option<Self> {
                (raw != 0).then_some(Self(raw))
            }
        }

        pub struct UpvalSlab;

        impl UpvalSlab {
            pub(crate) fn free(&mut self, _id: UpvalListId) {}
        }
    }

    pub use upval_slab::UpvalListId;

    include!(env!("WIND_SLAB_HEAP_SRC"));

    pub struct Heap {
        pub(crate) cells: CellVec<[u64; 2]>,
        pub(crate) marks: bits::BitSet,
        pub(crate) page_class: Vec<u8>,
        pub(crate) free_heads: [u32; SLAB_CLASSES],
        pub(crate) bump_next: [u32; SLAB_CLASSES],
        pub(crate) bump_end: [u32; SLAB_CLASSES],
        pub(crate) pages: pages::Pages,
        pub(crate) elements: ElementsArena,
        pub(crate) upval_lists: upval_slab::UpvalSlab,
        pub(crate) strings: crate::string::StringArena,
        pub(crate) allocs_since_gc: [u32; SLAB_CLASSES],
        pub(crate) live_bytes: usize,
        pub(crate) alloc_count: u64,
        pub(crate) freed_count: u64,
        pub(crate) unswept: Option<()>,
    }

    impl Heap {
        pub(crate) fn new_slab() -> Self {
            Self {
                cells: vec![[0u64; 2]; PAGE_GRANULES as usize],
                marks: bits::BitSet::default(),
                page_class: vec![PAGE_RESERVED],
                free_heads: [0; SLAB_CLASSES],
                bump_next: [0; SLAB_CLASSES],
                bump_end: [0; SLAB_CLASSES],
                pages: pages::Pages::default(),
                elements: ElementsArena,
                upval_lists: upval_slab::UpvalSlab,
                strings: crate::string::StringArena,
                allocs_since_gc: [0; SLAB_CLASSES],
                live_bytes: 0,
                alloc_count: 0,
                freed_count: 0,
                unswept: None,
            }
        }

        pub(crate) fn new_slab_with_page(class: SlabClass, init_marks: bool) -> Self {
            let mut heap = Self {
                cells: vec![[0u64; 2]; 2 * PAGE_GRANULES as usize],
                marks: bits::BitSet::default(),
                page_class: vec![PAGE_RESERVED, class as u8],
                free_heads: [0; SLAB_CLASSES],
                bump_next: [0; SLAB_CLASSES],
                bump_end: [0; SLAB_CLASSES],
                pages: pages::Pages::default(),
                elements: ElementsArena,
                upval_lists: upval_slab::UpvalSlab,
                strings: crate::string::StringArena,
                allocs_since_gc: [0; SLAB_CLASSES],
                live_bytes: 0,
                alloc_count: 0,
                freed_count: 0,
                unswept: None,
            };
            if init_marks {
                heap.marks.resize(2 * PAGE_GRANULES as usize);
            }
            heap
        }

        pub(crate) fn write_word(&mut self, granule: u32, word: u32, value: u64) {
            self.set_word(granule, word, value);
        }

        pub(crate) fn is_condemned(&self, _id: ObjectId) -> bool {
            false
        }

        pub(crate) fn ask_for_look(&mut self) {}

        pub(crate) fn ensure_arena_room(&mut self) {}

        pub(crate) fn reserve_granules(&mut self, _extra: usize) {}

        pub(crate) fn sweep_for_page(&mut self, _class: SlabClass) -> bool {
            false
        }

        pub(crate) fn sweep_empty_unswept_page(&mut self) {}

        pub fn symbol(&self, _id: SymbolId) -> Option<&()> {
            None
        }

        pub fn bigint(&self, _id: BigIntId) -> Option<&()> {
            None
        }
    }

    pub(crate) mod pages {
        use super::bits::take_highest;
        use super::{
            ElementsArena, FLAG_CLEAN, FLAG_EXOTIC, FLAG_INLINE_UPVALS, FLAG_SHARED_ELEMENTS,
            FLAG_TRACE, GRANULE_BYTES, Heap, ObjHeader, ObjectKind, PAGE_GRANULES, PAGE_SHIFT,
            SLAB_CLASSES, SlabClass, UpvalListId, checked_next_page_end, max_granules,
            upval_slab::UpvalSlab,
        };
        use crate::slab_vec::Vec;
        use crate::value::{DEAD_POISON_BITS, ElementsId, ObjectId, ShapeId, Value};

        include!(env!("WIND_SLAB_PAGES_SRC"));

        impl Heap {
            pub(crate) fn mark_page_empty_if_unmarked(
                &mut self,
                page: u32,
                prev_class: u8,
            ) -> bool {
                if !self.page_has_no_marks(page) {
                    return false;
                }
                self.push_empty_page(page, prev_class);
                true
            }
        }
    }
}

pub mod gc {
    pub mod mark {
        use crate::heap::{FLAG_CLEAN, Heap, ObjectKind, PAGE_GRANULES, PAGE_SHIFT, SlabClass};
        use crate::string::StringArena;
        use crate::value::{ObjectId, StringId, Value};

        include!(env!("WIND_MARK_SRC"));

        pub mod proof {
            include!("slab_mark_harnesses.inc.rs");
        }
    }
}

#[allow(dead_code)]
fn main() {}
