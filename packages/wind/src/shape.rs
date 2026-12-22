// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hidden-class transition tree, prototype-epoch buckets, and insertion-ordered dictionaries.

use core::ops::BitOr;

use hashbrown::HashMap;
use rustc_hash::FxBuildHasher;

use crate::atom::Atom;
use crate::value::{ObjectId, ShapeId, Value};

impl ShapeId {
    /// Empty ordinary object with no own properties.
    pub const EMPTY: Self = Self(0);
    /// Dictionary-mode object backed by a `DictObject`.
    pub const DICT: Self = Self(1);
    /// Non-callable native V8 host object.
    pub const HOST_OBJ: Self = Self(2);
    /// Callable native V8 host function or constructor.
    pub const HOST_FN: Self = Self(3);
    /// JavaScript `Proxy` exotic object.
    pub const PROXY: Self = Self(4);
    /// Plain array with no own properties besides `length`.
    pub const DENSE_ARRAY: Self = Self(5);
    /// First dynamically transitioned shape id.
    pub const FIRST_DYNAMIC: u32 = 6;

    /// Returns `true` for a dynamically transitioned ordinary shape.
    #[inline(always)]
    pub const fn is_dynamic(self) -> bool {
        self.0 >= Self::FIRST_DYNAMIC
    }

    /// Returns `true` for a reserved sentinel shape.
    #[inline(always)]
    pub const fn is_reserved(self) -> bool {
        self.0 < Self::FIRST_DYNAMIC
    }
}

/// Maximum number of properties tracked by the fast shape tree.
pub const MAX_SHAPE_PROPS: u16 = 64;
/// The same limit for names in the source, which are few. A computed key can take any number
/// of values, and the shape made for each of them would never be freed.
const MAX_NAMED_SHAPE_PROPS: u16 = 512;
/// Property count above which a shape lazily caches its lookup map.
pub const MAX_FAST_LOOKUP_PROPS: u16 = 8;
/// Property count above which a shape caches a flat lookup slice.
pub const FLAT_LOOKUP_MIN_PROPS: u16 = 4;
/// Number of prototype-epoch buckets.
pub const PROTO_EPOCH_BUCKETS: usize = 16;

/// Property attribute bits stored in shapes and dictionary entries.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct PropertyFlags(pub u8);

impl PropertyFlags {
    /// No attributes set.
    pub const NONE: Self = Self(0);
    /// `[[Writable]]` is true.
    pub const WRITABLE: Self = Self(1 << 0);
    /// `[[Enumerable]]` is true.
    pub const ENUMERABLE: Self = Self(1 << 1);
    /// `[[Configurable]]` is true.
    pub const CONFIGURABLE: Self = Self(1 << 2);
    /// Accessor property holding getter and setter instead of a value.
    pub const ACCESSOR: Self = Self(1 << 3);
    /// Default data-property attributes used by object literals.
    pub const DEFAULT: Self = Self(Self::WRITABLE.0 | Self::ENUMERABLE.0 | Self::CONFIGURABLE.0);

    /// Returns `true` when every bit in `other` is set.
    #[inline(always)]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Returns a copy with the bits in `other` set.
    #[inline(always)]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` when the property is writable.
    #[inline(always)]
    pub const fn is_writable(self) -> bool {
        self.contains(Self::WRITABLE)
    }

    /// Returns `true` when the property is an accessor.
    #[inline(always)]
    pub const fn is_accessor(self) -> bool {
        self.contains(Self::ACCESSOR)
    }

    /// Returns `true` when adding this property can change prototype-chain reads.
    #[inline(always)]
    pub const fn invalidates_prototype_ic(self) -> bool {
        self.is_accessor() || !self.is_writable()
    }
}

impl BitOr for PropertyFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

/// Shape-tree slot describing where a property lives and its attributes.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct PropSlot {
    /// Property ordinal in the shape; inline while below `inline_cap`.
    pub offset: u16,
    /// Property attributes.
    pub flags: PropertyFlags,
}

const _: () = assert!(core::mem::size_of::<PropSlot>() == 4);

