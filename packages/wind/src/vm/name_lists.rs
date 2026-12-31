// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cached per-shape key lists and prototype checks shared across loops and `Object` statics.
//! Entries stay bounded and hold no strings, so dead text is collected while shape keys live.

use alloc::sync::Arc;
use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::heap::ObjectKind;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, StringId};

use super::Vm;
use super::call_cold::private_raw_atom;
use super::ic::watch;
use super::property::own_private;
use super::property_cold::atom_index;

mod clean_protos;

pub(crate) use clean_protos::{
    clean_date_to_primitive_proto, clean_to_primitive_protos, clean_to_string_protos,
    has_no_desc_fields, is_known_empty_for_in_proto, json_plain_protos, proto_is_empty_for_in,
};

const INDEX_BITS: u32 = 6;
const LISTS: usize = 1 << INDEX_BITS;
const FOR_IN_BITS: u32 = 8;
const FOR_IN_LISTS: usize = 1 << FOR_IN_BITS;
const OBJ_FOR_IN_BITS: u32 = 5;
const OBJ_FOR_IN_LISTS: usize = 1 << OBJ_FOR_IN_BITS;
const MISSING_ATOMS: usize = 16;
pub(crate) const OBJ_FOR_IN_DICT: u8 = 1;
pub(crate) const OBJ_FOR_IN_ELEM: u8 = 2;
pub(crate) const OBJ_FOR_IN_DENSE_LEN: u8 = 3;
#[derive(Clone, Copy)]
struct Entry {
    shape: ShapeId,
    proto: Option<ObjectId>,
    epoch: u32,
    list: Option<ObjectId>,
    list_elems: Option<ElementsId>,
    first: u8,
}

impl Entry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        proto: None,
        epoch: 0,
        list: None,
        list_elems: None,
        first: 0,
    };
}

/// Weak per-shape cache of materialized key arrays, valid until a collection frees objects.
/// Storing `ElementsId` avoids re-reading the cached array header on every `Object.keys` hit.
#[derive(Clone, Copy)]
struct OwnKeyEntry {
    shape: ShapeId,
    cached: Option<(ObjectId, ElementsId)>,
    epoch: u64,
}

impl OwnKeyEntry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        cached: None,
        epoch: 0,
    };
}

/// One own enumerable string property of a dynamic shape, stored in insertion order.
/// Holding `Atom` and `PropertyFlags` avoids shape re-lookups while outliving young GC.
#[derive(Clone, Copy)]
pub(crate) struct ShapeKey {
    pub(crate) atom: Atom,
    pub(crate) offset: u16,
    pub(crate) flags: PropertyFlags,
}

#[derive(Clone)]
enum ShapeKeys {
    Empty,
    Unsuitable,
    Plain(Arc<[ShapeKey]>),
}

#[derive(Clone)]
struct ShapeKeyEntry {
    shape: ShapeId,
    keys: ShapeKeys,
}

impl ShapeKeyEntry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        keys: ShapeKeys::Empty,
    };
}

#[derive(Clone, Copy)]
struct AssignEntry {
    shape: ShapeId,
    proto: Option<ObjectId>,
    epoch: u32,
    count: u16,
}

impl AssignEntry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        proto: None,
        epoch: 0,
        count: 0,
    };
}

#[derive(Clone, Copy)]
struct SplitEntry {
    input: StringId,
    sep: StringId,
    lim: u32,
    gc_count: u64,
    cached: Option<(ObjectId, ElementsId)>,
}

impl SplitEntry {
    const EMPTY: Self = Self {
        input: StringId::EMPTY,
        sep: StringId::EMPTY,
        lim: 0,
        gc_count: u64::MAX,
        cached: None,
    };
}

#[derive(Clone, Copy)]
struct ConstArrayEntry {
    chunk: u32,
    index: u32,
    gc_count: u64,
    cached: Option<(ObjectId, ElementsId)>,
}

impl ConstArrayEntry {
    const EMPTY: Self = Self {
        chunk: 0,
        index: 0,
        gc_count: u64::MAX,
        cached: None,
    };
}

