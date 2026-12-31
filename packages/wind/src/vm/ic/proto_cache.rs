// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A shape says nothing about the prototype, so one site can meet many prototypes with one
//! shape. All sites share these tables, keyed by prototype or shape and name, instead of
//! growing their own.

use alloc::vec;
use alloc::boxed::Box;

use crate::atom::Atom;
use crate::compiler::bytecode::IcKind;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::shape::PropSlot;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::prop_policy::{
    computes_properties, creates_on_first_use, dict_cache_allows, is_global, is_kind_computed_atom,
};
use crate::vm::property::{Entry as OwnEntry, own_private, read_own_slot};
use crate::vm::property_cold::closure_has_prototype;
use super::answer;
use super::index_cache::{INDEX_CHAINS, Indices};

#[path = "proto_additions.rs"]
mod additions;
pub(crate) use additions::inherited_allows_addition;
const INDEX_BITS: u32 = 12;
/// The prototype, shape and addition sets share one hash and this many entries each.
pub(super) const SET_BITS: u32 = 11;
pub(super) const PROTO_ENTRIES: usize = 1 << SET_BITS;
pub(super) const SHAPE_ENTRIES: usize = PROTO_ENTRIES;
pub(super) const ADDITION_ENTRIES: usize = PROTO_ENTRIES;
pub(super) const ROOT_ADDITIONS: usize = 64;
const GETTERS: usize = 1024;
pub(crate) const GETTER_SLOTS: u32 = GETTERS as u32;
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
pub(super) const GETTERS_MASK: usize = GETTERS - 1;
pub(super) const CODE_EPOCH_MASK: u32 = 0x00FF_FFFF;
pub(super) const TRIVIAL_SHIFT: u32 = 3;
pub(super) const TRIVIAL_MASK: u8 = 0x07;
pub(crate) const NATIVE_DV_BYTE_LENGTH: u16 = 1;
pub(crate) const NATIVE_AB_BYTE_LENGTH: u16 = 2;
pub(crate) const NATIVE_MAP_SIZE: u16 = 3;
pub(crate) const NATIVE_SET_SIZE: u16 = 4;

/// A stateless native getter cached beside JS accessors, so host getters (Drop-V8 DOM) enter
/// the same table. `callee` is checked for identity and `magic` picks the handler.
#[derive(Clone, Copy)]
pub(crate) struct NativeAccessor {
    pub(crate) callee: ObjectId,
    pub(crate) magic: u16,
}

/// What a cached accessor runs: a JS closure target or a stateless native index.
/// Absence is encoded by `Option<FastTarget>` on `AccessorEntry`.
#[derive(Clone, Copy)]
pub(crate) enum FastTarget {
    Js(crate::vm::call::Target),
    Native(u32),
}

/// The JS closure target of a cached accessor entry, or `None` for a native or empty one.
#[inline(always)]
pub(super) fn js_target(target: Option<FastTarget>) -> Option<crate::vm::call::Target> {
    match target {
        Some(FastTarget::Js(target)) => Some(target),
        _ => None,
    }
}

/// One pre-resolved accessor for reads and writes: skips dict/proto lookups and `find_plain`.
/// Packs 24-bit `code_epoch` with 8-bit `flags` and trivial tag into one cache line.
#[derive(Clone, Copy)]
pub(super) struct AccessorEntry {
    pub(super) subject: u64,
    pub(super) epoch: u32,
    pub(super) code_epoch_flags: u32,
    pub(super) trivial_data: u64,
    pub(super) target: Option<FastTarget>,
}
const _: () = crate::platform::assert_size_32_le::<AccessorEntry>(64);

fn native_entry(
    vm: &Vm,
    callee: ObjectId,
    subject: u64,
    epoch: u32,
    flags: u8,
    index: u32,
) -> AccessorEntry {
    let magic = crate::vm::call::native_getter_magic(vm, callee).unwrap_or(0);
    let data = u64::from(callee.raw()) | (u64::from(magic) << 32);
    AccessorEntry::new(
        subject,
        epoch,
        vm.chunks.evictions(),
        flags,
        super::accessors::TRIVIAL_NONE,
        data,
        FastTarget::Native(index),
    )
}