/// Returns the slab class `0..=3` for an object holding `prop_count` properties.
#[inline]
pub const fn pool_for_prop_count(prop_count: u16) -> u8 {
    match prop_count {
        0 => 0,
        1..=2 => 1,
        3..=4 => 2,
        _ => 3,
    }
}

/// Returns the inline slot capacity `0`, `2`, `4`, or `8` for `prop_count`.
#[inline]
pub const fn inline_slot_count(prop_count: u16) -> u8 {
    match pool_for_prop_count(prop_count) {
        0 => 0,
        1 => 2,
        2 => 4,
        _ => 8,
    }
}

#[derive(Clone, Debug)]
enum Transitions {
    None,
    Single {
        atom: Atom,
        flags: PropertyFlags,
        next: ShapeId,
    },
    Table(Box<HashMap<(Atom, u8), ShapeId, FxBuildHasher>>),
}

/// Compact or hashed own-property lookup table cached on a shape.
#[derive(Clone, Debug)]
enum ShapeLookup {
    /// Small property sets stored contiguously for a single-line scan.
    Flat(Box<[(Atom, PropSlot)]>),
    /// Index of the table of larger sets. A shape and the ones that extend it share a table,
    /// so names at or past the property count of a shape are not its own.
    Shared(u32),
}

/// One node of the hidden-class transition tree.
#[derive(Clone, Debug)]
pub struct Shape {
    parent: Option<ShapeId>,
    atom: Atom,
    slot: PropSlot,
    prop_count: u16,
    transitions: Transitions,
    lookup: Option<Box<ShapeLookup>>,
}

impl Shape {
    fn reserved() -> Self {
        Self {
            parent: None,
            atom: Atom::INVALID,
            slot: PropSlot {
                offset: 0,
                flags: PropertyFlags::NONE,
            },
            prop_count: 0,
            transitions: Transitions::None,
            lookup: None,
        }
    }

    /// Returns the parent shape this shape transitions from.
    #[inline]
    pub fn parent(&self) -> Option<ShapeId> {
        self.parent
    }

    /// Returns the atom added by this transition.
    #[inline]
    pub fn last_atom(&self) -> Atom {
        self.atom
    }

    /// Returns the slot added by this transition.
    #[inline]
    pub fn last_slot(&self) -> PropSlot {
        self.slot
    }

    /// Returns the number of own properties described by this shape.
    #[inline]
    pub fn prop_count(&self) -> u16 {
        self.prop_count
    }
}

/// Shape transition tree, cached lookup maps, and prototype-epoch buckets.
#[derive(Clone, Debug)]
pub struct ShapeTable {
    shapes: Vec<Shape>,
    names: Vec<HashMap<Atom, PropSlot, FxBuildHasher>>,
    proto_epochs: [u32; PROTO_EPOCH_BUCKETS],
    global_proto_epoch: u64,
}

impl Default for ShapeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ShapeTable {
    /// Creates a shape table preloaded with the six reserved sentinel shapes.
    pub fn new() -> Self {
        let mut shapes = Vec::with_capacity(64);
        for _ in 0..ShapeId::FIRST_DYNAMIC {
            shapes.push(Shape::reserved());
        }
        Self {
            shapes,
            names: Vec::new(),
            proto_epochs: [0; PROTO_EPOCH_BUCKETS],
            global_proto_epoch: 0,
        }
    }

    /// Returns a shape by id.
    #[inline]
    pub fn shape(&self, id: ShapeId) -> Option<&Shape> {
        self.shapes.get(id.0 as usize)
    }

    /// Returns the number of shapes including reserved sentinels.
    #[inline]
    pub fn len(&self) -> usize {
        self.shapes.len()
    }

