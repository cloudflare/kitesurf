// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-byte-granule object slab, typed data arenas, and the owning `Heap`.

pub(crate) mod accounting;
pub(crate) mod arena;
pub(crate) mod bits;
pub mod data;
mod clone;
mod elements;
pub(crate) mod external;
pub(crate) mod literal_sites;
mod ordered;
mod outside;
mod pace;
mod pages;
mod parts;
pub mod promise;
pub(crate) mod room;
mod trace;
mod trim;
#[cfg(test)]
mod tests;

pub use arena::{Arena, ArenaMut, ArenaMutFixed, BufferBytes};
pub use data::{
    ArgumentsData, ArrayBufferData, ClosureData, CompiledHandle, FinalizationRegistration,
    FinalizationRegistryData, GeneratorData, GeneratorState, ProxyData, RegExpData, StackFrame,
    StackTraceData, SymbolData, TypedArrayData, UpvalueCell, WeakMapData, WeakRefData, WeakSetData,
};
pub(crate) use data::{RegExpLookups, RegExpProtocol};
pub use elements::{ElementsArena, ElementsKind, SparseElements};
pub(crate) use ordered::{Entry, MapData, OrderedTable, SetData};
pub(crate) use promise::{
    AsyncQueue, AsyncRequest, AsyncStage, AsyncState, CombinatorKind, Completion, ElementOutcome,
    NativeSlots, Phase, Reaction, ReactionTarget,
};
pub use promise::{PromiseData, PromiseState};
pub use room::{
    CELL_TABLE, cell_table_hint, clear_cell_table_hint, set_room_request, set_zeroed_bytes_alloc,
    take_room_request,
};
pub(crate) use room::try_alloc_zeroed_bytes;
pub(crate) use trace::{Edges, Trace};
pub(crate) use trim::{trim_list, trim_map};
pub(crate) use literal_sites::NEW_OBJECT_LEARN;

use crate::bigint::BigInt;
use rustc_hash::FxHashMap;

use crate::atom::Atom;
use crate::gc::RootStack;
use crate::host::{HostHandle, HostHooks};
use crate::shape::{DictObject, ShapeTable};
use crate::string::StringArena;
#[cfg(test)]
use room::growth;
use crate::value::{
    BigIntId, DictId, ElementsId, ObjectId, ShapeId, StringId, SymbolId, UpvalId, Value,
};

/// Bytes in one 16-byte memory granule.
pub const GRANULE_BYTES: usize = 16;
/// Granules in one homogeneous 16 KiB slab page.
pub const PAGE_GRANULES: u32 = 1024;
/// Bit shift converting a granule index into a page index.
pub const PAGE_SHIFT: u32 = 10;
/// Sentinel class for the reserved page zero.
const PAGE_RESERVED: u8 = 0xFF;
/// Minimum GC trigger threshold.
pub const MIN_GC_THRESHOLD: usize = 512 * 1024;

/// Object size class selecting a homogeneous slab page layout.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum SlabClass {
    /// 32 B cell, zero inline slots.
    Class0 = 0,
    /// 48 B cell, two inline slots.
    Class1 = 1,
    /// 64 B cell, four inline slots.
    Class2 = 2,
    /// 96 B cell, eight inline slots.
    Class3 = 3,
}

impl SlabClass {
    /// Returns the class index `0..=3`.
    #[inline(always)]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Returns the granule stride of one cell.
    #[inline(always)]
    pub const fn granules_per_cell(self) -> u32 {
        match self {
            Self::Class0 => 2,
            Self::Class1 => 3,
            Self::Class2 => 4,
            Self::Class3 => 6,
        }
    }

    /// Returns the cell size in bytes.
    #[inline(always)]
    pub const fn cell_bytes(self) -> u32 {
        self.granules_per_cell() * GRANULE_BYTES as u32
    }

    /// Returns the number of inline `Value` slots in the cell.
    #[inline(always)]
    pub const fn inline_slots(self) -> u8 {
        match self {
            Self::Class0 => 0,
            Self::Class1 => 2,
            Self::Class2 => 4,
            Self::Class3 => 8,
        }
    }

    /// Selects the smallest class that holds `prop_count` inline properties.
    #[inline]
    pub const fn for_prop_count(prop_count: u16) -> Self {
        match prop_count {
            0 => Self::Class0,
            1..=2 => Self::Class1,
            3..=4 => Self::Class2,
            _ => Self::Class3,
        }
    }

    /// Converts a page class byte back into a slab class.
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Class0),
            1 => Some(Self::Class1),
            2 => Some(Self::Class2),
            3 => Some(Self::Class3),
            _ => None,
        }
    }
}