/// Packed inline on `NameLists` as two `u64` words so `for-in` steps and `o[k]` reads avoid
/// dereferencing `tables` and cut four separate field stores down to two `u64` writes.
#[derive(Clone, Copy)]
struct ForInHint {
    shape_key: u64,
    gc_offset: u64,
}

impl ForInHint {
    const EMPTY: Self = Self {
        shape_key: u64::MAX,
        gc_offset: u64::MAX,
    };

    #[inline(always)]
    const fn pack_shape_key(shape: ShapeId, key: StringId) -> u64 {
        (shape.0 as u64) | ((key.0 as u64) << 32)
    }

    #[inline(always)]
    const fn pack_gc_offset(gc_count: u32, offset: u16) -> u64 {
        (gc_count as u64) | ((offset as u64) << 32)
    }
}
#[derive(Clone, Copy)]
struct ObjForInEntry {
    id: Option<ObjectId>,
    aux: u32,
    layout_epoch: u32,
    proto_epoch: u32,
    list: Option<ObjectId>,
    list_elems: Option<ElementsId>,
    kind: u8,
}
impl ObjForInEntry {
    const EMPTY: Self = Self {
        id: None,
        aux: 0,
        layout_epoch: 0,
        proto_epoch: 0,
        list: None,
        list_elems: None,
        kind: 0,
    };
}
#[derive(Clone, Copy)]
struct ForInDictHint {
    aux: u32,
    layout_epoch: u32,
    key: StringId,
    gc_count: u32,
    pos: u32,
}
impl ForInDictHint {
    const EMPTY: Self = Self {
        aux: 0,
        layout_epoch: 0,
        key: StringId::EMPTY,
        gc_count: u32::MAX,
        pos: 0,
    };
}
#[derive(Clone, Copy)]
struct ForInIndexHint {
    key: StringId,
    gc_count: u32,
    index: u32,
}
impl ForInIndexHint {
    const EMPTY: Self = Self {
        key: StringId::EMPTY,
        gc_count: u32::MAX,
        index: 0,
    };
}
#[derive(Clone, Copy)]
struct MissingAtomEntry {
    text: StringId,
    gc_count: u32,
    atoms_live: u32,
}
impl MissingAtomEntry {
    const EMPTY: Self = Self {
        text: StringId::EMPTY,
        gc_count: u32::MAX,
        atoms_live: u32::MAX,
    };
}
/// Cached plain-object shape transition for a named `delete o.prop`.
/// Both shapes and the deleted atom stay pinned in `ShapeTable`, so entries never dangle.
#[derive(Clone, Copy)]
pub(crate) struct DeleteEntry {
    pub(crate) shape: ShapeId,
    pub(crate) atom: Atom,
    pub(crate) next: ShapeId,
    pub(crate) offset: u16,
    pub(crate) last: u16,
}

impl DeleteEntry {
    const EMPTY: Self = Self {
        shape: ShapeId::EMPTY,
        atom: Atom::INVALID,
        next: ShapeId::EMPTY,
        offset: 0,
        last: 0,
    };
}

pub(crate) const JSON_LAYOUTS: usize = 512;

pub(crate) struct JsonPlainLayout {
    pub(crate) bytes: Box<[u8]>,
    pub(crate) entries: Box<[(u32, u32, u16)]>,
    pub(crate) key_bytes_len: u32,
    pub(crate) ascii: bool,
    pub(crate) max_offset: u16,
}

#[derive(Clone)]
pub(crate) enum JsonShapePlan {
    Empty,
    Fallback,
    Indexed,
    Plain(Arc<JsonPlainLayout>),
}

#[derive(Clone)]
pub(crate) struct JsonLayoutEntry {
    pub(crate) shape: ShapeId,
    pub(crate) plan: JsonShapePlan,
}

impl JsonLayoutEntry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        plan: JsonShapePlan::Empty,
    };
}

// Prototype ids here are live intrinsics and the epoch rejects reuse after a sweep;
// parse shapes hold only ShapeIds and atoms that the shape table keeps alive.
#[derive(Clone)]
struct JsonCaches {
    layouts: [JsonLayoutEntry; JSON_LAYOUTS],
    protos: Option<(Option<ObjectId>, Option<ObjectId>, u32, u8)>,
    parse_shapes: Option<Box<crate::builtins::json_codec::JsonShapeCache>>,
}