#[derive(Clone, Copy)]
pub(crate) enum Found {
    Data(Value),
    Accessor(Accessor),
}

/// What a prototype lookup answered: a value, an absent property, an accessor pair, or the
/// typed-array `length` marker. One table keeps every answer in one cache line.
#[derive(Clone, Copy)]
pub(crate) enum ProtoPayload {
    Data(Value),
    Missing,
    Accessor(Accessor),
    TypedLength,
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
    /// Marks the typed-array `length` marker that sits beside the accessor it reads through.
    typed: bool,
}
#[derive(Clone, Copy)]
pub(super) struct ProtoEntry {
    pub(super) key: Key,
    value: ProtoPayload,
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
        typed: false,
    };
}
impl ProtoEntry {
    const EMPTY: Self = Self {
        key: Key::EMPTY,
        value: ProtoPayload::Missing,
    };
}
/// Boxed because embedders move the `Vm` in and out of its owner around host callbacks,
/// and the table would otherwise be copied each time. Tables are allocated on first insert.
pub(crate) struct ProtoCache {
    pub(super) proto: Option<Box<[ProtoEntry; PROTO_ENTRIES]>>,
    additions: Option<Box<[Addition; ADDITION_ENTRIES]>>,
    pub(super) root_additions: Option<Box<[Addition; ROOT_ADDITIONS]>>,
    pub(super) root_addition_epoch: u32,
    pub(super) shapes: Option<Box<[Place; SHAPE_ENTRIES]>>,
    pub(super) last_absent: u64,
    pub(super) indices: [Indices; INDEX_CHAINS],
    pub(super) dv_byte_length_epoch: u64,
    pub(crate) proxy_define_clear_epoch: u64,
    pub(crate) proxy_traps: Option<
        Box<[crate::builtins::proxy::ProxyTrapEntry; crate::builtins::proxy::PROXY_TRAP_SLOTS]>,
    >,
    pub(crate) key_cache_gc: u64,
    pub(crate) key_cache: [u64; 16],
    pub(super) getters: Option<Box<[AccessorEntry; GETTERS]>>,
    getter_misses: u64,
}
fn table<T: Copy, const N: usize>(slot: &mut Option<Box<[T; N]>>, empty: T) -> &mut [T; N] {
    slot.get_or_insert_with(|| {
        vec![empty; N]
            .into_boxed_slice()
            .try_into()
            .ok()
            .expect("fixed table length")
    })
}
pub(super) fn getters_mut(vm: &mut Vm) -> &mut [AccessorEntry; GETTERS] {
    table::<AccessorEntry, GETTERS>(&mut vm.proto_cache.getters, AccessorEntry::EMPTY)
}
/// Clears a table that was allocated already and leaves a missing one missing.
fn clear_table<T: Copy, const N: usize>(slot: &mut Option<Box<[T; N]>>, empty: T) {
    if let Some(entries) = slot.as_deref_mut() {
        entries.fill(empty);
    }
}
impl ProtoCache {
    pub(crate) fn empty() -> Self {
        Self {
            proto: None,
            additions: None,
            root_additions: None,
            root_addition_epoch: 1,
            shapes: None,
            last_absent: u64::MAX,
            indices: [Indices::EMPTY; INDEX_CHAINS],
            dv_byte_length_epoch: u64::MAX,
            proxy_define_clear_epoch: u64::MAX,
            proxy_traps: None,
            key_cache_gc: u64::MAX,
            key_cache: [0; 16],
            getters: None,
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
        clear_table(&mut self.proto, ProtoEntry::EMPTY);
        clear_table(&mut self.additions, Addition::EMPTY);
        clear_table(&mut self.root_additions, Addition::EMPTY);
        self.root_addition_epoch = 1;
        clear_table(&mut self.shapes, Place::EMPTY);
        self.last_absent = u64::MAX;
        self.indices.fill(Indices::EMPTY);
        self.dv_byte_length_epoch = u64::MAX;
        self.proxy_define_clear_epoch = u64::MAX;
        clear_table(
            &mut self.proxy_traps,
            crate::builtins::proxy::ProxyTrapEntry::EMPTY,
        );
        self.key_cache_gc = u64::MAX;
        self.key_cache.fill(0);
        clear_table(&mut self.getters, AccessorEntry::EMPTY);
        self.getter_misses = 0;
    }
    pub(crate) fn clear_additions(&mut self) {
        clear_table(&mut self.additions, Addition::EMPTY);
    }

    /// Empties cached accessor entries when code is swapped out or freed.
    /// Leaves unrelated prototype tables and miss counters intact.
    #[cold]
    #[inline(never)]
    pub(crate) fn clear_getters(&mut self) {
        clear_table(&mut self.getters, AccessorEntry::EMPTY);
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
        self.proto.is_none()
            && self.shapes.is_none()
            && self.additions.is_none()
            && self.root_additions.is_none()
            && self.getters.is_none()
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
/// The 2-way set index of `(id, atom)` for a table of `N` entries.
#[inline(always)]
fn set_base(id: u32, atom: Atom, mask: usize) -> usize {
    index_of(id, atom) & mask & !1
}
#[inline(always)]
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
    let index = set_base(shape.0, atom, SHAPE_ENTRIES - 1);
    if let Some(places) = vm.proto_cache.shapes.as_deref() {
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
    let places = table::<Place, SHAPE_ENTRIES>(&mut vm.proto_cache.shapes, Place::EMPTY);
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
        return probe_own_accessor(vm, getters, id, atom, is_setter).copied();
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32)?;
    let set = getter_set(proto.raw(), atom);
    if let Some(&target) = validate_proto_accessor(vm, getters, proto, atom, set as u32, is_setter)
    {
        return Some(target);
    }
    validate_proto_accessor(vm, getters, proto, atom, (set + 2) as u32, is_setter).copied()
}
#[inline(always)]
pub(crate) fn probe_place(vm: &Vm, shape: ShapeId, atom: Atom) -> Option<Option<PropSlot>> {
    if !shape.is_dynamic() {
        return Some(None);
    }
    let places = vm.proto_cache.shapes.as_deref()?;
    let subject = subject(shape.0, atom);
    let index = set_base(shape.0, atom, SHAPE_ENTRIES - 1);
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
        vm.heap.shapes.global_proto_epoch_u32()
    } else {
        vm.heap.shapes.proto_epoch_for(start)
    }
}
/// Probes both ways of the 2-way prototype set for `(start, atom)`. `typed` selects the
/// typed-array `length` marker instead of the property answer it sits beside.
#[inline(always)]
fn probe_entry(vm: &Vm, start: ObjectId, atom: Atom, typed: bool) -> Option<(Key, ProtoPayload)> {
    let entries = vm.proto_cache.proto.as_deref()?;
    let subj = subject(start.raw(), atom);
    let index = set_base(start.raw(), atom, PROTO_ENTRIES - 1);
    for way in [index, index ^ 1] {
        let entry = &entries[way];
        if entry.key.subject == subj
            && entry.key.typed == typed
            && entry.key.epoch == epoch(vm, start, entry.key.above)
        {
            return Some((entry.key, entry.value));
        }
    }
    None
}
/// Returns the cached getter and whether it lives above `start` when the epoch matches.
/// Keeps direct `DataView.prototype.byteLength` caching scoped to `DataView.prototype` itself.
#[inline(always)]
pub(crate) fn probe_getter_entry(vm: &Vm, start: ObjectId, atom: Atom) -> Option<(Value, bool)> {
    let (key, payload) = probe_entry(vm, start, atom, false)?;
    match payload {
        ProtoPayload::Accessor(accessor)
            if accessor.getter.to_bits() != accessor.setter.to_bits() =>
        {
            Some((accessor.getter, key.above))
        }
        _ => None,
    }
}
pub(crate) fn note_getter_miss(vm: &mut Vm) {
    vm.proto_cache.getter_misses = vm.proto_cache.getter_misses.wrapping_add(1);
}
/// Probes both ways of the 2-way `getters` set for an own dictionary accessor.
/// Avoids IC slot ping-pong when distinct dictionary objects share one call site.
#[inline(always)]
fn probe_own_accessor<'a>(
    vm: &Vm,
    getters: &'a [AccessorEntry],
    id: ObjectId,
    atom: Atom,
    is_setter: bool,
) -> Option<&'a FastTarget> {
    let set = getter_set(id.raw(), atom);
    let subj = subject(id.raw(), atom);
    let expected = ACCESSOR_OWN | if is_setter { ACCESSOR_SETTER } else { 0 };
    let own_epoch = vm.heap.shapes.own_accessor_epoch();
    let code_epoch = vm.chunks.evictions();
    let off = usize::from(is_setter);
    for way in [set + off, set + 2 + off] {
        let entry = &getters[way];
        if entry.subject == subj
            && entry.epoch == own_epoch
            && entry.code_epoch() == code_epoch
            && entry.flags() & (ACCESSOR_OWN | ACCESSOR_SETTER | ACCESSOR_SHAPE) == expected
        {
            return entry.target.as_ref();
        }
    }
    None
}
/// Reports whether a cached `getters` entry still matches its live epoch and code epoch.
/// Lets `record_accessor` reuse stale ways after collections before evicting live entries.
fn getter_entry_live(vm: &Vm, entry: &AccessorEntry) -> bool {
    if entry.subject == 0 || entry.code_epoch() != vm.chunks.evictions() {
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
fn validate_proto_accessor<'a>(
    vm: &Vm,
    getters: &'a [AccessorEntry],
    proto: ObjectId,
    atom: Atom,
    pair_base: u32,
    is_setter: bool,
) -> Option<&'a FastTarget> {
    let slot = if is_setter { pair_base ^ 1 } else { pair_base };
    let entry = getters.get(slot as usize)?;
    let expected = if is_setter { ACCESSOR_SETTER } else { 0 };
    if entry.flags() & (ACCESSOR_OWN | ACCESSOR_SETTER | ACCESSOR_SHAPE) != expected
        || entry.code_epoch() != vm.chunks.evictions()
    {
        return None;
    }
    let above = entry.flags() & ACCESSOR_ABOVE != 0;
    if entry.subject != subject(proto.raw(), atom) || entry.epoch != epoch(vm, proto, above) {
        return None;
    }
    entry.target.as_ref()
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
            .flatten()
            .copied();
    }
    validate_proto_accessor(vm, getters, header.proto?, atom, pair_base, is_setter).copied()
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
        return probe_own_accessor(vm, getters, id, atom, is_setter).copied();
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32)?;
    validate_proto_accessor(vm, getters, proto, atom, pair_base, is_setter).copied()
}

