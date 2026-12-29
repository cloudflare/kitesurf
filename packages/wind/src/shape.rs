// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


use rustc_hash::FxBuildHasher;

use crate::atom::Atom;
mod soa;
pub use soa::{Shape, ShapeHot};
use soa::ShapeCold;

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
/// Total number of shapes one table holds, including reserved ones. New shapes past this limit
/// fall back to dictionaries; builtin installation uses the unbounded path.
pub const MAX_TOTAL_SHAPES: usize = 32_768;
/// How many properties an object may have to get `atom` as a computed key and keep its shape.
/// Programs make few symbols, so one says nothing about a map.
fn computed_limit(atom: Atom) -> u16 {
    if atom.is_symbol() {
        MAX_SHAPE_PROPS
    } else {
        MAX_COMPUTED_SHAPE_PROPS
    }
}
/// Property count above which a shape lazily caches its lookup map.
pub const MAX_FAST_LOOKUP_PROPS: u16 = 8;
/// Property count above which a shape caches a flat lookup slice.
pub const FLAT_LOOKUP_MIN_PROPS: u16 = 4;
/// Number of prototype-epoch buckets.
pub const PROTO_EPOCH_BUCKETS: usize = 16;

/// Two bits of one atom in the per-shape property bloom filter.
#[inline(always)]
fn atom_bloom_mask(atom: Atom) -> u64 {
    let h = atom.as_u32().wrapping_mul(0x9E37_79B1);
    (1u64 << (h >> 26)) | (1u64 << ((h >> 20) & 63))
}

/// Outgoing transitions kept inline as a linear scan before promoting to a hash table.
const MAX_SMALL_TRANSITIONS: usize = 6;

#[derive(Clone, Debug)]
enum Transitions {
    None,
    Single {
        atom: Atom,
        flags: PropertyFlags,
        next: ShapeId,
    },
    Small(Box<Vec<(Atom, u8, ShapeId)>>),
    Table(Box<HashMap<(Atom, u8), ShapeId, FxBuildHasher>>),
}

/// Compact or hashed own-property lookup table cached on a shape.
#[derive(Clone, Debug)]
enum ShapeLookup {
    /// Small property sets stored contiguously for a single-line scan.
    Flat(Box<[(Atom, PropSlot)]>),
}

const HOT_SLOT: usize = core::mem::size_of::<ShapeHot>();
const COLD_SLOT: usize = core::mem::size_of::<ShapeCold>();
const BLOOM_SLOT: usize = core::mem::size_of::<u64>();

/// Shape transition tree, cached lookup maps, and prototype-epoch buckets.
#[derive(Clone, Debug)]
pub struct ShapeTable {
    hot: Vec<ShapeHot>,
    cold: Vec<ShapeCold>,
    /// Two-bit property bloom per shape, parallel to `hot`; empty for reserved shapes.
    key_bloom: Vec<u64>,
    proto_epochs: [u32; PROTO_EPOCH_BUCKETS],
    global_proto_epoch: u64,
    extra_bytes: usize,
}

impl Default for ShapeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ShapeTable {
    /// Creates a shape table preloaded with the six reserved sentinel shapes.
    pub fn new() -> Self {
        let mut hot = Vec::with_capacity(64);
        let mut cold = Vec::with_capacity(64);
        let mut key_bloom = Vec::with_capacity(64);
        for _ in 0..ShapeId::FIRST_DYNAMIC {
            hot.push(ShapeHot::reserved());
            cold.push(ShapeCold::reserved());
            key_bloom.push(0);
        }
        Self {
            hot,
            cold,
            key_bloom,
            proto_epochs: [0; PROTO_EPOCH_BUCKETS],
            global_proto_epoch: 0,
            extra_bytes: 0,
        }
    }

    /// Returns a shape by id.
    #[inline]
    pub fn shape(&self, id: ShapeId) -> Option<&Shape> {
        self.hot.get(id.0 as usize)
    }

        self.hot
        self.hot
        let node = self.hot.get(shape.0 as usize)?;
    /// Returns the number of shapes including reserved sentinels.
    #[inline]
    pub fn len(&self) -> usize {
        self.hot.len()
    }