/// Header flag: object is extensible.
pub const FLAG_EXTENSIBLE: u16 = 1 << 0;
/// Header flag: object is frozen.
pub const FLAG_FROZEN: u16 = 1 << 1;
/// Header flag: object is sealed.
pub const FLAG_SEALED: u16 = 1 << 2;
/// Header flag: the object is old and was not written to since the last collection. `ObjHeader`
/// never shows it, because copies of a header are written to other objects and much later.
pub(crate) const FLAG_CLEAN: u16 = 1 << 3;
/// Header flag: object is callable.
pub const FLAG_CALLABLE: u16 = 1 << 4;
/// Header flag: object is a constructor.
pub const FLAG_CTOR: u16 = 1 << 5;
/// Header flag: object has exotic behavior.
pub const FLAG_EXOTIC: u16 = 1 << 6;
/// Header flag: object can appear on a prototype chain.
pub const FLAG_IS_PROTO: u16 = 1 << 7;
/// Header flag: object carries one of the hidden stack-trace slots.
pub const FLAG_TRACE: u16 = 1 << 9;
/// Header flag: object is an ECMAScript Error instance.
pub const FLAG_ERROR: u16 = 1 << 10;
/// Header flag on `ObjectKind::Ordinary`: internal direct-eval variable object.
/// Pairs with `ObjectKind::Ordinary` because bit 11 is `VIEW_TRACKING` on typed arrays.
pub(crate) const FLAG_VAR_OBJECT: u16 = 1 << 11;
/// Header flag on `ObjectKind::Array`: `elements` is shared with `payload`'s owner array.
/// Every write must copy the buffer, clear this bit and zero `payload` before mutating.
pub(crate) const FLAG_SHARED_ELEMENTS: u16 = 1 << 12;
/// Header flag: dynamic function constructor that reads `newTarget.prototype` itself.
pub const FLAG_DYNAMIC_CTOR: u16 = 1 << 15;

/// Kind-specific object behavior stored in `ObjHeader::kind`.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ObjectKind {
    /// Unallocated or swept cell; discriminant zero matches zeroed pages.
    Free = 0,
    /// Ordinary object.
    Ordinary,
    /// Dense or sparse array.
    Array,
    /// JS closure.
    Closure,
    /// Native builtin function.
    NativeFn,
    /// Bound function wrapper.
    BoundFn,
    /// Native V8 host object or function.
    Host,
    /// JS `Proxy` exotic object.
    Proxy,
    /// `Date` instance.
    Date,
    /// `RegExp` instance.
    RegExp,
    /// `Map` instance.
    Map,
    /// `Set` instance.
    Set,
    /// `WeakMap` instance.
    WeakMap,
    /// `WeakSet` instance.
    WeakSet,
    /// `WeakRef` instance.
    WeakRef,
    /// `FinalizationRegistry` instance.
    FinalizationRegistry,
    /// `Promise` instance.
    Promise,
    /// Generator or async generator instance.
    Generator,
    /// `ArrayBuffer` instance.
    ArrayBuffer,
    /// `TypedArray` or `DataView` instance.
    TypedArray,
    /// Mapped `arguments` object with parameter cells.
    Arguments,
    /// `String` object that has not stored its characters as properties.
    BoxedString,
    /// Embedder DOM node wrapper.
    DomNode = 22,
}

impl ObjectKind {
    /// Returns the one-byte discriminant.
    #[inline(always)]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Returns `true` for kinds with ordinary property semantics.
    #[inline(always)]
    pub const fn is_ordinary_like(self) -> bool {
        matches!(self, Self::Ordinary | Self::DomNode)
    }

    /// Decodes a kind byte, mapping unknown values to `Free`.
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Ordinary,
            2 => Self::Array,
            3 => Self::Closure,
            4 => Self::NativeFn,
            5 => Self::BoundFn,
            6 => Self::Host,
            7 => Self::Proxy,
            8 => Self::Date,
            9 => Self::RegExp,
            10 => Self::Map,
            11 => Self::Set,
            12 => Self::WeakMap,
            13 => Self::WeakSet,
            14 => Self::WeakRef,
            15 => Self::FinalizationRegistry,
            16 => Self::Promise,
            17 => Self::Generator,
            18 => Self::ArrayBuffer,
            19 => Self::TypedArray,
            20 => Self::Arguments,
            21 => Self::BoxedString,
            22 => Self::DomNode,
            _ => Self::Free,
        }
    }
}

