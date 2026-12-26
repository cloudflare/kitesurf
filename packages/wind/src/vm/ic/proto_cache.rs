// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A shape says nothing about the prototype, so one site can meet many prototypes with one
//! shape. All sites share this table, keyed by prototype and name, instead of growing their own.

use crate::atom::Atom;
use crate::compiler::bytecode::IcKind;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::shape::PropSlot;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::call_cold::is_private_atom;
use crate::vm::property::{Entry as OwnEntry, own_private, read_own_slot};
use crate::vm::property_cold::closure_has_prototype;
use crate::vm::Vm;
use crate::vm::upvalue::creates_on_first_use;
use super::answer;
use super::index_cache::{INDEX_CHAINS, Indices};

#[path = "proto_additions.rs"]
mod additions;
pub(crate) use additions::inherited_allows_addition;
const INDEX_BITS: u32 = 12;
const ENTRIES: usize = 1 << INDEX_BITS;
pub(super) const ROOT_ADDITIONS: usize = 64;
const ACCESSORS: usize = ENTRIES / 4;
const GETTERS: usize = 1024;
pub(crate) const GETTER_SLOTS: u32 = GETTERS as u32;
const TYPED_LENGTHS: usize = 256;
/// Stands for "not in the first prototype's shape"; no object can ever have this shape.
/// The reserved shapes would not do, because a prototype can be a dictionary or empty.
pub(crate) const NO_HOLDER: ShapeId = ShapeId(u32::MAX);
/// Remembered instead of what the getter returned, because that can differ for every read.
/// Either half is `undefined` when the property has none.
#[derive(Clone, Copy)]
pub(crate) struct Accessor {
    pub(crate) getter: Value,
    pub(crate) setter: Value,
}
pub(super) const ACCESSOR_OWN: u8 = 1 << 0;
pub(super) const ACCESSOR_SETTER: u8 = 1 << 1;
pub(super) const ACCESSOR_ABOVE: u8 = 1 << 2;
pub(super) const ACCESSOR_SHAPE: u8 = 1 << 6;
const ACCESSOR_NATIVE: u8 = 1 << 7;
pub(super) const GETTERS_MASK: usize = GETTERS - 1;
pub(super) const CODE_EPOCH_MASK: u32 = 0x00FF_FFFF;
pub(super) const TRIVIAL_SHIFT: u32 = 3;
pub(super) const TRIVIAL_MASK: u8 = 0x07;

/// One pre-resolved getter or setter for the accessor IC fast path.
#[derive(Clone, Copy)]
pub(crate) enum FastTarget {
    #[allow(dead_code)]
    None,
    Js(crate::vm::call::Target),
    Native(u32),
}

/// One pre-resolved accessor target: skips dict/proto lookups and `find_plain`.
/// Packs 24-bit `code_epoch` with flags and trivial tag; native targets keep their
/// table index in `trivial_data` and the flag bit in the tag byte.
#[derive(Clone, Copy)]
pub(super) struct GetterEntry {
    pub(super) subject: u64,
    pub(super) epoch: u32,
    pub(super) code_epoch_flags: u32,
    pub(super) trivial_data: u64,
    pub(super) target: Option<crate::vm::call::Target>,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<GetterEntry>() == 56);

#[inline(always)]
fn is_native_entry(entry: &GetterEntry) -> bool {
    entry.code_epoch_flags as u8 & ACCESSOR_NATIVE != 0
}

#[inline(always)]
fn entry_fast_target(entry: &GetterEntry, code_epoch: u32) -> Option<FastTarget> {
    if is_native_entry(entry) {
        return Some(FastTarget::Native(entry.trivial_data as u32));
    }
    let target = entry.target?;
    (entry.code_epoch() == code_epoch).then_some(FastTarget::Js(target))
}