impl JsonCaches {
    fn empty() -> Self {
        Self {
            layouts: core::array::from_fn(|_| JsonLayoutEntry::EMPTY),
            protos: None,
            parse_shapes: None,
        }
    }
}

#[derive(Clone)]
struct Tables {
    for_in: [Entry; FOR_IN_LISTS],
    own_keys: [OwnKeyEntry; LISTS],
    shape_keys: [ShapeKeyEntry; LISTS],
    assign_shapes: [AssignEntry; LISTS],
    split_cache: [SplitEntry; LISTS],
    const_arrays: [ConstArrayEntry; LISTS],
    deletes: [DeleteEntry; LISTS],
    plain_desc_proto: Option<(ObjectId, u32)>,
    plain_desc_root_shape: Option<ShapeId>,
    empty_enum_proto: Option<(ObjectId, u32)>,
    empty_fn_proto: Option<(ObjectId, u32)>,
    empty_arr_proto: Option<(ObjectId, u32)>,
    clean_to_string_protos: Option<u32>,
    clean_to_primitive_protos: Option<u32>,
    clean_date_to_primitive_proto: Option<u32>,
    obj_for_in: [ObjForInEntry; OBJ_FOR_IN_LISTS],
    missing_atoms: [MissingAtomEntry; MISSING_ATOMS],
    dict_hint: ForInDictHint,
    index_hint: ForInIndexHint,
}

impl Tables {
    fn empty() -> Self {
        Self {
            for_in: [Entry::EMPTY; FOR_IN_LISTS],
            own_keys: [OwnKeyEntry::EMPTY; LISTS],
            shape_keys: core::array::from_fn(|_| ShapeKeyEntry::EMPTY),
            assign_shapes: [AssignEntry::EMPTY; LISTS],
            split_cache: [SplitEntry::EMPTY; LISTS],
            const_arrays: [ConstArrayEntry::EMPTY; LISTS],
            deletes: [DeleteEntry::EMPTY; LISTS],
            plain_desc_proto: None,
            plain_desc_root_shape: None,
            empty_enum_proto: None,
            empty_fn_proto: None,
            empty_arr_proto: None,
            clean_to_string_protos: None,
            clean_to_primitive_protos: None,
            clean_date_to_primitive_proto: None,
            obj_for_in: [ObjForInEntry::EMPTY; OBJ_FOR_IN_LISTS],
            missing_atoms: [MissingAtomEntry::EMPTY; MISSING_ATOMS],
            dict_hint: ForInDictHint::EMPTY,
            index_hint: ForInIndexHint::EMPTY,
        }
    }
}

/// Caches own-key lists and lazy JSON codec tables without keeping GC cells alive.
/// Non-JSON realms leave `json` as `None` so bootstrap heap layout stays unchanged.
#[derive(Clone)]
pub(crate) struct NameLists {
    tables: Option<Box<Tables>>,
    json: Option<Box<JsonCaches>>,
    hint: ForInHint,
}

impl NameLists {
    pub(crate) fn new() -> Self {
        Self {
            tables: Some(Box::new(Tables::empty())),
            json: None,
            hint: ForInHint::EMPTY,
        }
    }

    pub(crate) fn clear_root_shape_cache(&mut self) {
        if let Some(tables) = self.tables.as_deref_mut() {
            tables.plain_desc_root_shape = None;
        }
    }

    pub(crate) fn clear_missing_atoms(&mut self) {
        if let Some(tables) = self.tables.as_deref_mut() {
            tables.missing_atoms.fill(MissingAtomEntry::EMPTY);
        }
    }