    /// Returns `true` when only reserved shapes exist.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.shapes.len() <= ShapeId::FIRST_DYNAMIC as usize
    }

    /// Visits every atom referenced by the shape tree.
    pub(crate) fn for_each_atom(&self, mut f: impl FnMut(Atom)) {
        for shape in &self.shapes {
            f(shape.atom);
            match &shape.transitions {
                Transitions::None => {}
                Transitions::Single { atom, .. } => f(*atom),
                Transitions::Table(table) => {
                    for &(atom, _) in table.keys() {
                        f(atom);
                    }
                }
            }
        }
    }

    fn find_transition(
        &self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> Option<ShapeId> {
        let shape = self.shapes.get(parent.0 as usize)?;
        match &shape.transitions {
            Transitions::None => None,
            Transitions::Single {
                atom: existing_atom,
                flags: existing_flags,
                next,
            } => {
                if *existing_atom == atom && existing_flags.0 == flags.0 {
                    Some(*next)
                } else {
                    None
                }
            }
            Transitions::Table(table) => table.get(&(atom, flags.0)).copied(),
        }
    }

    fn record_transition(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
        next: ShapeId,
    ) {
        let Some(shape) = self.shapes.get_mut(parent.0 as usize) else {
            return;
        };
        match &mut shape.transitions {
            Transitions::None => {
                shape.transitions = Transitions::Single { atom, flags, next };
            }
            Transitions::Single {
                atom: old_atom,
                flags: old_flags,
                next: old_next,
            } => {
                let mut table = HashMap::with_hasher(FxBuildHasher);
                table.insert((*old_atom, old_flags.0), *old_next);
                table.insert((atom, flags.0), next);
                shape.transitions = Transitions::Table(Box::new(table));
            }
            Transitions::Table(table) => {
                table.insert((atom, flags.0), next);
            }
        }
    }

    fn build_lookup(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        slot: PropSlot,
        prop_count: u16,
    ) -> Box<ShapeLookup> {
        let shared = match self.shape(parent).and_then(|shape| shape.lookup.as_deref()) {
            Some(ShapeLookup::Shared(index)) => Some(*index),
            _ => None,
        };
        // The names after those of the parent belong to another shape that extends it, and one
        // table cannot hold two shapes that differ, so then this shape starts a new one.
        if let Some(index) = shared
            && let Some(names) = self.names.get_mut(index as usize)
            && names.len() == usize::from(slot.offset)
        {
            names.insert(atom, slot);
            return Box::new(ShapeLookup::Shared(index));
        }
        let mut entries = Vec::with_capacity(usize::from(prop_count));
        let mut cursor = parent;
        while cursor.is_dynamic() {
            let Some(shape) = self.shapes.get(cursor.0 as usize) else {
                break;
            };
            entries.push((shape.atom, shape.slot));
            cursor = shape.parent.unwrap_or(ShapeId::EMPTY);
        }
        entries.push((atom, slot));
        if prop_count <= MAX_FAST_LOOKUP_PROPS {
            return Box::new(ShapeLookup::Flat(entries.into_boxed_slice()));
        }
        self.names.push(entries.into_iter().collect());
        Box::new(ShapeLookup::Shared(self.names.len() as u32 - 1))
    }

    /// Adds `atom` to `parent`, reusing an existing transition when possible.
    pub fn transition(&mut self, parent: ShapeId, atom: Atom, flags: PropertyFlags) -> ShapeId {
        if matches!(
            parent,
            ShapeId::DICT | ShapeId::HOST_OBJ | ShapeId::HOST_FN | ShapeId::PROXY
        ) {
            return ShapeId::DICT;
        }
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        match self.shapes.get(parent.0 as usize) {
            Some(shape) if shape.prop_count < MAX_SHAPE_PROPS => {
                self.add_transition(parent, shape.prop_count, atom, flags)
            }
            _ => ShapeId::DICT,
        }
    }

    /// Lets `transition` add a name from the source to a shape that is past the usual limit.
    pub(crate) fn prepare_named(&mut self, parent: ShapeId, atom: Atom) {
        let count = self.shape(parent).map_or(0, |shape| shape.prop_count);
        let flags = PropertyFlags::DEFAULT;
        if (MAX_SHAPE_PROPS..MAX_NAMED_SHAPE_PROPS).contains(&count)
            && self.lookup(parent, atom).is_none()
            && self.find_transition(parent, atom, flags).is_none()
        {
            self.add_transition(parent, count, atom, flags);
        }
    }

    fn add_transition(
        &mut self,
        parent: ShapeId,
        offset: u16,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        let prop_count = offset + 1;
        let slot = PropSlot { offset, flags };
        let lookup = if prop_count >= FLAT_LOOKUP_MIN_PROPS {
            Some(self.build_lookup(parent, atom, slot, prop_count))
        } else {
            None
        };
        let id = ShapeId(self.shapes.len() as u32);
        self.shapes.push(Shape {
            parent: Some(parent),
            atom,
            slot,
            prop_count,
            transitions: Transitions::None,
            lookup,
        });
        self.record_transition(parent, atom, flags, id);
        if flags.invalidates_prototype_ic() {
            self.bump_all_proto_epochs();
        }
        id
    }

    /// Looks up an own-property slot in `shape`.
    #[inline]
    pub fn lookup(&self, shape: ShapeId, atom: Atom) -> Option<PropSlot> {
        let data = self.shapes.get(shape.0 as usize)?;
        if let Some(lookup) = &data.lookup {
            return match &**lookup {
                ShapeLookup::Flat(entries) => {
                    for &(key, slot) in entries.iter() {
                        if key == atom {
                            return Some(slot);
                        }
                    }
                    None
                }
                ShapeLookup::Shared(index) => {
                    let slot = self.names.get(*index as usize)?.get(&atom).copied()?;
                    (slot.offset < data.prop_count).then_some(slot)
                }
            };
        }
        let mut cursor = shape;
        while cursor.is_dynamic() {
            let Some(current) = self.shapes.get(cursor.0 as usize) else {
                break;
            };
            if current.atom == atom {
                return Some(current.slot);
            }
            cursor = current.parent.unwrap_or(ShapeId::EMPTY);
        }
        None
    }

    /// Returns the shape after deleting `atom`, falling back to `DICT` unless it is the last prop.
    pub fn delete_property(&mut self, shape: ShapeId, atom: Atom) -> ShapeId {
        let Some(shape_data) = self.shapes.get(shape.0 as usize) else {
            return ShapeId::DICT;
        };
        let last_atom = shape_data.atom;
        let parent = shape_data.parent;
        if !shape.is_dynamic() {
            return ShapeId::DICT;
        }
        let Some(slot) = self.lookup(shape, atom) else {
            return shape;
        };
        if slot.flags.invalidates_prototype_ic() {
            self.bump_all_proto_epochs();
        }
        if last_atom == atom {
            return parent.unwrap_or(ShapeId::EMPTY);
        }
        ShapeId::DICT
    }

    /// Returns the global prototype mutation epoch.
    #[inline]
    pub fn global_proto_epoch(&self) -> u64 {
        self.global_proto_epoch
    }

    /// Returns the prototype epoch for bucket `bucket & 15`.
    #[inline]
    pub fn proto_epoch(&self, bucket: usize) -> u32 {
        self.proto_epochs[bucket & (PROTO_EPOCH_BUCKETS - 1)]
    }

    /// Returns the prototype epoch bucket guarding an object id.
    #[inline]
    pub fn proto_epoch_for(&self, object: ObjectId) -> u32 {
        self.proto_epoch(object.raw() as usize & (PROTO_EPOCH_BUCKETS - 1))
    }

    /// Bumps one prototype epoch bucket and the global epoch.
    pub fn bump_proto_epoch(&mut self, bucket: usize) -> u32 {
        let slot = &mut self.proto_epochs[bucket & (PROTO_EPOCH_BUCKETS - 1)];
        *slot = slot.wrapping_add(1);
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
        *slot
    }

    /// Bumps the prototype epoch bucket guarding `object`.
    pub fn bump_proto_for_object(&mut self, object: ObjectId) -> u32 {
        self.bump_proto_epoch(object.raw() as usize & (PROTO_EPOCH_BUCKETS - 1))
    }

    /// Bumps every prototype epoch bucket and the global epoch.
    pub fn bump_all_proto_epochs(&mut self) {
        for epoch in &mut self.proto_epochs {
            *epoch = epoch.wrapping_add(1);
        }
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
    }
}