fn native_entry(subject: u64, epoch: u32, code_epoch: u32, flags: u8, index: u32) -> GetterEntry {
    let code_epoch_flags =
        ((code_epoch & CODE_EPOCH_MASK) << 8) | u32::from(flags) | u32::from(ACCESSOR_NATIVE);
    GetterEntry {
        subject,
        epoch,
        code_epoch_flags,
        trivial_data: u64::from(index),
        target: None,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Found {
    Data(Value),
    Accessor(Accessor),
}
/// What an entry is about, as one number, so that finding it takes a single comparison. No
/// object and no shape that is looked up here has the number zero, which marks empty entries.
pub(super) fn subject(id: u32, atom: Atom) -> u64 {
    (u64::from(id) << 32) | u64::from(atom.0)
}
#[derive(Clone, Copy)]
pub(super) struct Key {
    pub(super) subject: u64,
    epoch: u32,
    /// A value held further up depends on every object below it, and those can be in any epoch
    /// bucket. Values on the first prototype use its own bucket, so unrelated writes spare them.
    above: bool,
    missing: bool,
}
#[derive(Clone, Copy)]
pub(super) struct Entry<T> {
    pub(super) key: Key,
    value: T,
}
#[derive(Clone, Copy)]
pub(super) struct Addition {
    subject: u64,
    epoch: u32,
}
impl Addition {
    const EMPTY: Self = Self {
        subject: 0,
        epoch: 0,
    };
}
const NO_SLOT: u32 = u32::MAX;
#[inline(always)]
fn pack_slot(slot: Option<PropSlot>) -> u32 {
    let Some(slot) = slot else { return NO_SLOT };
    u32::from(slot.offset) | (u32::from(slot.flags.0) << 16)
}
#[inline(always)]
fn unpack_slot(packed: u32) -> Option<PropSlot> {
    (packed != NO_SLOT).then_some(PropSlot {
        offset: packed as u16,
        flags: crate::shape::PropertyFlags((packed >> 16) as u8),
    })
}
/// Where a shape has a property, if at all. A shape never changes and no other one gets its
/// number, so unlike everything else here this never becomes wrong.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub(super) subject: u64,
    slot: u32,
}
impl Place {
    const EMPTY: Self = Self {
        subject: 0,
        slot: NO_SLOT,
    };
}
impl Key {
    const EMPTY: Self = Self {
        subject: 0,
        epoch: 0,
        above: false,
        missing: false,
    };
}
impl Entry<Value> {
    const EMPTY: Self = Self {
        key: Key::EMPTY,
        value: Value::UNDEFINED,
    };
}
impl Entry<Accessor> {
    const EMPTY: Self = Self {
        key: Key::EMPTY,
        value: Accessor {
            getter: Value::UNDEFINED,
            setter: Value::UNDEFINED,
        },
    };
}
/// Boxed because embedders move the `Vm` in and out of its owner around host callbacks,
/// and the table would otherwise be copied each time. Tables are allocated on first insert.
pub(crate) struct ProtoCache {
    pub(super) entries: Option<Box<[Entry<Value>]>>,
    accessors: Option<Box<[Entry<Accessor>]>>,
    additions: Option<Box<[Addition]>>,
    pub(super) root_additions: Option<Box<[Addition]>>,
    pub(super) root_addition_epoch: u32,
    pub(super) places: Option<Box<[Place]>>,
    pub(super) last_absent: u64,
    pub(super) indices: [Indices; INDEX_CHAINS],
    pub(super) dv_byte_length_epoch: u64,
    pub(crate) proxy_define_clear_epoch: u64,
    pub(crate) key_cache_gc: u64,
    pub(crate) key_cache: [u64; 16],
    pub(super) getters: Option<Box<[GetterEntry]>>,
    typed_lengths: Option<Box<[u64; TYPED_LENGTHS]>>,
    getter_misses: u64,
}
fn table<T: Copy, const N: usize>(slot: &mut Option<Box<[T]>>, empty: T) -> &mut [T] {
    slot.get_or_insert_with(|| vec![empty; N].into_boxed_slice())
}
pub(super) fn getters_mut(vm: &mut Vm) -> &mut [GetterEntry] {
    table::<GetterEntry, GETTERS>(&mut vm.proto_cache.getters, GetterEntry::EMPTY)
}
/// Clears a table that was allocated already and leaves a missing one missing.
fn clear_table<T: Copy>(slot: &mut Option<Box<[T]>>, empty: T) {
    if let Some(entries) = slot.as_deref_mut() {
        entries.fill(empty);
    }
}
impl ProtoCache {
    pub(crate) fn empty() -> Self {
        Self {
            entries: None,
            accessors: None,
            additions: None,
            root_additions: None,
            root_addition_epoch: 1,
            places: None,
            last_absent: u64::MAX,
            indices: [Indices::EMPTY; INDEX_CHAINS],
            dv_byte_length_epoch: u64::MAX,
            proxy_define_clear_epoch: u64::MAX,
            key_cache_gc: u64::MAX,
            key_cache: [0; 16],
            getters: None,
            typed_lengths: None,
            getter_misses: 0,
        }
    }
    pub(crate) fn new() -> Self {
        Self::empty()
    }
    pub(crate) fn reset(&mut self) {
        *self = Self::empty();
    }
    pub(crate) fn clear(&mut self) {
        clear_table(&mut self.entries, Entry::<Value>::EMPTY);
        clear_table(&mut self.accessors, Entry::<Accessor>::EMPTY);
        clear_table(&mut self.additions, Addition::EMPTY);
        clear_table(&mut self.root_additions, Addition::EMPTY);
        self.root_addition_epoch = 1;
        clear_table(&mut self.places, Place::EMPTY);
        self.last_absent = u64::MAX;
        self.indices.fill(Indices::EMPTY);
        self.dv_byte_length_epoch = u64::MAX;
        self.proxy_define_clear_epoch = u64::MAX;
        self.key_cache_gc = u64::MAX;
        self.key_cache.fill(0);
        clear_table(&mut self.getters, GetterEntry::EMPTY);
        if let Some(entries) = self.typed_lengths.as_deref_mut() {
            entries.fill(0);
        }
        self.getter_misses = 0;
    }
    pub(crate) fn clear_additions(&mut self) {
        clear_table(&mut self.additions, Addition::EMPTY);
    }
    #[inline]
    pub(crate) fn bump_root_additions(&mut self) {
        let next = self.root_addition_epoch.wrapping_add(1);
        if next == 0 {
            self.clear_additions();
            clear_table(&mut self.root_additions, Addition::EMPTY);
            self.root_addition_epoch = 1;
        } else {
            self.root_addition_epoch = next;
        }
    }
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_none()
            && self.places.is_none()
            && self.additions.is_none()
            && self.root_additions.is_none()
            && self.accessors.is_none()
            && self.getters.is_none()
            && self.typed_lengths.is_none()
    }
    #[cfg(test)]
    pub(crate) fn getter_misses(&self) -> u64 {
        self.getter_misses
    }
}
impl Clone for ProtoCache {
    /// Every table is a pure cache invalidated by epochs, so a clone starts empty.
    fn clone(&self) -> Self {
        Self::empty()
    }
}
/// Whether assigning `atom` to an object that lacks it, and inherits from `start`, creates an
/// own property. A setter, a read-only value or a proxy on the chain decides otherwise.
#[inline]
pub(super) fn index_of(id: u32, atom: Atom) -> usize {
    let mixed = (id ^ atom.0.rotate_left(16)).wrapping_mul(0x9E37_79B1);
    (mixed >> (u32::BITS - INDEX_BITS)) as usize
}
/// Finds a property of a shape. A site that has met more shapes than it can hold asks this
/// every time, and searching the shape itself takes several times as long.
#[inline(always)]
pub(crate) fn place_inline(vm: &mut Vm, shape: ShapeId, atom: Atom) -> Option<PropSlot> {
    if !shape.is_dynamic() {
        return None;
    }
    let subj = subject(shape.0, atom);
    let index = index_of(shape.0, atom) & !1;
    if let Some(places) = vm.proto_cache.places.as_deref() {
        let first = places[index];
        if first.subject == subj {
            return unpack_slot(first.slot);
        }
        let second = places[index ^ 1];
        if second.subject == subj {
            return unpack_slot(second.slot);
        }
    }
    unpack_slot(place_miss(vm, shape, atom, subj, index))
}
#[inline(never)]
fn place_packed(vm: &mut Vm, shape: ShapeId, atom: Atom) -> u32 {
    pack_slot(place_inline(vm, shape, atom))
}
#[cold]
#[inline(never)]
fn place_miss(vm: &mut Vm, shape: ShapeId, atom: Atom, subject: u64, index: usize) -> u32 {
    let slot = pack_slot(vm.heap.shapes.lookup(shape, atom));
    let places = table::<Place, ENTRIES>(&mut vm.proto_cache.places, Place::EMPTY);
    let prev = places[index].subject;
    if prev != 0 && prev != subject {
        places[index ^ 1] = places[index];
    }
    places[index] = Place { subject, slot };
    slot
}
#[inline(always)]
pub(crate) fn place(vm: &mut Vm, shape: ShapeId, atom: Atom) -> Option<PropSlot> {
    unpack_slot(place_packed(vm, shape, atom))
}
#[inline(always)]
pub(crate) fn is_absent_in_shape(vm: &mut Vm, shape: ShapeId, atom: Atom) -> bool {
    let key = subject(shape.0, atom);
    (vm.proto_cache.last_absent != u64::MAX && vm.proto_cache.last_absent == key)
        || place(vm, shape, atom).is_none()
}
#[inline(always)]
pub(super) fn getter_set(holder: u32, atom: Atom) -> usize {
    (index_of(holder, atom) & (GETTERS - 1)) & !3
}
/// Probes both ways of the 2-way `getters` set for an ordinary receiver without a cached
/// `pair_base`, serving megamorphic sites and `Reflect.get` on the shared table layout.
#[inline(always)]
pub(crate) fn probe_ordinary_getter_set(
    vm: &Vm,
    word0: u64,
    id: ObjectId,
    atom: Atom,
    is_setter: bool,
) -> Option<FastTarget> {
    let getters = vm.proto_cache.getters.as_deref()?;
    if word0 as u32 == ShapeId::DICT.0 {
        return probe_own_accessor(vm, getters, id, atom, is_setter);
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32)?;
    let set = getter_set(proto.raw(), atom);
    validate_proto_accessor(vm, getters, proto, atom, set as u32, is_setter)
        .or_else(|| validate_proto_accessor(vm, getters, proto, atom, (set + 2) as u32, is_setter))
}
#[inline(always)]
pub(crate) fn probe_place(vm: &Vm, shape: ShapeId, atom: Atom) -> Option<Option<PropSlot>> {
    if !shape.is_dynamic() {
        return Some(None);
    }
    let places = vm.proto_cache.places.as_deref()?;
    let subject = subject(shape.0, atom);
    let index = index_of(shape.0, atom) & !1;
    for way in [index, index ^ 1] {
        let known = places[way];
        if known.subject == subject {
            return Some(unpack_slot(known.slot));
        }
    }
    None
}
#[inline(always)]
pub(super) fn epoch(vm: &Vm, start: ObjectId, above: bool) -> u32 {
    if above {
        vm.heap.shapes.global_proto_epoch() as u32
    } else {
        vm.heap.shapes.proto_epoch_for(start)
    }
}
#[inline(always)]
fn probe_entry<T: Copy, const N: usize>(
    vm: &Vm,
    entries: &Option<Box<[Entry<T>]>>,
    start: ObjectId,
    atom: Atom,
) -> Option<Entry<T>> {
    let entries = entries.as_deref()?;
    let subject = subject(start.raw(), atom);
    let index = (index_of(start.raw(), atom) & (N - 1)) & !1;
    for way in [index, index ^ 1] {
        let Entry { key, value } = &entries[way];
        if key.subject == subject && key.epoch == epoch(vm, start, key.above) {
            return Some(Entry {
                key: *key,
                value: *value,
            });
        }
    }
    None
}
#[inline(always)]
fn probe<T: Copy, const N: usize>(
    vm: &Vm,
    entries: &Option<Box<[Entry<T>]>>,
    start: ObjectId,
    atom: Atom,
) -> Option<T> {
    probe_entry::<T, N>(vm, entries, start, atom).map(|entry| entry.value)
}
/// Returns the cached getter for `(start, atom)` when its prototype epoch still matches.
/// A miss leaves the read to `read_prop_ic`, which refills the table or runs the new accessor.
#[inline(always)]
pub(crate) fn probe_getter(vm: &Vm, start: ObjectId, atom: Atom) -> Option<Value> {
    let found = probe::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom)?;
    (found.getter.to_bits() != found.setter.to_bits()).then_some(found.getter)
}
/// Returns the cached getter and whether it lives above `start` when the epoch matches.
/// Keeps direct `DataView.prototype.byteLength` caching scoped to `DataView.prototype` itself.
#[inline(always)]
pub(crate) fn probe_getter_entry(vm: &Vm, start: ObjectId, atom: Atom) -> Option<(Value, bool)> {
    let entry = probe_entry::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom)?;
    let valid = entry.value.getter.to_bits() != entry.value.setter.to_bits();
    valid.then_some((entry.value.getter, entry.key.above))
}
pub(crate) fn note_getter_miss(vm: &mut Vm) {
    vm.proto_cache.getter_misses = vm.proto_cache.getter_misses.wrapping_add(1);
}
/// Probes both ways of the 2-way `getters` set for an own dictionary accessor.
/// Avoids IC slot ping-pong when distinct dictionary objects share one call site.
#[inline(always)]
fn probe_own_accessor(
    vm: &Vm,
    getters: &[GetterEntry],
    id: ObjectId,
    atom: Atom,
    is_setter: bool,
) -> Option<FastTarget> {
    let set = getter_set(id.raw(), atom);
    let subj = subject(id.raw(), atom);
    let expected = ACCESSOR_OWN | if is_setter { ACCESSOR_SETTER } else { 0 };
    let own_epoch = vm.heap.shapes.own_accessor_epoch();
    let code_epoch = vm.chunks.evictions() & CODE_EPOCH_MASK;
    let off = usize::from(is_setter);
    for way in [set + off, set + 2 + off] {
        let entry = &getters[way];
        if entry.subject == subj
            && entry.epoch == own_epoch
            && entry.flags() & (ACCESSOR_OWN | ACCESSOR_SETTER | ACCESSOR_SHAPE) == expected
            && (is_native_entry(entry) || entry.code_epoch() == code_epoch)
        {
            return entry_fast_target(entry, code_epoch);
        }
    }
    None
}
/// Reports whether a cached `getters` entry still matches its live epoch and code epoch.
/// Lets `record_accessor` reuse stale ways after collections before evicting live entries.
fn getter_entry_live(vm: &Vm, entry: &GetterEntry) -> bool {
    if entry.subject == 0
        || (!is_native_entry(entry)
            && entry.code_epoch() != (vm.chunks.evictions() & CODE_EPOCH_MASK))
    {
        return false;
    }
    if entry.flags() & ACCESSOR_SHAPE != 0 {
        return entry.epoch == vm.heap.shapes.gc_object_epoch();
    }
    let current = if entry.flags() & ACCESSOR_OWN != 0 {
        vm.heap.shapes.own_accessor_epoch()
    } else {
        let Some(proto) = ObjectId::from_raw((entry.subject >> 32) as u32) else {
            return false;
        };
        epoch(vm, proto, entry.flags() & ACCESSOR_ABOVE != 0)
    };
    entry.epoch == current
}
/// Picks the matching or empty/stale way inside a 4-entry 2-way `(getter, setter)` set.
/// Keeps way 0 intact on conflict eviction so existing cached IC slots stay valid.
fn choose_getter_pair(vm: &Vm, set: usize, subj: u64) -> usize {
    let Some(getters) = vm.proto_cache.getters.as_deref() else {
        return set;
    };
    if getters[set].subject == subj || getters[set ^ 1].subject == subj {
        return set;
    }
    if getters[set + 2].subject == subj || getters[set + 3].subject == subj {
        return set + 2;
    }
    if !getter_entry_live(vm, &getters[set]) && !getter_entry_live(vm, &getters[set + 1]) {
        return set;
    }
    set + 2
}
/// Validates a cached inherited JS accessor against the receiver's prototype and epoch.
/// Shared by `accessor_target_at` and `accessor_target_ordinary` to keep one check path.
#[inline(always)]
fn validate_proto_accessor(
    vm: &Vm,
    getters: &[GetterEntry],
    proto: ObjectId,
    atom: Atom,
    pair_base: u32,
    is_setter: bool,
) -> Option<FastTarget> {
    let slot = if is_setter { pair_base ^ 1 } else { pair_base };
    let entry = getters.get(slot as usize)?;
    let expected = if is_setter { ACCESSOR_SETTER } else { 0 };
    if entry.flags() & (ACCESSOR_OWN | ACCESSOR_SETTER | ACCESSOR_SHAPE) != expected
        || (!is_native_entry(entry)
            && entry.code_epoch() != (vm.chunks.evictions() & CODE_EPOCH_MASK))
    {
        return None;
    }
    let above = entry.flags() & ACCESSOR_ABOVE != 0;
    if entry.subject != subject(proto.raw(), atom) || entry.epoch != epoch(vm, proto, above) {
        return None;
    }
    entry_fast_target(entry, vm.chunks.evictions() & CODE_EPOCH_MASK)
}
#[inline(always)]
pub(crate) fn accessor_target_at(
    vm: &Vm,
    header: ObjHeader,
    id: ObjectId,
    atom: Atom,
    pair_base: u32,
    is_setter: bool,
) -> Option<FastTarget> {
    if !header.kind.is_ordinary_like()
        && (computes_properties(header) || creates_on_first_use(vm, header, atom))
    {
        return None;
    }
    let getters = vm.proto_cache.getters.as_deref()?;
    if header.shape == ShapeId::DICT {
        return header
            .kind
            .is_ordinary_like()
            .then(|| probe_own_accessor(vm, getters, id, atom, is_setter))
            .flatten();
    }
    validate_proto_accessor(vm, getters, header.proto?, atom, pair_base, is_setter)
}
/// Validates a cached JS accessor for an ordinary receiver from its first header word alone.
/// Probes both ways for dictionary receivers and indexes `pair_base` directly otherwise.
#[inline(always)]
pub(crate) fn accessor_target_ordinary(
    vm: &Vm,
    word0: u64,
    id: ObjectId,
    atom: Atom,
    pair_base: u32,
    is_setter: bool,
) -> Option<FastTarget> {
    let getters = vm.proto_cache.getters.as_deref()?;
    if word0 as u32 == ShapeId::DICT.0 {
        return probe_own_accessor(vm, getters, id, atom, is_setter);
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32)?;
    validate_proto_accessor(vm, getters, proto, atom, pair_base, is_setter)
}
/// Returns the cached getter target at `slot`, which is a pair base.
#[cfg(test)]
#[inline(always)]
pub(crate) fn getter_at(
    vm: &Vm,
    header: ObjHeader,
    id: ObjectId,
    atom: Atom,
    slot: u32,
) -> Option<FastTarget> {
    accessor_target_at(vm, header, id, atom, slot, false)
}

