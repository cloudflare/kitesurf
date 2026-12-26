// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Properties of an object without a shape, in the order they were added. Objects used as maps
//! end up here, so adding and removing names has to stay cheap at any size.

use super::PropertyFlags;
use crate::atom::Atom;
use crate::value::{ShapeId, Value};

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
    index: DictIndex,
    used: u32,
    live: u32,
    layout_epoch: u32,
}

#[derive(Clone, Debug, Default)]
enum DictIndex {
    #[default]
    Empty,
    Compact(SwissTable),
    Wide(Box<[u64]>),
}

/// SwissTable index: `ctrl` holds one control byte per slot plus a copy of its first eight bytes
/// at the end, so a group load at any slot stays inside the slice. `slots` holds the entry
/// position plus one, and is only read for a slot whose control byte matched the probe tag.
#[derive(Clone, Debug)]
struct SwissTable {
    ctrl: Box<[u8]>,
    slots: Box<[u32]>,
}

impl SwissTable {
    fn new(cap: usize) -> Self {
        Self {
            ctrl: vec![CTRL_EMPTY; cap + GROUP_WIDTH].into_boxed_slice(),
            slots: vec![0u32; cap].into_boxed_slice(),
        }
    }
}

/// Slot atom marking a removed entry whose order position is no longer used.
const REMOVED_ATOM: Atom = Atom::INVALID;
/// Smallest slot array that is compacted after removals.
const DICT_COMPACT_MIN: usize = 32;
/// Largest number of entries that has no index. Hashing a name and probing for it takes about
/// as long as comparing it with this many.
const DICT_SCAN_MAX: usize = 8;
const COMPACT_POS_MAX: usize = 0xFFFE;
const EMPTY_SLOT: u64 = 0;
const TOMBSTONE_SLOT: u64 = 1u64 << 32;
const DICT_HASH_MUL: u32 = 0x9E37_79B1;
const DICT_INDEX_MIN: usize = 16;
/// Control byte of a slot that never held an entry.
const CTRL_EMPTY: u8 = 0x00;
/// Control byte of a removed slot; probing continues past it.
const CTRL_DELETED: u8 = 0x01;
/// Top bit of a live control byte; the other seven bits hold `h2(atom)`.
const CTRL_LIVE: u8 = 0x80;
/// Slots one control-byte probe covers, and the length of the mirrored tail.
const GROUP_WIDTH: usize = 8;
const SWAR_ONES: u64 = 0x0101_0101_0101_0101;
const SWAR_HIGHS: u64 = 0x8080_8080_8080_8080;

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
            proto_epochs: [0; super::PROTO_EPOCH_BUCKETS],
            global_proto_epoch: 0,
            proto_write_epoch: 0,
            own_accessor_epoch: 0,
            gc_object_epoch: 0,
            shapes_for_deletes: super::MAX_SHAPES_FOR_DELETES,
            extra_bytes: 0,
            plain_array_word0: super::INVALID_PLAIN_ARRAY_WORD0,
            pending_computed: [(ShapeId::EMPTY, Atom::INVALID); super::PENDING_COMPUTED_LEN],
            pending_next: 0,
        }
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
        if super::collectable_symbol(atom).is_some() {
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

#[inline(always)]
fn hash_slot(atom: u32, len: usize) -> usize {
    let shift = 32 - len.trailing_zeros();
    (atom.wrapping_mul(DICT_HASH_MUL) >> shift) as usize
}

#[inline(always)]
fn needs_grow(used: u32, cap: usize) -> bool {
    (used as usize + 1) * 4 > cap * 3
}

fn target_cap(needed: usize) -> usize {
    ((needed.saturating_mul(4).saturating_add(2)) / 3)
        .next_power_of_two()
        .max(DICT_INDEX_MIN)
}

/// Seven-bit tag of `atom`'s hash with the live bit set, stored in a slot's control byte.
#[inline(always)]
fn h2(atom: Atom) -> u8 {
    (atom.0.wrapping_mul(DICT_HASH_MUL) as u8 & 0x7F) | CTRL_LIVE
}

/// High bit of each byte that is zero, Mycroft's SWAR zero-byte test.
#[inline(always)]
fn zero_bytes(word: u64) -> u64 {
    word.wrapping_sub(SWAR_ONES) & !word & SWAR_HIGHS
}

/// True when the probed group has an EMPTY slot, which ends the probe.
#[inline(always)]
fn has_empty(word: u64) -> bool {
    zero_bytes(word) != 0
}

/// High bit of each byte equal to `byte`. A byte above a true match can be flagged too, so
/// callers take the lowest flagged byte and compare the entry atom before trusting it.
#[inline(always)]
fn match_byte(word: u64, byte: u8) -> u64 {
    zero_bytes(word ^ (u64::from(byte) * SWAR_ONES))
}

#[inline(always)]
fn load_group(ctrl: &[u8], pos: usize) -> u64 {
    let mut bytes = [0u8; GROUP_WIDTH];
    bytes.copy_from_slice(&ctrl[pos..pos + GROUP_WIDTH]);
    u64::from_le_bytes(bytes)
}

#[inline(always)]
fn match_slot(pos: usize, mask: usize, matches: u64) -> usize {
    (pos + ((matches.trailing_zeros() as usize) >> 3)) & mask
}

/// Writes a slot's control byte and keeps the mirrored tail in sync.
#[inline(always)]
fn set_ctrl(ctrl: &mut [u8], mask: usize, slot: usize, byte: u8) {
    ctrl[slot] = byte;
    ctrl[((slot.wrapping_sub(GROUP_WIDTH)) & mask) + GROUP_WIDTH] = byte;
}

#[inline(always)]
fn write_slot(table: &mut SwissTable, mask: usize, slot: usize, tag: u8, position: u32) {
    table.slots[slot] = position + 1;
    set_ctrl(&mut table.ctrl, mask, slot, tag);
}

#[inline(always)]
fn find_compact(table: &SwissTable, entries: &[DictEntry], atom: Atom) -> Option<(usize, usize)> {
    let tag = h2(atom);
    let mask = table.slots.len() - 1;
    let mut pos = hash_slot(atom.0, table.slots.len());
    loop {
        let word = load_group(&table.ctrl, pos);
        let mut matches = match_byte(word, tag);
        while matches != 0 {
            let slot = match_slot(pos, mask, matches);
            matches &= matches - 1;
            let position = table.slots[slot].wrapping_sub(1) as usize;
            if entries
                .get(position)
                .is_some_and(|entry| entry.atom == atom)
            {
                return Some((slot, position));
            }
        }
        if has_empty(word) {
            return None;
        }
        pos = (pos + GROUP_WIDTH) & mask;
    }
}

#[cold]
#[inline(never)]
fn find_wide(slots: &[u64], atom: Atom) -> Option<(usize, usize)> {
    let tag = atom.0.wrapping_add(1);
    let mask = slots.len() - 1;
    let mut i = hash_slot(atom.0, slots.len());
    loop {
        let slot = *slots.get(i)?;
        if slot as u32 == tag {
            return Some((i, (slot >> 32) as usize));
        }
        if slot == EMPTY_SLOT {
            return None;
        }
        i = (i + 1) & mask;
    }
}

fn append_compact(table: &mut SwissTable, used: &mut u32, atom: Atom, end: u32) {
    let tag = h2(atom);
    let mask = table.slots.len() - 1;
    let mut pos = hash_slot(atom.0, table.slots.len());
    loop {
        let word = load_group(&table.ctrl, pos);
        let free = match_byte(word, CTRL_EMPTY) | match_byte(word, CTRL_DELETED);
        if free != 0 {
            let slot = match_slot(pos, mask, free);
            if table.ctrl[slot] == CTRL_EMPTY {
                *used += 1;
            }
            write_slot(table, mask, slot, tag, end);
            return;
        }
        pos = (pos + GROUP_WIDTH) & mask;
    }
}

fn claim_compact(
    table: &mut SwissTable,
    entries: &[DictEntry],
    used: &mut u32,
    atom: Atom,
    end: u32,
) -> usize {
    let tag = h2(atom);
    let mask = table.slots.len() - 1;
    let mut pos = hash_slot(atom.0, table.slots.len());
    let mut first_tomb = None;
    loop {
        let word = load_group(&table.ctrl, pos);
        let mut matches = match_byte(word, tag);
        while matches != 0 {
            let slot = match_slot(pos, mask, matches);
            matches &= matches - 1;
            let position = table.slots[slot].wrapping_sub(1) as usize;
            if entries
                .get(position)
                .is_some_and(|entry| entry.atom == atom)
            {
                return position;
            }
        }
        let empties = match_byte(word, CTRL_EMPTY);
        if first_tomb.is_none() {
            let below_empty = match empties {
                0 => u64::MAX,
                _ => (empties & empties.wrapping_neg()) - 1,
            };
            let deleted = match_byte(word, CTRL_DELETED) & below_empty;
            if deleted != 0 {
                first_tomb = Some(match_slot(pos, mask, deleted));
            }
        }
        if empties != 0 {
            let empty = match_slot(pos, mask, empties);
            let target = first_tomb.unwrap_or_else(|| {
                *used += 1;
                empty
            });
            write_slot(table, mask, target, tag, end);
            return end as usize;
        }
        pos = (pos + GROUP_WIDTH) & mask;
    }
}

#[cold]
#[inline(never)]
fn append_wide(slots: &mut [u64], used: &mut u32, atom: Atom, end: u32) {
    let tag = atom.0.wrapping_add(1);
    let mask = slots.len() - 1;
    let mut i = hash_slot(atom.0, slots.len());
    while slots[i] as u32 != 0 {
        i = (i + 1) & mask;
    }
    if slots[i] == EMPTY_SLOT {
        *used += 1;
    }
    slots[i] = u64::from(tag) | (u64::from(end) << 32);
}

#[cold]
#[inline(never)]
fn claim_wide(slots: &mut [u64], used: &mut u32, atom: Atom, end: u32) -> usize {
    let tag = atom.0.wrapping_add(1);
    let mask = slots.len() - 1;
    let mut i = hash_slot(atom.0, slots.len());
    let mut first_tomb = None;
    loop {
        let slot = slots[i];
        if slot as u32 == tag {
            return (slot >> 32) as usize;
        }
        if slot == EMPTY_SLOT {
            let target = if let Some(tomb) = first_tomb {
                tomb
            } else {
                *used += 1;
                i
            };
            slots[target] = u64::from(tag) | (u64::from(end) << 32);
            return end as usize;
        }
        if slot == TOMBSTONE_SLOT && first_tomb.is_none() {
            first_tomb = Some(i);
        }
        i = (i + 1) & mask;
    }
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

    /// Returns the backing bytes `with_indexed_capacity(count)` allocates for entries and index.
    /// Callers use this to reserve room below `Heap::cells` before building a large dict.
    pub(crate) fn bytes_for_indexed_capacity(count: usize) -> usize {
        let entry_bytes = count.saturating_mul(core::mem::size_of::<DictEntry>());
        let index_bytes = if count > DICT_SCAN_MAX {
            let cap = target_cap(count);
            if count >= COMPACT_POS_MAX {
                cap.saturating_mul(core::mem::size_of::<u64>())
            } else {
                cap.saturating_mul(core::mem::size_of::<u32>())
                    .saturating_add(cap + GROUP_WIDTH)
            }
        } else {
            0
        };
        entry_bytes.saturating_add(index_bytes)
    }

    /// Allocates an empty dictionary with pre-sized entries and hash index for `count` keys.
    /// Used by bulk JSON object loads to avoid repeated doubling and index rebuilds.
    pub(crate) fn with_indexed_capacity(count: usize) -> Self {
        let index = if count > DICT_SCAN_MAX {
            let cap = target_cap(count);
            if count >= COMPACT_POS_MAX {
                DictIndex::Wide(vec![EMPTY_SLOT; cap].into_boxed_slice())
            } else {
                DictIndex::Compact(SwissTable::new(cap))
            }
        } else {
            DictIndex::Empty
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

    /// An index can also be out of capacity when every name was removed. Either way no removed
    /// entry is left, so a scan meets only names.
    #[inline]
    fn is_indexed(&self) -> bool {
        !matches!(self.index, DictIndex::Empty)
    }

    /// Returns where the entry for `atom` is. It moves when the dictionary drops the gaps that
    /// removed entries leave, so `overwrite_at` has to check it.
    #[inline]
    pub(crate) fn position(&self, atom: Atom) -> Option<usize> {
        if atom == REMOVED_ATOM {
            return None;
        }
        match &self.index {
            DictIndex::Empty => self.entries.iter().position(|entry| entry.atom == atom),
            DictIndex::Compact(table) => find_compact(table, &self.entries, atom).map(|(_, p)| p),
            DictIndex::Wide(slots) => find_wide(slots, atom).map(|(_, p)| p),
        }
    }

    fn find_slot(&self, atom: Atom) -> Option<(usize, usize)> {
        if atom == REMOVED_ATOM {
            return None;
        }
        match &self.index {
            DictIndex::Empty => None,
            DictIndex::Compact(table) => find_compact(table, &self.entries, atom),
            DictIndex::Wide(slots) => find_wide(slots, atom),
        }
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
        if !self.is_indexed() && self.entries.len() > DICT_SCAN_MAX {
            self.rebuild_index_for(self.live as usize);
        }
        None
    }

    /// Adds a data property that is not there yet. The caller has just looked for it, so this does
    /// not search again.
    pub(crate) fn append(&mut self, atom: Atom, flags: PropertyFlags, value: Value) {
        debug_assert!(!self.contains_key(atom));
        self.layout_epoch = self.layout_epoch.wrapping_add(1);
        let end = self.entries.len() as u32;
        let is_indexed = self.is_indexed();
        if is_indexed {
            let grow = match &self.index {
                DictIndex::Empty => false,
                DictIndex::Compact(table) => {
                    needs_grow(self.used, table.slots.len()) || end as usize >= COMPACT_POS_MAX
                }
                DictIndex::Wide(slots) => needs_grow(self.used, slots.len()),
            };
            if grow {
                self.rebuild_index_for(self.live as usize + 1);
            }
            match &mut self.index {
                DictIndex::Empty => {}
                DictIndex::Compact(table) => append_compact(table, &mut self.used, atom, end),
                DictIndex::Wide(slots) => append_wide(slots, &mut self.used, atom, end),
            }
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
        if !self.is_indexed() {
            return self.position(atom).unwrap_or(end);
        }
        let grow = match &self.index {
            DictIndex::Empty => false,
            DictIndex::Compact(table) => {
                needs_grow(self.used, table.slots.len()) || end >= COMPACT_POS_MAX
            }
            DictIndex::Wide(slots) => needs_grow(self.used, slots.len()),
        };
        if grow {
            self.rebuild_index_for(self.live as usize + 1);
        }
        let end = end as u32;
        match &mut self.index {
            DictIndex::Empty => end as usize,
            DictIndex::Compact(table) => {
                claim_compact(table, &self.entries, &mut self.used, atom, end)
            }
            DictIndex::Wide(slots) => claim_wide(slots, &mut self.used, atom, end),
        }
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
        if !self.is_indexed() {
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
            DictIndex::Empty => {}
            DictIndex::Compact(table) => {
                let mask = table.slots.len() - 1;
                table.slots[slot_idx] = 0;
                set_ctrl(&mut table.ctrl, mask, slot_idx, CTRL_DELETED);
            }
            DictIndex::Wide(slots) => slots[slot_idx] = TOMBSTONE_SLOT,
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
            if self.is_indexed() {
                self.rebuild_index_for(self.live as usize);
            }
        }
    }

    fn rebuild_index_for(&mut self, needed: usize) {
        let cap = target_cap(needed);
        if self.entries.len() >= COMPACT_POS_MAX || needed >= COMPACT_POS_MAX {
            let mut slots = vec![EMPTY_SLOT; cap].into_boxed_slice();
            let mask = slots.len() - 1;
            let mut used = 0u32;
            for (position, entry) in (0u32..).zip(&self.entries) {
                if entry.atom == REMOVED_ATOM {
                    continue;
                }
                let tag = entry.atom.0.wrapping_add(1);
                let mut i = hash_slot(entry.atom.0, slots.len());
                while slots[i] != EMPTY_SLOT {
                    i = (i + 1) & mask;
                }
                slots[i] = u64::from(tag) | (u64::from(position) << 32);
                used += 1;
            }
            self.index = DictIndex::Wide(slots);
            self.used = used;
            return;
        }
        let mut table = SwissTable::new(cap);
        let mask = cap - 1;
        let mut used = 0u32;
        for (position, entry) in (0u32..).zip(&self.entries) {
            if entry.atom == REMOVED_ATOM {
                continue;
            }
            let mut i = hash_slot(entry.atom.0, cap);
            while table.ctrl[i] != CTRL_EMPTY {
                i = (i + 1) & mask;
            }
            write_slot(&mut table, mask, i, h2(entry.atom), position);
            used += 1;
        }
        self.index = DictIndex::Compact(table);
        self.used = used;
    }
}

impl crate::heap::arena::BufferBytes for DictObject {
    fn entries(&self) -> usize {
        self.entries.len()
    }

    #[inline(always)]
    fn buffer_bytes(&self) -> usize {
        let index_bytes = match &self.index {
            DictIndex::Empty => 0,
            DictIndex::Compact(table) => {
                table.slots.len() * core::mem::size_of::<u32>() + table.ctrl.len()
            }
            DictIndex::Wide(slots) => slots.len() * core::mem::size_of::<u64>(),
        };
        self.entries.capacity() * core::mem::size_of::<DictEntry>() + index_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(raw: u32) -> Atom {
        Atom(raw)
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
                    let value = Value::from_i32(step);
                    let replaced = dict.insert(atom(name), flags, value, Value::UNDEFINED);
                    assert_eq!(replaced.map(|entry| entry.value), old);
                    match known {
                        Some(position) => expected[position].1 = step,
                        None => expected.push((name, step)),
                    }
                }
                assert_eq!(dict.len(), expected.len());
                let found = dict.get(atom(name)).and_then(|entry| entry.value.as_i32());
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
        let flags = PropertyFlags::DEFAULT;
        let mut dict = DictObject::new();
        dict.insert(atom(0), flags, Value::from_i32(0), Value::UNDEFINED);
        for name in 1..=20u32 {
            dict.insert(
                atom(name),
                flags,
                Value::from_i32(name as i32),
                Value::UNDEFINED,
            );
        }
        dict.insert(atom(65537), flags, Value::from_i32(65537), Value::UNDEFINED);
        dict.insert(atom(65536), flags, Value::from_i32(65536), Value::UNDEFINED);
        assert!(matches!(dict.index, DictIndex::Compact(_)));
        for name in [0u32, 1, 65536, 65537] {
            assert!(dict.contains_key(atom(name)));
            assert_eq!(
                dict.get(atom(name)).and_then(|entry| entry.value.as_i32()),
                Some(name as i32)
            );
        }
        for name in [0u32, 1, 65536, 65537] {
            assert!(dict.remove(atom(name)).is_some());
            assert!(!dict.contains_key(atom(name)));
            dict.insert(
                atom(name),
                flags,
                Value::from_i32(name as i32),
                Value::UNDEFINED,
            );
            assert!(dict.contains_key(atom(name)));
            assert_eq!(
                dict.get(atom(name)).and_then(|entry| entry.value.as_i32()),
                Some(name as i32)
            );
        }
        assert!(!dict.contains_key(Atom::INVALID));
        assert_eq!(dict.remove(Atom::INVALID), None);

        let mut wide = DictObject::new();
        for name in 0..COMPACT_POS_MAX as u32 + 10 {
            wide.insert(
                atom(name),
                flags,
                Value::from_i32(name as i32),
                Value::UNDEFINED,
            );
            if name == COMPACT_POS_MAX as u32 - 1 {
                assert!(matches!(wide.index, DictIndex::Compact(_)));
                assert!(wide.contains_key(atom(name)));
            }
        }
        assert!(matches!(wide.index, DictIndex::Wide(_)));
        for name in [0u32, 65533, 65534, 65543] {
            assert_eq!(
                wide.get(atom(name)).and_then(|entry| entry.value.as_i32()),
                Some(name as i32)
            );
        }
        assert!(wide.remove(atom(65534)).is_some());
        assert!(!wide.contains_key(atom(65534)));
        assert_eq!(
            wide.get(atom(65543)).and_then(|entry| entry.value.as_i32()),
            Some(65543)
        );
    }

    #[test]
    fn with_indexed_capacity_covers_scan_compact_wide_and_duplicates() {
        use crate::heap::arena::BufferBytes;

        let flags = PropertyFlags::DEFAULT;
        let mut small = DictObject::with_indexed_capacity(4);
        assert!(matches!(small.index, DictIndex::Empty));
        assert_eq!(
            DictObject::bytes_for_indexed_capacity(4),
            small.buffer_bytes()
        );
        for i in 1..=4u32 {
            assert!(
                small
                    .insert(atom(i), flags, Value::from_i32(i as i32), Value::UNDEFINED)
                    .is_none()
            );
        }
        let prev = small.insert(atom(2), flags, Value::from_i32(20), Value::UNDEFINED);
        assert_eq!(prev.map(|e| e.value), Some(Value::from_i32(2)));
        assert_eq!(small.len(), 4);

        let mut compact = DictObject::with_indexed_capacity(128);
        assert!(matches!(compact.index, DictIndex::Compact(_)));
        assert_eq!(
            DictObject::bytes_for_indexed_capacity(128),
            compact.buffer_bytes()
        );
        let entries_ptr = compact.entries.as_ptr();
        for i in 1..=128u32 {
            assert!(
                compact
                    .insert(atom(i), flags, Value::from_i32(i as i32), Value::UNDEFINED)
                    .is_none()
            );
        }
        assert_eq!(compact.entries.as_ptr(), entries_ptr);
        let prev = compact.insert(atom(64), flags, Value::from_i32(640), Value::UNDEFINED);
        assert_eq!(prev.map(|e| e.value), Some(Value::from_i32(64)));
        assert_eq!(compact.len(), 128);
        assert_eq!(
            compact.get(atom(64)).map(|e| e.value),
            Some(Value::from_i32(640))
        );

        let mut wide = DictObject::with_indexed_capacity(COMPACT_POS_MAX);
        assert!(matches!(wide.index, DictIndex::Wide(_)));
        assert_eq!(
            DictObject::bytes_for_indexed_capacity(COMPACT_POS_MAX),
            wide.buffer_bytes()
        );
        let wide_ptr = wide.entries.as_ptr();
        for i in 1..=(COMPACT_POS_MAX as u32) {
            wide.insert(atom(i), flags, Value::from_i32(i as i32), Value::UNDEFINED);
        }
        assert_eq!(wide.entries.as_ptr(), wide_ptr);
        let prev = wide.insert(
            atom(COMPACT_POS_MAX as u32),
            flags,
            Value::from_i32(-1),
            Value::UNDEFINED,
        );
        assert_eq!(
            prev.map(|e| e.value),
            Some(Value::from_i32(COMPACT_POS_MAX as i32))
        );
        assert_eq!(wide.len(), COMPACT_POS_MAX);
        assert_eq!(
            wide.get(atom(COMPACT_POS_MAX as u32)).map(|e| e.value),
            Some(Value::from_i32(-1))
        );
    }

    #[test]
    fn swiss_index_reuses_tombstones_and_keeps_small_dicts_unallocated() {
        use crate::heap::arena::BufferBytes;

        let flags = PropertyFlags::DEFAULT;
        let mut small = DictObject::new();
        for name in 1..=DICT_SCAN_MAX as u32 {
            small.insert(
                atom(name),
                flags,
                Value::from_i32(name as i32),
                Value::UNDEFINED,
            );
        }
        assert!(matches!(small.index, DictIndex::Empty));
        assert_eq!(
            small.buffer_bytes(),
            small.entries.capacity() * core::mem::size_of::<DictEntry>()
        );

        let mut dict = DictObject::new();
        for name in 1..=40u32 {
            assert!(
                dict.insert(
                    atom(name),
                    flags,
                    Value::from_i32(name as i32),
                    Value::UNDEFINED
                )
                .is_none()
            );
        }
        let DictIndex::Compact(table) = &dict.index else {
            panic!("40 keys must be indexed");
        };
        assert_eq!(table.ctrl.len(), table.slots.len() + GROUP_WIDTH);
        assert_eq!(&table.ctrl[..GROUP_WIDTH], &table.ctrl[table.slots.len()..]);
        let cap = table.slots.len();

        let prev = dict.insert(atom(17), flags, Value::from_i32(-17), Value::UNDEFINED);
        assert_eq!(prev.map(|e| e.value), Some(Value::from_i32(17)));
        assert_eq!(dict.get(atom(17)).and_then(|e| e.value.as_i32()), Some(-17));
        for name in (1..=40u32).step_by(3) {
            assert!(dict.remove(atom(name)).is_some());
            assert!(!dict.contains_key(atom(name)));
        }
        for name in 1..=40u32 {
            let found = dict.get(atom(name)).and_then(|e| e.value.as_i32());
            let wanted = if name % 3 == 1 {
                None
            } else if name == 17 {
                Some(-17)
            } else {
                Some(name as i32)
            };
            assert_eq!(found, wanted, "atom {name}");
        }
        for name in (1..=40u32).step_by(3) {
            dict.insert(
                atom(name),
                flags,
                Value::from_i32(name as i32 + 100),
                Value::UNDEFINED,
            );
        }
        let DictIndex::Compact(table) = &dict.index else {
            panic!("reinserting into tombstones keeps the index compact");
        };
        assert_eq!(table.slots.len(), cap);
        assert_eq!(&table.ctrl[..GROUP_WIDTH], &table.ctrl[cap..]);
        for name in 1..=40u32 {
            let found = dict.get(atom(name)).and_then(|e| e.value.as_i32());
            let wanted = if name % 3 == 1 {
                Some(name as i32 + 100)
            } else if name == 17 {
                Some(-17)
            } else {
                Some(name as i32)
            };
            assert_eq!(found, wanted, "atom {name}");
        }
        assert_eq!(dict.len(), 40);
    }

    #[test]
    fn swiss_index_matches_btreemap_under_heavy_churn() {
        use std::collections::BTreeMap;

        let flags = PropertyFlags::DEFAULT;
        let mut dict = DictObject::new();
        let mut model: BTreeMap<u32, i32> = BTreeMap::new();
        let mut seed = 0x51ED_270Bu32;
        for step in 0..6000i32 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let name = (seed >> 13) % 700;
            let value = Value::from_i32(step);
            match step % 4 {
                0 | 1 => {
                    let old = dict.insert(atom(name), flags, value, Value::UNDEFINED);
                    assert_eq!(old.and_then(|e| e.value.as_i32()), model.insert(name, step));
                }
                2 => {
                    let removed = dict.remove(atom(name)).and_then(|e| e.value.as_i32());
                    assert_eq!(removed, model.remove(&name));
                }
                _ => {
                    assert_eq!(
                        dict.get(atom(name)).and_then(|e| e.value.as_i32()),
                        model.get(&name).copied()
                    );
                }
            }
            assert_eq!(dict.len(), model.len());
        }
        assert!(
            model.len() > 400,
            "churn must exercise a large rehashed dict"
        );
        let DictIndex::Compact(table) = &dict.index else {
            panic!("heavy churn keeps the compact index");
        };
        assert!(table.slots.len() >= 512);
        assert_eq!(table.ctrl.len(), table.slots.len() + GROUP_WIDTH);
        assert_eq!(&table.ctrl[..GROUP_WIDTH], &table.ctrl[table.slots.len()..]);
        for name in 0..700u32 {
            assert_eq!(
                dict.get(atom(name)).and_then(|e| e.value.as_i32()),
                model.get(&name).copied(),
                "atom {name}"
            );
        }
        let mut listed: Vec<u32> = dict.iter().map(|e| e.atom.0).collect();
        listed.sort_unstable();
        assert_eq!(listed, model.keys().copied().collect::<Vec<_>>());
    }
}