    /// Builds a zero-allocation placeholder name-list cache for the static VM swap slot.
    /// Leaves the table box unallocated until a real VM writes a cached entry.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            tables: None,
            json: None,
            hint: ForInHint::EMPTY,
        }
    }

    fn tables(&self) -> Option<&Tables> {
        self.tables.as_deref()
    }
    fn tables_mut(&mut self) -> &mut Tables {
        self.tables.get_or_insert_with(|| Box::new(Tables::empty()))
    }
    fn json_mut(&mut self) -> &mut JsonCaches {
        self.json
            .get_or_insert_with(|| Box::new(JsonCaches::empty()))
    }
    fn slot(shape: ShapeId, proto: Option<ObjectId>) -> usize {
        let proto = proto.map_or(0, ObjectId::raw);
        let mixed = (shape.0 ^ proto.rotate_left(16)).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - INDEX_BITS)) as usize
    }
    fn for_in_slot(shape: ShapeId, proto: Option<ObjectId>) -> usize {
        let proto = proto.map_or(0, ObjectId::raw);
        let mixed = (shape.0 ^ proto.rotate_left(16)).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - FOR_IN_BITS)) as usize
    }

    fn shape_slot(shape: ShapeId) -> usize {
        let mixed = shape.0.wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - INDEX_BITS)) as usize
    }

    fn split_slot(input: StringId, sep: StringId, lim: u32) -> usize {
        let mixed = (input.0 ^ sep.0.rotate_left(11) ^ lim).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - INDEX_BITS)) as usize
    }

    fn const_array_slot(chunk: u32, index: u32) -> usize {
        let mixed = (chunk ^ index.rotate_left(16)).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - INDEX_BITS)) as usize
    }

    fn delete_slot(shape: ShapeId, atom: Atom) -> usize {
        let mixed = (shape.0 ^ atom.0.rotate_left(16)).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - INDEX_BITS)) as usize
    }

    #[inline(always)]
    pub(crate) fn find_delete(&self, shape: ShapeId, atom: Atom) -> Option<DeleteEntry> {
        let entry = self.tables()?.deletes[Self::delete_slot(shape, atom)];
        (entry.shape == shape && entry.atom == atom).then_some(entry)
    }

    pub(crate) fn insert_delete(
        &mut self,
        shape: ShapeId,
        atom: Atom,
        next: ShapeId,
        offset: u16,
        last: u16,
    ) {
        self.tables_mut().deletes[Self::delete_slot(shape, atom)] = DeleteEntry {
            shape,
            atom,
            next,
            offset,
            last,
        };
    }

    /// Looks up a cached `for-in` key list for `(shape, proto)` under the current prototype
    /// epoch. Returns `None` on a miss so `for_in_start_register` rebuilds the list.
    #[inline(always)]
    pub(crate) fn find_for_in(
        &self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
    ) -> Option<(ObjectId, ElementsId, u8)> {
        let tables = self.tables()?;
        let entry = tables.for_in[Self::for_in_slot(shape, proto)];
        let same = entry.shape == shape && entry.proto == proto && entry.epoch == epoch;
        if !same {
            return None;
        }
        Some((entry.list?, entry.list_elems?, entry.first))
    }

    pub(crate) fn insert(
        &mut self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
        list: ObjectId,
        list_elems: ElementsId,
        first: u8,
    ) {
        debug_assert_ne!(epoch, u32::MAX);
        self.tables_mut().for_in[Self::for_in_slot(shape, proto)] = Entry {
            shape,
            proto,
            epoch,
            list: Some(list),
            list_elems: Some(list_elems),
            first,
        };
    }

    /// Remembers the non-accessor own slot of the key just yielded by a fast `for-in` step.
    /// Stamped with `gc_count` so a freed and reused `StringId` can never false-match.
    #[inline(always)]
    pub(crate) fn set_hint(&mut self, shape: ShapeId, key: StringId, offset: u16, gc_count: u32) {
        self.hint = ForInHint {
            shape_key: ForInHint::pack_shape_key(shape, key),
            gc_offset: ForInHint::pack_gc_offset(gc_count, offset),
        };
    }

    /// Returns the cached slot offset when `shape`, `key`, and `gc_count` all match the last
    /// `for-in` step, letting `o[k]` skip `key_atom` and `proto_cache::place`.
    #[inline(always)]
    pub(crate) fn hint_slot(&self, shape: ShapeId, key: StringId, gc_count: u32) -> Option<u16> {
        let want = ForInHint::pack_shape_key(shape, key);
        if self.hint.shape_key != want {
            return None;
        }
        let gc_offset = self.hint.gc_offset;
        ((gc_offset as u32) == gc_count).then_some((gc_offset >> 32) as u16)
    }

    /// Returns the packed `(shape, key)` word of the last `for-in` slot hint.
    /// Callers compare the key half first so non-loop keyed reads miss in one load.
    #[inline(always)]
    pub(crate) fn hint_shape_key(&self) -> u64 {
        self.hint.shape_key
    }

    /// Returns the cached slot offset when the hint's collection epoch still matches.
    /// Callers must have already verified both key and dynamic shape against `hint_shape_key`.
    #[inline(always)]
    pub(crate) fn hint_offset_if_gc(&self, gc_count: u32) -> Option<u16> {
        let gc_offset = self.hint.gc_offset;
        ((gc_offset as u32) == gc_count).then_some((gc_offset >> 32) as u16)
    }
    fn obj_for_in_slot(kind: u8, id: Option<ObjectId>, aux: u32) -> usize {
        let raw = id.map_or(0, ObjectId::raw);
        let mixed = (aux ^ raw.rotate_left(13) ^ u32::from(kind)).wrapping_mul(0x9E37_79B1);
        (mixed >> (u32::BITS - OBJ_FOR_IN_BITS)) as usize
    }
    #[inline(always)]
    pub(crate) fn find_obj_for_in(
        &self,
        kind: u8,
        id: Option<ObjectId>,
        aux: u32,
        layout_epoch: u32,
        proto_epoch: u32,
    ) -> Option<(ObjectId, ElementsId)> {
        let entry = self.tables()?.obj_for_in[Self::obj_for_in_slot(kind, id, aux)];
        let same = entry.kind == kind
            && entry.id == id
            && entry.aux == aux
            && entry.layout_epoch == layout_epoch
            && entry.proto_epoch == proto_epoch;
        same.then_some((entry.list?, entry.list_elems?))
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn insert_obj_for_in(
        &mut self,
        kind: u8,
        id: Option<ObjectId>,
        aux: u32,
        layout_epoch: u32,
        proto_epoch: u32,
        list: ObjectId,
        list_elems: ElementsId,
    ) {
        debug_assert_ne!(proto_epoch, u32::MAX);
        let slot = Self::obj_for_in_slot(kind, id, aux);
        self.tables_mut().obj_for_in[slot] = ObjForInEntry {
            id,
            aux,
            layout_epoch,
            proto_epoch,
            list: Some(list),
            list_elems: Some(list_elems),
            kind,
        };
    }
    #[inline(always)]
    pub(crate) fn set_dict_hint(
        &mut self,
        aux: u32,
        layout_epoch: u32,
        key: StringId,
        pos: u32,
        gc_count: u32,
    ) {
        if let Some(tables) = self.tables.as_deref_mut() {
            tables.dict_hint = ForInDictHint {
                aux,
                layout_epoch,
                key,
                gc_count,
                pos,
            };
        }
    }
    #[inline(always)]
    pub(crate) fn hint_dict(&self, aux: u32, key: StringId, gc_count: u32) -> Option<(u32, u32)> {
        let hint = self.tables()?.dict_hint;
        let matched = aux != 0 && hint.aux == aux && hint.key == key && hint.gc_count == gc_count;
        matched.then_some((hint.layout_epoch, hint.pos))
    }
    #[inline(always)]
    pub(crate) fn set_index_hint(&mut self, key: StringId, index: u32, gc_count: u32) {
        if let Some(tables) = self.tables.as_deref_mut() {
            tables.index_hint = ForInIndexHint {
                key,
                gc_count,
                index,
            };
        }
    }
    #[inline(always)]
    pub(crate) fn hint_index(&self, key: StringId, gc_count: u32) -> Option<u32> {
        let hint = self.tables()?.index_hint;
        (key != StringId::EMPTY && hint.key == key && hint.gc_count == gc_count)
            .then_some(hint.index)
    }
    #[inline(always)]
    pub(crate) fn is_missing_atom(&self, text: StringId, gc_count: u32, atoms_live: u32) -> bool {
        let Some(tables) = self.tables() else {
            return false;
        };
        let entry = tables.missing_atoms[(text.0 as usize) & (MISSING_ATOMS - 1)];
        entry.text == text && entry.gc_count == gc_count && entry.atoms_live == atoms_live
    }
    #[inline(always)]
    pub(crate) fn note_missing_atom(&mut self, text: StringId, gc_count: u32, atoms_live: u32) {
        let slot = (text.0 as usize) & (MISSING_ATOMS - 1);
        self.tables_mut().missing_atoms[slot] = MissingAtomEntry {
            text,
            gc_count,
            atoms_live,
        };
    }
    pub(crate) fn json_layout_slot(shape: ShapeId) -> usize {
        (shape.0.wrapping_mul(0x9E37_79B1) >> (u32::BITS - 9)) as usize
    }
    pub(crate) fn json_layouts_mut(&mut self) -> &mut [JsonLayoutEntry; JSON_LAYOUTS] {
        &mut self.json_mut().layouts
    }
    pub(crate) fn json_parse_shapes_mut(
        &mut self,
    ) -> &mut crate::builtins::json_codec::JsonShapeCache {
        self.json_mut()
            .parse_shapes
            .get_or_insert_with(|| Box::new(crate::builtins::json_codec::JsonShapeCache::new()))
    }
}