/// One insertion-ordered dictionary property entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DictEntry {
    /// Property key atom.
    pub atom: Atom,
    /// Property attributes.
    pub flags: PropertyFlags,
    /// Data value, or accessor getter when `flags` has `ACCESSOR`.
    pub value: Value,
    /// Accessor setter; ignored for data properties.
    pub setter: Value,
}

/// Insertion-ordered property dictionary used by `ShapeId::DICT` objects.
#[derive(Clone, Debug, Default)]
pub struct DictObject {
    entries: Vec<DictEntry>,
    index: HashMap<Atom, u32, FxBuildHasher>,
    live: usize,
}

/// Slot atom marking a removed entry whose order position is no longer used.
const REMOVED_ATOM: Atom = Atom::INVALID;
/// Smallest slot array that is compacted after removals.
const DICT_COMPACT_MIN: usize = 32;

impl DictObject {
    /// Creates an empty dictionary.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of properties.
    #[inline]
    pub fn len(&self) -> usize {
        self.live
    }

    /// Returns `true` when no properties are present.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Returns the entry for `atom`.
    #[inline]
    pub fn get(&self, atom: Atom) -> Option<&DictEntry> {
        let position = *self.index.get(&atom)? as usize;
        self.entries.get(position)
    }

    /// Returns a mutable entry for `atom`.
    #[inline]
    pub fn get_mut(&mut self, atom: Atom) -> Option<&mut DictEntry> {
        let position = *self.index.get(&atom)? as usize;
        self.entries.get_mut(position)
    }

