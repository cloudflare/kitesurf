// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Properties of an object without a shape, in the order they were added. Objects used as maps
//! end up here, so adding and removing names has to stay cheap at any size.

use alloc::vec::Vec;

use super::PropertyFlags;
use crate::atom::Atom;
use crate::small_map::{CompactIndex, TOMBSTONE_SLOT, TOMB_U32};
use crate::value::{ShapeId, SymbolId, Value};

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

/// Insertion-ordered property dictionary used by `ShapeId::DICT` objects. Most of them are
/// small, and then a scan of the entries finds a name before a hash table would.
#[derive(Clone, Debug, Default)]
pub struct DictObject {
    entries: Vec<DictEntry>,
    index: CompactIndex,
    used: u32,
    live: u32,
    layout_epoch: u32,
}

/// Slot atom marking a removed entry whose order position is no longer used.
const REMOVED_ATOM: Atom = Atom::INVALID;
/// Smallest slot array that is compacted after removals.
const DICT_COMPACT_MIN: usize = 32;
/// Largest number of entries that has no index. Hashing a name and probing for it takes about
/// as long as comparing it with this many.
const DICT_SCAN_MAX: usize = 8;
const REMOVED: DictEntry = DictEntry {
    atom: REMOVED_ATOM,
    flags: PropertyFlags::NONE,
    value: Value::UNDEFINED,
    setter: Value::UNDEFINED,
};

impl super::ShapeTable {
    /// Builds a zero-allocation placeholder shape table for the static VM swap slot.
    /// Avoids preallocating the 64-shape buffer behind `Heap::cells`.
    #[cold]
    pub(crate) fn empty_placeholder() -> Self {
        Self {
            hot: Vec::new(),
            cold: Vec::new(),
            key_bloom: Vec::new(),
            names: Vec::new(),
            symbols: hashbrown::HashSet::with_hasher(rustc_hash::FxBuildHasher),
            proto_epochs: [0; super::PROTO_EPOCH_BUCKETS],
            global_proto_epoch: 0,
            global_proto_epoch_u32: 0,
            proto_write_epoch: 0,
            own_accessor_epoch: 0,
            gc_object_epoch: 0,
            shapes_for_deletes: super::MAX_SHAPES_FOR_DELETES,
            extra_bytes: 0,
            plain_array_word0: super::INVALID_PLAIN_ARRAY_WORD0,
            clean_add: super::flags::CleanAddProtos::EMPTY,
            pending_computed: [(ShapeId::EMPTY, Atom::INVALID); super::PENDING_COMPUTED_LEN],
            pending_next: 0,
        }
    }

    /// Returns whether `atom` may create or reuse a shape without exceeding `MAX_SHAPE_SYMBOLS`.
    /// Non-collectable keys and local symbols already rooted in `self.symbols` are always allowed.
    #[inline]
    pub(super) fn symbol_allowed_in_shape(&self, atom: Atom) -> bool {
        let Some(id) = super::collectable_symbol(atom) else {
            return true;
        };
        self.symbols.len() < super::MAX_SHAPE_SYMBOLS || self.symbol_is_rooted(id)
    }

    /// Checks `self.symbols` out of line once the symbol cap is reached.
    /// Keeps `HashSet::contains` out of every shape-transition fast path.
    #[cold]
    #[inline(never)]
    fn symbol_is_rooted(&self, id: SymbolId) -> bool {
        self.symbols.contains(&id)
    }