impl Vm {
    pub(crate) fn json_parse_parts(
        &mut self,
    ) -> (
        &mut crate::heap::Heap,
        &mut crate::atom::AtomTable,
        &mut crate::builtins::json_codec::JsonShapeCache,
    ) {
        let cache = self.name_lists.json_parse_shapes_mut();
        (&mut self.heap, &mut self.atoms, cache)
    }

    #[inline]
    pub(crate) fn json_stringify_parts(
        &mut self,
    ) -> (
        &mut crate::heap::Heap,
        &mut crate::atom::AtomTable,
        &mut [JsonLayoutEntry; JSON_LAYOUTS],
        Vec<u8>,
    ) {
        let buf = self.scratch.take_json_bytes();
        let layouts = self.name_lists.json_layouts_mut();
        (&mut self.heap, &mut self.atoms, layouts, buf)
    }

    #[inline]
    pub(crate) fn return_json_buf(&mut self, buf: Vec<u8>) {
        self.scratch.put_json_bytes(buf);
    }
}

#[inline(always)]
pub(crate) fn find_own_keys(vm: &Vm, shape: ShapeId) -> Option<(ObjectId, ElementsId)> {
    let tables = vm.name_lists.tables()?;
    let entry = tables.own_keys[NameLists::shape_slot(shape)];
    let epoch = vm.heap.shapes.global_proto_epoch();
    entry
        .cached
        .filter(|_| entry.shape == shape && entry.epoch == epoch)
}