/// Returns the cached setter target at `slot`, which is a pair base.
#[inline(always)]
pub(crate) fn setter_at(
    vm: &Vm,
    header: ObjHeader,
    id: ObjectId,
    atom: Atom,
    slot: u32,
) -> Option<FastTarget> {
    accessor_target_at(vm, header, id, atom, slot, true)
}

/// Returns the native table index when `value` is a stateless unbranded `NativeFn`.
pub(crate) fn fast_native_index(vm: &Vm, value: Value) -> Option<u32> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return None;
    }
    let native = vm.natives.get(header.aux_u32 as usize)?;
    if native.has_state || native.branded.is_some() {
        return None;
    }
    Some(header.aux_u32)
}

pub(crate) fn record_accessor(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    target: crate::vm::call::Target,
    is_setter: bool,
) -> Option<(u32, bool)> {
    record_target(
        vm,
        id,
        atom,
        target.closure,
        FastTarget::Js(target),
        is_setter,
    )
}

pub(crate) fn record_native_getter(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    getter: ObjectId,
    index: u32,
) -> Option<u32> {
    record_target(vm, id, atom, getter, FastTarget::Native(index), false).map(|(slot, _)| slot)
}

pub(crate) fn record_native_setter(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    setter: ObjectId,
    index: u32,
) -> Option<u32> {
    record_target(vm, id, atom, setter, FastTarget::Native(index), true).map(|(slot, _)| slot)
}