    /// Creates a bounded transition after `find_transition` missed on `parent`.
    /// Enforces symbol, property-count, branch, and total-shape caps before adding a shape.
    #[cold]
    #[inline(never)]
    pub(super) fn transition_bounded_slow(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        if !self.symbol_allowed_in_shape(atom) {
            return ShapeId::DICT;
        }
        let total = self.hot.len();
        let Some(shape) = self.hot.get(parent.0 as usize) else {
            return ShapeId::DICT;
        };
        let offset = shape.prop_count;
        let Some(cold) = self.cold.get_mut(parent.0 as usize) else {
            return ShapeId::DICT;
        };
        if matches!(
            parent,
            ShapeId::DICT | ShapeId::HOST_OBJ | ShapeId::HOST_FN | ShapeId::PROXY
        ) || offset >= super::MAX_SHAPE_PROPS
            || cold.computed_branches >= super::MAX_COMPUTED_BRANCHES
            || total >= super::MAX_TOTAL_SHAPES
        {
            return ShapeId::DICT;
        }
        cold.computed_branches += 1;
        self.push_transition(parent, offset, atom, flags)
    }

    #[cfg(test)]
    pub(crate) fn symbol_count(&self) -> usize {
        self.symbols.len()
    }

    /// Promotes a `(parent, atom)` pair past `MAX_COMPUTED_SHAPE_PROPS` only on its second miss,
    /// leaving one-off maps at 16 shapes while letting repeated record clones stay shaped.
    pub(crate) fn confirm_computed(&mut self, parent: ShapeId, atom: Atom) -> bool {
        for slot in &mut self.pending_computed {
            if *slot == (parent, atom) {
                *slot = (ShapeId::EMPTY, Atom::INVALID);
                return true;
            }
        }
        let index = usize::from(self.pending_next) % super::PENDING_COMPUTED_LEN;
        self.pending_computed[index] = (parent, atom);
        self.pending_next = ((index + 1) % super::PENDING_COMPUTED_LEN) as u8;
        false
    }

    /// Extends `expects_computed` with the repeat gate so slow-path `set_element` writes match
    /// `transition_computed` and keep repeated computed records out of dictionaries.
    pub(crate) fn admit_computed(&mut self, shape: ShapeId, atom: Atom) -> bool {
        if !self.symbol_allowed_in_shape(atom) {
            return false;
        }
        if self.expects_computed(shape, atom) {
            return true;
        }
        let Some(data) = self.shape(shape) else {
            return true;
        };
        let Some(cold) = self.cold.get(shape.0 as usize) else {
            return true;
        };
        if data.prop_count >= super::MAX_SHAPE_PROPS
            || cold.computed_branches >= super::MAX_REPEATED_COMPUTED_BRANCHES
            || self.hot.len() >= super::MAX_TOTAL_SHAPES
        {
            return false;
        }
        self.confirm_computed(shape, atom)
    }

    /// Drops pending `(ShapeId, Atom)` pairs before atom reclamation so freed atom ids cannot
    /// alias fresh keys and accidentally confirm an unrelated computed transition.
    pub(crate) fn clear_pending_computed(&mut self) {
        self.pending_computed.fill((ShapeId::EMPTY, Atom::INVALID));
        self.pending_next = 0;
    }
}

/// Looks up a hash-table transition out of line so `find_transition` stays small enough to
/// inline on the common single- and small-transition paths.
#[cold]
#[inline(never)]
pub(super) fn find_transition_table(
    table: &hashbrown::HashMap<(Atom, u8), ShapeId, rustc_hash::FxBuildHasher>,
    atom: Atom,
    flags: u8,
) -> Option<ShapeId> {
    table.get(&(atom, flags)).copied()
}

impl DictObject {
    /// Creates an empty dictionary.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty dictionary with room for `count` properties, for an object whose shape
    /// already tells how many it needs.
    pub(crate) fn with_capacity(count: usize) -> Self {
        Self {
            entries: Vec::with_capacity(count),
            ..Self::default()
        }
    }

    /// Creates an empty dictionary with fallible room for `count` properties and its index.
    /// Returns `Err(())` on capacity overflow or allocation failure instead of aborting.
    pub(crate) fn try_with_capacity(count: usize) -> Result<Self, ()> {
        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(|_| ())?;
        let index = if count > DICT_SCAN_MAX {
            CompactIndex::try_with_capacity(count, 0)?
        } else {
            CompactIndex::Empty
        };
        Ok(Self {
            entries,
            index,
            used: 0,
            live: 0,
            layout_epoch: 0,
        })
    }

