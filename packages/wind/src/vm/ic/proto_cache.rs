// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A shape says nothing about the prototype, so one site can meet many prototypes with one
//! shape. All sites share this table, keyed by prototype and name, instead of growing their own.

use crate::atom::Atom;
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::compiler::bytecode::IcKind;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::shape::PropSlot;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::call_cold::is_private_atom;
use crate::vm::property::{Entry as OwnEntry, own_private, read_own_slot};
use crate::vm::property_cold::{atom_index, closure_has_prototype};
use crate::vm::Vm;
use crate::vm::upvalue::creates_on_first_use;

use super::answer;

const INDEX_BITS: u32 = 12;
const ENTRIES: usize = 1 << INDEX_BITS;
const ACCESSORS: usize = ENTRIES / 4;
const GETTERS: usize = 256;
pub(crate) const GETTER_SLOTS: u32 = GETTERS as u32;
const TYPED_LENGTHS: usize = 256;
const INDEX_CHAINS: usize = 4;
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

const ACCESSOR_OWN: u8 = 1 << 0;
const ACCESSOR_SETTER: u8 = 1 << 1;
const ACCESSOR_ABOVE: u8 = 1 << 2;

/// One pre-resolved JS accessor for reads and writes: skips dict/proto lookups and `find_plain`.
/// Not a GC root; `gc/sweep.rs` bumps all proto epochs on any freed object, invalidating it.
#[derive(Clone, Copy)]
struct GetterEntry {
    subject: u64,
    epoch: u32,
    code_epoch: u32,
    target: Option<crate::vm::call::Target>,
    flags: u8,
}

impl GetterEntry {
    const EMPTY: Self = Self {
        subject: 0,
        epoch: 0,
        code_epoch: 0,
        target: None,
        flags: 0,
    };
}

#[derive(Clone, Copy)]
struct TypedLengthEntry {
    proto: u32,
    epoch: u32,
}

impl TypedLengthEntry {
    const EMPTY: Self = Self { proto: 0, epoch: 0 };
}

#[derive(Clone, Copy)]
pub(crate) enum Found {
    Data(Value),
    Accessor(Accessor),
}

/// What an entry is about, as one number, so that finding it takes a single comparison. No
/// object and no shape that is looked up here has the number zero, which marks empty entries.
fn subject(id: u32, atom: Atom) -> u64 {
    (u64::from(id) << 32) | u64::from(atom.0)
}

#[derive(Clone, Copy)]
struct Key {
    subject: u64,
    epoch: u32,
    /// A value held further up depends on every object below it, and those can be in any epoch
    /// bucket. Values on the first prototype use its own bucket, so unrelated writes spare them.
    above: bool,
}

#[derive(Clone, Copy)]
struct Entry<T> {
    key: Key,
    value: T,
}

#[derive(Clone, Copy)]
struct Addition {
    subject: u64,
    epoch: u32,
}

impl Addition {
    const EMPTY: Self = Self {
        subject: 0,
        epoch: 0,
    };
}

/// Where a shape has a property, if at all. A shape never changes and no other one gets its
/// number, so unlike everything else here this never becomes wrong.
#[derive(Clone, Copy)]
struct Place {
    subject: u64,
    slot: Option<PropSlot>,
}

impl Place {
    const EMPTY: Self = Self {
        subject: 0,
        slot: None,
    };
}

