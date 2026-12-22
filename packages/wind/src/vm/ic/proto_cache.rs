// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A shape says nothing about the prototype, so one site can meet many prototypes with one
//! shape. All sites share this table, keyed by prototype and name, instead of growing their own.

use crate::atom::Atom;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::call_cold::private_raw_atom;
use crate::vm::property::own_private;
use crate::vm::property_cold::{atom_index, closure_has_prototype};
use crate::vm::Vm;

const INDEX_BITS: u32 = 10;
const ENTRIES: usize = 1 << INDEX_BITS;
const INDEX_CHAINS: usize = 4;
/// Stands for "not in the first prototype's shape"; no object can ever have this shape.
/// The reserved shapes would not do, because a prototype can be a dictionary or empty.
pub(crate) const NO_HOLDER: ShapeId = ShapeId(u32::MAX);

#[derive(Clone, Copy)]
struct Entry {
    start: u32,
    atom: u32,
    epoch: u32,
    /// A value held further up depends on every object below it, and those can be in any epoch
    /// bucket. Values on the first prototype use its own bucket, so unrelated writes spare them.
    above: bool,
    value: Value,
}

#[derive(Clone, Copy)]
struct Addition {
    start: u32,
    atom: u32,
    epoch: u32,
}

impl Addition {
    const EMPTY: Self = Self {
        start: 0,
        atom: 0,
        epoch: 0,
    };

    fn is_for(&self, start: ObjectId, atom: Atom) -> bool {
        self.start == start.raw() && self.atom == atom.0
    }
}

impl Entry {
    const EMPTY: Self = Self {
        start: 0,
        atom: 0,
        epoch: 0,
        above: false,
        value: Value::UNDEFINED,
    };

    fn is_for(&self, start: ObjectId, atom: Atom) -> bool {
        self.start == start.raw() && self.atom == atom.0
    }
}

#[derive(Clone, Copy)]
struct Indices {
    start: u32,
    epoch: u32,
    names: Names,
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
    };
}

/// Boxed because embedders move the `Vm` in and out of its owner around host callbacks,
/// and the table would otherwise be copied each time.
#[derive(Clone)]
pub(crate) struct ProtoCache {
    entries: Box<[Entry; ENTRIES]>,
    additions: Box<[Addition; ENTRIES]>,
    indices: [Indices; INDEX_CHAINS],
}

impl ProtoCache {
    pub(crate) fn new() -> Self {
        Self {
            entries: Box::new([Entry::EMPTY; ENTRIES]),
            additions: Box::new([Addition::EMPTY; ENTRIES]),
            indices: [Indices::EMPTY; INDEX_CHAINS],
        }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.fill(Entry::EMPTY);
        self.additions.fill(Addition::EMPTY);
        self.indices.fill(Indices::EMPTY);
    }
}

/// Whether no object from `start` up has an index of its own, so that adding any index to an
/// object that inherits from it needs no lookup. A setter or read-only index would interfere.
pub(crate) fn inherits_no_index(vm: &mut Vm, start: Option<ObjectId>) -> bool {
    let Some(start) = start else {
        return true;
    };
    // Built-ins write elements without bumping an epoch, so those are looked at every time.
    // Names that are indices always go through a definition, which does bump it.
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        let own = matches!(header.kind, ObjectKind::Arguments | ObjectKind::TypedArray)
            || header
                .elements
                .is_some_and(|elements| vm.heap.elements.len(elements) > 0);
        if own || computes_properties(header) {
            return false;
        }
        current = header.proto;
    }
    names_no_index(vm, start)
}

fn names_no_index(vm: &mut Vm, start: ObjectId) -> bool {
    let slot = start.raw() as usize % INDEX_CHAINS;
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    let known = vm.proto_cache.indices[slot];
    let mut next = Indices {
        start: start.raw(),
        epoch,
        names: Names::Unknown,
    };
    if known.start == next.start && known.epoch == epoch {
        match known.names {
            Names::Clear => return true,
            Names::Some => return false,
            // Reading every name costs more than one lookup, so it has to be worth it. Code that
            // changes prototypes between its writes never gets this far.
            Names::Unknown => next.names = read_names(vm, start),
        }
    }
    vm.proto_cache.indices[slot] = next;
    matches!(next.names, Names::Clear)
}

fn read_names(vm: &mut Vm, start: ObjectId) -> Names {
    watch(vm, start, None);
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if own_names(vm, header).any(|atom| atom_index(vm, atom).is_some()) {
            return Names::Some;
        }
        current = header.proto;
    }
    Names::Clear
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
    let index = index_of(start, atom);
    let entry = &vm.proto_cache.additions[index];
    if entry.is_for(start, atom) && entry.epoch == vm.heap.shapes.global_proto_epoch() as u32 {
        return true;
    }
    check_addition(vm, start, atom, index)
}

#[inline]
fn index_of(start: ObjectId, atom: Atom) -> usize {
    let mixed = (start.raw() ^ atom.0.rotate_left(16)).wrapping_mul(0x9E37_79B1);
    (mixed >> (u32::BITS - INDEX_BITS)) as usize
}

