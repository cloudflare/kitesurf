// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 16-byte-granule object slab, typed data arenas, and the owning `Heap`.

pub(crate) mod accounting;
pub(crate) mod arena;
pub mod budget;
pub mod data;
mod clone;
mod elements;
pub(crate) mod external;
mod spare_elements;
#[cfg(test)]
mod tests;

pub use arena::{Arena, ArenaMut, ArenaMutFixed, BufferBytes};
pub use data::{
    FinalizationRegistryData, GeneratorData, GeneratorState, ProxyData, RegExpData, StackFrame,
    StackTraceData, SymbolData, TypedArrayData, UpvalueCell, WeakMapData, WeakRefData, WeakSetData,
};
pub use elements::{DenseView, ElementsArena, ElementsKind, SparseElements};
    AsyncQueue, AsyncRequest, AsyncStage, AsyncState, Completion, NativeSlots, Phase, Reaction,
    ReactionTarget,
    CELL_TABLE, cell_table_hint, clear_cell_table_hint, clear_cell_table_hint_if, set_room_request,
    set_zeroed_bytes_alloc, take_room_request,

use crate::bigint::BigInt;

use crate::gc::RootStack;
use crate::shape::{DictObject, ShapeTable};
use crate::string::StringArena;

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
    Class3 = 3,
}

impl SlabClass {
    #[inline(always)]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Returns the granule stride of one cell.
    #[inline(always)]
    pub const fn granules_per_cell(self) -> u32 {
    }

    /// Returns the cell size in bytes.
    #[inline(always)]
    pub const fn cell_bytes(self) -> u32 {
        self.granules_per_cell() * GRANULE_BYTES as u32
    }

    /// Returns the number of inline `Value` slots in the cell.
    #[inline(always)]
    pub const fn inline_slots(self) -> u8 {
    }