    /// Returns where the entry for `atom` is. It moves when the dictionary drops the gaps that
    /// removed entries leave, so `overwrite_at` has to check it.
    pub(crate) fn position(&self, atom: Atom) -> Option<usize> {
        self.index.get(&atom).map(|&position| position as usize)
    }

    /// Writes a value without looking `atom` up, or returns false when `position` does not hold
    /// a plain writable property of that name.
    #[inline(always)]
    pub(crate) fn overwrite_at(&mut self, position: usize, atom: Atom, value: Value) -> bool {
        match self.entries.get_mut(position) {
            Some(entry)
                if entry.atom == atom
                    && entry.flags.is_writable()
                    && !entry.flags.is_accessor() =>
            {
                entry.value = value;
                true
            }
            _ => false,
        }
    }

    /// Returns `true` when `atom` is present.
    #[inline]
    pub fn contains_key(&self, atom: Atom) -> bool {
        self.index.contains_key(&atom)
    }

    /// Iterates live entries in insertion order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &DictEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.atom != REMOVED_ATOM)
    }

    /// Iterates live entries mutably in insertion order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut DictEntry> {
        self.entries
            .iter_mut()
            .filter(|entry| entry.atom != REMOVED_ATOM)
    }

    /// Inserts or replaces a property, preserving the original position on replace.
    pub fn insert(
        &mut self,
        atom: Atom,
        flags: PropertyFlags,
        value: Value,
        setter: Value,
    ) -> Option<DictEntry> {
        let entry = DictEntry {
            atom,
            flags,
            value,
            setter,
        };
        if let Some(&position) = self.index.get(&atom) {
            let old = self.entries[position as usize];
            self.entries[position as usize] = entry;
            return Some(old);
        }
        let position = self.entries.len() as u32;
        self.entries.push(entry);
        self.index.insert(atom, position);
        self.live += 1;
        None
    }

    /// Removes `atom` while keeping the insertion order of remaining entries.
    pub fn remove(&mut self, atom: Atom) -> Option<DictEntry> {
        let position = self.index.remove(&atom)? as usize;
        let slot = self.entries.get_mut(position)?;
        let removed = *slot;
        *slot = DictEntry {
            atom: REMOVED_ATOM,
            flags: PropertyFlags::NONE,
            value: Value::UNDEFINED,
            setter: Value::UNDEFINED,
        };
        self.live = self.live.saturating_sub(1);
        if self.entries.len() >= DICT_COMPACT_MIN && self.live * 2 < self.entries.len() {
            self.compact();
        }
        Some(removed)
    }

    fn compact(&mut self) {
        self.entries.retain(|entry| entry.atom != REMOVED_ATOM);
        self.index.clear();
        for (position, entry) in self.entries.iter().enumerate() {
            self.index.insert(entry.atom, position as u32);
        }
    }
}

impl crate::heap::arena::BufferBytes for DictObject {
    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        self.entries.capacity() * core::mem::size_of::<DictEntry>()
            + self.index.capacity() * (core::mem::size_of::<(Atom, u32)>() + 1)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use core::num::NonZeroU32;