pub(crate) fn insert_own_keys(vm: &mut Vm, shape: ShapeId, list: ObjectId, elements: ElementsId) {
    if !shape.is_dynamic() {
        return;
    }
    let epoch = vm.heap.shapes.global_proto_epoch();
    let slot = NameLists::shape_slot(shape);
    vm.name_lists.tables_mut().own_keys[slot] = OwnKeyEntry {
        shape,
        cached: Some((list, elements)),
        epoch,
    };
}

/// Returns a cached split array when the input, separator, limit and GC count still match.
/// A collection bumps `gc_count`, so stale `StringId` reuse cannot false-hit here.
#[inline]
pub(crate) fn find_split(
    vm: &Vm,
    input: StringId,
    sep: StringId,
    lim: u32,
) -> Option<(ObjectId, ElementsId)> {
    let entry = vm.name_lists.tables()?.split_cache[NameLists::split_slot(input, sep, lim)];
    let same = entry.input == input
        && entry.sep == sep
        && entry.lim == lim
        && entry.gc_count == vm.heap.gc_count();
    entry.cached.filter(|_| same)
}

/// Records a split key on its first miss and reports whether it already missed since the
/// last collection, so one-shot splits never allocate a hidden owner or copy on write.
pub(crate) fn mark_split_seen(vm: &mut Vm, input: StringId, sep: StringId, lim: u32) -> bool {
    let slot = NameLists::split_slot(input, sep, lim);
    let gc_count = vm.heap.gc_count();
    let entry = &mut vm.name_lists.tables_mut().split_cache[slot];
    if entry.input == input && entry.sep == sep && entry.lim == lim && entry.gc_count == gc_count {
        return true;
    }
    *entry = SplitEntry {
        input,
        sep,
        lim,
        gc_count,
        cached: None,
    };
    false
}