    /// Selects the smallest class that holds `prop_count` inline properties.
    #[inline]
    pub const fn for_prop_count(prop_count: u16) -> Self {
        match prop_count {
            0 => Self::Class0,
            1..=2 => Self::Class1,
            3..=4 => Self::Class2,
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

/// Owning heap: object slab, element/property arenas, strings, shapes, and GC roots.
pub struct Heap {
    pub(crate) cells: Vec<[u64; 2]>,
    pub(crate) marks: bits::BitSet,
    pub(crate) page_class: Vec<u8>,
    pub(crate) strings: StringArena,
    pub(crate) key_strings: Vec<StringId>,
    pub shapes: ShapeTable,
    pub(crate) symbols: Arena<SymbolData>,
    pub(crate) bigints: Arena<BigInt>,
    pub(crate) elements: ElementsArena,
    pub(crate) dicts: Arena<DictObject>,
    pub(crate) closures: Arena<ClosureData>,
    pub(crate) upvalues: Arena<UpvalueCell>,
    pub(crate) typed_arrays: Arena<TypedArrayData>,
    pub(crate) maps: Arena<MapData>,
    pub(crate) sets: Arena<SetData>,
    pub(crate) weak_maps: Arena<WeakMapData>,
    pub(crate) weak_sets: Arena<WeakSetData>,
    pub(crate) weak_refs: Arena<WeakRefData>,
    pub(crate) finalization_registries: Arena<FinalizationRegistryData>,
    pub(crate) proxies: Arena<ProxyData>,
    pub(crate) promises: Arena<PromiseData>,
    pub(crate) generators: Arena<GeneratorData>,
    pub(crate) arguments: Arena<ArgumentsData>,
    pub(crate) stack_trace_objects: FxHashMap<ObjectId, u32>,
    pub(crate) external: external::ExternalBinary,
    pub(crate) roots: RootStack,
    pub(crate) keep_during_job: Vec<Value>,
    pub(crate) pending_finalizations: Vec<Value>,
    live_bytes: usize,
    cell_table_ptr: usize,
    alloc_count: u64,
    gc_count: u64,
    gc_threshold: usize,
}

/// Sentinel for an atom without a cached property-name string.
pub(crate) const NO_KEY_STRING: StringId = StringId(u32::MAX);

/// Returns the cached property-name string of `atom`, if one is alive.
pub(crate) fn key_string(key_strings: &[StringId], atom: Atom) -> Option<StringId> {
    if atom.is_symbol() {
        return None;
    }
    let id = *key_strings.get(atom.as_u32() as usize)?;
    (id != NO_KEY_STRING).then_some(id)
}

/// Caches the property-name string `id` for `atom`.
pub(crate) fn set_key_string(key_strings: &mut Vec<StringId>, atom: Atom, id: StringId) {
    if atom.is_symbol() {
        return;
    }
    let index = atom.as_u32() as usize;
    if key_strings.len() <= index {
        key_strings.resize(index + 1, NO_KEY_STRING);
    }
    key_strings[index] = id;
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    pub fn new() -> Self {
        Self {
            cells: vec![[0u64; 2]; PAGE_GRANULES as usize],
            marks: bits::BitSet::default(),
            page_class: vec![PAGE_RESERVED],
            key_strings: Vec::new(),
            shapes: ShapeTable::new(),
            symbols: Arena::new(),
            bigints: Arena::new(),
            elements: ElementsArena::new(),
            dicts: Arena::new(),
            closures: Arena::new(),
            upvalues: Arena::new(),
            typed_arrays: Arena::new(),
            maps: Arena::new(),
            sets: Arena::new(),
            weak_maps: Arena::new(),
            weak_sets: Arena::new(),
            weak_refs: Arena::new(),
            finalization_registries: Arena::new(),
            proxies: Arena::new(),
            promises: Arena::new(),
            generators: Arena::new(),
            arguments: Arena::new(),
            stack_trace_objects: FxHashMap::default(),
            external: external::ExternalBinary::default(),
            roots: RootStack::new(),
            keep_during_job: Vec::new(),
            pending_finalizations: Vec::new(),
            live_bytes: 0,
            cell_table_ptr: 0,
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

            self.gc_threshold.min(live.saturating_add(buf_room))
        } else {
            let non_buffer = live.saturating_sub(buffers);
            let obj_room = self.pace.non_buffer_next_at().saturating_sub(non_buffer);
            live.saturating_add(obj_room.min(buf_room))
        let tracked = live + self.elements.spares_capacity_bytes();
        tracked >= self.effective_gc_threshold(live)
        self.gc_count += 1;
    }

    /// Returns per-class allocation counts since the last collection.
    #[inline]
        self.allocs_since_gc
    }

    pub(crate) fn get_word(&self, granule: u32, word: u32) -> u64 {
        let (index, half) = cell_word_index(granule, word);
        self.cells.get(index).map(|cell| cell[half]).unwrap_or(0)
    }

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
            kind: ObjectKind::from_u8(((word3 >> 16) & 0xFF) as u8),
            inline_cap: ((word3 >> 24) & 0xFF) as u8,
            aux_u32: (word3 >> 32) as u32,
        }
    }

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
    }

    /// Allocates an object cell of `class` with `header`.
    #[inline]
    pub fn alloc_object(&mut self, class: SlabClass, mut header: ObjHeader) -> ObjectId {
        #[cfg(feature = "gc_zeal")]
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

    /// Allocates a dictionary object.
    pub fn alloc_dict(&mut self, dict: DictObject) -> DictId {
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
        let id = raw
            .checked_add(SymbolId::WELL_KNOWN_COUNT - 1)
            .expect("symbol 32-bit handle space exhausted");
        SymbolId(id)
    }

    /// Keeps a symbol alive for as long as the heap, because the host stores its id.
    pub fn pin_symbol(&mut self, id: SymbolId) {
        {
            data.pinned = true;
        }
    }

    /// Borrows the symbol payload for `id`.
    pub fn symbol(&self, id: SymbolId) -> Option<&SymbolData> {
    }

    /// Allocates a BigInt value.
    pub fn alloc_bigint(&mut self, value: BigInt) -> BigIntId {
    }

    /// Borrows the BigInt value for `id`.
    pub fn bigint(&self, id: BigIntId) -> Option<&BigInt> {
        self.bigints.get_raw(id.raw())
    }

    /// Allocates a closure data slot.
    pub fn alloc_closure(&mut self, data: ClosureData) -> u32 {
        self.closures.alloc_raw(data)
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

impl Drop for Heap {
    fn drop(&mut self) {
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