    /// Returns the backing bytes `with_indexed_capacity(count)` allocates for entries and index.
    /// Callers use this to reserve room below `Heap::cells` before building a large dict.
    pub(crate) fn bytes_for_indexed_capacity(count: usize) -> usize {
        let entry_bytes = count.saturating_mul(core::mem::size_of::<DictEntry>());
        let index_bytes = if count > DICT_SCAN_MAX {
            CompactIndex::bytes_for_capacity(count)
        } else {
            0
        };
        entry_bytes.saturating_add(index_bytes)
    }

    /// Allocates an empty dictionary with pre-sized entries and hash index for `count` keys.
    /// Used by bulk JSON object loads to avoid repeated doubling and index rebuilds.
    pub(crate) fn with_indexed_capacity(count: usize) -> Self {
        let index = if count > DICT_SCAN_MAX {
            CompactIndex::with_capacity(count, 0)
        } else {
            CompactIndex::Empty
        };
        Self {
            entries: Vec::with_capacity(count),
            index,
            used: 0,
            live: 0,
            layout_epoch: 0,
        }
    }

    /// Returns the number of properties.
    #[inline]
    pub fn len(&self) -> usize {
        self.live as usize
    }

    /// Returns `true` when no properties are present.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Returns where the entry for `atom` is. It moves when the dictionary drops the gaps that
    /// removed entries leave, so `overwrite_at` has to check it.
    #[inline]
    pub(crate) fn position(&self, atom: Atom) -> Option<usize> {
        if atom == REMOVED_ATOM {
            return None;
        }
        if matches!(self.index, CompactIndex::Empty) {
            return self.entries.iter().position(|entry| entry.atom == atom);
        }
        self.index
            .find(atom.0, |position| {
                self.entries
                    .get(position)
                    .is_some_and(|entry| entry.atom == atom)
            })
            .map(|(_, position)| position)
    }

    fn find_slot(&self, atom: Atom) -> Option<(usize, usize)> {
        if atom == REMOVED_ATOM {
            return None;
        }
        self.index.find(atom.0, |position| {
            self.entries
                .get(position)
                .is_some_and(|entry| entry.atom == atom)
        })
    }

    /// Returns the entry for `atom`.
    #[inline]
    pub fn get(&self, atom: Atom) -> Option<&DictEntry> {
        self.entries.get(self.position(atom)?)
    }

    /// Returns a mutable entry for `atom`.
    #[inline]
    pub fn get_mut(&mut self, atom: Atom) -> Option<&mut DictEntry> {
        let position = self.position(atom)?;
        self.entries.get_mut(position)
    }

    /// Returns the entry that `position` has found.
    #[inline]
    pub(crate) fn entry_mut(&mut self, position: usize) -> Option<&mut DictEntry> {
        self.entries.get_mut(position)
    }

    /// All entries by position. Removed ones hold no value.
    pub(crate) fn slots(&self) -> &[DictEntry] {
        &self.entries
    }