    fn atom(raw: u32) -> Atom {
        Atom(raw)
    }

    #[test]
    fn reserved_shape_ids_match_the_contract() {
        assert_eq!(ShapeId::EMPTY.0, 0);
        assert_eq!(ShapeId::DICT.0, 1);
        assert_eq!(ShapeId::HOST_OBJ.0, 2);
        assert_eq!(ShapeId::HOST_FN.0, 3);
        assert_eq!(ShapeId::PROXY.0, 4);
        assert_eq!(ShapeId::DENSE_ARRAY.0, 5);
        assert_eq!(ShapeId::FIRST_DYNAMIC, 6);
        assert!(ShapeId::EMPTY.is_reserved());
        assert!(!ShapeId(ShapeId::FIRST_DYNAMIC).is_reserved());
    }

    #[test]
    fn pool_helpers_match_slab_classes() {
        assert_eq!(pool_for_prop_count(0), 0);
        assert_eq!(inline_slot_count(0), 0);
        assert_eq!(pool_for_prop_count(1), 1);
        assert_eq!(pool_for_prop_count(2), 1);
        assert_eq!(inline_slot_count(2), 2);
        assert_eq!(pool_for_prop_count(3), 2);
        assert_eq!(pool_for_prop_count(4), 2);
        assert_eq!(inline_slot_count(4), 4);
        assert_eq!(pool_for_prop_count(5), 3);
        assert_eq!(pool_for_prop_count(64), 3);
        assert_eq!(inline_slot_count(64), 8);
    }

    #[test]
    fn transitions_share_and_lookup_properties() {
        let mut table = ShapeTable::new();
        let flags = PropertyFlags::DEFAULT;
        let first = table.transition(ShapeId::EMPTY, atom(1), flags);
        let second = table.transition(first, atom(2), flags);
        assert_eq!(second, table.transition(first, atom(2), flags));
        assert_ne!(first, second);
        assert_eq!(table.lookup(first, atom(1)).map(|s| s.offset), Some(0));
        assert_eq!(table.lookup(second, atom(1)).map(|s| s.offset), Some(0));
        assert_eq!(table.lookup(second, atom(2)).map(|s| s.offset), Some(1));
        assert_eq!(table.lookup(second, atom(3)), None);
        assert_eq!(table.lookup(ShapeId::EMPTY, atom(1)), None);
        assert_eq!(table.lookup(ShapeId::DICT, atom(1)), None);
    }

    #[test]
    fn transition_table_branches_and_builds_lookup_map() {
        let mut table = ShapeTable::new();
        let flags = PropertyFlags::DEFAULT;
        let a = table.transition(ShapeId::EMPTY, atom(1), flags);
        let ab = table.transition(a, atom(2), flags);
        let ac = table.transition(a, atom(3), flags);
        assert_ne!(ab, ac);
        let mut current = ShapeId::EMPTY;
        for index in 0..=MAX_FAST_LOOKUP_PROPS {
            current = table.transition(current, atom(10 + u32::from(index)), flags);
        }
        for index in 0..=MAX_FAST_LOOKUP_PROPS {
            let slot = table.lookup(current, atom(10 + u32::from(index)));
            assert_eq!(slot.map(|s| s.offset), Some(index));
        }
        assert_eq!(
            table.shape(current).map(|shape| shape.prop_count()),
            Some(MAX_FAST_LOOKUP_PROPS + 1)
        );
    }

    fn chain(table: &mut ShapeTable, start: ShapeId, names: core::ops::Range<u32>) -> Vec<ShapeId> {
        let mut shapes = vec![start];
        for name in names {
            let parent = shapes[shapes.len() - 1];
            table.prepare_named(parent, atom(name));
            shapes.push(table.transition(parent, atom(name), PropertyFlags::DEFAULT));
        }
        shapes
    }