/// Fixed 32-byte object header stored in the first two granules of a cell.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ObjHeader {
    /// Hidden class; reserved sentinels select host, proxy, and dict paths.
    pub shape: ShapeId,
    /// `[[Prototype]]`; `None` is `null`.
    pub proto: Option<ObjectId>,
    /// Indexed elements storage; `None` allocates nothing.
    pub elements: Option<ElementsId>,
    /// `OverflowId` of the values outside the cell, or a dictionary id when the shape is `DICT`.
    /// An object keeps its buffer when it loses properties, so this can be set without need.
    pub aux: u32,
    /// Kind-specific inline payload (host handle, closure slot, or `Date` bits).
    pub payload: u64,
    /// `FLAG_*` attribute bits.
    pub flags: u16,
    /// Kind-specific behavior.
    pub kind: ObjectKind,
    /// Inline property slot capacity (`0`, `2`, `4`, or `8`).
    pub inline_cap: u8,
    /// Secondary kind-specific field.
    pub aux_u32: u32,
}

const _: () = assert!(core::mem::size_of::<ObjHeader>() == 32);

impl ObjHeader {
    /// Builds an extensible header of `kind` with no properties or elements.
    pub const fn new(kind: ObjectKind) -> Self {
        Self {
            shape: ShapeId::EMPTY,
            proto: None,
            elements: None,
            aux: 0,
            payload: 0,
            flags: FLAG_EXTENSIBLE,
            kind,
            inline_cap: 0,
            aux_u32: 0,
        }
    }

    /// Returns `true` when the object is extensible.
    #[inline(always)]
    pub const fn is_extensible(&self) -> bool {
        self.flags & FLAG_EXTENSIBLE != 0
    }

    /// Returns the native host handle stored in `payload`.
    #[inline(always)]
    pub const fn host_handle(&self) -> HostHandle {
        HostHandle::new(self.payload as u32)
    }
}

/// Owning heap: object slab, element/property arenas, strings, shapes, and GC roots.
pub struct Heap {
    id: u64,
    pub(crate) cells: Vec<[u64; 2]>,
    /// The objects that the last collection reached. Those are old, and all others are young.
    /// One that was written to since then is still old, but also in `written`.
    pub(crate) marks: bits::BitSet,
    pub(crate) written: Vec<ObjectId>,
    /// How many objects the running collection has made old. A full one marks all of them again,
    /// so the marks alone would not tell how many of the young ones survived.
    pub(crate) became_old: i64,
    pub(crate) page_class: Vec<u8>,
    pub(crate) free_heads: [u32; 4],
    pub(crate) bump_next: [u32; 4],
    pub(crate) bump_end: [u32; 4],
    pages: pages::Pages,
    pub(crate) allocs_since_gc: [u32; 4],
    pub strings: StringArena,
    /// Strings made from property names. This does not keep them alive, so a collection drops
    /// the ones that nothing else refers to.
    pub(crate) key_strings: FxHashMap<Atom, StringId>,
    pub shapes: ShapeTable,
    pub(crate) symbols: Arena<SymbolData>,
    pub(crate) bigints: Arena<BigInt>,
    pub(crate) elements: ElementsArena,
    pub(crate) buffers: outside::Buffers,
    pub(crate) dicts: Arena<DictObject>,
    pub(crate) closures: Arena<ClosureData>,
    pub(crate) upvalues: Arena<UpvalueCell>,
    pub(crate) spare_lists: data::SpareLists,
    pub(crate) array_buffers: Arena<ArrayBufferData>,
    pub(crate) typed_arrays: Arena<TypedArrayData>,
    pub(crate) maps: Arena<MapData>,
    pub(crate) sets: Arena<SetData>,
    pub(crate) weak_maps: Arena<WeakMapData>,
    pub(crate) weak_sets: Arena<WeakSetData>,
    pub(crate) weak_refs: Arena<WeakRefData>,
    pub(crate) finalization_registries: Arena<FinalizationRegistryData>,
    pub(crate) proxies: Arena<ProxyData>,
    pub(crate) regexps: Arena<RegExpData>,
    pub(crate) regexp_lookups: RegExpLookups,
    pub(crate) promises: Arena<PromiseData>,
    pub(crate) native_slots: Arena<NativeSlots>,
    pub(crate) generators: Arena<GeneratorData>,
    pub(crate) arguments: Arena<ArgumentsData>,
    pub(crate) stack_traces: Arena<StackTraceData>,
    pub(crate) stack_trace_objects: FxHashMap<ObjectId, u32>,
    pub(crate) external: external::ExternalBinary,
    pub(crate) roots: RootStack,
    pub(crate) keep_during_job: Vec<Value>,
    pub(crate) pending_finalizations: Vec<Value>,
    live_bytes: usize,
    last_room_request: (usize, usize),
    alloc_count: u64,
    freed_count: u64,
    gc_count: u64,
    gc_threshold: usize,
    pace: pace::Pace,
    pub(crate) literal_sites: Option<Box<literal_sites::LiteralSites>>,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    /// Creates an empty heap with a reserved page zero.
    pub fn new() -> Self {
        Self {
            id: clone::next_heap_id(),
            cells: vec![[0u64; 2]; PAGE_GRANULES as usize],
            marks: bits::BitSet::default(),
            written: Vec::new(),
            became_old: 0,
            page_class: vec![PAGE_RESERVED],
            free_heads: [0; 4],
            bump_next: [0; 4],
            bump_end: [0; 4],
            pages: pages::Pages::default(),
            allocs_since_gc: [0; 4],
            strings: StringArena::new(),
            key_strings: FxHashMap::default(),
            shapes: ShapeTable::new(),
            symbols: Arena::new(),
            bigints: Arena::new(),
            elements: ElementsArena::new(),
            buffers: outside::Buffers::default(),
            dicts: Arena::new(),
            closures: Arena::new(),
            upvalues: Arena::new(),
            spare_lists: data::SpareLists::default(),
            array_buffers: Arena::new(),
            typed_arrays: Arena::new(),
            maps: Arena::new(),
            sets: Arena::new(),
            weak_maps: Arena::new(),
            weak_sets: Arena::new(),
            weak_refs: Arena::new(),
            finalization_registries: Arena::new(),
            proxies: Arena::new(),
            regexps: Arena::new(),
            regexp_lookups: RegExpLookups::default(),
            promises: Arena::new(),
            native_slots: Arena::new(),
            generators: Arena::new(),
            arguments: Arena::new(),
            stack_traces: Arena::new(),
            stack_trace_objects: FxHashMap::default(),
            external: external::ExternalBinary::default(),
            roots: RootStack::new(),
            keep_during_job: Vec::new(),
            pending_finalizations: Vec::new(),
            live_bytes: 0,
            last_room_request: (0, 0),
            alloc_count: 0,
            freed_count: 0,
            gc_count: 0,
            gc_threshold: MIN_GC_THRESHOLD,
            pace: pace::Pace::default(),
            literal_sites: None,
        }
    }

