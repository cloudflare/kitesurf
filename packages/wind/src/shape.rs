// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hidden classes in a transition tree, and the epochs that tell when a prototype changed.
//! Objects that no shape can describe keep their properties in a dictionary.

use alloc::vec;
use alloc::boxed::Box;
use alloc::vec::Vec;

use hashbrown::{HashMap, HashSet};
use rustc_hash::FxBuildHasher;
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::value::{ObjectId, ShapeId, SymbolId};

mod dict;
pub use dict::{DictEntry, DictObject};
mod flags;
mod property_flags;
pub use flags::{PropSlot, inline_slot_count, pool_for_prop_count};
pub use property_flags::PropertyFlags;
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
/// The same limit for names in the source, which are few. A computed key can take any number
/// of values, and the shape made for each of them would never be freed.
pub(crate) const MAX_NAMED_SHAPE_PROPS: u16 = 512;
/// Total number of shapes one table holds, including reserved ones. New shapes past this limit
/// fall back to dictionaries; builtin installation uses the unbounded path.
pub const MAX_TOTAL_SHAPES: usize = 32_768;
/// Maximum distinct collectable local symbols rooted by shapes before falling back to `DICT`.
/// Bounds permanent symbol retention while keeping common library keys shaped.
pub(crate) const MAX_SHAPE_SYMBOLS: usize = 1024;
/// Number of properties from which a new computed key suggests a map. Sharing a shape is then
/// unlikely, and named writes to a few properties still want one.
const MAX_COMPUTED_SHAPE_PROPS: u16 = 16;
/// How many computed keys may each lead from one shape to a new one. More of them are the keys
/// of a map, even if it never holds many at once, and their shapes would pile up for ever.
const MAX_COMPUTED_BRANCHES: u16 = 128;
/// Cap branches past `MAX_COMPUTED_SHAPE_PROPS` tightly so repeated records stay shaped while
/// accidental key collisions across maps cannot fan out the shape tree.
const MAX_REPEATED_COMPUTED_BRANCHES: u16 = 8;
/// Ring buffer of recent `(parent, atom)` misses past `MAX_COMPUTED_SHAPE_PROPS`; a second miss
/// on the same pair proves the key sequence repeats and admits that transition up to 64 props.
const PENDING_COMPUTED_LEN: usize = 16;
/// How many properties an object may have to get `atom` as a computed key and keep its shape.
/// Programs make few symbols, so one says nothing about a map.
fn computed_limit(atom: Atom) -> u16 {
    if atom.is_symbol() {
        MAX_SHAPE_PROPS
    } else {
        MAX_COMPUTED_SHAPE_PROPS
    }
}
/// How many shapes `delete` may create. A page that deletes the same few names needs hardly any,
/// and one that keeps finding new combinations gets dictionaries from then on.
const MAX_SHAPES_FOR_DELETES: u16 = 512;
/// How many properties `delete` moves up at most to close the gap. An object with more of them
/// becomes a dictionary.
const MAX_MOVED: usize = 16;
/// Property count above which a shape lazily caches its lookup map.
pub const MAX_FAST_LOOKUP_PROPS: u16 = 8;
/// Property count above which a shape caches a flat lookup slice.
pub const FLAT_LOOKUP_MIN_PROPS: u16 = 4;
/// Number of prototype-epoch buckets.
pub const PROTO_EPOCH_BUCKETS: usize = 16;

/// Sentinel for an unverified or invalidated `Array.prototype -> Object.prototype` chain.
/// No live object can carry `ShapeId(u32::MAX)`, so one `u64` compare never false-matches.
const INVALID_PLAIN_ARRAY_WORD0: u64 = u64::MAX;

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
    // Boxing the Vec keeps `Transitions` to one pointer so `ShapeCold` stays within 40 bytes.
    // Most shapes have zero or one transition, so an inline Vec header would bloat every entry.
    #[allow(clippy::box_collection)]
    Small(Box<Vec<(Atom, u8, ShapeId)>>),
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