#[inline(never)]
fn check_addition(vm: &mut Vm, start: ObjectId, atom: Atom, index: usize) -> bool {
    if private_raw_atom(atom).is_some() {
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
    vm.proto_cache.additions[index] = Addition {
        start: start.raw(),
        atom: atom.0,
        epoch,
    };
    true
}

fn epoch(vm: &Vm, start: u32, above: bool) -> u32 {
    if above {
        vm.heap.shapes.global_proto_epoch() as u32
    } else {
        vm.heap.shapes.proto_epoch(start as usize)
    }
}

/// Callers must already know that the receiver has no such property of its own, because the
/// table only covers the chain from `start` upwards.
#[inline(never)]
pub(crate) fn inherited(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<Value> {
    let index = index_of(start, atom);
    for way in [index, index ^ 1] {
        let entry = &vm.proto_cache.entries[way];
        if entry.is_for(start, atom) && entry.epoch == epoch(vm, entry.start, entry.above) {
            return Some(entry.value);
        }
    }
    fill(vm, start, atom, index)
}

#[inline(never)]
fn fill(vm: &mut Vm, start: ObjectId, atom: Atom, index: usize) -> Option<Value> {
    let (owner, value) = resolve(vm, start, atom)?;
    watch(vm, start, Some(owner));
    let above = owner != start;
    let entry = Entry {
        start: start.raw(),
        atom: atom.0,
        epoch: epoch(vm, start.raw(), above),
        above,
        value,
    };
    let entries = &mut vm.proto_cache.entries;
    if !entries[index].is_for(start, atom) {
        entries[index ^ 1] = entries[index];
    }
    entries[index] = entry;
    Some(value)
}

/// Only an unchanging answer can be stored, so the walk gives up at a getter and at anything
/// that computes its properties. Global bindings also live outside the global object.
fn resolve(vm: &Vm, start: ObjectId, atom: Atom) -> Option<(ObjectId, Value)> {
    if answered_by_kind(vm, atom) {
        return None;
    }
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if computes_properties(header) || vm.global_object == Some(id) {
            return None;
        }
        match own_data(vm, id, header, atom) {
            Own::Data(value) => return Some((id, value)),
            Own::Other => return None,
            Own::Missing => current = header.proto,
        }
    }
    None
}

/// Writes to a marked object leave the fast path and bump its epoch, which is what makes the
/// stored value safe. An unmarked object anywhere on the chain could change unnoticed.
fn watch(vm: &mut Vm, start: ObjectId, owner: Option<ObjectId>) {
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
    private_raw_atom(atom).is_some()
        || vm.atoms.resolve(atom).is_some_and(|name| {
            matches!(name, "length" | "NaN" | "Infinity")
                || name.starts_with(|first: char| first == '-' || first.is_ascii_digit())
        })
}

fn computes_properties(header: ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) || header.shape == ShapeId::PROXY
}

enum Own {
    Data(Value),
    Missing,
    Other,
}

/// A function creates its `length` and `name` when something first looks for them. Until then
/// it only seems to lack them, and a cached answer would come from its prototype instead.
pub(crate) fn creates_on_first_use(vm: &Vm, header: ObjHeader, atom: Atom) -> bool {
    header.kind == ObjectKind::Closure && matches!(vm.atoms.resolve(atom), Some("length" | "name"))
}

fn own_data(vm: &Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Own {
    let Some((flags, value, _)) = own_private(vm, id, atom) else {
        return if creates_on_first_use(vm, header, atom) {
            Own::Other
        } else {
            Own::Missing
        };
    };
    let hidden = header.kind == ObjectKind::Closure
        && atom == vm.atom_prototype
        && !closure_has_prototype(vm, header);
    if hidden || flags.is_accessor() || value.is_empty() {
        return Own::Other;
    }
    Own::Data(value)
}

/// Dictionaries all have the same shape, and a full site has no room for another one. In both
/// cases the shape decides nothing, so the receiver itself is searched before its prototypes.
#[inline(never)]
pub(crate) fn lookup(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    let header = vm.heap.header(id);
    if computes_properties(header) {
        return None;
    }
    match own_data(vm, id, header, atom) {
        Own::Data(value) => Some(value),
        Own::Other => None,
        Own::Missing => inherited(vm, header.proto?, atom),
    }
}

/// A dictionary or an owner further up has no slot that the first prototype's shape vouches
/// for. Those sites get `NO_HOLDER`, so they always ask the shared table.
pub(crate) fn describe(vm: &mut Vm, start: ObjectId, atom: Atom) -> Option<(ShapeId, u16)> {
    let header = vm.heap.header(start);
    if header.shape.is_dynamic()
        && atom != vm.atom_prototype
        && !answered_by_kind(vm, atom)
        && let Some(slot) = vm.heap.shapes.lookup(header.shape, atom)
        && !slot.flags.is_accessor()
    {
        return Some((header.shape, slot.offset));
    }
    inherited(vm, start, atom).map(|_| (NO_HOLDER, 0))
}

/// While the first prototype keeps the shape the site saw, the slot holds the current value,
/// so this needs neither an epoch nor a mark that would slow writes to the prototype.
#[inline]
pub(crate) fn from_prototype(
    vm: &mut Vm,
    start: ObjectId,
    atom: Atom,
    holder: ShapeId,
    offset: u32,
) -> Option<Value> {
    let (shape, aux, inline_cap) = vm.heap.shape_aux_cap_of(start);
    if shape != holder {
        return inherited(vm, start, atom);
    }
    if offset < u32::from(inline_cap) {
        return Some(vm.heap.inline_value(start, offset as u8));
    }
    let values = vm.heap.overflows.get_raw(aux)?;
    values
        .get((offset - u32::from(inline_cap)) as usize)
        .copied()
}