    #[test]
    fn shapes_that_share_a_table_see_only_their_own_names() {
        let mut table = ShapeTable::new();
        let shapes = chain(&mut table, ShapeId::EMPTY, 0..100);
        for (count, &shape) in shapes.iter().enumerate() {
            for name in 0..100u32 {
                let own = (name < count as u32).then_some(name as u16);
                let found = table.lookup(shape, atom(name)).map(|slot| slot.offset);
                assert_eq!(found, own, "{name} in {count}");
            }
        }
        let mut branch = chain(&mut table, shapes[50], 70..90);
        branch.extend(chain(&mut table, shapes[100], 100..110));
        for name in 0..110u32 {
            let found = table.lookup(branch[20], atom(name)).map(|slot| slot.offset);
            let own = match name {
                0..50 => Some(name as u16),
                70..90 => Some(name as u16 - 20),
                _ => None,
            };
            assert_eq!(found, own, "{name} in the branch");
            let first = table
                .lookup(shapes[100], atom(name))
                .map(|slot| slot.offset);
            assert_eq!(
                first,
                (name < 100).then_some(name as u16),
                "{name} in the first"
            );
        }
    }

    #[test]
    fn many_names_need_one_entry_each() {
        let mut table = ShapeTable::new();
        let shapes = chain(&mut table, ShapeId::EMPTY, 0..600);
        let last = usize::from(MAX_NAMED_SHAPE_PROPS);
        assert!(shapes[last].is_dynamic());
        assert_eq!(shapes[last + 1], ShapeId::DICT);
        let entries: usize = table.names.iter().map(HashMap::len).sum();
        assert_eq!(entries, last);
        let other = table.transition(shapes[80], atom(1000), PropertyFlags::DEFAULT);
        assert_eq!(other, ShapeId::DICT);
    }

    #[test]
    fn property_limit_falls_back_to_dict_and_reserved_shapes_stay_sentinel() {
        let mut table = ShapeTable::new();
        let flags = PropertyFlags::DEFAULT;
        let mut current = ShapeId::EMPTY;
        for index in 0..MAX_SHAPE_PROPS {
            current = table.transition(current, atom(100 + u32::from(index)), flags);
        }
        assert!(current.is_dynamic());
        assert_eq!(table.transition(current, atom(200), flags), ShapeId::DICT);
        assert_eq!(
            table.transition(ShapeId::DICT, atom(1), flags),
            ShapeId::DICT
        );
        assert_eq!(
            table.transition(ShapeId::HOST_OBJ, atom(1), flags),
            ShapeId::DICT
        );
        assert_eq!(
            table.transition(ShapeId::HOST_FN, atom(1), flags),
            ShapeId::DICT
        );
        assert_eq!(
            table.transition(ShapeId::PROXY, atom(1), flags),
            ShapeId::DICT
        );
    }

    #[test]
    fn deleting_last_property_returns_parent_and_middle_returns_dict() {
        let mut table = ShapeTable::new();
        let flags = PropertyFlags::DEFAULT;
        let a = table.transition(ShapeId::EMPTY, atom(1), flags);
        let ab = table.transition(a, atom(2), flags);
        assert_eq!(table.delete_property(ab, atom(2)), a);
        assert_eq!(table.delete_property(ab, atom(1)), ShapeId::DICT);
        assert_eq!(table.delete_property(a, atom(1)), ShapeId::EMPTY);
        assert_eq!(table.delete_property(ab, atom(9)), ab);
        assert_eq!(
            table.delete_property(ShapeId::EMPTY, atom(1)),
            ShapeId::DICT
        );
    }

    #[test]
    fn proto_epochs_bump_per_bucket_and_globally() {
        let mut table = ShapeTable::new();
        assert_eq!(table.proto_epoch(0), 0);
        let object = ObjectId::new(NonZeroU32::new(21).expect("21 is nonzero"));
        let bumped = table.bump_proto_for_object(object);
        assert_eq!(bumped, 1);
        assert_eq!(table.proto_epoch_for(object), 1);
        assert_eq!(table.proto_epoch(((object.raw() + 1) % 16) as usize), 0);
        assert_eq!(table.global_proto_epoch(), 1);
        table.bump_all_proto_epochs();
        assert_eq!(table.proto_epoch(0), 1);
        assert_eq!(table.proto_epoch((object.raw() & 15) as usize), 2);
        assert_eq!(table.proto_epoch(15), 1);
        assert_eq!(table.global_proto_epoch(), 2);
        let before = table.global_proto_epoch();
        let ordinary = table.transition(ShapeId::EMPTY, atom(1), PropertyFlags::DEFAULT);
        assert!(ordinary.is_dynamic());
        assert_eq!(table.global_proto_epoch(), before);
        let accessor = table.transition(
            ordinary,
            atom(2),
            PropertyFlags::DEFAULT.union(PropertyFlags::ACCESSOR),
        );
        assert!(accessor.is_dynamic());
        assert_eq!(table.global_proto_epoch(), before + 1);
        let non_writable = table.transition(
            accessor,
            atom(3),
            PropertyFlags::ENUMERABLE | PropertyFlags::CONFIGURABLE,
        );
        assert!(non_writable.is_dynamic());
        assert_eq!(table.global_proto_epoch(), before + 2);
    }