    /// Generation bumped on key add, delete, or redefine, but not on plain value overwrites.
    /// Lets `instanceof` validate dictionary constructors without marking them `FLAG_IS_PROTO`.
    #[inline(always)]
    pub(crate) fn layout_epoch(&self) -> u32 {
        self.layout_epoch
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

    pub(crate) const WRITE_MISSING: i32 = -1;
    pub(crate) const WRITE_REJECTED: i32 = -2;
    pub(crate) const WRITE_SAME: i32 = -3;

    /// Overwrites an existing plain writable data entry for `atom` in one lookup.
    /// Returns slot index on write, or `WRITE_SAME`, `WRITE_REJECTED`, `WRITE_MISSING`.
    #[inline(always)]
    pub(crate) fn overwrite_data(&mut self, atom: Atom, value: Value) -> i32 {
        let Some(pos) = self.position(atom) else {
            return Self::WRITE_MISSING;
        };
        let Some(entry) = self.entries.get_mut(pos) else {
            return Self::WRITE_MISSING;
        };
        if !entry.flags.is_writable() || entry.flags.is_accessor() {
            return Self::WRITE_REJECTED;
        }
        if entry.value.to_bits() == value.to_bits() {
            return Self::WRITE_SAME;
        }
        entry.value = value;
        pos as i32
    }

    /// Returns `true` when `atom` is present.
    #[inline]
    pub fn contains_key(&self, atom: Atom) -> bool {
        self.position(atom).is_some()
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
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        let entry = DictEntry {
            atom,
            flags,
            value,
            setter,
        };
        let position = self.claim(atom);
        if let Some(existing) = self.entries.get_mut(position) {
            return Some(core::mem::replace(existing, entry));
        }
        self.entries.push(entry);
        self.live += 1;
        if matches!(self.index, CompactIndex::Empty) && self.entries.len() > DICT_SCAN_MAX {
            self.rebuild_index_for(self.live as usize);
        }
        None
    }

    /// Adds a data property that is not there yet. The caller has just looked for it, so this does
    /// not search again.
    pub(crate) fn append(&mut self, atom: Atom, flags: PropertyFlags, value: Value) {
        debug_assert!(!self.contains_key(atom));
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        let end = self.entries.len();
        let is_indexed = !matches!(self.index, CompactIndex::Empty);
        if is_indexed {
            if self.index.needs_grow(self.used, end) {
                self.rebuild_index_for(self.live as usize + 1);
            }
            self.used += u32::from(self.index.claim(atom.0, end, |_| false).1);
        }
        self.entries.push(DictEntry {
            atom,
            flags,
            value,
            setter: Value::UNDEFINED,
        });
        self.live += 1;
        if !is_indexed && self.entries.len() > DICT_SCAN_MAX {
            self.rebuild_index_for(self.live as usize);
        }
    }

    /// Returns where the entry of `atom` is. For a new name that is the end, where the caller
    /// has to push the entry, because the index already refers to it.
    fn claim(&mut self, atom: Atom) -> usize {
        let end = self.entries.len();
        if atom == REMOVED_ATOM {
            return end;
        }
        if matches!(self.index, CompactIndex::Empty) {
            return self.position(atom).unwrap_or(end);
        }
        if self.index.needs_grow(self.used, end) {
            self.rebuild_index_for(self.live as usize + 1);
        }
        let entries = &self.entries;
        let mut eq = |position: usize| {
            entries
                .get(position)
                .is_some_and(|entry| entry.atom == atom)
        };
        let (found, fresh) = self.index.claim(atom.0, end, &mut eq);
        self.used += u32::from(fresh);
        found
    }

    /// Removes `atom` while keeping the insertion order of remaining entries.
    pub fn remove(&mut self, atom: Atom) -> Option<DictEntry> {
        self.remove_if(atom, |_| true)?.ok()
    }

    /// Removes `atom` unless `allowed` rejects its attributes, which gives an error. Asking
    /// for the attributes first would search for the name twice.
    pub(crate) fn remove_if(
        &mut self,
        atom: Atom,
        allowed: impl Fn(PropertyFlags) -> bool,
    ) -> Option<Result<DictEntry, PropertyFlags>> {
        if matches!(self.index, CompactIndex::Empty) {
            let position = self.position(atom)?;
            let flags = self.entries[position].flags;
            if !allowed(flags) {
                return Some(Err(flags));
            }
            self.live -= 1;
            self.layout_epoch = self.layout_epoch.wrapping_add(1);
            return Some(Ok(self.entries.remove(position)));
        }
        let (slot_idx, position) = self.find_slot(atom)?;
        let flags = self.entries.get(position)?.flags;
        if !allowed(flags) {
            return Some(Err(flags));
        }
        match &mut self.index {
            CompactIndex::Empty => {}
            CompactIndex::Compact(slots) => slots[slot_idx] = TOMB_U32,
            CompactIndex::Wide(slots) => slots[slot_idx] = TOMBSTONE_SLOT,
        }
        let removed = core::mem::replace(&mut self.entries[position], REMOVED);
        self.live -= 1;
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        self.drop_removed();
        Some(Ok(removed))
    }

    /// Entries that are added and removed again would otherwise fill the array with gaps, and
    /// every so often all the others would have to move.
    fn drop_removed(&mut self) {
        while self
            .entries
            .last()
            .is_some_and(|entry| entry.atom == REMOVED_ATOM)
        {
            self.entries.pop();
        }
        if self.entries.len() >= DICT_COMPACT_MIN && (self.live as usize) * 2 < self.entries.len() {
            self.entries.retain(|entry| entry.atom != REMOVED_ATOM);
            if !matches!(self.index, CompactIndex::Empty) {
                self.rebuild_index_for(self.live as usize);
            }
        }
    }

    fn rebuild_index_for(&mut self, needed: usize) {
        let entries_len = self.entries.len();
        let items = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(position, entry)| {
                (entry.atom != REMOVED_ATOM).then_some((entry.atom.0, position))
            });
        self.used = self.index.rebuild(needed, entries_len, items);
    }
}