impl Key {
    const EMPTY: Self = Self {
        subject: 0,
        epoch: 0,
        above: false,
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

#[derive(Clone, Copy)]
struct Indices {
    start: u32,
    epoch: u32,
    names: Names,
    plain_array: bool,
}

#[derive(Clone, Copy)]
enum Names {
    Unknown,
    Clear,
    Some,
}

impl Indices {
    const EMPTY: Self = Self {
        start: 0,
        epoch: 0,
        names: Names::Unknown,
        plain_array: false,
    };
}

/// Boxed because embedders move the `Vm` in and out of its owner around host callbacks,
/// and the table would otherwise be copied each time. Tables are allocated on first insert.
pub(crate) struct ProtoCache {
    entries: Option<Box<[Entry<Value>]>>,
    accessors: Option<Box<[Entry<Accessor>]>>,
    additions: Option<Box<[Addition]>>,
    places: Option<Box<[Place]>>,
    indices: [Indices; INDEX_CHAINS],
    getters: Option<Box<[GetterEntry]>>,
    typed_lengths: Option<Box<[TypedLengthEntry]>>,
    getter_misses: u64,
}

fn table<T: Copy, const N: usize>(slot: &mut Option<Box<[T]>>, empty: T) -> &mut [T] {
    slot.get_or_insert_with(|| vec![empty; N].into_boxed_slice())
}

/// Clears a table that was allocated already and leaves a missing one missing.
fn clear_table<T: Copy>(slot: &mut Option<Box<[T]>>, empty: T) {
    if let Some(entries) = slot.as_deref_mut() {
        entries.fill(empty);
    }
}

impl ProtoCache {
    fn empty() -> Self {
        Self {
            entries: None,
            accessors: None,
            additions: None,
            places: None,
            indices: [Indices::EMPTY; INDEX_CHAINS],
            getters: None,
            typed_lengths: None,
            getter_misses: 0,
        }
    }

    pub(crate) fn new() -> Self {
        Self {
            entries: Some(vec![Entry::<Value>::EMPTY; ENTRIES].into_boxed_slice()),
            places: Some(vec![Place::EMPTY; ENTRIES].into_boxed_slice()),
            ..Self::empty()
        }
    }

    pub(crate) fn clear(&mut self) {
        clear_table(&mut self.entries, Entry::<Value>::EMPTY);
        clear_table(&mut self.accessors, Entry::<Accessor>::EMPTY);
        clear_table(&mut self.additions, Addition::EMPTY);
        clear_table(&mut self.places, Place::EMPTY);
        self.indices.fill(Indices::EMPTY);
        clear_table(&mut self.getters, GetterEntry::EMPTY);
        clear_table(&mut self.typed_lengths, TypedLengthEntry::EMPTY);
        self.getter_misses = 0;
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

/// Whether no object from `start` up has an index of its own, so that adding any index to an
/// object that inherits from it needs no lookup. A setter or read-only index would interfere.
pub(crate) fn inherits_no_index(vm: &mut Vm, start: Option<ObjectId>) -> bool {
    let Some(start) = start else {
        return true;
    };
    !stores_indices(vm, start) && names_no_index(vm, start)
}

/// The same for one index. This has an answer also right after a collection or a change of any
/// prototype, when reading all names again is not worth it yet, so appending never has to wait.
pub(crate) fn inherits_no_index_at(vm: &mut Vm, start: Option<ObjectId>, index: u32) -> bool {
    let Some(start) = start else {
        return true;
    };
    if fast_chain_clear(vm, start) {
        return true;
    }
    !stores_indices(vm, start) && (names_no_index(vm, start) || !names_index(vm, start, index))
}

#[inline(always)]
fn has_no_elements(vm: &Vm, id: ObjectId) -> bool {
    vm.heap
        .elements_of(id)
        .is_none_or(|elements| vm.heap.elements.len(elements) == 0)
}

/// Verifies the standard `Array.prototype -> Object.prototype -> null` chain once per epoch so
/// subsequent appends only check that neither prototype has elements.
#[inline(always)]
fn fast_chain_clear(vm: &Vm, start: ObjectId) -> bool {
    let slot = start.raw() as usize % INDEX_CHAINS;
    let known = vm.proto_cache.indices[slot];
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    if known.start != start.raw()
        || known.epoch != epoch
        || !matches!(known.names, Names::Clear)
        || !known.plain_array
    {
        return false;
    }
    has_no_elements(vm, start)
        && vm
            .intrinsics
            .object_proto
            .is_none_or(|proto| has_no_elements(vm, proto))
}

/// Fast path for `push` that skips reading the array length when the prototype chain is known
/// clear of indices. Any prototype index or non-standard chain falls back to the indexed check.
#[inline(always)]
pub(crate) fn inherits_no_index_push(
    vm: &mut Vm,
    start: Option<ObjectId>,
    elements: crate::value::ElementsId,
) -> bool {
    let Some(start) = start else {
        return true;
    };
    if fast_chain_clear(vm, start) {
        return true;
    }
    let length = vm.heap.elements.len(elements);
    inherits_no_index_at(vm, Some(start), length)
}

/// Built-ins write elements without bumping an epoch, so those are looked at every time.
/// Names that are indices always go through a definition, which does bump it.
#[inline]
fn stores_indices(vm: &Vm, start: ObjectId) -> bool {
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        let own = matches!(
            header.kind,
            ObjectKind::Arguments | ObjectKind::TypedArray | ObjectKind::BoxedString
        ) || header
            .elements
            .is_some_and(|elements| vm.heap.elements.len(elements) > 0);
        if own || computes_properties(header) {
            return true;
        }
        current = header.proto;
    }
    false
}

#[inline(never)]
fn names_index(vm: &Vm, start: ObjectId, index: u32) -> bool {
    let Ok(number) = i32::try_from(index) else {
        return true;
    };
    let mut buffer = [0; INT_DIGITS];
    let digits = int_digits(number, 10, &mut buffer);
    let Ok(text) = core::str::from_utf8(digits) else {
        return true;
    };
    // No object has a name that was never stored, and that is true of nearly every index.
    // Storing it here would keep one more name for each length that an array ever had.
    let Some(atom) = vm.atoms.find(text) else {
        return false;
    };
    let mut current = Some(start);
    while let Some(id) = current {
        if own_private(vm, id, atom).is_some() {
            return true;
        }
        current = vm.heap.proto_of(id);
    }
    false
}

fn names_no_index(vm: &mut Vm, start: ObjectId) -> bool {
    let slot = start.raw() as usize % INDEX_CHAINS;
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let known = vm.proto_cache.indices[slot];
    let mut next = Indices {
        start: start.raw(),
        epoch,
        names: Names::Unknown,
        plain_array: false,
    };
    if known.start == next.start && known.epoch == epoch {
        match known.names {
            Names::Clear => return true,
            Names::Some => return false,
            // Reading every name costs more than one lookup, so it has to be worth it. Code that
            // changes prototypes between its writes never gets this far.
            Names::Unknown => {
                let (names, plain_array) = read_names(vm, start);
                next.names = names;
                next.plain_array = plain_array;
            }
        }
    }
    vm.proto_cache.indices[slot] = next;
    matches!(next.names, Names::Clear)
}

fn read_names(vm: &mut Vm, start: ObjectId) -> (Names, bool) {
    watch(vm, start, None);
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if own_names(vm, header).any(|atom| atom_index(vm, atom).is_some()) {
            return (Names::Some, false);
        }
        current = header.proto;
    }
    (Names::Clear, is_plain_array_chain(vm, start))
}

fn is_plain_array_chain(vm: &Vm, start: ObjectId) -> bool {
    if Some(start) != vm.intrinsics.array_proto {
        return false;
    }
    let Some(object_proto) = vm.intrinsics.object_proto else {
        return false;
    };
    let h1 = vm.heap.header(start);
    let Some(second) = h1.proto else {
        return false;
    };
    let h2 = vm.heap.header(second);
    second == object_proto
        && h2.proto.is_none()
        && h1.kind == ObjectKind::Array
        && h2.kind == ObjectKind::Ordinary
        && !computes_properties(h1)
        && !computes_properties(h2)
}

fn own_names(vm: &Vm, header: ObjHeader) -> impl Iterator<Item = Atom> + '_ {
    let dict = (header.shape == ShapeId::DICT).then(|| vm.heap.dicts.get_raw(header.aux));
    let mut cursor = header.shape;
    let shape = core::iter::from_fn(move || {
        let data = cursor
            .is_dynamic()
            .then(|| vm.heap.shapes.shape(cursor))??;
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
        Some(data.last_atom())
    });
    dict.flatten()
        .into_iter()
        .flat_map(|dict| dict.iter().map(|entry| entry.atom))
        .chain(shape)
}

/// Whether assigning `atom` to an object that lacks it, and inherits from `start`, creates an
/// own property. A setter, a read-only value or a proxy on the chain decides otherwise.
#[inline]
pub(crate) fn inherited_allows_addition(vm: &mut Vm, start: ObjectId, atom: Atom) -> bool {
    let index = index_of(start.raw(), atom);
    if let Some(additions) = vm.proto_cache.additions.as_deref() {
        let entry = &additions[index];
        if entry.subject == subject(start.raw(), atom)
            && entry.epoch == vm.heap.shapes.global_proto_epoch() as u32
        {
            return true;
        }
    }
    check_addition(vm, start, atom, index)
}

#[inline]
fn index_of(id: u32, atom: Atom) -> usize {
    let mixed = (id ^ atom.0.rotate_left(16)).wrapping_mul(0x9E37_79B1);
    (mixed >> (u32::BITS - INDEX_BITS)) as usize
}

/// Finds a property of a shape. A site that has met more shapes than it can hold asks this
/// every time, and searching the shape itself takes several times as long.
#[inline]
pub(crate) fn place(vm: &mut Vm, shape: ShapeId, atom: Atom) -> Option<PropSlot> {
    if !shape.is_dynamic() {
        return None;
    }
    let subject = subject(shape.0, atom);
    let index = index_of(shape.0, atom);
    if let Some(places) = vm.proto_cache.places.as_deref() {
        for way in [index, index ^ 1] {
            let known = places[way];
            if known.subject == subject {
                return known.slot;
            }
        }
    }
    let slot = vm.heap.shapes.lookup(shape, atom);
    let places = table::<Place, ENTRIES>(&mut vm.proto_cache.places, Place::EMPTY);
    places[index ^ 1] = places[index];
    places[index] = Place { subject, slot };
    slot
}

#[inline(never)]
fn check_addition(vm: &mut Vm, start: ObjectId, atom: Atom, index: usize) -> bool {
    if is_private_atom(atom) {
        return false;
    }
    let is_length = match vm.atoms.resolve(atom) {
        Some(name) => {
            if matches!(name, "NaN" | "Infinity")
                || name.starts_with(|first: char| first == '-' || first.is_ascii_digit())
            {
                return false;
            }
            name == "length"
        }
        None => false,
    };
    let mut owner = None;
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if computes_properties(header) || vm.global_object == Some(id) {
            return false;
        }
        if creates_on_first_use(vm, header, atom) {
            return false;
        }
        if is_length && header.kind != ObjectKind::Ordinary {
            return false;
        }
        if atom == vm.atom_prototype && header.kind == ObjectKind::Closure {
            return false;
        }
        if let Some((flags, _, _)) = own_private(vm, id, atom) {
            if flags.is_accessor() || !flags.is_writable() {
                return false;
            }
            owner = Some(id);
            break;
        }
        current = header.proto;
    }
    watch(vm, start, owner);
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let additions = table::<Addition, ENTRIES>(&mut vm.proto_cache.additions, Addition::EMPTY);
    additions[index] = Addition {
        subject: subject(start.raw(), atom),
        epoch,
    };
    true
}