    #[test]
    fn dict_object_preserves_insertion_order_and_reindexes_removals() {
        let mut dict = DictObject::new();
        let flags = PropertyFlags::DEFAULT;
        assert!(dict.is_empty());
        assert_eq!(
            dict.insert(atom(1), flags, Value::from_i32(1), Value::UNDEFINED),
            None
        );
        assert_eq!(
            dict.insert(atom(2), flags, Value::from_i32(2), Value::UNDEFINED),
            None
        );
        assert_eq!(
            dict.insert(atom(3), flags, Value::from_i32(3), Value::UNDEFINED),
            None
        );
        let replaced = dict.insert(atom(1), flags, Value::from_i32(9), Value::UNDEFINED);
        assert_eq!(replaced.map(|e| e.value), Some(Value::from_i32(1)));
        let order: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
        assert_eq!(order, vec![1, 2, 3]);
        assert_eq!(dict.get_mut(atom(2)).map(|e| e.atom), Some(atom(2)));
        assert!(dict.contains_key(atom(3)));
        let removed = dict.remove(atom(2));
        assert_eq!(removed.map(|e| e.value), Some(Value::from_i32(2)));
        let order: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
        assert_eq!(order, vec![1, 3]);
        assert_eq!(dict.get(atom(3)).map(|e| e.value), Some(Value::from_i32(3)));
        assert_eq!(dict.len(), 2);
        assert_eq!(dict.remove(atom(99)), None);
        for entry in dict.iter_mut() {
            entry.value = Value::TRUE;
        }
        assert_eq!(dict.get(atom(1)).map(|e| e.value), Some(Value::TRUE));
    }

    #[test]
    fn flags_cover_attributes_and_prototype_ic_invalidation() {
        let combined = PropertyFlags::WRITABLE | PropertyFlags::ENUMERABLE;
        assert!(combined.contains(PropertyFlags::WRITABLE));
        assert!(!combined.contains(PropertyFlags::CONFIGURABLE));
        assert!(!combined.invalidates_prototype_ic());
        assert!(PropertyFlags::ACCESSOR.invalidates_prototype_ic());
        assert!(PropertyFlags::ENUMERABLE.invalidates_prototype_ic());
        assert!(PropertyFlags::DEFAULT.contains(PropertyFlags::CONFIGURABLE));
    }
    #[test]
    fn dict_object_removal_keeps_order_and_compacts() {
        let mut dict = DictObject::new();
        let flags = PropertyFlags::DEFAULT;
        for index in 1..=200u32 {
            dict.insert(
                atom(index),
                flags,
                Value::from_i32(index as i32),
                Value::UNDEFINED,
            );
        }
        assert_eq!(dict.len(), 200);
        for index in 1..=150u32 {
            assert!(dict.remove(atom(index)).is_some());
        }
        assert_eq!(dict.len(), 50);
        let order: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
        assert_eq!(order, (151..=200u32).collect::<Vec<_>>());
        assert_eq!(dict.get(atom(150)), None);
        assert_eq!(
            dict.get(atom(151)).map(|e| e.value),
            Some(Value::from_i32(151))
        );
        dict.insert(atom(201), flags, Value::from_i32(201), Value::UNDEFINED);
        let all: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
        assert_eq!(&all[all.len() - 2..], &[200, 201]);
        assert_eq!(dict.len(), 51);
        for entry in dict.iter_mut() {
            entry.value = Value::TRUE;
        }
        assert_eq!(dict.get(atom(201)).map(|e| e.value), Some(Value::TRUE));
    }
}
