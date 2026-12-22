// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-byte-granule object slab, typed data arenas, and the owning `Heap`.

pub(crate) mod accounting;
pub(crate) mod arena;
pub mod data;
mod elements;
pub(crate) mod external;
mod ordered;
pub mod promise;
#[cfg(test)]
mod tests;

pub use arena::{Arena, ArenaMut, ArenaMutFixed, BufferBytes};
pub use data::{
    ArgumentsData, ArrayBufferData, ClosureData, CompiledHandle, FinalizationRegistration,
    FinalizationRegistryData, GeneratorData, GeneratorState, ProxyData, RegExpData, StackFrame,
    StackTraceData, SymbolData, TypedArrayData, UpvalueCell, WeakMapData, WeakRefData, WeakSetData,
};
pub(crate) use data::RegExpLookups;
pub use elements::{ElementsArena, ElementsKind, SparseElements};
pub(crate) use ordered::{Entry, MapData, SetData};
pub(crate) use promise::{
    AsyncQueue, AsyncRequest, AsyncStage, AsyncState, CombinatorKind, Completion, ElementOutcome,
    NativeSlots, Reaction, ReactionTarget,
};
pub use promise::{PromiseData, PromiseState};

use num_bigint::BigInt;
use rustc_hash::FxHashMap;

use crate::atom::Atom;
use crate::gc::RootStack;
use crate::host::{HostHandle, HostHooks};
use crate::shape::{DictObject, ShapeTable};
use crate::string::StringArena;
use crate::value::{
    BigIntId, DEAD_POISON_BITS, DictId, ElementsId, ObjectId, OverflowId, ShapeId, StringId,
    SymbolId, UpvalId, Value,
};

/// Bytes in one 16-byte memory granule.
pub const GRANULE_BYTES: usize = 16;
/// Granules in one homogeneous 16 KiB slab page.
pub const PAGE_GRANULES: u32 = 1024;
/// Bit shift converting a granule index into a page index.
pub const PAGE_SHIFT: u32 = 10;
/// Sentinel class for the reserved page zero.
const PAGE_RESERVED: u8 = 0xFF;
/// Objects larger than this live heap size grow in fixed increments.
const LINEAR_GROWTH_THRESHOLD_BYTES: usize = 4 * 1024 * 1024;
/// Granule increment used for linear growth above the threshold (2 MiB).
const LINEAR_GROWTH_STEP_GRANULES: usize = (2 * 1024 * 1024) / GRANULE_BYTES;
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
/// Header flag: object is in dictionary mode.
pub const FLAG_DICT: u16 = 1 << 3;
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
}

impl ObjectKind {
    /// Returns the one-byte discriminant.
    #[inline(always)]
    pub const fn as_u8(self) -> u8 {
        self as u8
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
    /// Overflow buffer id, dictionary id, or array length cache.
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

    /// Returns `true` when the object is a native host object or function.
    #[inline(always)]
    pub const fn is_host(&self) -> bool {
        matches!(self.kind, ObjectKind::Host)
    }

    /// Returns the native host handle stored in `payload`.
    #[inline(always)]
    pub const fn host_handle(&self) -> HostHandle {
        HostHandle::new(self.payload as u32)
    }
}

/// Owning heap: object slab, element/property arenas, strings, shapes, and GC roots.
#[derive(Clone)]
pub struct Heap {
    pub(crate) cells: Vec<[u64; 2]>,
    pub(crate) page_class: Vec<u8>,
    pub(crate) free_heads: [u32; 4],
    pub(crate) bump_next: [u32; 4],
    pub(crate) bump_end: [u32; 4],
    pub(crate) allocs_since_gc: [u32; 4],
    pub(crate) strings: StringArena,
    /// Strings made from property names. A collection may free them, so it empties this.
    pub(crate) key_strings: FxHashMap<Atom, StringId>,
    pub shapes: ShapeTable,
    pub(crate) symbols: Arena<SymbolData>,
    pub(crate) bigints: Arena<BigInt>,
    pub(crate) elements: ElementsArena,
    pub(crate) overflows: Arena<Vec<Value>>,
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
    alloc_count: u64,
    gc_count: u64,
    gc_threshold: usize,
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
            cells: vec![[0u64; 2]; PAGE_GRANULES as usize],
            page_class: vec![PAGE_RESERVED],
            free_heads: [0; 4],
            bump_next: [0; 4],
            bump_end: [0; 4],
            allocs_since_gc: [0; 4],
            strings: StringArena::new(),
            key_strings: FxHashMap::default(),
            shapes: ShapeTable::new(),
            symbols: Arena::new(),
            bigints: Arena::new(),
            elements: ElementsArena::new(),
            overflows: Arena::new(),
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
            alloc_count: 0,
            gc_count: 0,
            gc_threshold: MIN_GC_THRESHOLD,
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