    /// Returns the total number of object allocations.
    #[inline]
    pub fn alloc_count(&self) -> u64 {
        self.alloc_count
    }

    /// Returns the number of completed collections.
    #[inline]
    pub fn gc_count(&self) -> u64 {
        self.gc_count
    }

    #[inline(always)]
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Returns the current GC trigger threshold in bytes.
    #[inline(always)]
    pub fn gc_threshold(&self) -> usize {
        self.gc_threshold
    }

    /// Returns the byte threshold at which a full collection is due.
    /// Falls back to `gc_threshold` before the first full collection sets `pace.full_at`.
    #[inline(always)]
    pub(crate) fn full_gc_threshold(&self) -> usize {
        self.pace
            .full_at()
            .saturating_add(self.buffer_bytes())
            .max(self.gc_threshold)
    }

    /// Returns whether pre-compile full collections are not backed off at `owned` bytes.
    /// A full collection that freed little defers the next pre-compile check until `owned` grows.
    #[inline(always)]
    pub(crate) fn may_collect_before_compile(&self, owned: usize) -> bool {
        owned >= self.pace.compile_after()
    }

    /// Backs off pre-compile full collections when the one just run freed less than one eighth.
    /// Leaves `compile_after` clear otherwise so repeated dead scripts keep collecting promptly.
    pub(crate) fn note_pre_compile_collection(&mut self, before: usize) {
        let after = self.live_bytes();
        if before.saturating_sub(after).saturating_mul(8) < before {
            self.pace
                .back_off_compile(self.unmarked_bytes().saturating_sub(self.buffer_bytes()));
        } else {
            self.pace.clear_compile_backoff();
        }
    }

    #[inline(always)]
    pub(crate) fn effective_gc_threshold(&self, live: usize) -> usize {
        let buffers = self.buffer_bytes();
        let buf_room = self.pace.buffer_at().saturating_sub(buffers);
        if self.pace.full_at() == 0 {
            return self.gc_threshold.min(live.saturating_add(buf_room));
        }
        let non_buffer = live.saturating_sub(buffers);
        let obj_room = self.pace.non_buffer_next_at().saturating_sub(non_buffer);
        live.saturating_add(obj_room.min(buf_room))
    }

    #[inline(always)]
    pub(crate) fn gc_due(&self) -> bool {
        let live = self.live_bytes();
        live >= self.effective_gc_threshold(live)
    }

    /// Returns the number of objects that no collection has freed yet.
    pub(crate) fn object_count(&self) -> usize {
        (self.alloc_count - self.freed_count) as usize
    }

    pub(crate) fn wants_full_collection(&self) -> bool {
        self.pace.wants_full()
    }

    /// Whether a young collection would have been worth it. This is for a full one, between marking
    /// and sweeping. Old garbage does not count, however much there is.
    pub(crate) fn enough_young_died(&self) -> bool {
        let texts = &self.strings.dynamic;
        let mut made: usize = self.allocs_since_gc.iter().map(|&n| n as usize).sum();
        let mut kept = usize::try_from(self.became_old).unwrap_or(0);
        for raw in texts.candidates(false) {
            made += 1;
            kept += usize::from(texts.is_clean(raw));
        }
        made > 0 && pace::is_worth_it(made.saturating_sub(kept), made)
    }

