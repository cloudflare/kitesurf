// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cached per-shape key lists and prototype checks shared across loops and `Object` statics.
//! Entries stay bounded and hold no strings, so dead text is collected while shape keys live.

use std::sync::Arc;

use crate::atom::Atom;
use crate::heap::ObjectKind;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, StringId, Value};

use super::Vm;
use super::call_cold::private_raw_atom;
use super::ic::watch;
use super::property::own_private;
use super::property_cold::atom_index;

const INDEX_BITS: u32 = 6;
const LISTS: usize = 1 << INDEX_BITS;
const FOR_IN_BITS: u32 = 8;
const FOR_IN_LISTS: usize = 1 << FOR_IN_BITS;

#[derive(Clone, Copy)]
struct Entry {
    shape: ShapeId,
    proto: Option<ObjectId>,
    epoch: u32,
    list: Option<ObjectId>,
}

impl Entry {
    const EMPTY: Self = Self {
        shape: ShapeId::DICT,
        proto: None,
        epoch: 0,
        list: None,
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
/// Holding `Atom` rather than `StringId` lets the cache outlive young collections safely.
#[derive(Clone, Copy)]
pub(crate) struct ShapeKey {
    pub(crate) atom: Atom,
    pub(crate) offset: u16,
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

#[derive(Clone, Copy)]
struct ForInHint {
    shape: ShapeId,
    key: StringId,
    gc_count: u32,
    offset: u16,
}

impl ForInHint {
    const EMPTY: Self = Self {
        shape: ShapeId::EMPTY,
        key: StringId::EMPTY,
        gc_count: 0,
        offset: 0,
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

pub(crate) const JSON_LAYOUTS: usize = 128;

pub(crate) struct JsonPlainLayout {
    pub(crate) bytes: Box<[u8]>,
    pub(crate) entries: Box<[(u32, u32, u16)]>,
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
    protos: Option<(Option<ObjectId>, Option<ObjectId>, u32)>,
    buf: Vec<u8>,
    parse_shapes: Option<Box<crate::builtins::json_codec::JsonShapeCache>>,
}

impl JsonCaches {
    fn empty() -> Self {
        Self {
            layouts: core::array::from_fn(|_| JsonLayoutEntry::EMPTY),
            protos: None,
            buf: Vec::new(),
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
    empty_enum_proto: Option<(ObjectId, u32)>,
    empty_fn_proto: Option<(ObjectId, u32)>,
    clean_to_string_protos: Option<u32>,
    clean_to_primitive_protos: Option<u32>,
    hint: ForInHint,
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
            empty_enum_proto: None,
            empty_fn_proto: None,
            clean_to_string_protos: None,
            clean_to_primitive_protos: None,
            hint: ForInHint::EMPTY,
        }
    }
}

/// Caches own-key lists and lazy JSON codec tables without keeping GC cells alive.
/// Non-JSON realms leave `json` as `None` so bootstrap heap layout stays unchanged.
#[derive(Clone)]
pub(crate) struct NameLists {
    tables: Option<Box<Tables>>,
    json: Option<Box<JsonCaches>>,
}

impl NameLists {
    pub(crate) fn new() -> Self {
        Self {
            tables: Some(Box::new(Tables::empty())),
            json: None,
        }
    }

    /// Builds a zero-allocation placeholder name-list cache for the static VM swap slot.
    /// Leaves the table box unallocated until a real VM writes a cached entry.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            tables: None,
            json: None,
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

    pub(crate) fn find(
        &self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
    ) -> Option<ObjectId> {
        let entry = self.tables()?.for_in[Self::for_in_slot(shape, proto)];
        let same = entry.shape == shape && entry.proto == proto && entry.epoch == epoch;
        entry.list.filter(|_| same)
    }

    /// Looks up a cached `for-in` list and whether `proto` is known empty in one table read.
    /// Avoids a second table lookup and an out-of-line `proto_is_empty_for_in` call on hits.
    #[inline(always)]
    pub(crate) fn find_for_in(
        &self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
    ) -> Option<(ObjectId, bool)> {
        let tables = self.tables()?;
        let entry = tables.for_in[Self::for_in_slot(shape, proto)];
        let same = entry.shape == shape && entry.proto == proto && entry.epoch == epoch;
        let list = entry.list.filter(|_| same)?;
        let empty_proto = proto.is_none_or(|p| tables.empty_enum_proto == Some((p, epoch)));
        Some((list, empty_proto))
    }

    pub(crate) fn insert(
        &mut self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        epoch: u32,
        list: ObjectId,
    ) {
        self.tables_mut().for_in[Self::for_in_slot(shape, proto)] = Entry {
            shape,
            proto,
            epoch,
            list: Some(list),
        };
    }

    /// Remembers the non-accessor own slot of the key just yielded by a fast `for-in` step.
    /// Stamped with `gc_count` so a freed and reused `StringId` can never false-match.
    #[inline(always)]
    pub(crate) fn set_hint(&mut self, shape: ShapeId, key: StringId, offset: u16, gc_count: u32) {
        if let Some(tables) = self.tables.as_deref_mut() {
            tables.hint = ForInHint {
                shape,
                key,
                gc_count,
                offset,
            };
        }
    }

    /// Returns the cached slot offset when `shape`, `key`, and `gc_count` all match the last
    /// `for-in` step, letting `o[k]` skip `key_atom` and `proto_cache::place`.
    #[inline(always)]
    pub(crate) fn hint_slot(&self, shape: ShapeId, key: StringId, gc_count: u32) -> Option<u16> {
        let hint = self.tables()?.hint;
        let matched = hint.shape == shape && hint.key == key && hint.gc_count == gc_count;
        matched.then_some(hint.offset)
    }

    pub(crate) fn json_layout_slot(shape: ShapeId) -> usize {
        (shape.0.wrapping_mul(0x9E37_79B1) >> (u32::BITS - 7)) as usize
    }

    pub(crate) fn json_stringify_parts(
        &mut self,
    ) -> (&mut [JsonLayoutEntry; JSON_LAYOUTS], Vec<u8>) {
        let json = self.json_mut();
        let buf = core::mem::take(&mut json.buf);
        (&mut json.layouts, buf)
    }

    pub(crate) fn return_json_buf(&mut self, buf: Vec<u8>) {
        if buf.capacity() > 0 && buf.capacity() <= 4096 {
            self.json_mut().buf = buf;
        }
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

    pub(crate) fn json_stringify_parts(
        &mut self,
    ) -> (
        &mut crate::heap::Heap,
        &mut crate::atom::AtomTable,
        &mut [JsonLayoutEntry; JSON_LAYOUTS],
        Vec<u8>,
    ) {
        let (layouts, buf) = self.name_lists.json_stringify_parts();
        (&mut self.heap, &mut self.atoms, layouts, buf)
    }

    pub(crate) fn return_json_buf(&mut self, buf: Vec<u8>) {
        self.name_lists.return_json_buf(buf);
    }
}

pub(crate) fn json_plain_protos(vm: &mut Vm) -> (bool, bool) {
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let cached = vm.name_lists.json.as_deref().and_then(|j| j.protos);
    if cached == Some((object_proto, array_proto, epoch)) {
        return (true, true);
    }
    let o_plain =
        object_proto.is_none_or(|id| super::plain_object::lacks_inherited(vm, id, Atom::TO_JSON));
    let a_plain =
        array_proto.is_none_or(|id| super::plain_object::lacks_inherited(vm, id, Atom::TO_JSON));
    if o_plain && a_plain {
        if let Some(id) = object_proto {
            watch(vm, id, None);
        }
        if let Some(id) = array_proto {
            watch(vm, id, None);
        }
        let epoch = vm.heap.shapes.global_proto_epoch() as u32;
        vm.name_lists.json_mut().protos = Some((object_proto, array_proto, epoch));
    }
    (o_plain, a_plain)
}

pub(crate) fn is_known_empty_for_in_proto(vm: &Vm, proto: ObjectId) -> bool {
    if vm.heap.elements_of(proto).is_some() {
        return false;
    }
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let Some(t) = vm.name_lists.tables() else {
        return false;
    };
    if t.empty_enum_proto == Some((proto, epoch)) {
        return true;
    }
    t.empty_fn_proto == Some((proto, epoch))
        && vm
            .intrinsics
            .object_proto
            .is_none_or(|op| vm.heap.elements_of(op).is_none())
}

pub(crate) fn proto_is_empty_for_in(vm: &mut Vm, proto: Option<ObjectId>) -> bool {
    let Some(proto_id) = proto else {
        return true;
    };
    if is_known_empty_for_in_proto(vm, proto_id) {
        return true;
    }
    let is_obj = Some(proto_id) == vm.intrinsics.object_proto;
    let is_fn = !is_obj && Some(proto_id) == vm.intrinsics.function_proto;
    if !is_obj && !is_fn {
        return false;
    }
    let header = vm.heap.header(proto_id);
    let ok_kind = if is_obj {
        header.kind == ObjectKind::Ordinary && header.proto.is_none()
    } else {
        header.kind == ObjectKind::NativeFn && header.proto == vm.intrinsics.object_proto
    };
    if !ok_kind
        || header.shape == ShapeId::PROXY
        || header.elements.is_some()
        || vm.global_object == Some(proto_id)
    {
        return false;
    }
    if is_fn && !proto_is_empty_for_in(vm, header.proto) {
        return false;
    }
    let clean = crate::vm::plain_object::visit_names(vm, proto_id, |property| {
        !property.flags.contains(PropertyFlags::ENUMERABLE)
    });
    if !clean {
        return false;
    }
    watch(vm, proto_id, None);
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let tables = vm.name_lists.tables_mut();
    if is_obj {
        tables.empty_enum_proto = Some((proto_id, epoch));
    } else {
        tables.empty_fn_proto = Some((proto_id, epoch));
    }
    true
}

pub(crate) fn clean_to_string_protos(vm: &mut Vm) -> bool {
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    if vm
        .name_lists
        .tables()
        .is_some_and(|t| t.clean_to_string_protos == Some(epoch))
    {
        return true;
    }
    let Some(obj_proto) = vm.intrinsics.object_proto else {
        return false;
    };
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let header = vm.heap.header(obj_proto);
    let clean_obj = header.proto.is_none()
        && header.kind == ObjectKind::Ordinary
        && header.shape != ShapeId::PROXY
        && vm.global_object != Some(obj_proto)
        && own_private(vm, obj_proto, tag_atom).is_none();
    if !clean_obj {
        return false;
    }
    let protos = [
        vm.intrinsics.array_proto,
        vm.intrinsics.regexp_proto,
        vm.intrinsics.function_proto,
        vm.intrinsics.string_proto,
        vm.intrinsics.number_proto,
        vm.intrinsics.boolean_proto,
    ];
    for proto in protos {
        let Some(p) = proto else {
            return false;
        };
        let header = vm.heap.header(p);
        let clean = header.proto == Some(obj_proto)
            && !matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            && header.shape != ShapeId::PROXY
            && vm.global_object != Some(p)
            && own_private(vm, p, tag_atom).is_none();
        if !clean {
            return false;
        }
    }
    watch(vm, obj_proto, None);
    for p in protos.into_iter().flatten() {
        watch(vm, p, None);
    }
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    vm.name_lists.tables_mut().clean_to_string_protos = Some(epoch);
    true
}

fn has_data_object(vm: &Vm, id: ObjectId, atom: Atom, expected: ObjectId) -> bool {
    own_private(vm, id, atom)
        .is_some_and(|(flags, val, _)| !flags.is_accessor() && val == Value::from_object(expected))
}

/// Reports whether `Object.prototype` and `Array.prototype` keep their default conversion hooks.
/// Watching both prototypes invalidates the cached epoch on any mutation or prototype change.
pub(crate) fn clean_to_primitive_protos(vm: &mut Vm) -> bool {
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    if vm
        .name_lists
        .tables()
        .is_some_and(|t| t.clean_to_primitive_protos == Some(epoch))
    {
        return true;
    }
    clean_to_primitive_protos_slow(vm)
}

#[inline(never)]
fn clean_to_primitive_protos_slow(vm: &mut Vm) -> bool {
    let (Some(obj_proto), Some(arr_proto)) =
        (vm.intrinsics.object_proto, vm.intrinsics.array_proto)
    else {
        return false;
    };
    let (Some(obj_val_of), Some(obj_to_str), Some(arr_to_str), Some(arr_join)) = (
        vm.intrinsics.object_value_of,
        vm.intrinsics.object_to_string,
        vm.intrinsics.array_to_string,
        vm.intrinsics.array_join,
    ) else {
        return false;
    };
    let prim_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let obj_h = vm.heap.header(obj_proto);
    let clean_obj = obj_h.proto.is_none()
        && obj_h.kind == ObjectKind::Ordinary
        && obj_h.shape != ShapeId::PROXY
        && vm.global_object != Some(obj_proto)
        && own_private(vm, obj_proto, prim_atom).is_none()
        && own_private(vm, obj_proto, tag_atom).is_none()
        && has_data_object(vm, obj_proto, Atom::VALUE_OF, obj_val_of)
        && has_data_object(vm, obj_proto, Atom::TO_STRING, obj_to_str);
    if !clean_obj {
        return false;
    }
    let join_atom = vm.atoms.intern("join");
    let arr_h = vm.heap.header(arr_proto);
    let clean_arr = arr_h.proto == Some(obj_proto)
        && !matches!(arr_h.kind, ObjectKind::Host | ObjectKind::Proxy)
        && arr_h.shape != ShapeId::PROXY
        && vm.global_object != Some(arr_proto)
        && own_private(vm, arr_proto, prim_atom).is_none()
        && own_private(vm, arr_proto, Atom::VALUE_OF).is_none()
        && has_data_object(vm, arr_proto, Atom::TO_STRING, arr_to_str)
        && has_data_object(vm, arr_proto, join_atom, arr_join);
    if !clean_arr {
        return false;
    }
    watch(vm, obj_proto, None);
    watch(vm, arr_proto, None);
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    vm.name_lists.tables_mut().clean_to_primitive_protos = Some(epoch);
    true
}

#[inline]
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
    });
    true
}

/// Reports whether `proto` and its ancestors are plain ordinary objects with none of `fields`.
/// Watched prototypes bump the global epoch on any write, invalidating the cached answer.
pub(crate) fn has_no_desc_fields(vm: &mut Vm, proto: Option<ObjectId>, fields: &[Atom; 6]) -> bool {
    let Some(proto) = proto else {
        return true;
    };
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    if vm.name_lists.tables().and_then(|t| t.plain_desc_proto) == Some((proto, epoch)) {
        return true;
    }
    if !check_no_desc_fields(vm, proto, fields) {
        return false;
    }
    watch(vm, proto, None);
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    vm.name_lists.tables_mut().plain_desc_proto = Some((proto, epoch));
    true
}

fn check_no_desc_fields(vm: &Vm, start: ObjectId, fields: &[Atom; 6]) -> bool {
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Ordinary
            || header.shape == ShapeId::PROXY
            || vm.global_object == Some(id)
        {
            return false;
        }
        if fields
            .iter()
            .any(|&atom| own_private(vm, id, atom).is_some())
        {
            return false;
        }
        current = header.proto;
    }
    true
}

/// Returns the property count when every slot of `shape` can be copied onto an empty object
/// with prototype `dest_proto` directly, without calling setters or changing key order.
pub(crate) fn plain_assign_count(
    vm: &mut Vm,
    shape: ShapeId,
    dest_proto: Option<ObjectId>,
) -> Option<u16> {
    if !shape.is_dynamic() {
        return None;
    }
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let slot = NameLists::slot(shape, dest_proto);
    let entry = vm.name_lists.tables().map(|t| t.assign_shapes[slot]);
    if let Some(entry) = entry
        && entry.shape == shape
        && entry.proto == dest_proto
        && entry.epoch == epoch
    {
        return Some(entry.count);
    }
    let count = check_plain_assign(vm, shape, dest_proto)?;
    if let Some(proto) = dest_proto {
        watch(vm, proto, None);
    }
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    vm.name_lists.tables_mut().assign_shapes[slot] = AssignEntry {
        shape,
        proto: dest_proto,
        epoch,
        count,
    };
    Some(count)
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