/// Drops ephemeral key and split caches so cloned realm snapshots start with empty tables.
/// Avoids carrying bootstrap cache entries across independent realms.
pub(crate) fn clear_cached(vm: &mut Vm) {
    vm.name_lists = NameLists::new();
}

/// Remembers the hidden owner and shared elements of a split result until the next collection.
/// The entry is stamped with the current `gc_count` so any collection invalidates it.
pub(crate) fn insert_split(
    vm: &mut Vm,
    input: StringId,
    sep: StringId,
    lim: u32,
    owner: ObjectId,
    elements: ElementsId,
) {
    let slot = NameLists::split_slot(input, sep, lim);
    vm.name_lists.tables_mut().split_cache[slot] = SplitEntry {
        input,
        sep,
        lim,
        gc_count: vm.heap.gc_count(),
        cached: Some((owner, elements)),
    };
}

/// Returns a cached shared const-array owner when chunk, index, and `gc_count` match.
/// Every collection bumps `gc_count`, so freed owners and evicted chunks never false-hit.
#[inline]
pub(crate) fn find_const_array(
    vm: &Vm,
    chunk: ChunkId,
    index: u32,
) -> Option<(ObjectId, ElementsId)> {
    let raw = chunk.0.get();
    let entry = vm.name_lists.tables()?.const_arrays[NameLists::const_array_slot(raw, index)];
    let same = entry.chunk == raw && entry.index == index && entry.gc_count == vm.heap.gc_count();
    entry.cached.filter(|_| same)
}

/// Records a const-array site on its first miss since the last collection.
/// Returns `true` on the second miss so one-shot literals never allocate a hidden owner.
pub(crate) fn mark_const_array_seen(vm: &mut Vm, chunk: ChunkId, index: u32) -> bool {
    let raw = chunk.0.get();
    let slot = NameLists::const_array_slot(raw, index);
    let gc_count = vm.heap.gc_count();
    let entry = &mut vm.name_lists.tables_mut().const_arrays[slot];
    if entry.chunk == raw && entry.index == index && entry.gc_count == gc_count {
        return true;
    }
    *entry = ConstArrayEntry {
        chunk: raw,
        index,
        gc_count,
        cached: None,
    };
    false
}

/// Remembers the hidden owner and shared elements of a const-array literal until next GC.
/// Stamped with `gc_count` so any collection invalidates the entry before IDs can be reused.
pub(crate) fn insert_const_array(
    vm: &mut Vm,
    chunk: ChunkId,
    index: u32,
    owner: ObjectId,
    elements: ElementsId,
) {
    let raw = chunk.0.get();
    let slot = NameLists::const_array_slot(raw, index);
    vm.name_lists.tables_mut().const_arrays[slot] = ConstArrayEntry {
        chunk: raw,
        index,
        gc_count: vm.heap.gc_count(),
        cached: Some((owner, elements)),
    };
}

/// Returns the cached enumerable string keys of dynamic `shape`, or `None` when the shape has
/// index names, private slots or accessors that need the general enumeration path.
pub(crate) fn own_shape_keys(vm: &mut Vm, shape: ShapeId) -> Option<Arc<[ShapeKey]>> {
    if !shape.is_dynamic() {
        return None;
    }
    let slot = NameLists::shape_slot(shape);
    if let Some(entry) = vm.name_lists.tables().map(|t| &t.shape_keys[slot])
        && entry.shape == shape
    {
        return match &entry.keys {
            ShapeKeys::Plain(keys) => Some(Arc::clone(keys)),
            ShapeKeys::Unsuitable | ShapeKeys::Empty => None,
        };
    }
    let built = build_shape_keys(vm, shape);
    let result = built.as_ref().map(Arc::clone);
    let keys = built.map_or(ShapeKeys::Unsuitable, ShapeKeys::Plain);
    vm.name_lists.tables_mut().shape_keys[slot] = ShapeKeyEntry { shape, keys };
    result
}