/// Returns the cached getter target at `slot`, which is a pair base.
/// Used by tests to verify which accessors entered the shared table.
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
/// Shares the accessor validation path with the runtime fast paths.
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

/// Returns the native table index for a stateless unbranded `NativeFn`.
/// Exotic or inline-resolving natives stay on the slow path so state is preserved.
pub(crate) fn fast_native_index(vm: &Vm, value: Value) -> Option<u32> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return None;
    }
    let stateful = crate::heap::FLAG_EXOTIC | crate::heap::header::FLAG_INLINE_RESOLVING;
    if header.flags & stateful != 0 {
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

/// Records a stateless native getter and returns the pair slot that holds it.
/// The slot is stored in the IC before the getter runs, so a throwing getter stays cached.
pub(crate) fn record_native_getter(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    getter: ObjectId,
    index: u32,
) -> Option<u32> {
    record_target(vm, id, atom, getter, FastTarget::Native(index), false).map(|(slot, _)| slot)
}

/// Records a stateless native setter and returns the pair slot that holds it.
/// The slot is stored in the IC before the setter runs, so a throwing setter stays cached.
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
    if vm.chunks.evictions() > CODE_EPOCH_MASK {
        return None;
    }
    if let FastTarget::Js(js_target) = target {
        let chunk = vm
            .chunks
            .get(js_target.chunk)
            .and_then(|chunk| chunk.as_resident())?;
        if chunk.lazy_id().is_some() {
            return None;
        }
    }
    let header = vm.heap.header(id);
    if !header.kind.is_ordinary_like()
        && (computes_properties(header) || creates_on_first_use(vm, header, atom))
    {
        return None;
    }
    if is_setter && is_global(vm, id) {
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
        let own_epoch = vm.fresh_own_accessor_epoch();
        (id, own_epoch, flags)
    } else if header.shape.is_dynamic() && vm.heap.shapes.lookup(header.shape, atom).is_some() {
        return None;
    } else {
        let start = header.proto?;
        let (key, payload) = probe_entry(vm, start, atom, false)?;
        if key.epoch == u32::MAX {
            return None;
        }
        let ProtoPayload::Accessor(found) = payload else {
            return None;
        };
        let half = if is_setter {
            found.setter
        } else {
            found.getter
        };
        if half.as_object() != Some(expected) || found.getter.to_bits() == found.setter.to_bits() {
            return None;
        }
        let flags = if is_setter { ACCESSOR_SETTER } else { 0 }
            | if key.above { ACCESSOR_ABOVE } else { 0 };
        (start, key.epoch, flags)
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
                super::accessors::bind_trivial(vm, js_target)
            };
            let (tag, data) = trivial.pack();
            let entry = AccessorEntry::new(
                subj,
                epoch,
                vm.chunks.evictions(),
                flags,
                tag,
                data,
                FastTarget::Js(js_target),
            );
            (trivial, entry)
        }
        FastTarget::Native(index) => {
            let entry = native_entry(vm, expected, subj, epoch, flags, index);
            (super::accessors::TrivialGetter::None, entry)
        }
    };
    let getters =
        table::<AccessorEntry, GETTERS>(&mut vm.proto_cache.getters, AccessorEntry::EMPTY);
    if getters[slot ^ 1].subject != subj {
        getters[slot ^ 1] = AccessorEntry::EMPTY;
    }
    getters[slot] = entry;
    let is_trivial = !matches!(trivial, super::accessors::TrivialGetter::None)
        && !(header.shape == ShapeId::DICT
            && matches!(trivial, super::accessors::TrivialGetter::OwnField { .. }));
    Some((pair_base as u32, is_trivial))
}
/// Records a stateless native getter for `(proto, atom)` beside the JS accessor entries.
pub(crate) fn record_native_accessor(
    vm: &mut Vm,
    proto: ObjectId,
    atom: Atom,
    callee: ObjectId,
    magic: u16,
    above: bool,
) {
    let header = vm.heap.header(callee);
    if header.kind != ObjectKind::NativeFn {
        return;
    }
    let index = header.aux_u32;
    let flags = if above { ACCESSOR_ABOVE } else { 0 };
    let subj = subject(proto.raw(), atom);
    let entry_epoch = if above {
        vm.fresh_global_proto_epoch_u32()
    } else {
        vm.fresh_proto_epoch_for(proto)
    };
    let pair_base = choose_getter_pair(vm, getter_set(proto.raw(), atom), subj);
    let data = u64::from(callee.raw()) | (u64::from(magic) << 32);
    let getters =
        table::<AccessorEntry, GETTERS>(&mut vm.proto_cache.getters, AccessorEntry::EMPTY);
    if getters[pair_base ^ 1].subject != subj {
        getters[pair_base ^ 1] = AccessorEntry::EMPTY;
    }
    getters[pair_base] = AccessorEntry::new(
        subj,
        entry_epoch,
        vm.chunks.evictions(),
        flags,
        super::accessors::TRIVIAL_NONE,
        data,
        FastTarget::Native(index),
    );
}
/// The native accessor cached for `(proto, atom)`, when it is still the property's getter.
#[inline(always)]
pub(crate) fn probe_native_accessor(
    vm: &Vm,
    proto: ObjectId,
    atom: Atom,
) -> Option<NativeAccessor> {
    let (callee, _) = probe_getter_entry(vm, proto, atom)?;
    let callee = callee.as_object()?;
    let getters = vm.proto_cache.getters.as_deref()?;
    let set = getter_set(proto.raw(), atom);
    let subj = subject(proto.raw(), atom);
    let code_epoch = vm.chunks.evictions();
    for base in [set, set + 2] {
        let entry = &getters[base];
        if !matches!(entry.target, Some(FastTarget::Native(_))) {
            continue;
        }
        if entry.subject != subj
            || entry.flags() & (ACCESSOR_OWN | ACCESSOR_SETTER | ACCESSOR_SHAPE) != 0
            || entry.code_epoch() != code_epoch
            || entry.epoch != epoch(vm, proto, entry.flags() & ACCESSOR_ABOVE != 0)
        {
            continue;
        }
        let cached = NativeAccessor {
            callee: ObjectId::from_raw(entry.trivial_data as u32)?,
            magic: (entry.trivial_data >> 32) as u16,
        };
        return (cached.callee == callee).then_some(cached);
    }
    None
}
/// Inserts one way of the 2-way prototype set, keeping the answer and the typed-length marker
/// for one `(start, atom)` in separate ways.
fn insert_proto(entries: &mut [ProtoEntry; PROTO_ENTRIES], key: Key, value: ProtoPayload) {
    debug_assert_ne!(key.epoch, u32::MAX);
    let index = set_base(
        (key.subject >> 32) as u32,
        Atom(key.subject as u32),
        PROTO_ENTRIES - 1,
    );
    let prev = entries[index].key;
    let same = prev.subject == key.subject && prev.typed == key.typed;
    if prev.subject != 0 && !same {
        entries[index ^ 1] = entries[index];
    }
    entries[index] = ProtoEntry { key, value };
}
/// Callers must already know that the receiver has no such property of its own, because the
/// table only covers the chain from `start` upwards. Returns `EMPTY` when it has no answer.
#[inline(never)]
pub(crate) fn inherited(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    probe_or_search(vm, start, atom)
}
#[inline(always)]
fn payload_value(payload: ProtoPayload) -> Value {
    match payload {
        ProtoPayload::Data(value) => value,
        ProtoPayload::Missing => Value::UNDEFINED,
        ProtoPayload::Accessor(_) | ProtoPayload::TypedLength => Value::EMPTY,
    }
}
#[inline(always)]
pub(crate) fn probe_or_search(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    match probe_entry(vm, start, atom, false) {
        Some((_, payload)) => payload_value(payload),
        None => search_value(vm, start, atom),
    }
}
/// Checks whether `atom` exists on `start`'s prototype chain using the prototype set.
/// Returns `None` on proxies, host objects, globals, or exotic names so callers bail out.
#[inline(always)]
pub(crate) fn probe_has_on_proto(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<bool> {
    if let Some((key, _)) = probe_entry(vm, start, atom, false) {
        return Some(!key.missing);
    }
    has_on_proto_miss(vm, start, atom)
}

#[inline(never)]
fn has_on_proto_miss(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<bool> {
    search_after_entries_miss(vm, start, atom)?;
    probe_entry(vm, start, atom, false).map(|(key, _)| !key.missing)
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
    if let Some((_, payload)) = probe_entry(vm, start, atom, false) {
        match payload {
            ProtoPayload::Data(value) if !value.is_empty() => return Some(Found::Data(value)),
            ProtoPayload::Missing => return Some(Found::Data(Value::UNDEFINED)),
            ProtoPayload::Accessor(accessor) => return Some(Found::Accessor(accessor)),
            _ => {}
        }
    }
    search_after_entries_miss(vm, start, atom)
}
#[inline(never)]
fn search_after_entries_miss(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<Found> {
    let (owner, found) = resolve(vm, start, atom)?;
    watch(vm, start, owner);
    let above = owner != Some(start);
    let entry_epoch = if above {
        vm.fresh_global_proto_epoch_u32()
    } else {
        vm.fresh_proto_epoch_for(start)
    };
    let key = Key {
        subject: subject(start.raw(), atom),
        epoch: entry_epoch,
        above,
        missing: owner.is_none(),
        typed: false,
    };
    let payload = match found {
        Found::Data(value) => ProtoPayload::Data(value),
        Found::Accessor(value) => ProtoPayload::Accessor(value),
    };
    let entries = table::<ProtoEntry, PROTO_ENTRIES>(&mut vm.proto_cache.proto, ProtoEntry::EMPTY);
    insert_proto(entries, key, payload);
    Some(found)
}
/// Only an unchanging answer can be stored, so the walk gives up at anything that computes its
/// properties. Global bindings also live outside the global object.
fn resolve(vm: &Vm, start: ObjectId, atom: Atom) -> Option<(Option<ObjectId>, Found)> {
    if is_kind_computed_atom(vm, atom) {
        return None;
    }
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if computes_properties(header) || is_global(vm, id) {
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
/// Records that `proto` inherits `length` from the original getter at the current epoch.
/// The whole chain up to `owner` is watched so any mutation invalidates this entry.
pub(crate) fn remember_typed_length(vm: &mut Vm, proto: ObjectId, owner: ObjectId) {
    watch(vm, proto, Some(owner));
    let epoch = vm.fresh_global_proto_epoch_u32();
    let key = Key {
        subject: subject(proto.raw(), Atom::LENGTH),
        epoch,
        above: true,
        missing: false,
        typed: true,
    };
    let entries = table::<ProtoEntry, PROTO_ENTRIES>(&mut vm.proto_cache.proto, ProtoEntry::EMPTY);
    insert_proto(entries, key, ProtoPayload::TypedLength);
}
/// Whether `proto` was remembered at the current prototype epoch.
/// A changed prototype or watched property bumps the epoch and misses here.
#[inline(always)]
pub(crate) fn typed_length_valid(vm: &Vm, proto: Option<ObjectId>) -> bool {
    let Some(proto) = proto else {
        return false;
    };
    probe_entry(vm, proto, Atom::LENGTH, true)
        .is_some_and(|(_, payload)| matches!(payload, ProtoPayload::TypedLength))
}
/// Records that `DataView.prototype.byteLength` is the original getter at its current epoch.
/// Watching `proto` ensures any mutation or freeing GC sweep bumps the epoch and misses.
pub(crate) fn remember_dv_byte_length(vm: &mut Vm, proto: ObjectId) {
    watch(vm, proto, Some(proto));
    let epoch = vm.fresh_proto_epoch_for(proto);
    debug_assert_ne!(epoch, u32::MAX);
    vm.proto_cache.dv_byte_length_epoch = u64::from(epoch);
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
        Some(slot) => {
            let raw = read_own_slot(vm, id, header, slot.offset);
            let (get, set) = crate::vm::property::read_shaped_accessor(vm, slot.flags, raw);
            Some((slot.flags, get, set))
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
    answer(find_by_name(vm, cells, id, atom))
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
pub(crate) fn accessor(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    any_shape: bool,
) -> Option<(Accessor, bool)> {
    let header = vm.heap.header(id);
    if computes_properties(header) || creates_on_first_use(vm, header, atom) {
        return None;
    }
    if header.shape == ShapeId::DICT && atom != vm.atom_prototype {
        let dict = vm.heap.dicts.get_raw(header.aux);
        if let Some(entry) = dict.and_then(|dict| dict.get(atom)) {
            let calls = entry.flags.is_accessor() && !entry.value.is_empty();
            return calls.then_some((
                Accessor {
                    getter: entry.value,
                    setter: entry.setter,
                },
                header.kind.is_ordinary_like(),
            ));
        }
    } else if any_shape || header.shape == ShapeId::DICT || header.shape.is_dynamic() {
        match own_property_again(vm, id, header, atom) {
            Own::Found(Found::Accessor(accessor)) => return Some((accessor, false)),
            Own::Found(Found::Data(_)) | Own::Other => return None,
            Own::Missing => {}
        }
    }
    let start = header.proto?;
    let known = probe_entry(vm, start, atom, false).and_then(|(_, payload)| match payload {
        ProtoPayload::Accessor(accessor) => Some(accessor),
        _ => None,
    });
    // A site that takes any shape also reads names that no object has. Its failed lookup has
    // just stored any accessor there is, so another search would only repeat that.
    if known.is_some() || any_shape {
        return known.map(|accessor| (accessor, true));
    }
    match search(vm, start, atom)? {
        Found::Accessor(accessor) => Some((accessor, true)),
        Found::Data(_) => None,
    }
}
/// A site only remembers a slot of the first prototype. Further up the shared table is faster
/// than checking every shape on the way there, and `NO_HOLDER` sends the site to it.
pub(crate) fn describe(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<(IcKind, ShapeId, u16)> {
    let header = vm.heap.header(start);
    if header.shape.is_dynamic()
        && atom != vm.atom_prototype
        && !is_kind_computed_atom(vm, atom)
        && !is_global(vm, start)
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
/// Dictionaries all have the same shape, and a full site has no room for another one. In both
/// cases the shape decides nothing, so the receiver itself is searched before its prototypes.
#[inline(never)]
pub(crate) fn find_by_name(vm: &mut Vm, cells: *mut u64, id: ObjectId, atom: Atom) -> Value {
    let word0 = super::header_word(cells, id, 0);
    let word3 = super::header_word(cells, id, 3);
    let shape = ShapeId(word0 as u32);
    let kind_raw = (word3 >> 16) & 0xFF;
    if kind_raw == ObjectKind::Host as u64
        || kind_raw == ObjectKind::Proxy as u64
        || shape == ShapeId::PROXY
        || (shape == ShapeId::DICT && !dict_cache_allows(kind_raw as u8))
    {
        return Value::EMPTY;
    }
    if shape.is_dynamic() && atom != vm.atom_prototype {
        if let Some(slot) = place_inline(vm, shape, atom) {
            if slot.flags.is_accessor() {
                return Value::EMPTY;
            }
            let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            return super::own_value(vm, cells, id, word3, u32::from(slot.offset));
        }
        if kind_raw != ObjectKind::Ordinary as u64
            && creates_on_first_use(vm, vm.heap.header(id), atom)
        {
            return Value::EMPTY;
        }
        let found = match ObjectId::from_raw((word0 >> 32) as u32) {
            Some(start) => probe_or_search(vm, start, atom),
            None => Value::EMPTY,
        };
        if found.is_empty() {
            vm.proto_cache.last_absent = subject(shape.0, atom);
        }
        return found;
    }
    if shape == ShapeId::EMPTY {
        if kind_raw != ObjectKind::Ordinary as u64
            && creates_on_first_use(vm, vm.heap.header(id), atom)
        {
            return Value::EMPTY;
        }
        return match ObjectId::from_raw((word0 >> 32) as u32) {
            Some(start) => probe_or_search(vm, start, atom),
            None => Value::EMPTY,
        };
    }
    find_by_name_slow(vm, id, atom)
}

#[cold]
#[inline(never)]
fn find_by_name_slow(vm: &mut Vm, id: ObjectId, atom: Atom) -> Value {
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return Value::EMPTY;
    }
    let missing = match own_property(vm, id, header, atom) {
        Own::Found(Found::Data(value)) => return value,
        Own::Found(Found::Accessor(_)) | Own::Other => false,
        Own::Missing => true,
    };
    match header.proto {
        Some(start) if missing => probe_or_search(vm, start, atom),
        _ => Value::EMPTY,
    }
}