#[inline(always)]
fn epoch(vm: &Vm, start: ObjectId, above: bool) -> u32 {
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
    let index = index_of(start.raw(), atom) & (N - 1);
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

pub(crate) fn note_getter_miss(vm: &mut Vm) {
    vm.proto_cache.getter_misses = vm.proto_cache.getter_misses.wrapping_add(1);
}

#[inline(always)]
pub(crate) fn accessor_target_at(
    vm: &Vm,
    header: ObjHeader,
    id: ObjectId,
    atom: Atom,
    pair_base: u32,
    is_setter: bool,
) -> Option<crate::vm::call::Target> {
    if header.kind != ObjectKind::Ordinary
        && (computes_properties(header) || creates_on_first_use(vm, header, atom))
    {
        return None;
    }
    let slot = if is_setter { pair_base ^ 1 } else { pair_base };
    let entry = *vm.proto_cache.getters.as_deref()?.get(slot as usize)?;
    let target = entry.target?;
    let expected =
        u8::from(header.shape == ShapeId::DICT) | if is_setter { ACCESSOR_SETTER } else { 0 };
    if entry.flags & (ACCESSOR_OWN | ACCESSOR_SETTER) != expected {
        return None;
    }
    let holder = if entry.flags & ACCESSOR_OWN != 0 {
        id
    } else {
        header.proto?
    };
    let above = entry.flags & ACCESSOR_ABOVE != 0;
    if entry.subject == subject(holder.raw(), atom)
        && entry.code_epoch == vm.chunks.evictions()
        && entry.epoch == epoch(vm, holder, above)
    {
        return Some(target);
    }
    None
}

pub(crate) fn record_accessor(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    target: crate::vm::call::Target,
    is_setter: bool,
) -> Option<u32> {
    if vm
        .chunks
        .get(target.chunk)
        .and_then(|chunk| chunk.as_resident())
        .is_none_or(|body| body.lazy_id().is_some())
    {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        && (computes_properties(header) || creates_on_first_use(vm, header, atom))
    {
        return None;
    }
    if is_setter && vm.global_object == Some(id) {
        return None;
    }
    let (holder, epoch, flags) = if header.shape == ShapeId::DICT {
        if is_setter || header.kind != ObjectKind::Ordinary || atom == vm.atom_prototype {
            return None;
        }
        let dict = vm.heap.dicts.get_raw(header.aux)?;
        let entry = dict.get(atom)?;
        if !entry.flags.is_accessor()
            || entry.value.as_object() != Some(target.closure)
            || entry.value.to_bits() == entry.setter.to_bits()
        {
            return None;
        }
        watch(vm, id, Some(id));
        (id, vm.heap.shapes.proto_epoch_for(id), ACCESSOR_OWN)
    } else {
        let start = header.proto?;
        let found = probe_entry::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom)?;
        let half = if is_setter {
            found.value.setter
        } else {
            found.value.getter
        };
        if half.as_object() != Some(target.closure)
            || found.value.getter.to_bits() == found.value.setter.to_bits()
        {
            return None;
        }
        let flags = if is_setter { ACCESSOR_SETTER } else { 0 }
            | if found.key.above { ACCESSOR_ABOVE } else { 0 };
        (start, found.key.epoch, flags)
    };
    let pair_base = index_of(holder.raw(), atom) % GETTERS;
    let slot = if is_setter { pair_base ^ 1 } else { pair_base };
    let getters = table::<GetterEntry, GETTERS>(&mut vm.proto_cache.getters, GetterEntry::EMPTY);
    getters[slot] = GetterEntry {
        subject: subject(holder.raw(), atom),
        epoch,
        code_epoch: vm.chunks.evictions(),
        target: Some(target),
        flags,
    };
    Some(pair_base as u32)
}

fn insert<T: Copy, const N: usize>(
    entries: &mut [Entry<T>],
    start: ObjectId,
    atom: Atom,
    entry: Entry<T>,
) {
    let index = index_of(start.raw(), atom) & (N - 1);
    if entries[index].key.subject != subject(start.raw(), atom) {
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
fn probe_or_search(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    match probe::<Value, ENTRIES>(vm, &vm.proto_cache.entries, start, atom) {
        Some(value) => value,
        None => search_value(vm, start, atom),
    }
}

#[inline(never)]
fn search_value(vm: &mut Vm, start: ObjectId, atom: Atom) -> Value {
    match search(vm, start, atom) {
        Some(Found::Data(value)) => value,
        _ => Value::EMPTY,
    }
}

#[inline(never)]
fn search(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<Found> {
    if let Some(value) = probe::<Value, ENTRIES>(vm, &vm.proto_cache.entries, start, atom) {
        return Some(Found::Data(value));
    }
    if let Some(accessor) = probe::<Accessor, ACCESSORS>(vm, &vm.proto_cache.accessors, start, atom)
    {
        return Some(Found::Accessor(accessor));
    }
    let (owner, found) = resolve(vm, start, atom)?;
    watch(vm, start, owner);
    let above = owner != Some(start);
    let key = Key {
        subject: subject(start.raw(), atom),
        epoch: epoch(vm, start, above),
        above,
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

/// Records that `proto` inherits `length` from the original getter at the current epoch.
/// The whole chain up to `owner` is watched so any mutation invalidates this entry.
pub(crate) fn remember_typed_length(vm: &mut Vm, proto: ObjectId, owner: ObjectId) {
    watch(vm, proto, Some(owner));
    let entry = TypedLengthEntry {
        proto: proto.raw(),
        epoch: vm.heap.shapes.global_proto_epoch() as u32,
    };
    let index = index_of(proto.raw(), Atom::LENGTH) % TYPED_LENGTHS;
    let entries = table::<TypedLengthEntry, TYPED_LENGTHS>(
        &mut vm.proto_cache.typed_lengths,
        TypedLengthEntry::EMPTY,
    );
    for slot in [index, index ^ 1] {
        if entries[slot].proto == proto.raw() || entries[slot].proto == 0 {
            entries[slot] = entry;
            return;
        }
    }
    entries[index ^ 1] = entries[index];
    entries[index] = entry;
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
    let index = index_of(proto.raw(), Atom::LENGTH) % TYPED_LENGTHS;
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    [index, index ^ 1].into_iter().any(|slot| {
        let entry = entries[slot];
        entry.proto == proto.raw() && entry.epoch == epoch
    })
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

fn computes_properties(header: ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) || header.shape == ShapeId::PROXY
}

enum Own {
    Found(Found),
    Missing,
    Other,
}

fn own_property(vm: &Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Own {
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
    answer(find_by_name(vm, id, atom))
}

/// Dictionaries all have the same shape, and a full site has no room for another one. In both
/// cases the shape decides nothing, so the receiver itself is searched before its prototypes.
#[inline(always)]
pub(super) fn find_by_name(vm: &mut Vm, id: ObjectId, atom: Atom) -> Value {
    let header = vm.heap.header(id);
    if computes_properties(header) {
        return Value::EMPTY;
    }
    // Only functions have a say in what their own `prototype` is. For all other names the place
    // of the property is the whole answer, and that is what most sites get here for.
    let missing = if header.shape.is_dynamic() && atom != vm.atom_prototype {
        match place(vm, header.shape, atom) {
            Some(slot) if slot.flags.is_accessor() => return Value::EMPTY,
            Some(slot) => return read_own_slot(vm, id, header, slot.offset),
            None => !creates_on_first_use(vm, header, atom),
        }
    } else {
        match own_property(vm, id, header, atom) {
            Own::Found(Found::Data(value)) => return value,
            Own::Found(Found::Accessor(_)) | Own::Other => false,
            Own::Missing => true,
        }
    };
    match header.proto {
        Some(start) if missing => probe_or_search(vm, start, atom),
        _ => Value::EMPTY,
    }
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