const SHAPE_ALL_CONFIGURABLE: u8 = 1 << 0;
const SHAPE_HAS_TO_STRING_TAG: u8 = 1 << 1;
const SHAPE_HAS_CALLEE: u8 = 1 << 2;
const SHAPE_ALL_PLAIN_DATA: u8 = 1 << 3;
const SHAPE_HAS_TO_PRIMITIVE: u8 = 1 << 4;
const SHAPE_HAS_SYMBOL: u8 = 1 << 5;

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
    names: Vec<HashMap<Atom, PropSlot, FxBuildHasher>>,
    /// Local symbols that name a property in any shape, kept rooted for the collector.
    /// Capped at `MAX_SHAPE_SYMBOLS` so unbounded local symbol keys spill to dictionaries.
    symbols: HashSet<SymbolId, FxBuildHasher>,
    proto_epochs: [u32; PROTO_EPOCH_BUCKETS],
    global_proto_epoch: u64,
    global_proto_epoch_u32: u32,
    proto_write_epoch: u32,
    plain_array_word0: u64,
    pub(super) clean_add: flags::CleanAddProtos,
    own_accessor_epoch: u32,
    gc_object_epoch: u32,
    shapes_for_deletes: u16,
    extra_bytes: usize,
    pending_computed: [(ShapeId, Atom); PENDING_COMPUTED_LEN],
    pending_next: u8,
}