fn record_target(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    expected: ObjectId,
    target: FastTarget,
    is_setter: bool,
) -> Option<(u32, bool)> {
    if let FastTarget::Js(target) = target
        && vm
            .chunks
            .get(target.chunk)
            .and_then(|chunk| chunk.as_resident())
            .is_none_or(|body| body.lazy_id().is_some())
    {
        return None;
    }
    let header = vm.heap.header(id);
    if !header.kind.is_ordinary_like()
        && (computes_properties(header) || creates_on_first_use(vm, header, atom))
    {
        return None;
    }
    if is_setter && vm.global_object == Some(id) {
        return None;
    }
    let (holder, epoch, flags) = if header.shape == ShapeId::DICT {
        if !header.kind.is_ordinary_like() || atom == vm.atom_prototype {
            return None;
        }
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = dict.get(atom)?;
        let half = if is_setter { entry.setter } else { entry.value };
        if !entry.flags.is_accessor()
            || half.as_object() != Some(expected)
            || entry.value.to_bits() == entry.setter.to_bits()
        {
            return None;
        }
        let flags = ACCESSOR_OWN | if is_setter { ACCESSOR_SETTER } else { 0 };
        (id, vm.heap.shapes.own_accessor_epoch(), flags)
    } else {
        let start = header.proto?;
        let found = probe_entry::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom)?;
        let half = if is_setter {
            found.value.setter
        } else {
            found.value.getter
        };
        if half.as_object() != Some(expected)
            || found.value.getter.to_bits() == found.value.setter.to_bits()
        {
            return None;
        }
        let flags = if is_setter { ACCESSOR_SETTER } else { 0 }
            | if found.key.above { ACCESSOR_ABOVE } else { 0 };
        (start, found.key.epoch, flags)
    };
    let set = getter_set(holder.raw(), atom);
    let subj = subject(holder.raw(), atom);
    let pair_base = choose_getter_pair(vm, set, subj);
    let slot = if is_setter { pair_base ^ 1 } else { pair_base };
    let (trivial, entry) = match target {
        FastTarget::Js(js_target) => {
            let trivial = if is_setter {
                super::accessors::TrivialGetter::None
            } else {
                super::accessors::classify_trivial(vm, js_target)
            };
            let (tag, data) = trivial.pack();
            let entry = GetterEntry::new(
                subj,
                epoch,
                vm.chunks.evictions(),
                flags,
                tag,
                data,
                js_target,
            );
            (trivial, entry)
        }
        FastTarget::Native(index) => {
            let entry = native_entry(subj, epoch, vm.chunks.evictions(), flags, index);
            (super::accessors::TrivialGetter::None, entry)
        }
        FastTarget::None => return None,
    };
    let getters = table::<GetterEntry, GETTERS>(&mut vm.proto_cache.getters, GetterEntry::EMPTY);
    if getters[slot ^ 1].subject != subj {
        getters[slot ^ 1] = GetterEntry::EMPTY;
    }
    getters[slot] = entry;
    let is_trivial = !matches!(trivial, super::accessors::TrivialGetter::None)
        && !(header.shape == ShapeId::DICT
            && matches!(trivial, super::accessors::TrivialGetter::OwnField { .. }));
    Some((pair_base as u32, is_trivial))
}
fn insert<T: Copy, const N: usize>(
    entries: &mut [Entry<T>],
    start: ObjectId,
    atom: Atom,
    entry: Entry<T>,
) {
    let index = (index_of(start.raw(), atom) & (N - 1)) & !1;
    let prev = entries[index].key.subject;
    if prev != 0 && prev != entry.key.subject {
        entries[index ^ 1] = entries[index];
    }
    entries[index] = entry;
}
/// Callers must already know that the receiver has no such property of its own, because the
/// table only covers the chain from `start` upwards. Returns `EMPTY` when it has no answer.
#[inline(never)]
pub(crate) fn inherited(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    probe_or_search(vm, start, atom)
}
#[inline(always)]
pub(crate) fn probe_or_search(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    match probe::<Value, ENTRIES>(vm, &vm.proto_cache.entries, start, atom) {
        Some(value) => value,
        None => search_value(vm, start, atom),
    }
}
/// Checks whether `atom` exists on `start`'s prototype chain using `ProtoCache::entries`.
/// Returns `None` on proxies, host objects, globals, or exotic names so callers bail out.
#[inline(always)]
pub(crate) fn probe_has_on_proto(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<bool> {
    if let Some(entry) = probe_entry::<Value, ENTRIES>(vm, &vm.proto_cache.entries, start, atom) {
        return Some(!entry.key.missing);
    }
    has_on_proto_miss(vm, start, atom)
}

#[inline(never)]
fn has_on_proto_miss(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<bool> {
    search_after_entries_miss(vm, start, atom)?;
    probe_entry::<Value, ENTRIES>(vm, &vm.proto_cache.entries, start, atom)
        .map(|entry| !entry.key.missing)
}
#[inline(never)]
fn search_value(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    match search_after_entries_miss(vm, start, atom) {
        Some(Found::Data(value)) => value,
        _ => Value::EMPTY,
    }
}
#[inline(never)]
fn search(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<Found> {
    if let Some(value) = probe::<Value, ENTRIES>(vm, &vm.proto_cache.entries, start, atom)
        && !value.is_empty()
    {
        return Some(Found::Data(value));
    }
    search_after_entries_miss(vm, start, atom)
}
#[inline(never)]
fn search_after_entries_miss(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<Found> {
    if let Some(hit) =
        probe_entry::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom)
    {
        let entries =
            table::<Entry<Value>, ENTRIES>(&mut vm.proto_cache.entries, Entry::<Value>::EMPTY);
        insert::<Value, ENTRIES>(
            entries,
            start,
            atom,
            Entry {
                key: hit.key,
                value: Value::EMPTY,
            },
        );
        return Some(Found::Accessor(hit.value));
    }
    let (owner, found) = resolve(vm, start, atom)?;
    watch(vm, start, owner);
    let above = owner != Some(start);
    let key = Key {
        subject: subject(start.raw(), atom),
        epoch: epoch(vm, start, above),
        above,
        missing: owner.is_none(),
    };
    let cache = &mut vm.proto_cache;
    match found {
        Found::Data(value) => {
            let entries = table::<Entry<Value>, ENTRIES>(&mut cache.entries, Entry::<Value>::EMPTY);
            insert::<Value, ENTRIES>(entries, start, atom, Entry { key, value });
        }
        Found::Accessor(value) => {
            let accessors =
                table::<Entry<Accessor>, ACCESSORS>(&mut cache.accessors, Entry::<Accessor>::EMPTY);
            insert::<Accessor, ACCESSORS>(accessors, start, atom, Entry { key, value });
            let entries = table::<Entry<Value>, ENTRIES>(&mut cache.entries, Entry::<Value>::EMPTY);
            insert::<Value, ENTRIES>(
                entries,
                start,
                atom,
                Entry {
                    key,
                    value: Value::EMPTY,
                },
            );
        }
    }
    Some(found)
}
/// Only an unchanging answer can be stored, so the walk gives up at anything that computes its
/// properties. Global bindings also live outside the global object.
fn resolve(vm: &Vm, start: ObjectId, atom: Atom) -> Option<(Option<ObjectId>, Found)> {
    if answered_by_kind(vm, atom) {
        return None;
    }
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if computes_properties(header) || vm.global_object == Some(id) {
            return None;
        }
        match own_property(vm, id, header, atom) {
            Own::Found(found) => return Some((Some(id), found)),
            Own::Other => return None,
            Own::Missing => current = header.proto,
        }
    }
    // Code asks all the time for properties that only some objects have. This answer depends on
    // the whole chain, because the property can appear on any object of it.
    Some((None, Found::Data(Value::UNDEFINED)))
}
#[inline(always)]
fn typed_length_key(proto: ObjectId, epoch: u32) -> u64 {
    u64::from(proto.raw()) | (u64::from(epoch) << 32)
}
/// Records that `proto` inherits `length` from the original getter at the current epoch.
/// The whole chain up to `owner` is watched so any mutation invalidates this entry.
pub(crate) fn remember_typed_length(vm: &mut Vm, proto: ObjectId, owner: ObjectId) {
    watch(vm, proto, Some(owner));
    let index = (index_of(proto.raw(), Atom::LENGTH) & (TYPED_LENGTHS - 1)) & !1;
    let key = typed_length_key(proto, vm.heap.shapes.global_proto_epoch() as u32);
    let entries = vm
        .proto_cache
        .typed_lengths
        .get_or_insert_with(|| Box::new([0u64; TYPED_LENGTHS]));
    for slot in [index, index ^ 1] {
        if entries[slot] == 0 || entries[slot] as u32 == proto.raw() {
            entries[slot] = key;
            return;
        }
    }
    entries[index ^ 1] = entries[index];
    entries[index] = key;
}
/// Whether `proto` was remembered at the current prototype epoch.
/// A changed prototype or watched property bumps the epoch and misses here.
#[inline(always)]
pub(crate) fn typed_length_valid(vm: &Vm, proto: Option<ObjectId>) -> bool {
    let Some(proto) = proto else {
        return false;
    };
    let Some(entries) = vm.proto_cache.typed_lengths.as_deref() else {
        return false;
    };
    let index = (index_of(proto.raw(), Atom::LENGTH) & (TYPED_LENGTHS - 1)) & !1;
    let key = typed_length_key(proto, vm.heap.shapes.global_proto_epoch() as u32);
    entries[index] == key || entries[index ^ 1] == key
}
/// Records that `DataView.prototype.byteLength` is the original getter at its current epoch.
/// Watching `proto` ensures any mutation or freeing GC sweep bumps the epoch and misses.
pub(crate) fn remember_dv_byte_length(vm: &mut Vm, proto: ObjectId) {
    watch(vm, proto, Some(proto));
    vm.proto_cache.dv_byte_length_epoch = u64::from(vm.heap.shapes.proto_epoch_for(proto));
}
/// Whether `proto` is `DataView.prototype` and still at the epoch where `byteLength` was valid.
/// Any write to `DataView.prototype` or freeing GC sweep bumps the epoch and misses here.
#[inline(always)]
pub(crate) fn dv_byte_length_valid(vm: &Vm, proto: Option<ObjectId>) -> bool {
    let Some(dv_proto) = vm.intrinsics.data_view_proto else {
        return false;
    };
    proto == Some(dv_proto)
        && vm.proto_cache.dv_byte_length_epoch
            == u64::from(vm.heap.shapes.proto_epoch_for(dv_proto))
}
/// Writes to a marked object leave the fast path and bump its epoch, which is what makes the
/// stored value safe. An unmarked object anywhere on the chain could change unnoticed.
pub(crate) fn watch(vm: &mut Vm, start: ObjectId, owner: Option<ObjectId>) {
    let mut current = Some(start);
    while let Some(id) = current {
        let mut header = vm.heap.header(id);
        if header.flags & FLAG_IS_PROTO == 0 {
            header.flags |= FLAG_IS_PROTO;
            vm.heap.set_header(id, &header);
        }
        current = if Some(id) == owner {
            None
        } else {
            header.proto
        };
    }
}
/// Arrays, strings and typed arrays take these names from their elements, and share shapes
/// with objects that inherit them. Private names resolve by brand, not by inheritance.
pub(crate) fn answered_by_kind(vm: &Vm, atom: Atom) -> bool {
    is_private_atom(atom)
        || vm.atoms.resolve(atom).is_some_and(|name| {
            matches!(name, "length" | "NaN" | "Infinity")
                || name.starts_with(|first: char| first == '-' || first.is_ascii_digit())
        })
}
#[inline(always)]
pub(super) fn computes_properties(header: ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) || header.shape == ShapeId::PROXY
}
pub(super) enum Own {
    Found(Found),
    Missing,
    Other,
}
pub(super) fn own_property(vm: &Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Own {
    judge(vm, header, atom, own_private(vm, id, atom))
}
/// Does the same as `own_property` for a site that sees one object after another, mostly of
/// shapes it has met before.
fn own_property_again(vm: &mut Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Own {
    let own = match place(vm, header.shape, atom) {
        Some(slot) if !slot.flags.is_accessor() => {
            let value = read_own_slot(vm, id, header, slot.offset);
            Some((slot.flags, value, Value::UNDEFINED))
        }
        None if header.shape.is_dynamic() => None,
        _ => own_private(vm, id, atom),
    };
    judge(vm, header, atom, own)
}
fn judge(vm: &Vm, header: ObjHeader, atom: Atom, own: Option<OwnEntry>) -> Own {
    let Some((flags, value, setter)) = own else {
        return if creates_on_first_use(vm, header, atom) {
            Own::Other
        } else {
            Own::Missing
        };
    };
    let hidden = header.kind == ObjectKind::Closure
        && atom == vm.atom_prototype
        && !closure_has_prototype(vm, header);
    if hidden || value.is_empty() {
        return Own::Other;
    }
    Own::Found(if flags.is_accessor() {
        Found::Accessor(Accessor {
            getter: value,
            setter,
        })
    } else {
        Found::Data(value)
    })
}
#[inline(never)]
pub(crate) fn lookup(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    answer(super::typed_length::find_by_name(vm, cells, id, atom))
}
/// Unlike `lookup`, this tells an accessor apart from an answer that has to be computed. Only
/// a site that is about to remember one needs to know.
pub(crate) fn find(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Found> {
    let header = vm.heap.header(id);
    if computes_properties(header) {
        return None;
    }
    match own_property(vm, id, header, atom) {
        Own::Found(found) => Some(found),
        Own::Other => None,
        Own::Missing => search(vm, header.proto?, atom),
    }
}
/// The accessor that `id` has or inherits, for a site that has reason to expect one. Its shape
/// already rules out an own property, except where all shapes look alike to the site.
pub(crate) fn accessor(vm: &mut Vm, id: ObjectId, atom: Atom, any_shape: bool) -> Option<Accessor> {
    let header = vm.heap.header(id);
    if computes_properties(header) || creates_on_first_use(vm, header, atom) {
        return None;
    }
    // An object with an accessor of its own is a dictionary. Its entry is all there is to know, and
    // the general search takes longer than most getters. A function can hide its `prototype`.
    if header.shape == ShapeId::DICT && atom != vm.atom_prototype {
        let dict = vm.heap.dicts.get_raw(header.aux);
        if let Some(entry) = dict.and_then(|dict| dict.get(atom)) {
            let calls = entry.flags.is_accessor() && !entry.value.is_empty();
            return calls.then_some(Accessor {
                getter: entry.value,
                setter: entry.setter,
            });
        }
    } else if any_shape || header.shape == ShapeId::DICT {
        match own_property_again(vm, id, header, atom) {
            Own::Found(Found::Accessor(accessor)) => return Some(accessor),
            Own::Found(Found::Data(_)) | Own::Other => return None,
            Own::Missing => {}
        }
    }
    let start = header.proto?;
    let known = probe::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom);
    // A site that takes any shape also reads names that no object has. Its failed lookup has
    // just stored any accessor there is, so another search would only repeat that.
    if known.is_some() || any_shape {
        return known;
    }
    match search(vm, start, atom)? {
        Found::Accessor(accessor) => Some(accessor),
        Found::Data(_) => None,
    }
}
/// A site only remembers a slot of the first prototype. Further up the shared table is faster
/// than checking every shape on the way there, and `NO_HOLDER` sends the site to it.
pub(crate) fn describe(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<(IcKind, ShapeId, u16)> {
    let header = vm.heap.header(start);
    if header.shape.is_dynamic()
        && atom != vm.atom_prototype
        && !answered_by_kind(vm, atom)
        && vm.global_object != Some(start)
        && let Some(slot) = vm.heap.shapes.lookup(header.shape, atom)
        && !slot.flags.is_accessor()
    {
        return Some((IcKind::ProtoConst, header.shape, slot.offset));
    }
    let kind = match search(vm, start, atom)? {
        Found::Data(_) => IcKind::ProtoConst,
        Found::Accessor(_) => IcKind::Accessor,
    };
    Some((kind, NO_HOLDER, 0))
}
/// The main loop does this itself for a site that has met one shape. It contains the code for
/// sites with several shapes twice, and this would make both copies too large.
#[inline(never)]
pub(crate) fn from_prototype(
    vm: &mut Vm,
    start: ObjectId,
    atom: Atom,
    holder: ShapeId,
    offset: u32,
) -> Value {
    let header = vm.heap.header(start);
    if header.shape == holder {
        return read_own_slot(vm, start, header, offset as u16);
    }
    probe_or_search(vm, start, atom)
}