fn build_shape_keys(vm: &Vm, shape: ShapeId) -> Option<Arc<[ShapeKey]>> {
    let mut out = Vec::new();
    let mut cursor = shape;
    while cursor.is_dynamic() {
        let node = vm.heap.shapes.shape(cursor)?;
        if !push_shape_key(vm, node.last_atom(), node.last_slot(), &mut out) {
            return None;
        }
        cursor = node.parent().unwrap_or(ShapeId::EMPTY);
    }
    out.reverse();
    Some(out.into())
}

fn push_shape_key(
    vm: &Vm,
    atom: Atom,
    slot: crate::shape::PropSlot,
    out: &mut Vec<ShapeKey>,
) -> bool {
    if atom.is_symbol() {
        return private_raw_atom(atom).is_none();
    }
    if atom_index(vm, atom).is_some() {
        return false;
    }
    if !slot.flags.contains(PropertyFlags::ENUMERABLE) {
        return true;
    }
    if slot.flags.is_accessor() {
        return false;
    }
    out.push(ShapeKey {
        atom,
        offset: slot.offset,
        flags: slot.flags,
    });
    true
}

const NO_PLAIN_ASSIGN: u32 = u32::MAX;

/// Returns the property count when every slot of `shape` can be copied onto an empty object
/// with prototype `dest_proto` directly, without calling setters or changing key order.
#[inline(always)]
pub(crate) fn plain_assign_count(
    vm: &mut Vm,
    shape: ShapeId,
    dest_proto: Option<ObjectId>,
) -> Option<u16> {
    if !shape.is_dynamic() {
        return None;
    }
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let slot = NameLists::slot(shape, dest_proto);
    let entry = vm.name_lists.tables().map(|t| t.assign_shapes[slot]);
    if let Some(entry) = entry
        && entry.shape == shape
        && entry.proto == dest_proto
        && entry.epoch == epoch
    {
        return Some(entry.count);
    }
    let raw = plain_assign_count_slow(vm, shape, dest_proto, slot);
    (raw != NO_PLAIN_ASSIGN).then_some(raw as u16)
}

#[cold]
#[inline(never)]
fn plain_assign_count_slow(
    vm: &mut Vm,
    shape: ShapeId,
    dest_proto: Option<ObjectId>,
    slot: usize,
) -> u32 {
    let Some(count) = check_plain_assign(vm, shape, dest_proto) else {
        return NO_PLAIN_ASSIGN;
    };
    if let Some(proto) = dest_proto {
        watch(vm, proto, None);
    }
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    vm.name_lists.tables_mut().assign_shapes[slot] = AssignEntry {
        shape,
        proto: dest_proto,
        epoch,
        count,
    };
    u32::from(count)
}

fn check_plain_assign(vm: &Vm, shape: ShapeId, dest_proto: Option<ObjectId>) -> Option<u16> {
    let mut cursor = shape;
    let mut count = 0u16;
    while cursor != ShapeId::EMPTY {
        let node = vm.heap.shapes.shape(cursor)?;
        let atom = node.last_atom();
        if node.last_slot().flags != PropertyFlags::DEFAULT
            || atom.is_symbol()
            || atom_index(vm, atom).is_some()
            || !adds_freely(vm, dest_proto, atom)
        {
            return None;
        }
        cursor = node.parent()?;
        count += 1;
    }
    Some(count)
}

fn adds_freely(vm: &Vm, start: Option<ObjectId>, atom: Atom) -> bool {
    let mut current = start;
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Ordinary
            || header.shape == ShapeId::PROXY
            || vm.global_object == Some(id)
        {
            return false;
        }
        if let Some((flags, _, _)) = own_private(vm, id, atom) {
            return flags.is_writable() && !flags.is_accessor();
        }
        current = header.proto;
    }
    true
}

/// Reports whether `shape` currently occupies its slot in the remembered shape-key cache.
/// Used by unit tests to verify survival across young collections and bounded eviction.
#[cfg(test)]
pub(crate) fn has_cached_shape_keys(vm: &Vm, shape: ShapeId) -> bool {
    let Some(tables) = vm.name_lists.tables() else {
        return false;
    };
    let slot = NameLists::shape_slot(shape);
    let entry = &tables.shape_keys[slot];
    entry.shape == shape && matches!(entry.keys, ShapeKeys::Plain(_))
}