impl crate::heap::arena::BufferBytes for DictObject {
    fn entries(&self) -> usize {
        self.entries.len()
    }

    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        let index_bytes = match &self.index {
            CompactIndex::Empty => 0,
            CompactIndex::Compact(slots) => slots.len() * 4,
            CompactIndex::Wide(slots) => slots.len() * 8,
        };
        self.entries.capacity() * core::mem::size_of::<DictEntry>() + index_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use crate::heap::arena::BufferBytes;
    use crate::small_map::COMPACT_POS_MAX;

    fn atom(raw: u32) -> Atom {
        Atom(raw)
    }

    fn insert_i32(dict: &mut DictObject, name: u32, value: i32) -> Option<DictEntry> {
        dict.insert(
            atom(name),
            PropertyFlags::DEFAULT,
            Value::from_i32(value),
            Value::UNDEFINED,
        )
    }

    fn get_i32(dict: &DictObject, name: u32) -> Option<i32> {
        dict.get(atom(name)).and_then(|entry| entry.value.as_i32())
    }

    fn assert_bytes(count: usize, dict: &DictObject) {
        assert_eq!(
            DictObject::bytes_for_indexed_capacity(count),
            dict.buffer_bytes()
        );
    }

    #[test]
    fn dict_object_preserves_insertion_order_and_reindexes_removals() {
        let mut dict = DictObject::new();
        assert!(dict.is_empty());
        assert_eq!(insert_i32(&mut dict, 1, 1), None);
        assert_eq!(insert_i32(&mut dict, 2, 2), None);
        assert_eq!(insert_i32(&mut dict, 3, 3), None);
        let replaced = insert_i32(&mut dict, 1, 9);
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
    fn dict_object_removal_keeps_order_and_compacts() {
        let mut dict = DictObject::new();
        for index in 1..=200u32 {
            insert_i32(&mut dict, index, index as i32);
        }
        assert_eq!(dict.len(), 200);
        for index in 1..=150u32 {
            assert!(dict.remove(atom(index)).is_some());
        }
        assert_eq!(dict.len(), 50);
        let order: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
        assert_eq!(order, (151..=200u32).collect::<Vec<_>>());
        assert_eq!(dict.get(atom(150)), None);
        assert_eq!(get_i32(&dict, 151), Some(151));
        insert_i32(&mut dict, 201, 201);
        let all: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
        assert_eq!(&all[all.len() - 2..], &[200, 201]);
        assert_eq!(dict.len(), 51);
        for entry in dict.iter_mut() {
            entry.value = Value::TRUE;
        }
        assert_eq!(dict.get(atom(201)).map(|e| e.value), Some(Value::TRUE));
    }

    #[test]
    fn every_size_behaves_like_an_ordered_list() {
        let flags = PropertyFlags::DEFAULT;
        for size in [1u32, 7, 8, 9, 31, 32, 33, 200] {
            let mut dict = DictObject::new();
            let mut expected: Vec<(u32, i32)> = Vec::new();
            let mut seed = size;
            for step in 0..2000 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let name = (seed >> 16) % size;
                let known = expected.iter().position(|entry| entry.0 == name);
                let old = known.map(|position| Value::from_i32(expected[position].1));
                if (seed >> 8).is_multiple_of(3) {
                    let removed = dict.remove(atom(name));
                    assert_eq!(removed.map(|entry| entry.value), old);
                    expected.retain(|entry| entry.0 != name);
                } else if known.is_none() && step % 2 == 0 {
                    dict.append(atom(name), flags, Value::from_i32(step));
                    expected.push((name, step));
                } else {
                    let replaced = insert_i32(&mut dict, name, step);
                    assert_eq!(replaced.map(|entry| entry.value), old);
                    match known {
                        Some(position) => expected[position].1 = step,
                        None => expected.push((name, step)),
                    }
                }
                assert_eq!(dict.len(), expected.len());
                let found = get_i32(&dict, name);
                let wanted = expected.iter().find(|entry| entry.0 == name);
                assert_eq!(found, wanted.map(|entry| entry.1));
            }
            let listed: Vec<u32> = dict.iter().map(|entry| entry.atom.0).collect();
            let wanted: Vec<u32> = expected.iter().map(|entry| entry.0).collect();
            assert_eq!(listed, wanted, "{size} names");
        }
    }