    /// Returns `true` when only reserved shapes exist.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.hot.len() <= ShapeId::FIRST_DYNAMIC as usize
    }

    /// Returns the memory held by the shape table, leaving out fixed reserved capacity until a
    /// dynamic shape exists.
    pub fn held_bytes(&self) -> usize {
        let reserved = ShapeId::FIRST_DYNAMIC as usize;
        if self.hot.len() <= reserved {
            return 0;
        }
        let shapes = self.hot.capacity().saturating_sub(reserved) * HOT_SLOT
            + self.cold.capacity().saturating_sub(reserved) * COLD_SLOT
            + self.key_bloom.capacity().saturating_sub(reserved) * BLOOM_SLOT;
        let name_map = core::mem::size_of::<HashMap<Atom, PropSlot, FxBuildHasher>>();
    /// Visits every atom referenced by the shape tree.
    pub(crate) fn for_each_atom(&self, mut f: impl FnMut(Atom)) {
        for (hot, cold) in self.hot.iter().zip(&self.cold) {
            f(hot.atom);
            match &cold.transitions {
                Transitions::None => {}
                Transitions::Single { atom, .. } => f(*atom),
                Transitions::Small(entries) => {
                    for &(atom, _, _) in entries.iter() {
                        f(atom);
                    }
                }
                Transitions::Table(table) => {
                    for &(atom, _) in table.keys() {
                        f(atom);
                    }
                }
            }
        }
    }

        &self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> Option<ShapeId> {
        let cold = self.cold.get(parent.0 as usize)?;
        match &cold.transitions {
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
            Transitions::Small(entries) => entries
                .iter()
                .find(|&&(existing_atom, existing_flags, _)| {
                    existing_atom == atom && existing_flags == flags.0
                })
                .map(|&(_, _, next)| next),
        }
    }

    fn record_transition(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
        next: ShapeId,
    ) {
        let mut extra = 0usize;
        let small_entry = core::mem::size_of::<(Atom, u8, ShapeId)>() + 1;
        let table_entry = core::mem::size_of::<((Atom, u8), ShapeId)>() + 1;
        if let Some(cold) = self.cold.get_mut(parent.0 as usize) {
            match &mut cold.transitions {
                Transitions::None => {
                    cold.transitions = Transitions::Single { atom, flags, next };
                }
                Transitions::Single {
                    atom: old_atom,
                    flags: old_flags,
                    next: old_next,
                } => {
                    extra += core::mem::size_of::<Vec<(Atom, u8, ShapeId)>>()
                        + entries.capacity() * small_entry;
                    cold.transitions = Transitions::Small(Box::new(entries));
                }
                Transitions::Small(entries) if entries.len() < MAX_SMALL_TRANSITIONS => {
                    let before = entries.capacity();
                    entries.push((atom, flags.0, next));
                    extra += entries.capacity().saturating_sub(before) * small_entry;
                }
                Transitions::Small(entries) => {
                    let mut table = HashMap::with_hasher(FxBuildHasher);
                    for &(old_atom, old_flags, old_next) in entries.iter() {
                        table.insert((old_atom, old_flags), old_next);
                    }
                    table.insert((atom, flags.0), next);
                    extra += core::mem::size_of::<HashMap<(Atom, u8), ShapeId, FxBuildHasher>>()
                        + table.capacity() * table_entry;
                    extra = extra.saturating_sub(
                        core::mem::size_of::<Vec<(Atom, u8, ShapeId)>>()
                            + entries.capacity() * small_entry,
                    );
                    cold.transitions = Transitions::Table(Box::new(table));
                }
                Transitions::Table(table) => {
                    let before = table.capacity();
                    table.insert((atom, flags.0), next);
                    extra += table.capacity().saturating_sub(before) * table_entry;
                }
            }
        }
        self.extra_bytes += extra;
    }

    fn build_lookup(
        parent: ShapeId,
        atom: Atom,
        slot: PropSlot,
        prop_count: u16,
    ) -> (Box<ShapeLookup>, usize) {
        let shared = match self
            .cold
            .get(parent.0 as usize)
            .and_then(|cold| cold.lookup.as_deref())
        {
        let mut extra = core::mem::size_of::<ShapeLookup>();
        let entry = core::mem::size_of::<(Atom, PropSlot)>() + 1;
            let before = names.capacity();
            extra += names.capacity().saturating_sub(before) * entry;
            return (Box::new(ShapeLookup::Shared(index)), extra);
        let mut entries = Vec::with_capacity(usize::from(prop_count));
        let mut cursor = parent;
        while cursor.is_dynamic() {
            let Some(shape) = self.hot.get(cursor.0 as usize) else {
                break;
            };
            entries.push((shape.atom, shape.slot));
            cursor = shape.parent.unwrap_or(ShapeId::EMPTY);
        }
        entries.push((atom, slot));
        if prop_count <= MAX_FAST_LOOKUP_PROPS {
            let bytes = entries.len() * core::mem::size_of::<(Atom, PropSlot)>();
            return (
                Box::new(ShapeLookup::Flat(entries.into_boxed_slice())),
                extra + bytes,
            );
        }
        let index = self.names.len() as u32 - 1;
        let map_bytes = self.names[index as usize].capacity() * entry;
        (Box::new(ShapeLookup::Shared(index)), extra + map_bytes)
    }

    /// Adds a fixed engine-defined transition, bypassing `MAX_TOTAL_SHAPES` so engine object
    /// builders never receive `DICT`. Page-chosen keys must use `transition`/`transition_bounded`.
    pub(crate) fn transition_engine(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        let offset = self.hot.get(parent.0 as usize).map_or(0, |s| s.prop_count);
        self.push_transition(parent, offset, atom, flags)
    }

    /// Adds `atom` to `parent`, reusing an existing transition when possible.
    pub fn transition(&mut self, parent: ShapeId, atom: Atom, flags: PropertyFlags) -> ShapeId {
            return ShapeId::DICT;
        }
        if matches!(
            parent,
            ShapeId::DICT | ShapeId::HOST_OBJ | ShapeId::HOST_FN | ShapeId::PROXY
        ) {
            return ShapeId::DICT;
        }
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        if self.hot.len() >= MAX_TOTAL_SHAPES {
            return ShapeId::DICT;
        }
        match self.hot.get(parent.0 as usize) {
    /// Adds a name from the source ahead of the write, up to `MAX_NAMED_SHAPE_PROPS`.
            return;
        }
        if parent.is_reserved() && parent != ShapeId::EMPTY && parent != ShapeId::DENSE_ARRAY {
            return;
        }
        let count = self
            .shape(parent)
            .map_or(MAX_NAMED_SHAPE_PROPS, |shape| shape.prop_count);
        if self.hot.len() < MAX_TOTAL_SHAPES
            && count < MAX_NAMED_SHAPE_PROPS
            return ShapeId::DICT;
        }
        if self.hot.len() < MAX_TOTAL_SHAPES
        let used = |cold: &ShapeCold| usize::from(cold.computed_branches);
        self.cold.iter().map(used).sum()
            return false;
        }
            .is_none_or(|data| data.prop_count < computed_limit(atom))
            return ShapeId::DICT;
        }
        let Some(cold) = self.cold.get(parent.0 as usize) else {
            return ShapeId::DICT;
        };
            || cold.computed_branches >= MAX_REPEATED_COMPUTED_BRANCHES
            || self.hot.len() >= MAX_TOTAL_SHAPES
        self.transition_bounded(parent, atom, flags)
    }

    pub(crate) fn transition_bounded(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
                None if may_create
                    && self.shapes_for_deletes > 0
                    && self.hot.len() < MAX_TOTAL_SHAPES =>
                {
        let hot_cap = self.hot.capacity();
        let cold_cap = self.cold.capacity();
        let bloom_cap = self.key_bloom.capacity();
        let old_bytes = hot_cap.saturating_mul(HOT_SLOT)
            + cold_cap.saturating_mul(COLD_SLOT)
            + bloom_cap.saturating_mul(BLOOM_SLOT);
        let free_bytes = (hot_cap - self.hot.len()).saturating_mul(HOT_SLOT)
            + (cold_cap - self.cold.len()).saturating_mul(COLD_SLOT)
            + (bloom_cap - self.key_bloom.len()).saturating_mul(BLOOM_SLOT);
        let new_bytes = hot_cap.max(4).saturating_mul(2).saturating_mul(HOT_SLOT)
            + cold_cap.max(4).saturating_mul(2).saturating_mul(COLD_SLOT)
            + bloom_cap
                .max(4)
                .saturating_mul(2)
                .saturating_mul(BLOOM_SLOT);
        let ptr = (self.hot.as_ptr() as usize) | usize::from(free_bytes <= lookahead / 4);
        let at_capacity = self.hot.len() == self.hot.capacity()
            || self.cold.len() == self.cold.capacity()
            || self.key_bloom.len() == self.key_bloom.capacity();
        at_capacity
            && self.hot.capacity().saturating_mul(HOT_SLOT)
                + self.cold.capacity().saturating_mul(COLD_SLOT)
                + self.key_bloom.capacity().saturating_mul(BLOOM_SLOT)
        let hot_cap = self.hot.capacity();
        let cold_cap = self.cold.capacity();
        let bloom_cap = self.key_bloom.capacity();
        let old_bytes = hot_cap.saturating_mul(HOT_SLOT)
            + cold_cap.saturating_mul(COLD_SLOT)
            + bloom_cap.saturating_mul(BLOOM_SLOT);
        let new_bytes = hot_cap.max(4).saturating_mul(2).saturating_mul(HOT_SLOT)
            + cold_cap.max(4).saturating_mul(2).saturating_mul(COLD_SLOT)
            + bloom_cap
                .max(4)
                .saturating_mul(2)
                .saturating_mul(BLOOM_SLOT);
        (new_bytes >= 256 * 1024).then_some((self.hot.as_ptr() as usize, old_bytes, new_bytes))
    fn push_transition(
        &mut self,
        parent: ShapeId,
        offset: u16,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        let (lookup, extra) = if prop_count >= FLAT_LOOKUP_MIN_PROPS {
            let (lookup, extra) = self.build_lookup(parent, atom, slot, prop_count);
            (Some(lookup), extra)
        } else {
            (None, 0)
        };
        let parent_bloom = self.key_bloom.get(parent.0 as usize).copied().unwrap_or(0);
        let id = ShapeId(self.hot.len() as u32);
        self.hot.push(ShapeHot {
            parent: Some(parent),
            atom,
            slot,
            prop_count,
            flags: flags_byte,
        });
        self.cold.push(ShapeCold {
            transitions: Transitions::None,
            lookup,
        });
        self.key_bloom.push(parent_bloom | atom_bloom_mask(atom));
        self.extra_bytes += extra;
        self.record_transition(parent, atom, flags, id);
            self.bump_all_proto_epochs();
        }
        id
    }

    /// Looks up an own-property slot in `shape`.
    #[inline]
    pub fn lookup(&self, shape: ShapeId, atom: Atom) -> Option<PropSlot> {
        let mask = atom_bloom_mask(atom);
        if (*self.key_bloom.get(shape.0 as usize)? & mask) != mask {
            return None;
        }
        let data = self.hot.get(shape.0 as usize)?;
        let cold = self.cold.get(shape.0 as usize)?;
        if let Some(lookup) = &cold.lookup {
            return match &**lookup {
                ShapeLookup::Flat(entries) => {
                    for &(key, slot) in entries.iter() {
                        if key == atom {
                            return Some(slot);
                        }
                    }
                    None
                }
            };
        }
        let mut cursor = shape;
        while cursor.is_dynamic() {
            let Some(current) = self.hot.get(cursor.0 as usize) else {
                break;
            };
            if current.atom == atom {
                return Some(current.slot);
            }
            cursor = current.parent.unwrap_or(ShapeId::EMPTY);
        }
        None
    }

    /// `None` when no shape may be made. `change` gets each name with its current attributes.
    ) -> Option<ShapeId> {
            let data = self.shape(cursor)?;
        let mut next = cursor;
        for (atom, old) in names.into_iter().rev() {
            let flags = change(atom, old);
            next = match self.find_transition(next, atom, flags) {
                Some(known) => known,
                None if self.hot.len() >= MAX_TOTAL_SHAPES => return None,
                None => self.transition(next, atom, flags),
            };
            if next == ShapeId::DICT {
                return Some(ShapeId::DICT);
            }
        }
        Some(next)
    /// Returns the shape after deleting `atom`, falling back to `DICT` unless it is the last prop.
    pub fn delete_property(&mut self, shape: ShapeId, atom: Atom) -> ShapeId {
        let Some(shape_data) = self.hot.get(shape.0 as usize) else {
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
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
    }

    /// Bumps the prototype epoch bucket guarding `object`.
    pub fn bump_proto_for_object(&mut self, object: ObjectId) -> u32 {
        self.bump_proto_epoch(object.raw() as usize & (PROTO_EPOCH_BUCKETS - 1))
    }

    /// Bumps every prototype epoch bucket and the global epoch.
    pub fn bump_all_proto_epochs(&mut self) {
        for epoch in &mut self.proto_epochs {
        }
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
    }
}

#[cfg(test)]