    pub(crate) fn finish_collection(
        &mut self,
        full: bool,
        bytes_before: usize,
        buffers_before: usize,
        young_died: bool,
    ) {
        self.gc_count += 1;
        self.allocs_since_gc = [0; 4];
        let live = self.live_bytes();
        if full {
            self.pace.after_full(
                live,
                self.unmarked_bytes(),
                buffers_before,
                self.buffer_bytes(),
                young_died,
            );
            if bytes_before.saturating_sub(live).saturating_mul(8) >= bytes_before {
                self.pace.clear_compile_backoff();
            }
        } else {
            self.pace
                .after_young(bytes_before, live, self.buffer_bytes());
        }
        self.gc_threshold = self.pace.next_at();
        self.expect_growth();
    }

    /// Tells the next young collection to read an old object again. Only the first write after
    /// a collection has to, whatever it stores.
    #[inline(always)]
    fn note_write(&mut self, id: ObjectId) {
        if self.get_word(id.raw(), 3) & u64::from(FLAG_CLEAN) != 0 {
            self.record_write(id);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn record_write(&mut self, id: ObjectId) {
        self.make_room_below_table(room::written_growth(&self.written));
        if let Some(cell) = self.cells.get_mut(id.raw() as usize + 1) {
            cell[1] &= !u64::from(FLAG_CLEAN);
            self.written.push(id);
        }
    }

    /// Where an inline cache goes when `FLAG_IS_PROTO` or `FLAG_CLEAN` is set. The loop tests
    /// both at once, so telling the collector about writes costs it nothing.
    #[cold]
    #[inline(never)]
    pub(crate) fn admit_write(&mut self, id: ObjectId) -> bool {
        let word = self.get_word(id.raw(), 3);
        if word & u64::from(FLAG_IS_PROTO) != 0 {
            return false;
        }
        self.record_write(id);
        true
    }

    /// Most objects that a full collection reaches have the flag already. Writing it again would
    /// send every cell of a large heap back to memory.
    #[inline]
    pub(crate) fn mark_clean(&mut self, id: ObjectId) {
        if let Some(cell) = self.cells.get_mut(id.raw() as usize + 1)
            && cell[1] & u64::from(FLAG_CLEAN) == 0
        {
            cell[1] |= u64::from(FLAG_CLEAN);
            self.became_old += 1;
        }
    }

    /// Returns per-class allocation counts since the last collection.
    #[inline]
    pub fn allocs_since_gc(&self) -> [u32; 4] {
        self.allocs_since_gc
    }

    pub(crate) fn get_word(&self, granule: u32, word: u32) -> u64 {
        let (index, half) = cell_word_index(granule, word);
        self.cells.get(index).map(|cell| cell[half]).unwrap_or(0)
    }

    fn set_word(&mut self, granule: u32, word: u32, value: u64) {
        let (index, half) = cell_word_index(granule, word);
        if let Some(cell) = self.cells.get_mut(index) {
            cell[half] = value;
        }
    }

    pub(crate) fn read_header_raw(&self, granule: u32) -> ObjHeader {
        let index = granule as usize;
        let (word0, word1, word2, word3) = match (self.cells.get(index), self.cells.get(index + 1))
        {
            (Some(first), Some(second)) => (first[0], first[1], second[0], second[1]),
            _ => (0, 0, 0, 0),
        };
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

    fn write_header_raw(&mut self, granule: u32, header: &ObjHeader) {
        debug_assert_eq!(header.flags & FLAG_CLEAN, 0);
        let proto = header.proto.map_or(0, ObjectId::raw);
        let elements = header.elements.map_or(0, ElementsId::raw);
        let word0 = u64::from(header.shape.0) | (u64::from(proto) << 32);
        let word1 = u64::from(elements) | (u64::from(header.aux) << 32);
        let word3 = u64::from(header.flags)
            | (u64::from(header.kind.as_u8()) << 16)
            | (u64::from(header.inline_cap) << 24)
            | (u64::from(header.aux_u32) << 32);
        let index = granule as usize;
        if let Some(cell) = self.cells.get_mut(index) {
            cell[0] = word0;
            cell[1] = word1;
        }
        if let Some(cell) = self.cells.get_mut(index + 1) {
            cell[0] = header.payload;
            cell[1] = word3;
        }
    }

    /// Reads the kind and low payload word of `id`.
    #[inline(always)]
    pub(crate) fn kind_payload_of(&self, id: ObjectId) -> (ObjectKind, u32) {
        let Some(cell) = self.cells.get(id.raw() as usize + 1) else {
            return (ObjectKind::Free, 0);
        };
        let word3 = cell[1];
        (
            ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8),
            cell[0] as u32,
        )
    }

    /// Reads what a call checks first, the kind, payload and flags, from one cell.
    #[inline(always)]
    pub(crate) fn callee_words(&self, id: ObjectId) -> (ObjectKind, u32, u16) {
        let Some(cell) = self.cells.get(id.raw() as usize + 1) else {
            return (ObjectKind::Free, 0, 0);
        };
        let word3 = cell[1];
        (
            ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8),
            cell[0] as u32,
            word3 as u16,
        )
    }

    /// Reads `word0`, `word1`, and `word3` of `id`'s header under one slice check.
    /// Skips `word2` (`payload`) and `ObjHeader` decoding on hot dense-array writes.
    #[inline(always)]
    pub(crate) fn array_header_words(&self, id: ObjectId) -> Option<(u64, u64, u64)> {
        let pair = self.cells.get(id.raw() as usize..)?.first_chunk::<2>()?;
        Some((pair[0][0], pair[0][1], pair[1][1]))
    }

    /// Reads inline slot `slot` without rechecking the header capacity.
    #[inline]
    pub(crate) fn inline_value(&self, id: ObjectId, slot: u8) -> Value {
        Value(self.get_word(id.raw(), 4 + u32::from(slot)))
    }

    /// Writes inline slot `slot` without rechecking the header capacity.
    #[inline]
    pub(crate) fn set_inline_value(&mut self, id: ObjectId, slot: u8, value: Value) {
        self.note_write(id);
        self.set_word(id.raw(), 4 + u32::from(slot), value.0);
    }

    /// Writes a non-GC value into inline slot `slot` without dirtying `id` for young collections.
    /// Callers must only pass numbers, booleans, `null`, or `undefined`.
    #[inline]
    pub(crate) fn set_inline_primitive(&mut self, id: ObjectId, slot: u8, value: Value) {
        debug_assert!(value.is_number() || value.is_bool() || value.is_nullish());
        self.set_word(id.raw(), 4 + u32::from(slot), value.0);
    }

    /// Reads the shape, aux word, and inline slot capacity of `id`.
    #[inline]
    pub(crate) fn shape_aux_cap_of(&self, id: ObjectId) -> (ShapeId, u32, u8) {
        let granule = id.raw() as usize;
        let mut shape = 0u32;
        let mut aux = 0u32;
        let mut inline_cap = 0u8;
        if let Some(cell) = self.cells.get(granule) {
            shape = cell[0] as u32;
            aux = (cell[1] >> 32) as u32;
        }
        if let Some(cell) = self.cells.get(granule + 1) {
            inline_cap = ((cell[1] >> 24) & 0xFF) as u8;
        }
        (ShapeId(shape), aux, inline_cap)
    }

    /// Returns the decoded header of `id`.
    pub fn header(&self, id: ObjectId) -> ObjHeader {
        self.read_header_raw(id.raw())
    }

    /// Replaces the header of `id`.
    pub fn set_header(&mut self, id: ObjectId, header: &ObjHeader) {
        self.note_write(id);
        self.write_header_raw(id.raw(), header);
    }

    /// Writes only `ObjHeader::shape`, which refers to nothing. The collector hears about it
    /// anyway, like about every change of a cell, so that nobody has to know which ones matter.
    pub(crate) fn set_shape(&mut self, id: ObjectId, shape: ShapeId) {
        self.note_write(id);
        let word = self.get_word(id.raw(), 0);
        self.set_word(id.raw(), 0, (word >> 32) << 32 | u64::from(shape.0));
    }

    /// Writes only `ObjHeader::payload`. That saves decoding and encoding the header of a new
    /// closure once more.
    #[inline]
    pub(crate) fn set_payload(&mut self, id: ObjectId, payload: u64) {
        self.note_write(id);
        self.set_word(id.raw(), 2, payload);
    }

    /// Returns the hidden-class id of `id`.
    #[inline]
    pub fn shape_of(&self, id: ObjectId) -> ShapeId {
        ShapeId(self.get_word(id.raw(), 0) as u32)
    }

    /// Returns the object kind of `id`.
    #[inline]
    pub fn kind_of(&self, id: ObjectId) -> ObjectKind {
        ObjectKind::from_u8(((self.get_word(id.raw(), 3) >> 16) & 0xFF) as u8)
    }

    /// Returns the [[Prototype]] of `id`.
    #[inline]
    pub fn proto_of(&self, id: ObjectId) -> Option<ObjectId> {
        ObjectId::from_raw((self.get_word(id.raw(), 0) >> 32) as u32)
    }

    /// Reads the elements handle word of `id`.
    #[inline]
    pub(crate) fn elements_of(&self, id: ObjectId) -> Option<ElementsId> {
        ElementsId::from_raw(self.get_word(id.raw(), 1) as u32)
    }

    /// Returns the inline slot capacity of `id`.
    #[inline]
    pub fn inline_cap(&self, id: ObjectId) -> u8 {
        ((self.get_word(id.raw(), 3) >> 24) & 0xFF) as u8
    }

    /// Reads inline slot `slot` of `id`.
    pub fn get_inline(&self, id: ObjectId, slot: u8) -> Option<Value> {
        if slot >= self.inline_cap(id) {
            return None;
        }
        Some(Value(self.get_word(id.raw(), 4 + u32::from(slot))))
    }

    /// Writes inline slot `slot` of `id`, returning `false` when out of range.
    pub fn set_inline(&mut self, id: ObjectId, slot: u8, value: Value) -> bool {
        if slot >= self.inline_cap(id) {
            return false;
        }
        self.set_inline_value(id, slot, value);
        true
    }

    /// Sets every inline slot of `id` to `undefined`. A dictionary now owns the values of the
    /// properties that the shape described, and the collector traces inline slots regardless.
    pub fn clear_inline_slots(&mut self, id: ObjectId) {
        self.note_write(id);
        let first = id.raw() as usize + 2;
        let end = first + usize::from(self.inline_cap(id)).div_ceil(2);
        if let Some(slice) = self.cells.get_mut(first..end) {
            slice.fill([Value::UNDEFINED.0; 2]);
        }
    }

    pub(crate) fn class_of_granule(&self, granule: u32) -> Option<SlabClass> {
        if granule < PAGE_GRANULES || (granule as usize) >= self.cells.len() {
            return None;
        }
        let page = (granule >> PAGE_SHIFT) as usize;
        let class_byte = *self.page_class.get(page)?;
        let class = SlabClass::from_u8(class_byte)?;
        let offset = granule & (PAGE_GRANULES - 1);
        if !offset.is_multiple_of(class.granules_per_cell()) {
            return None;
        }
        Some(class)
    }

    /// Returns `true` when `id` refers to a live, aligned object header.
    pub fn is_live(&self, id: ObjectId) -> bool {
        if self.class_of_granule(id.raw()).is_none() {
            return false;
        }
        self.kind_of(id) != ObjectKind::Free
    }

    /// Returns `true` when `id` is a `DomNode` with expandos or a changed integrity level.
    pub fn dom_node_has_expandos(&self, id: ObjectId) -> bool {
        let header = self.header(id);
        header.kind == ObjectKind::DomNode
            && (header.shape != ShapeId::EMPTY
                || header.elements.is_some()
                || header.aux != 0
                || (header.flags & (FLAG_FROZEN | FLAG_SEALED)) != 0
                || (header.flags & FLAG_EXTENSIBLE) == 0)
    }

    /// Allocates an object cell of `class` with `header`.
    /// Under `gc_zeal`, a collection runs before every object allocation.
    #[inline]
    pub fn alloc_object(&mut self, class: SlabClass, mut header: ObjHeader) -> ObjectId {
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
        let undef = [Value::UNDEFINED.to_bits(); 2];
        match class {
            SlabClass::Class0 => {}
            SlabClass::Class1 => cells[2] = undef,
            SlabClass::Class2 => {
                cells[2] = undef;
                cells[3] = undef;
            }
            SlabClass::Class3 => {
                cells[2] = undef;
                cells[3] = undef;
                cells[4] = undef;
                cells[5] = undef;
            }
        }
        self.live_bytes += class.cell_bytes() as usize;
        self.alloc_count += 1;
        self.allocs_since_gc[class.index()] = self.allocs_since_gc[class.index()].saturating_add(1);
        ObjectId::from_raw(granule).expect("granted slab granule is nonzero")
    }

    /// Allocates an elements buffer.
    #[inline]
    pub fn alloc_elements(&mut self, kind: ElementsKind) -> ElementsId {
        let id = self.elements.alloc(kind);
        if self.elements.slots.has_grown() {
            self.ask_for_look();
        }
        id
    }

    /// Allocates a dictionary object.
    pub fn alloc_dict(&mut self, dict: DictObject) -> DictId {
        let raw = self.dicts.alloc_id(dict);
        self.notice_buffers();
        DictId::new(raw)
    }

    /// Allocates a dynamic string from Latin-1 bytes.
    pub fn alloc_latin1(&mut self, bytes: &[u8]) -> StringId {
        self.strings.intern_latin1(bytes)
    }

    /// Allocates a dynamic symbol, starting at id 32.
    pub fn alloc_symbol(&mut self, description: Option<StringId>, registered: bool) -> SymbolId {
        let raw = self.symbols.alloc_raw(SymbolData {
            description,
            registered,
            pinned: false,
        });
        SymbolId(raw + SymbolId::WELL_KNOWN_COUNT - 1)
    }

    /// Keeps a symbol alive for as long as the heap, because the host stores its id.
    pub fn pin_symbol(&mut self, id: SymbolId) {
        if let Some(raw) = Self::symbol_slot(id)
            && let Some(mut data) = self.symbols.get_raw_mut(raw)
        {
            data.pinned = true;
        }
    }

    /// Borrows the symbol payload for `id`.
    pub fn symbol(&self, id: SymbolId) -> Option<&SymbolData> {
        self.symbols.get_raw(Self::symbol_slot(id)?)
    }

    pub(crate) fn symbol_slot(id: SymbolId) -> Option<u32> {
        id.is_gc_managed()
            .then(|| id.0 - SymbolId::WELL_KNOWN_COUNT + 1)
    }

    /// Allocates a BigInt value.
    pub fn alloc_bigint(&mut self, value: BigInt) -> BigIntId {
        let raw = self.bigints.alloc_id(value);
        if self.bigints.has_grown() {
            self.ask_for_look();
        }
        BigIntId::new(raw)
    }

    /// Borrows the BigInt value for `id`.
    pub fn bigint(&self, id: BigIntId) -> Option<&BigInt> {
        self.bigints.get_raw(id.raw())
    }

    /// Allocates a closure data slot.
    pub fn alloc_closure(&mut self, data: ClosureData) -> u32 {
        self.closures.alloc_raw(data)
    }

    /// Allocates an upvalue cell.
    pub fn alloc_upvalue(&mut self, cell: UpvalueCell) -> UpvalId {
        UpvalId::new(self.upvalues.alloc_id(cell))
    }

    /// Allocates mapping cells for a mapped `arguments` object.
    pub fn alloc_arguments(&mut self, data: ArgumentsData) -> u32 {
        self.arguments.alloc_raw(data)
    }

    /// Moves the properties that the shape of `id` describes into a dictionary, clears its inline
    /// slots, and returns the dictionary id. `id` must not be a dictionary already.
    pub(crate) fn convert_shaped_to_dict(&mut self, id: ObjectId) -> u32 {
        let header = self.header(id);
        let mut props = Vec::new();
        let mut cursor = header.shape;
        while cursor.is_dynamic() {
            let Some(shape) = self.shapes.shape(cursor) else {
                break;
            };
            props.push((shape.last_atom(), shape.last_slot()));
            cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
        }
        let mut dict = DictObject::with_capacity((props.len() + 1).max(4));
        for (atom, slot) in props.into_iter().rev() {
            let value = if slot.offset < u16::from(header.inline_cap) {
                self.get_inline(id, slot.offset as u8)
                    .unwrap_or(Value::UNDEFINED)
            } else {
                let index = u32::from(slot.offset) - u32::from(header.inline_cap);
                self.outside_value(id, index).unwrap_or(Value::UNDEFINED)
            };
            dict.append(atom, slot.flags, value);
        }
        if let Some(buffer) = self.overflow_of(&header) {
            self.free_overflow(buffer);
        }
        let raw = self.alloc_dict(dict).raw();
        self.clear_inline_slots(id);
        let mut next = header;
        next.shape = ShapeId::DICT;
        next.aux = raw;
        self.set_header(id, &next);
        raw
    }

    pub(crate) fn dict_of(&self, header: &ObjHeader) -> Option<DictId> {
        if header.shape != ShapeId::DICT {
            return None;
        }
        DictId::from_raw(header.aux)
    }

    /// Runs a full mark-sweep collection rooted at the heap root stack.
    pub fn collect<V>(&mut self, host: &mut dyn HostHooks<V>) -> crate::gc::GcStats {
        crate::gc::collect(self, &[], host)
    }

    /// Keeps `value` alive until the end of the current job.
    pub fn keep_alive_until_job_end(&mut self, value: Value) {
        self.keep_during_job.push(value);
    }

    /// Clears the `KeepDuringJob` set after the job boundary.
    pub fn clear_keep_during_job(&mut self) {
        self.keep_during_job.clear();
    }
}

impl core::fmt::Debug for Heap {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Heap")
            .field("live_bytes", &self.live_bytes())
            .field("alloc_count", &self.alloc_count)
            .field("gc_count", &self.gc_count)
            .finish()
    }
}

/// Maps a cell-relative word index into the flat granule array.
#[inline(always)]
pub(crate) fn cell_word_index(granule: u32, word: u32) -> (usize, usize) {
    let half = word >> 1;
    ((granule + half) as usize, (word & 1) as usize)
}

/// Returns the payload index stored in a kind-specific object header.
#[inline]
pub(crate) fn payload_index(header: &ObjHeader) -> u32 {
    header.payload as u32
}