    #[test]
    fn a_name_that_comes_and_goes_leaves_no_gaps() {
        let mut dict = DictObject::new();
        let flags = PropertyFlags::DEFAULT;
        for name in 0..100 {
            dict.insert(atom(name), flags, Value::NULL, Value::UNDEFINED);
        }
        let entries = dict.entries.capacity();
        for name in 100..5000 {
            dict.insert(atom(name), flags, Value::NULL, Value::UNDEFINED);
            assert!(dict.remove(atom(name)).is_some());
        }
        assert_eq!(dict.entries.len(), 100);
        assert_eq!(dict.entries.capacity(), entries);
        assert_eq!(dict.remove(Atom::INVALID), None);
        assert!(!dict.contains_key(Atom::INVALID));
    }

    #[test]
    fn a_rejected_removal_changes_nothing() {
        for size in [3u32, 30] {
            let mut dict = DictObject::new();
            for name in 0..size {
                dict.insert(atom(name), PropertyFlags::NONE, Value::NULL, Value::NULL);
            }
            let configurable = |flags: PropertyFlags| flags.contains(PropertyFlags::CONFIGURABLE);
            let refused = dict.remove_if(atom(1), configurable);
            assert_eq!(refused, Some(Err(PropertyFlags::NONE)));
            assert_eq!(dict.remove_if(atom(size), configurable), None);
            assert_eq!(dict.len(), size as usize);
            assert!(dict.contains_key(atom(1)));
        }
    }