    /// Returns the current GC trigger threshold in bytes.
    #[inline(always)]
    pub fn gc_threshold(&self) -> usize {
        self.gc_threshold
    }

    pub(crate) fn record_gc(&mut self) {
        self.gc_count += 1;
        let external = self.external.bytes();
        let owned = self.live_bytes() - external;
        self.gc_threshold = (owned.saturating_mul(10) / 7).max(MIN_GC_THRESHOLD) + external;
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

    pub(crate) fn set_word(&mut self, granule: u32, word: u32, value: u64) {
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
            flags: (word3 & 0xFFFF) as u16,
            kind: ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8),
            inline_cap: ((word3 >> 24) & 0xFF) as u8,
            aux_u32: (word3 >> 32) as u32,
        }
    }

    pub(crate) fn write_header_raw(&mut self, granule: u32, header: &ObjHeader) {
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

    /// Reads inline slot `slot` without rechecking the header capacity.
    #[inline]
    pub(crate) fn inline_value(&self, id: ObjectId, slot: u8) -> Value {
        Value(self.get_word(id.raw(), 4 + u32::from(slot)))
    }

    /// Writes inline slot `slot` without rechecking the header capacity.
    #[inline]
    pub(crate) fn set_inline_value(&mut self, id: ObjectId, slot: u8, value: Value) {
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
        self.write_header_raw(id.raw(), header);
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
        self.set_word(id.raw(), 4 + u32::from(slot), value.0);
        true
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

    fn reserve_granules(&mut self, additional: usize) {
        if self.cells.len() + additional <= self.cells.capacity() {
            return;
        }
        if self.cells.len() * GRANULE_BYTES >= LINEAR_GROWTH_THRESHOLD_BYTES {
            self.cells
                .reserve_exact(LINEAR_GROWTH_STEP_GRANULES.max(additional));
        } else {
            self.cells.reserve(additional);
        }
    }

    #[cold]
    #[inline(never)]
    fn open_page(&mut self, class: SlabClass) {
        let start = self.cells.len() as u32;
        self.reserve_granules(PAGE_GRANULES as usize);
        self.cells
            .resize(start as usize + PAGE_GRANULES as usize, [0u64; 2]);
        self.page_class.push(class as u8);
        let stride = class.granules_per_cell();
        let cells_per_page = PAGE_GRANULES / stride;
        let index = class.index();
        self.bump_next[index] = start;
        self.bump_end[index] = start + cells_per_page * stride;
    }

    #[inline]
    fn take_granule(&mut self, class: SlabClass) -> u32 {
        let index = class.index();
        let head = self.free_heads[index];
        if head != 0 {
            let next = self.cells[head as usize][0] as u32;
            self.free_heads[index] = next;
            return head;
        }
        let stride = class.granules_per_cell();
        let next = self.bump_next[index];
        if next == 0 || next + stride > self.bump_end[index] {
            self.open_page(class);
        }
        let granule = self.bump_next[index];
        self.bump_next[index] = granule + stride;
        granule
    }

    fn free_granule(&mut self, granule: u32, class: SlabClass, poison: bool) {
        let index = class.index();
        let cell_words = class.granules_per_cell() * 2;
        let word3 =
            (u64::from(class.inline_slots()) << 24) | (u64::from(ObjectKind::Free.as_u8()) << 16);
        self.set_word(granule, 0, u64::from(self.free_heads[index]));
        if poison {
            for word in 1..cell_words {
                self.set_word(granule, word, DEAD_POISON_BITS);
            }
        } else {
            for word in 1..cell_words {
                self.set_word(granule, word, 0);
            }
        }
        self.set_word(granule, 3, word3);
        self.free_heads[index] = granule;
    }

    pub(crate) fn release_object(&mut self, id: ObjectId, poison: bool) -> bool {
        let Some(class) = self.class_of_granule(id.raw()) else {
            return false;
        };
        if !self.is_live(id) {
            return false;
        }
        self.free_granule(id.raw(), class, poison);
        self.live_bytes = self.live_bytes.saturating_sub(class.cell_bytes() as usize);
        true
    }

    /// Allocates an object cell of `class` with `header`.
    /// Under `gc_zeal`, a full collection runs before every object allocation.
    #[inline]
    pub fn alloc_object(&mut self, class: SlabClass, mut header: ObjHeader) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
        {
            crate::gc::collect::<()>(self, &[], &mut crate::host::NoopHostHooks);
        }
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
        self.elements.alloc(kind)
    }

    /// Allocates an overflow property buffer.
    pub fn alloc_overflow(&mut self, values: Vec<Value>) -> OverflowId {
        OverflowId::new(self.overflows.alloc_id(values))
    }

    /// Allocates a dictionary object.
    pub fn alloc_dict(&mut self, dict: DictObject) -> DictId {
        DictId::new(self.dicts.alloc_id(dict))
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
        if id.is_gc_managed()
            && let Some(mut data) = self
                .symbols
                .get_raw_mut(id.0 - SymbolId::WELL_KNOWN_COUNT + 1)
        {
            data.pinned = true;
        }
    }

    /// Borrows the symbol payload for `id`.
    pub fn symbol(&self, id: SymbolId) -> Option<&SymbolData> {
        if !id.is_gc_managed() {
            return None;
        }
        self.symbols.get_raw(id.0 - SymbolId::WELL_KNOWN_COUNT + 1)
    }

    /// Allocates a BigInt value.
    pub fn alloc_bigint(&mut self, value: BigInt) -> BigIntId {
        BigIntId::new(self.bigints.alloc_id(value))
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

    pub(crate) fn overflow_of(&self, header: &ObjHeader) -> Option<OverflowId> {
        if header.shape == ShapeId::DICT {
            return None;
        }
        let shape = self.shapes.shape(header.shape)?;
        if shape.prop_count() <= u16::from(header.inline_cap) {
            return None;
        }
        OverflowId::from_raw(header.aux)
    }

    pub(crate) fn dict_of(&self, header: &ObjHeader) -> Option<DictId> {
        if header.shape != ShapeId::DICT {
            return None;
        }
        DictId::from_raw(header.aux)
    }

    /// Visits every strong GC-managed value held by `id`, excluding weak edges.
    pub(crate) fn visit_strong_values(&self, id: ObjectId, visit: &mut dyn FnMut(Value)) {
        let header = self.header(id);
        if header.kind == ObjectKind::Free {
            return;
        }
        if let Some(proto) = header.proto {
            visit(Value::from_object(proto));
        }
        for slot in 0..header.inline_cap {
            if let Some(value) = self.get_inline(id, slot) {
                visit(value);
            }
        }
        self.visit_container_values(&header, visit);
        self.visit_kind_values(id, &header, visit);
    }

    fn visit_container_values(&self, header: &ObjHeader, visit: &mut dyn FnMut(Value)) {
        if let Some(elements_id) = header.elements
            && let Some(kind) = self.elements.get(elements_id)
        {
            kind.for_each_value(visit);
        }
        if let Some(dict_id) = self.dict_of(header) {
            if let Some(dict) = self.dicts.get_raw(dict_id.raw()) {
                for entry in dict.iter() {
                    visit(entry.value);
                    visit(entry.setter);
                    if let Some(name) = crate::shape::collectable_symbol(entry.atom) {
                        visit(Value::from_symbol(name));
                    }
                }
            }
            return;
        }
        if let Some(overflow_id) = self.overflow_of(header)
            && let Some(values) = self.overflows.get_raw(overflow_id.raw())
        {
            for &value in values {
                visit(value);
            }
        }
    }

    fn visit_kind_values(&self, id: ObjectId, header: &ObjHeader, visit: &mut dyn FnMut(Value)) {
        if header.flags & FLAG_TRACE != 0
            && let Some(&slot) = self.stack_trace_objects.get(&id)
            && let Some(trace) = self.stack_traces.get_raw(slot)
        {
            match trace {
                StackTraceData::Text(text) | StackTraceData::Frames(_, Some(text)) => {
                    visit(Value::from_string(*text))
                }
                StackTraceData::Override(value) => visit(*value),
                StackTraceData::Frames(_, None) => {}
            }
        }
        let index = header.payload as u32;
        match header.kind {
            ObjectKind::Closure => self.visit_closure_values(index, visit),
            ObjectKind::TypedArray => {
                if let Some(view) = self.typed_arrays.get_raw(index)
                    && let Some(buffer) = view.buffer
                {
                    visit(Value::from_object(buffer));
                }
            }
            ObjectKind::Map => self.visit_map_values(index, visit),
            ObjectKind::Set => self.visit_set_values(index, visit),
            ObjectKind::FinalizationRegistry => {
                if let Some(registry) = self.finalization_registries.get_raw(index) {
                    visit(registry.cleanup);
                    for registration in registry.registrations.iter().chain(&registry.ready) {
                        visit(registration.held);
                    }
                }
            }
            ObjectKind::Proxy => {
                if let Some(proxy) = self.proxies.get_raw(index) {
                    visit(proxy.target);
                    visit(proxy.handler);
                }
            }
            ObjectKind::RegExp => {
                if let Some(regexp) = self.regexps.get_raw(index) {
                    visit(Value::from_string(regexp.source));
                    visit(Value::from_string(regexp.flags));
                }
            }
            ObjectKind::Promise => {
                if let Some(promise) = self.promises.get_raw(index) {
                    promise.visit(visit);
                }
            }
            ObjectKind::NativeFn if header.flags & FLAG_EXOTIC != 0 => {
                if let Some(slots) = self.native_slots.get_raw(index) {
                    slots.visit(visit);
                }
            }
            ObjectKind::Generator => {
                if let Some(generator) = self.generators.get_raw(index) {
                    generator.visit(&self.upvalues, visit);
                }
            }
            ObjectKind::Arguments => {
                if let Some(data) = self.arguments.get_raw(index) {
                    for upval in data.map.iter().flatten() {
                        if let Some(cell) = self.upvalues.get_raw(upval.raw()) {
                            visit(cell.value);
                        }
                    }
                }
            }
            ObjectKind::Ordinary if header.flags & FLAG_EXOTIC != 0 => {
                if let Some(trace) = self.stack_traces.get_raw(index) {
                    match trace {
                        StackTraceData::Text(text) | StackTraceData::Frames(_, Some(text)) => {
                            visit(Value::from_string(*text))
                        }
                        StackTraceData::Override(value) => visit(*value),
                        StackTraceData::Frames(_, None) => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn visit_closure_values(&self, index: u32, visit: &mut dyn FnMut(Value)) {
        let Some(closure) = self.closures.get_raw(index) else {
            return;
        };
        for object in closure.env.into_iter().chain(closure.home) {
            visit(Value::from_object(object));
        }
        for &upvalue in &closure.upvalues {
            if let Some(cell) = self.upvalues.get_raw(upvalue.raw()) {
                visit(cell.value);
            }
        }
    }

    fn visit_map_values(&self, index: u32, visit: &mut dyn FnMut(Value)) {
        let Some(map) = self.maps.get_raw(index) else {
            return;
        };
        for &(key, value) in map.entries() {
            visit(key);
            visit(value);
        }
    }

    fn visit_set_values(&self, index: u32, visit: &mut dyn FnMut(Value)) {
        let Some(set) = self.sets.get_raw(index) else {
            return;
        };
        for &value in set.entries() {
            visit(value);
        }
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