/// The symbol a property is named by, if the collector could free it.
/// Shapes root up to `MAX_SHAPE_SYMBOLS` of these; any further ones live in dictionaries.
pub(crate) fn collectable_symbol(name: Atom) -> Option<SymbolId> {
    name.symbol_id()
        .filter(|id| id.is_gc_managed() && !crate::vm::is_private_atom(name))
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
            names: Vec::new(),
            symbols: HashSet::default(),
            proto_epochs: [0; PROTO_EPOCH_BUCKETS],
            global_proto_epoch: 0,
            global_proto_epoch_u32: 0,
            proto_write_epoch: 0,
            plain_array_word0: INVALID_PLAIN_ARRAY_WORD0,
            clean_add: flags::CleanAddProtos::EMPTY,
            own_accessor_epoch: 0,
            gc_object_epoch: 0,
            shapes_for_deletes: MAX_SHAPES_FOR_DELETES,
            extra_bytes: 0,
            pending_computed: [(ShapeId::EMPTY, Atom::INVALID); PENDING_COMPUTED_LEN],
            pending_next: 0,
        }
    }

    /// Returns a shape by id.
    #[inline]
    pub fn shape(&self, id: ShapeId) -> Option<&Shape> {
        self.hot.get(id.0 as usize)
    }

    /// Returns `true` when every property described by `shape` is configurable.
    /// Reserved shapes other than `EMPTY` are excluded by callers checking `is_dynamic`.
    #[inline(always)]
    pub fn all_configurable(&self, shape: ShapeId) -> bool {
        self.shape(shape)
            .is_some_and(|s| s.flags & SHAPE_ALL_CONFIGURABLE != 0)
    }

    /// Returns `true` when `shape` may carry or inherit a `Symbol.toStringTag` property.
    /// Missing shapes are treated as dirty so callers take the general lookup path.
    #[inline(always)]
    pub(crate) fn has_to_string_tag(&self, shape: ShapeId) -> bool {
        self.hot
            .get(shape.0 as usize)
            .is_none_or(|s| s.flags & SHAPE_HAS_TO_STRING_TAG != 0)
    }

    /// Returns `true` when `shape` may carry a tag or an `arguments` `callee` property.
    /// Missing shapes are treated as dirty so callers take the general lookup path.
    #[inline(always)]
    pub(crate) fn has_to_string_tag_or_callee(&self, shape: ShapeId) -> bool {
        self.hot
            .get(shape.0 as usize)
            .is_none_or(|s| s.flags & (SHAPE_HAS_TO_STRING_TAG | SHAPE_HAS_CALLEE) != 0)
    }

    /// Returns `true` when `shape` may override ToPrimitive or `Object.prototype.toString`.
    /// Missing shapes are treated as dirty so callers take the general lookup path.
    #[inline(always)]
    pub(crate) fn has_custom_to_primitive(&self, shape: ShapeId) -> bool {
        const MASK: u8 = SHAPE_HAS_TO_PRIMITIVE | SHAPE_HAS_TO_STRING_TAG | SHAPE_HAS_CALLEE;
        self.hot
            .get(shape.0 as usize)
            .is_none_or(|s| s.flags & MASK != 0)
    }

    /// Returns `true` when `shape` contains any visible (non-private) symbol property.
    /// Missing shapes return `true` so callers take the general listing path.
    #[inline(always)]
    pub(crate) fn has_symbol(&self, shape: ShapeId) -> bool {
        self.hot
            .get(shape.0 as usize)
            .is_none_or(|s| s.flags & SHAPE_HAS_SYMBOL != 0)
    }

    /// Returns the property count when every property of dynamic `shape` has default
    /// attributes and a non-symbol key, avoiding a parent-chain walk on object spread.
    #[inline(always)]
    pub fn plain_spread_count(&self, shape: ShapeId) -> Option<u16> {
        if !shape.is_dynamic() {
            return None;
        }
        let node = self.hot.get(shape.0 as usize)?;
        (node.flags & SHAPE_ALL_PLAIN_DATA != 0).then_some(node.prop_count)
    }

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
    #[inline(always)]
    pub fn held_bytes(&self) -> usize {
        let reserved = ShapeId::FIRST_DYNAMIC as usize;
        if self.hot.len() <= reserved {
            return 0;
        }
        let shapes = self.hot.capacity().saturating_sub(reserved) * HOT_SLOT
            + self.cold.capacity().saturating_sub(reserved) * COLD_SLOT
            + self.key_bloom.capacity().saturating_sub(reserved) * BLOOM_SLOT;
        let name_map = core::mem::size_of::<HashMap<Atom, PropSlot, FxBuildHasher>>();
        shapes
            + self.names.capacity() * name_map
            + self.symbols.capacity() * (core::mem::size_of::<SymbolId>() + 1)
            + self.extra_bytes
    }

    /// Whether `id` names a property in any shape, which makes it a root for the collector.
    /// Kept bounded by `MAX_SHAPE_SYMBOLS` so extra local symbols are collected normally.
    pub(crate) fn names_symbol(&self, id: SymbolId) -> bool {
        self.symbols.contains(&id)
    }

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

    #[inline]
    pub(crate) fn find_transition(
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
            Transitions::Table(table) => dict::find_transition_table(table, atom, flags.0),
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
                    let entries = vec![(*old_atom, old_flags.0, *old_next), (atom, flags.0, next)];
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
        &mut self,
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
            Some(ShapeLookup::Shared(index)) => Some(*index),
            _ => None,
        };
        let mut extra = core::mem::size_of::<ShapeLookup>();
        let entry = core::mem::size_of::<(Atom, PropSlot)>() + 1;
        // The names after those of the parent belong to another shape that extends it, and one
        // table cannot hold two shapes that differ, so then this shape starts a new one.
        if let Some(index) = shared
            && let Some(names) = self.names.get_mut(index as usize)
            && names.len() == usize::from(slot.offset)
        {
            let before = names.capacity();
            names.insert(atom, slot);
            extra += names.capacity().saturating_sub(before) * entry;
            return (Box::new(ShapeLookup::Shared(index)), extra);
        }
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
        self.names.push(entries.into_iter().collect());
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
        if !self.symbol_allowed_in_shape(atom) {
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
            Some(shape) if shape.prop_count < MAX_SHAPE_PROPS => {
                self.push_transition(parent, shape.prop_count, atom, flags)
            }
            _ => ShapeId::DICT,
        }
    }

    /// Adds a name from the source ahead of the write, up to `MAX_NAMED_SHAPE_PROPS`.
    pub(crate) fn prepare_named(&mut self, parent: ShapeId, atom: Atom) {
        self.prepare_with(parent, atom, PropertyFlags::DEFAULT);
    }

    /// The same for a name that gets other attributes.
    /// Those of private members are not the usual ones.
    pub(crate) fn prepare_with(&mut self, parent: ShapeId, atom: Atom, flags: PropertyFlags) {
        if !self.symbol_allowed_in_shape(atom) {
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
            && self.lookup(parent, atom).is_none()
            && self.find_transition(parent, atom, flags).is_none()
        {
            self.push_transition(parent, count, atom, flags);
        }
    }

    pub(crate) fn transition_named(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        if !self.symbol_allowed_in_shape(atom) {
            return ShapeId::DICT;
        }
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        if parent.is_reserved() && parent != ShapeId::EMPTY && parent != ShapeId::DENSE_ARRAY {
            return ShapeId::DICT;
        }
        let count = self
            .shape(parent)
            .map_or(MAX_NAMED_SHAPE_PROPS, |shape| shape.prop_count);
        if self.hot.len() < MAX_TOTAL_SHAPES
            && count < MAX_NAMED_SHAPE_PROPS
            && self.lookup(parent, atom).is_none()
        {
            return self.push_transition(parent, count, atom, flags);
        }
        ShapeId::DICT
    }

    #[cfg(test)]
    pub(crate) fn computed_branches_in_use(&self) -> usize {
        let used = |cold: &ShapeCold| usize::from(cold.computed_branches);
        self.cold.iter().map(used).sum()
    }

    /// Whether an object with `shape` that gets the computed key `atom` should keep a shape. It
    /// does when it is small, and when another object took the same way before.
    pub(crate) fn expects_computed(&self, shape: ShapeId, atom: Atom) -> bool {
        if !self.symbol_allowed_in_shape(atom) {
            return false;
        }
        self.shape(shape)
            .is_none_or(|data| data.prop_count < computed_limit(atom))
            || self.lookup(shape, atom).is_some()
            || self
                .find_transition(shape, atom, PropertyFlags::DEFAULT)
                .is_some()
    }

    /// Like `transition` for a computed key that `parent` does not have. It returns `DICT` for an
    /// object that seems to be a map, so that not every key of it gets a shape.
    pub(crate) fn transition_computed(&mut self, parent: ShapeId, atom: Atom) -> ShapeId {
        if !self.symbol_allowed_in_shape(atom) {
            return ShapeId::DICT;
        }
        let flags = PropertyFlags::DEFAULT;
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        if parent != ShapeId::EMPTY && !parent.is_dynamic() {
            return ShapeId::DICT;
        }
        let Some(shape) = self.shape(parent) else {
            return ShapeId::DICT;
        };
        if shape.prop_count < computed_limit(atom) {
            return self.transition_bounded(parent, atom, flags);
        }
        let Some(cold) = self.cold.get(parent.0 as usize) else {
            return ShapeId::DICT;
        };
        if shape.prop_count >= MAX_SHAPE_PROPS
            || cold.computed_branches >= MAX_REPEATED_COMPUTED_BRANCHES
            || self.hot.len() >= MAX_TOTAL_SHAPES
            || !self.confirm_computed(parent, atom)
        {
            return ShapeId::DICT;
        }
        self.transition_bounded(parent, atom, flags)
    }

    /// Reuses an existing transition or creates a bounded one, returning `DICT` past the limits.
    /// Existing transitions were already admitted, so symbol and branch checks stay on misses.
    #[inline]
    pub(crate) fn transition_bounded(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        self.transition_bounded_slow(parent, atom, flags)
    }

    /// Returns the shape with all names of `shape` except `atom`, where the later ones have moved
    /// up by one slot. Without one, or if it may not be created, the object needs a dictionary.
    pub(crate) fn without(
        &mut self,
        shape: ShapeId,
        atom: Atom,
        may_create: bool,
    ) -> Option<ShapeId> {
        let mut later = SmallVec::<[(Atom, PropertyFlags); MAX_MOVED]>::new();
        let mut cursor = shape;
        let (parent, removed) = loop {
            let data = self.shape(cursor)?;
            let parent = data.parent?;
            if data.atom == atom {
                break (parent, data.slot.flags);
            }
            if later.len() == MAX_MOVED {
                return None;
            }
            later.push((data.atom, data.slot.flags));
            cursor = parent;
        };
        let mut next = parent;
        for &(atom, flags) in later.iter().rev() {
            next = match self.find_transition(next, atom, flags) {
                Some(known) => known,
                None if may_create
                    && self.shapes_for_deletes > 0
                    && self.hot.len() < MAX_TOTAL_SHAPES =>
                {
                    self.shapes_for_deletes -= 1;
                    self.transition(next, atom, flags)
                }
                None => return None,
            };
        }
        if next == ShapeId::DICT {
            return None;
        }
        if removed.invalidates_prototype_ic() {
            self.bump_all_proto_epochs();
        }
        Some(next)
    }

    /// Reports an imminent `shapes` growth at or above 256 KiB so `Heap::cells` can make room
    /// below itself when an object page opens before the table doubles.
    pub(crate) fn imminent_growth(&self) -> Option<(usize, usize, usize)> {
        let hot_cap = self.hot.capacity();
        let cold_cap = self.cold.capacity();
        let bloom_cap = self.key_bloom.capacity();
        let old_bytes = hot_cap.saturating_mul(HOT_SLOT)
            + cold_cap.saturating_mul(COLD_SLOT)
            + bloom_cap.saturating_mul(BLOOM_SLOT);
        if old_bytes < 128 * 1024 {
            return None;
        }
        let free_bytes = (hot_cap - self.hot.len()).saturating_mul(HOT_SLOT)
            + (cold_cap - self.cold.len()).saturating_mul(COLD_SLOT)
            + (bloom_cap - self.key_bloom.len()).saturating_mul(BLOOM_SLOT);
        let lookahead = (old_bytes / 8).min(256 * 1024);
        if free_bytes > lookahead {
            return None;
        }
        let new_bytes = hot_cap.max(4).saturating_mul(2).saturating_mul(HOT_SLOT)
            + cold_cap.max(4).saturating_mul(2).saturating_mul(COLD_SLOT)
            + bloom_cap
                .max(4)
                .saturating_mul(2)
                .saturating_mul(BLOOM_SLOT);
        let ptr = (self.hot.as_ptr() as usize) | usize::from(free_bytes <= lookahead / 4);
        (new_bytes >= 256 * 1024).then_some((ptr, old_bytes, new_bytes))
    }

    /// Returns whether the next `shapes.push` will double a table already at least 128 KiB.
    /// Callers check this before transitions that can happen without opening an object page.
    #[inline(always)]
    pub(crate) fn at_capacity_for_room(&self) -> bool {
        let at_capacity = self.hot.len() == self.hot.capacity()
            || self.cold.len() == self.cold.capacity()
            || self.key_bloom.len() == self.key_bloom.capacity();
        at_capacity
            && self.hot.capacity().saturating_mul(HOT_SLOT)
                + self.cold.capacity().saturating_mul(COLD_SLOT)
                + self.key_bloom.capacity().saturating_mul(BLOOM_SLOT)
                >= 128 * 1024
    }

    /// Returns the exact `(ptr, old_bytes, new_bytes)` growth request for the next `shapes.push`.
    /// Called only on the cold capacity boundary so `Heap::cells` slides before `shapes` moves.
    #[cold]
    #[inline(never)]
    pub(crate) fn exact_growth_request(&self) -> Option<(usize, usize, usize)> {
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
    }

    fn push_transition(
        &mut self,
        parent: ShapeId,
        offset: u16,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        let prop_count = offset + 1;
        let slot = PropSlot { offset, flags };
        let (lookup, extra) = if prop_count >= FLAT_LOOKUP_MIN_PROPS {
            let (lookup, extra) = self.build_lookup(parent, atom, slot, prop_count);
            (Some(lookup), extra)
        } else {
            (None, 0)
        };
        let parent_flags = self.shape(parent).map_or(0, |s| s.flags);
        let mut flags_byte = 0;
        if parent_flags & SHAPE_ALL_CONFIGURABLE != 0 && flags.contains(PropertyFlags::CONFIGURABLE)
        {
            flags_byte |= SHAPE_ALL_CONFIGURABLE;
        }
        if parent_flags & SHAPE_HAS_TO_STRING_TAG != 0
            || atom == Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG)
        {
            flags_byte |= SHAPE_HAS_TO_STRING_TAG;
        }
        if parent_flags & SHAPE_HAS_CALLEE != 0 || atom == Atom::CALLEE {
            flags_byte |= SHAPE_HAS_CALLEE;
        }
        if parent_flags & SHAPE_HAS_TO_PRIMITIVE != 0
            || atom == Atom::VALUE_OF
            || atom == Atom::TO_STRING
            || atom == Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE)
        {
            flags_byte |= SHAPE_HAS_TO_PRIMITIVE;
        }
        if parent_flags & SHAPE_ALL_PLAIN_DATA != 0
            && flags == PropertyFlags::DEFAULT
            && !atom.is_symbol()
        {
            flags_byte |= SHAPE_ALL_PLAIN_DATA;
        }
        if parent_flags & SHAPE_HAS_SYMBOL != 0
            || (atom.is_symbol() && !crate::vm::is_private_atom(atom))
        {
            flags_byte |= SHAPE_HAS_SYMBOL;
        }
        flags_byte |= flags::writable_data_flag(parent_flags, atom, flags);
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
            computed_branches: 0,
            freeze_shape: soa::UNSET_SHAPE,
            transitions: Transitions::None,
            lookup,
        });
        self.key_bloom.push(parent_bloom | atom_bloom_mask(atom));
        self.extra_bytes += extra;
        self.record_transition(parent, atom, flags, id);
        self.symbols.extend(collectable_symbol(atom));
        // Nothing inherits a private member, so no cached read depends on one.
        // Classes would otherwise empty all caches when their first instance appears.
        if flags.invalidates_prototype_ic() && !crate::vm::is_private_atom(atom) {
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
                ShapeLookup::Shared(index) => {
                    let slot = self.names.get(*index as usize)?.get(&atom).copied()?;
                    (slot.offset < data.prop_count).then_some(slot)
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

    /// Returns a shape with the same names in the same slots and with changed attributes, or
    /// `None` when no shape may be made. `change` gets each name with its current attributes.
    pub(crate) fn with_attributes(
        &mut self,
        shape: ShapeId,
        change: impl Fn(Atom, PropertyFlags) -> PropertyFlags,
    ) -> Option<ShapeId> {
        let mut names = SmallVec::<[(Atom, PropertyFlags); 16]>::new();
        let mut cursor = shape;
        while cursor.is_dynamic() {
            let data = self.shape(cursor)?;
            names.push((data.atom, data.slot.flags));
            cursor = data.parent.unwrap_or(ShapeId::EMPTY);
        }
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
    }

    /// Returns the frozen shape for `shape`, remembering the transition on `ShapeCold`.
    /// Avoids collecting names and re-probing transition tables on repeated `Object.freeze`.
    #[inline]
    pub(crate) fn frozen_shape(&mut self, shape: ShapeId) -> Option<ShapeId> {
        if shape == ShapeId::EMPTY {
            return Some(ShapeId::EMPTY);
        }
        if !shape.is_dynamic() {
            return None;
        }
        let cached = self.cold.get(shape.0 as usize)?.freeze_shape;
        if cached != soa::UNSET_SHAPE {
            return Some(ShapeId(cached));
        }
        self.frozen_shape_miss(shape)
    }

    #[cold]
    #[inline(never)]
    fn frozen_shape_miss(&mut self, shape: ShapeId) -> Option<ShapeId> {
        let next = self.with_attributes(shape, |atom, old| {
            if crate::vm::is_private_atom(atom) {
                return old;
            }
            let kept = if old.is_accessor() {
                !PropertyFlags::CONFIGURABLE.0
            } else {
                !(PropertyFlags::CONFIGURABLE.0 | PropertyFlags::WRITABLE.0)
            };
            PropertyFlags(old.0 & kept)
        })?;
        if next != ShapeId::DICT
            && let Some(cold) = self.cold.get_mut(shape.0 as usize)
        {
            cold.freeze_shape = next.0;
        }
        Some(next)
    }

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

    #[inline]
    pub fn proto_write_epoch(&self) -> u32 {
        self.proto_write_epoch
    }

    #[inline(always)]
    fn plain_array_word0_for(proto: ObjectId) -> u64 {
        (u64::from(proto.raw()) << 32) | u64::from(ShapeId::DENSE_ARRAY.0)
    }

    /// Returns the expected header `word0` of a plain dense array when its prototype chain is
    /// clear of elements and index names, or `u64::MAX` when unverified or invalidated.
    #[inline(always)]
    pub(crate) fn plain_array_word0(&self) -> u64 {
        self.plain_array_word0
    }

    /// Marks `array_proto -> Object.prototype -> null` clear of elements and index names.
    /// Any subsequent prototype-epoch bump or GC sweep resets this back to `u64::MAX`.
    #[inline]
    pub(crate) fn set_plain_array_word0(&mut self, array_proto: ObjectId) {
        self.plain_array_word0 = Self::plain_array_word0_for(array_proto);
    }

    /// Reports whether `proto` is the verified standard `Array.prototype` for this epoch.
    /// Avoids reloading `global_proto_epoch` or inspecting prototype element slots.
    #[inline(always)]
    pub(crate) fn is_plain_array_proto(&self, proto: ObjectId) -> bool {
        self.plain_array_word0 == Self::plain_array_word0_for(proto)
    }

    /// Epoch bumped when any own dictionary accessor is replaced or removed, or objects are swept.
    /// Lets `ProtoCache::getters` validate dictionary receivers without setting `FLAG_IS_PROTO`.
    #[inline(always)]
    pub(crate) fn own_accessor_epoch(&self) -> u32 {
        self.own_accessor_epoch
    }

    /// Epoch bumped only when GC frees objects or all epochs reset, never on property defines.
    /// Keeps shape-slot closure target caches alive across unrelated `Object.defineProperty` calls.
    #[inline(always)]
    pub(crate) fn gc_object_epoch(&self) -> u32 {
        self.gc_object_epoch
    }

    #[inline(always)]
    fn bump_sat(slot: &mut u32) -> u32 {
        let next = slot.saturating_add(1);
        *slot = next;
        next
    }

    /// Returns the saturating 32-bit prototype epoch read by 32-bit caches.
    /// Saturating at `u32::MAX` makes cached entries miss until the VM resets them.
    #[inline(always)]
    pub(crate) fn global_proto_epoch_u32(&self) -> u32 {
        self.global_proto_epoch_u32
    }

    /// Invalidates cached own-dictionary accessors after a dictionary accessor changes or drops.
    /// Leaves prototype epochs untouched so unrelated prototype caches survive.
    #[inline]
    pub(crate) fn bump_own_accessor_epoch(&mut self) {
        Self::bump_sat(&mut self.own_accessor_epoch);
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
        let next = {
            let slot = &mut self.proto_epochs[bucket & (PROTO_EPOCH_BUCKETS - 1)];
            Self::bump_sat(slot)
        };
        Self::bump_sat(&mut self.global_proto_epoch_u32);
        Self::bump_sat(&mut self.proto_write_epoch);
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
        self.clear_proto_fast_caches();
        next
    }

    /// Bumps the prototype epoch bucket guarding `object`.
    pub fn bump_proto_for_object(&mut self, object: ObjectId) -> u32 {
        self.bump_proto_epoch(object.raw() as usize & (PROTO_EPOCH_BUCKETS - 1))
    }

    /// Bumps every prototype epoch bucket and the global epoch.
    pub fn bump_all_proto_epochs(&mut self) {
        for epoch in &mut self.proto_epochs {
            Self::bump_sat(epoch);
        }
        Self::bump_sat(&mut self.global_proto_epoch_u32);
        Self::bump_sat(&mut self.proto_write_epoch);
        Self::bump_sat(&mut self.own_accessor_epoch);
        Self::bump_sat(&mut self.gc_object_epoch);
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
        self.clear_proto_fast_caches();
    }

    /// Invalidates object-id prototype caches after GC freed objects without bumping
    /// `proto_write_epoch`, which guards only permanent realm-rooted prototypes.
    pub fn bump_gc_proto_epochs(&mut self) {
        for epoch in &mut self.proto_epochs {
            Self::bump_sat(epoch);
        }
        Self::bump_sat(&mut self.global_proto_epoch_u32);
        Self::bump_sat(&mut self.own_accessor_epoch);
        Self::bump_sat(&mut self.gc_object_epoch);
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
        self.clear_proto_fast_caches();
    }

    /// Resets every 32-bit epoch to `1` after the VM clears all caches that read them.
    /// Keeps 64-bit `global_proto_epoch` strictly monotonic for 64-bit guards.
    #[cold]
    #[inline(never)]
    pub(crate) fn reset_saturated_proto_epochs(&mut self) {
        self.proto_epochs.fill(1);
        self.global_proto_epoch_u32 = 1;
        self.proto_write_epoch = 1;
        self.own_accessor_epoch = 1;
        self.gc_object_epoch = 1;
        self.clear_proto_fast_caches();
    }

    #[cfg(test)]
    pub(crate) fn set_proto_epoch_for_test(&mut self, object: ObjectId, epoch: u32) {
        let bucket = object.raw() as usize & (PROTO_EPOCH_BUCKETS - 1);
        self.proto_epochs[bucket] = epoch;
    }

    #[cfg(test)]
    pub(crate) fn set_global_proto_epoch_for_test(&mut self, epoch: u64) {
        self.global_proto_epoch = epoch;
        self.global_proto_epoch_u32 = epoch as u32;
    }

    #[cfg(test)]
    pub(crate) fn set_global_proto_epoch_u32_for_test(&mut self, epoch: u32) {
        self.global_proto_epoch_u32 = epoch;
    }

    #[cfg(test)]
    pub(crate) fn set_proto_write_epoch_for_test(&mut self, epoch: u32) {
        self.proto_write_epoch = epoch;
    }

    #[cfg(test)]
    pub(crate) fn set_own_accessor_epoch_for_test(&mut self, epoch: u32) {
        self.own_accessor_epoch = epoch;
    }

    #[cfg(test)]
    pub(crate) fn set_gc_object_epoch_for_test(&mut self, epoch: u32) {
        self.gc_object_epoch = epoch;
    }
}

#[cfg(test)]
mod tests;