    #[test]
    fn compact_index_handles_zero_atom_low16_collisions_and_wide_promotion() {
        let mut dict = DictObject::new();
        insert_i32(&mut dict, 0, 0);
        for name in 1..=20u32 {
            insert_i32(&mut dict, name, name as i32);
        }
        insert_i32(&mut dict, 65537, 65537);
        insert_i32(&mut dict, 65536, 65536);
        assert!(matches!(dict.index, CompactIndex::Compact(_)));
        for name in [0u32, 1, 65536, 65537] {
            assert!(dict.contains_key(atom(name)));
            assert_eq!(get_i32(&dict, name), Some(name as i32));
        }
        for name in [0u32, 1, 65536, 65537] {
            assert!(dict.remove(atom(name)).is_some());
            assert!(!dict.contains_key(atom(name)));
            insert_i32(&mut dict, name, name as i32);
            assert!(dict.contains_key(atom(name)));
            assert_eq!(get_i32(&dict, name), Some(name as i32));
        }
        assert!(!dict.contains_key(Atom::INVALID));
        assert_eq!(dict.remove(Atom::INVALID), None);

        let mut wide = DictObject::new();
        for name in 0..COMPACT_POS_MAX as u32 + 10 {
            insert_i32(&mut wide, name, name as i32);
            if name == COMPACT_POS_MAX as u32 - 1 {
                assert!(matches!(wide.index, CompactIndex::Compact(_)));
                assert!(wide.contains_key(atom(name)));
            }
        }
        assert!(matches!(wide.index, CompactIndex::Wide(_)));
        for name in [0u32, 65533, 65534, 65543] {
            assert_eq!(get_i32(&wide, name), Some(name as i32));
        }
        assert!(wide.remove(atom(65534)).is_some());
        assert!(!wide.contains_key(atom(65534)));
        assert_eq!(get_i32(&wide, 65543), Some(65543));
    }

    #[test]
    fn with_indexed_capacity_covers_scan_compact_wide_and_duplicates() {
        let mut small = DictObject::with_indexed_capacity(4);
        assert!(matches!(small.index, CompactIndex::Empty));
        assert_bytes(4, &small);
        for i in 1..=4u32 {
            assert!(insert_i32(&mut small, i, i as i32).is_none());
        }
        let prev = insert_i32(&mut small, 2, 20);
        assert_eq!(prev.map(|e| e.value), Some(Value::from_i32(2)));
        assert_eq!(small.len(), 4);

        let mut compact = DictObject::with_indexed_capacity(128);
        assert!(matches!(compact.index, CompactIndex::Compact(_)));
        assert_bytes(128, &compact);
        let entries_ptr = compact.entries.as_ptr();
        for i in 1..=128u32 {
            assert!(insert_i32(&mut compact, i, i as i32).is_none());
        }
        assert_eq!(compact.entries.as_ptr(), entries_ptr);
        let prev = insert_i32(&mut compact, 64, 640);
        assert_eq!(prev.map(|e| e.value), Some(Value::from_i32(64)));
        assert_eq!(compact.len(), 128);
        assert_eq!(get_i32(&compact, 64), Some(640));

        let mut wide = DictObject::with_indexed_capacity(COMPACT_POS_MAX);
        assert!(matches!(wide.index, CompactIndex::Wide(_)));
        assert_bytes(COMPACT_POS_MAX, &wide);
        let wide_ptr = wide.entries.as_ptr();
        for i in 1..=(COMPACT_POS_MAX as u32) {
            insert_i32(&mut wide, i, i as i32);
        }
        assert_eq!(wide.entries.as_ptr(), wide_ptr);
        let prev = insert_i32(&mut wide, COMPACT_POS_MAX as u32, -1);
        assert_eq!(
            prev.map(|e| e.value),
            Some(Value::from_i32(COMPACT_POS_MAX as i32))
        );
        assert_eq!(wide.len(), COMPACT_POS_MAX);
        assert_eq!(get_i32(&wide, COMPACT_POS_MAX as u32), Some(-1));
    }

    #[test]
    fn try_with_capacity_handles_overflow_and_preallocates_index() {
        assert!(DictObject::try_with_capacity(usize::MAX).is_err());
        assert!(DictObject::try_with_capacity(isize::MAX as usize).is_err());
        let small = DictObject::try_with_capacity(4).expect("small");
        assert!(matches!(small.index, CompactIndex::Empty));
        assert!(small.entries.capacity() >= 4);
        let indexed = DictObject::try_with_capacity(128).expect("indexed");
        assert!(matches!(indexed.index, CompactIndex::Compact(_)));
        assert_bytes(128, &indexed);
    }
}
