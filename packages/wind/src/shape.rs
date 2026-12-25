// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hidden classes in a transition tree, and the epochs that tell when a prototype changed.
//! Objects that no shape can describe keep their properties in a dictionary.

use core::ops::BitOr;

use hashbrown::{HashMap, HashSet};
use rustc_hash::FxBuildHasher;
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::value::{ObjectId, ShapeId, SymbolId};

mod dict;
pub use dict::{DictEntry, DictObject};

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
    /// Shaped accessor slot holds a 2-slot cell (`inline[0] = getter`, `inline[1] = setter`)
    /// instead of a direct getter; stripped whenever flags leave shape storage.
    pub const ACCESSOR_PAIR: Self = Self(1 << 4);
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

    #[inline(always)]
    pub const fn is_accessor_pair(self) -> bool {
        self.contains(Self::ACCESSOR_PAIR)
    }

    #[inline(always)]
    pub const fn without_accessor_pair(self) -> Self {
        Self(self.0 & !Self::ACCESSOR_PAIR.0)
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

/// Returns the slab class `0..=4` for an object holding `prop_count` properties.
#[inline]
pub const fn pool_for_prop_count(prop_count: u16) -> u8 {
    match prop_count {
        0 => 0,
        1..=2 => 1,
        3..=4 => 2,
        5..=6 => 3,
        _ => 4,
    }
}

/// Returns the inline slot capacity `0`, `2`, `4`, `6`, or `8` for `prop_count`.
#[inline]
pub const fn inline_slot_count(prop_count: u16) -> u8 {
    match pool_for_prop_count(prop_count) {
        0 => 0,
        1 => 2,
        2 => 4,
        3 => 6,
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

const SHAPE_ALL_CONFIGURABLE: u8 = 1 << 0;
const SHAPE_HAS_TO_STRING_TAG: u8 = 1 << 1;
const SHAPE_HAS_CALLEE: u8 = 1 << 2;
const SHAPE_ALL_PLAIN_DATA: u8 = 1 << 3;

/// One node of the hidden-class transition tree.
#[derive(Debug)]
pub struct Shape {
    parent: Option<ShapeId>,
    atom: Atom,
    slot: PropSlot,
    flags: u8,
    prop_count: u16,
    computed_branches: u16,
    transitions: Transitions,
    lookup: Option<Box<ShapeLookup>>,
}

/// Cloned out of line so `Heap::clone` does not inline shape transition and lookup loops.
/// Keeping those loops separate stops snapshot cloning from exhausting V8's tiering budget.
impl Clone for Shape {
    #[inline(never)]
    fn clone(&self) -> Self {
        let Self {
            parent,
            atom,
            slot,
            flags,
            prop_count,
            computed_branches,
            transitions,
            lookup,
        } = self;
        Self {
            parent: *parent,
            atom: *atom,
            slot: *slot,
            flags: *flags,
            prop_count: *prop_count,
            computed_branches: *computed_branches,
            transitions: transitions.clone(),
            lookup: lookup.clone(),
        }
    }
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
            flags: SHAPE_ALL_CONFIGURABLE | SHAPE_ALL_PLAIN_DATA,
            prop_count: 0,
            computed_branches: 0,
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
    /// The symbols that name a property in any shape. They live as long as the shapes do, which
    /// is forever: another symbol with the id of a freed one would find its property.
    symbols: HashSet<SymbolId, FxBuildHasher>,
    proto_epochs: [u32; PROTO_EPOCH_BUCKETS],
    global_proto_epoch: u64,
    proto_write_epoch: u32,
    plain_array_word0: u64,
    own_accessor_epoch: u32,
    shapes_for_deletes: u16,
    extra_bytes: usize,
    pending_computed: [(ShapeId, Atom); PENDING_COMPUTED_LEN],
    pending_next: u8,
}

/// The symbol a property is named by, if the collector could free it.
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
    pub(crate) fn memory_parts(&self) -> crate::vm::memory::ShapeStats {
        use crate::vm::memory::{ShapeStats, list, table};
        let shapes_b = list(&self.shapes);
        let names_vec_b = list(&self.names);
        let names_inner_b = self
            .names
            .iter()
            .map(|names| table(names.capacity(), size_of::<(Atom, PropSlot)>()))
            .sum();
        let symbols_b = table(self.symbols.capacity(), size_of::<SymbolId>());
        let mut trans_tables_count = 0;
        let mut trans_tables_b = 0;
        let mut lookups_count = 0;
        let mut lookups_b = 0;
        for shape in &self.shapes {
            if let Transitions::Table(next) = &shape.transitions {
                trans_tables_count += 1;
                trans_tables_b += size_of_val(&**next)
                    + table(next.capacity(), size_of::<((Atom, u8), ShapeId)>());
            }
            if let Some(lookup) = shape.lookup.as_deref() {
                lookups_count += 1;
                lookups_b += size_of_val(lookup);
                if let ShapeLookup::Flat(slots) = lookup {
                    lookups_b += size_of_val(&**slots);
                }
            }
        }
        let total_bytes =
            shapes_b + names_vec_b + names_inner_b + symbols_b + trans_tables_b + lookups_b;
        ShapeStats {
            shapes_len: self.shapes.len(),
            shapes_cap: self.shapes.capacity(),
            shapes_b,
            names_len: self.names.len(),
            names_cap: self.names.capacity(),
            names_vec_b,
            names_inner_b,
            symbols_len: self.symbols.len(),
            symbols_cap: self.symbols.capacity(),
            symbols_b,
            trans_tables_count,
            trans_tables_b,
            lookups_count,
            lookups_b,
            total_bytes,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn memory_bytes(&self) -> usize {
        self.memory_parts().total_bytes
    }

    /// Creates a shape table preloaded with the six reserved sentinel shapes.
    pub fn new() -> Self {
        let mut shapes = Vec::with_capacity(64);
        for _ in 0..ShapeId::FIRST_DYNAMIC {
            shapes.push(Shape::reserved());
        }
        Self {
            shapes,
            names: Vec::new(),
            symbols: HashSet::default(),
            proto_epochs: [0; PROTO_EPOCH_BUCKETS],
            global_proto_epoch: 0,
            proto_write_epoch: 0,
            plain_array_word0: INVALID_PLAIN_ARRAY_WORD0,
            own_accessor_epoch: 0,
            shapes_for_deletes: MAX_SHAPES_FOR_DELETES,
            extra_bytes: 0,
            pending_computed: [(ShapeId::EMPTY, Atom::INVALID); PENDING_COMPUTED_LEN],
            pending_next: 0,
        }
    }

    /// Returns a shape by id.
    #[inline]
    pub fn shape(&self, id: ShapeId) -> Option<&Shape> {
        self.shapes.get(id.0 as usize)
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
        self.shapes
            .get(shape.0 as usize)
            .is_none_or(|s| s.flags & SHAPE_HAS_TO_STRING_TAG != 0)
    }

    /// Returns `true` when `shape` may carry a tag or an `arguments` `callee` property.
    /// Missing shapes are treated as dirty so callers take the general lookup path.
    #[inline(always)]
    pub(crate) fn has_to_string_tag_or_callee(&self, shape: ShapeId) -> bool {
        self.shapes
            .get(shape.0 as usize)
            .is_none_or(|s| s.flags & (SHAPE_HAS_TO_STRING_TAG | SHAPE_HAS_CALLEE) != 0)
    }

    /// Returns the property count when every property of dynamic `shape` has default
    /// attributes and a non-symbol key, avoiding a parent-chain walk on object spread.
    #[inline(always)]
    pub fn plain_spread_count(&self, shape: ShapeId) -> Option<u16> {
        if !shape.is_dynamic() {
            return None;
        }
        let node = self.shapes.get(shape.0 as usize)?;
        (node.flags & SHAPE_ALL_PLAIN_DATA != 0).then_some(node.prop_count)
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

    /// Returns the memory held by the shape table, leaving out fixed reserved capacity until a
    /// dynamic shape exists.
    #[inline(always)]
    pub fn held_bytes(&self) -> usize {
        let reserved = ShapeId::FIRST_DYNAMIC as usize;
        if self.shapes.len() <= reserved {
            return 0;
        }
        let shapes = (self.shapes.capacity() - reserved) * core::mem::size_of::<Shape>();
        let name_map = core::mem::size_of::<HashMap<Atom, PropSlot, FxBuildHasher>>();
        shapes
            + self.names.capacity() * name_map
            + self.symbols.capacity() * (core::mem::size_of::<SymbolId>() + 1)
            + self.extra_bytes
    }

    /// Whether `id` names a property in any shape, which makes it a root for the collector.
    pub(crate) fn names_symbol(&self, id: SymbolId) -> bool {
        self.symbols.contains(&id)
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
        let mut extra = 0usize;
        if let Some(shape) = self.shapes.get_mut(parent.0 as usize) {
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
                    let entry = core::mem::size_of::<((Atom, u8), ShapeId)>() + 1;
                    extra += core::mem::size_of::<HashMap<(Atom, u8), ShapeId, FxBuildHasher>>()
                        + table.capacity() * entry;
                    shape.transitions = Transitions::Table(Box::new(table));
                }
                Transitions::Table(table) => {
                    let before = table.capacity();
                    table.insert((atom, flags.0), next);
                    let entry = core::mem::size_of::<((Atom, u8), ShapeId)>() + 1;
                    extra += table.capacity().saturating_sub(before) * entry;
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
        let shared = match self.shape(parent).and_then(|shape| shape.lookup.as_deref()) {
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
            let Some(shape) = self.shapes.get(cursor.0 as usize) else {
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

    /// Adds a name from the source ahead of the write, up to `MAX_NAMED_SHAPE_PROPS`.
    pub(crate) fn prepare_named(&mut self, parent: ShapeId, atom: Atom) {
        self.prepare_with(parent, atom, PropertyFlags::DEFAULT);
    }

    /// The same for a name that gets other attributes.
    /// Those of private members are not the usual ones.
    pub(crate) fn prepare_with(&mut self, parent: ShapeId, atom: Atom, flags: PropertyFlags) {
        if parent.is_reserved() && parent != ShapeId::EMPTY && parent != ShapeId::DENSE_ARRAY {
            return;
        }
        let count = self
            .shape(parent)
            .map_or(MAX_NAMED_SHAPE_PROPS, |shape| shape.prop_count);
        if self.shapes.len() < MAX_TOTAL_SHAPES
            && count < MAX_NAMED_SHAPE_PROPS
            && self.lookup(parent, atom).is_none()
            && self.find_transition(parent, atom, flags).is_none()
        {
            self.add_transition(parent, count, atom, flags);
        }
    }

    #[cfg(test)]
    pub(crate) fn computed_branches_in_use(&self) -> usize {
        let used = |shape: &Shape| usize::from(shape.computed_branches);
        self.shapes.iter().map(used).sum()
    }

    /// Whether an object with `shape` that gets the computed key `atom` should keep a shape. It
    /// does when it is small, and when another object took the same way before.
    pub(crate) fn expects_computed(&self, shape: ShapeId, atom: Atom) -> bool {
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
        if shape.prop_count >= MAX_SHAPE_PROPS
            || shape.computed_branches >= MAX_REPEATED_COMPUTED_BRANCHES
            || self.shapes.len() >= MAX_TOTAL_SHAPES
            || !self.confirm_computed(parent, atom)
        {
            return ShapeId::DICT;
        }
        self.transition_bounded(parent, atom, flags)
    }

    /// Like `transition` for a key the program invents: returns `DICT` past the branch limit.
    pub(crate) fn transition_bounded(
        &mut self,
        parent: ShapeId,
        atom: Atom,
        flags: PropertyFlags,
    ) -> ShapeId {
        if let Some(next) = self.find_transition(parent, atom, flags) {
            return next;
        }
        let total = self.shapes.len();
        let Some(shape) = self.shapes.get_mut(parent.0 as usize) else {
            return ShapeId::DICT;
        };
        let offset = shape.prop_count;
        if matches!(
            parent,
            ShapeId::DICT | ShapeId::HOST_OBJ | ShapeId::HOST_FN | ShapeId::PROXY
        ) || offset >= MAX_SHAPE_PROPS
            || shape.computed_branches >= MAX_COMPUTED_BRANCHES
            || total >= MAX_TOTAL_SHAPES
        {
            return ShapeId::DICT;
        }
        shape.computed_branches += 1;
        self.add_transition(parent, offset, atom, flags)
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
                    && self.shapes.len() < MAX_TOTAL_SHAPES =>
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

    fn add_transition(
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
        if parent_flags & SHAPE_ALL_PLAIN_DATA != 0
            && flags == PropertyFlags::DEFAULT
            && !atom.is_symbol()
        {
            flags_byte |= SHAPE_ALL_PLAIN_DATA;
        }
        let id = ShapeId(self.shapes.len() as u32);
        self.shapes.push(Shape {
            parent: Some(parent),
            atom,
            slot,
            flags: flags_byte,
            prop_count,
            computed_branches: 0,
            transitions: Transitions::None,
            lookup,
        });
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
                None if self.shapes.len() >= MAX_TOTAL_SHAPES => return None,
                None => self.transition(next, atom, flags),
            };
            if next == ShapeId::DICT {
                return Some(ShapeId::DICT);
            }
        }
        Some(next)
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

    /// Invalidates cached own-dictionary accessors after a dictionary accessor changes or drops.
    /// Leaves prototype epochs untouched so unrelated prototype caches survive.
    #[inline]
    pub(crate) fn bump_own_accessor_epoch(&mut self) {
        self.own_accessor_epoch = self.own_accessor_epoch.wrapping_add(1);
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
        self.proto_write_epoch = self.proto_write_epoch.wrapping_add(1);
        self.plain_array_word0 = INVALID_PLAIN_ARRAY_WORD0;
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
        self.proto_write_epoch = self.proto_write_epoch.wrapping_add(1);
        self.plain_array_word0 = INVALID_PLAIN_ARRAY_WORD0;
        self.own_accessor_epoch = self.own_accessor_epoch.wrapping_add(1);
    }

    /// Invalidates object-id prototype caches after GC freed objects without bumping
    /// `proto_write_epoch`, which guards only permanent realm-rooted prototypes.
    pub fn bump_gc_proto_epochs(&mut self) {
        for epoch in &mut self.proto_epochs {
            *epoch = epoch.wrapping_add(1);
        }
        self.global_proto_epoch = self.global_proto_epoch.wrapping_add(1);
        self.plain_array_word0 = INVALID_PLAIN_ARRAY_WORD0;
        self.own_accessor_epoch = self.own_accessor_epoch.wrapping_add(1);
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
        assert_eq!(pool_for_prop_count(6), 3);
        assert_eq!(inline_slot_count(6), 6);
        assert_eq!(pool_for_prop_count(7), 4);
        assert_eq!(pool_for_prop_count(64), 4);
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
    fn symbol_computed_keys_keep_shapes_past_the_string_limit() {
        let mut table = ShapeTable::new();
        let flags = PropertyFlags::DEFAULT;
        let mut parent = ShapeId::EMPTY;
        for index in 0..20u32 {
            parent = table.transition(parent, atom(index), flags);
        }
        let symbol = Atom::from_symbol(SymbolId(100));
        assert!(table.expects_computed(parent, symbol));
        let with_symbol = table.transition_computed(parent, symbol);
        assert!(with_symbol.is_dynamic());
        let string = atom(100);
        assert!(!table.expects_computed(parent, string));
        assert_eq!(table.transition_computed(parent, string), ShapeId::DICT);
        for index in 0..MAX_COMPUTED_BRANCHES - 1 {
            let name = Atom::from_symbol(SymbolId(200 + u32::from(index)));
            assert!(table.transition_computed(parent, name).is_dynamic());
        }
        let last = Atom::from_symbol(SymbolId(200 + u32::from(MAX_COMPUTED_BRANCHES - 1)));
        assert_eq!(table.transition_computed(parent, last), ShapeId::DICT);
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
        assert_eq!(table.without(ab, atom(9), true), None);
        assert_eq!(table.without(ab, atom(2), false), Some(a));
        assert_eq!(table.without(ab, atom(1), false), None);
        let b = table.without(ab, atom(1), true).expect("a new shape");
        assert_eq!(table.without(ab, atom(1), false), Some(b));
        assert_eq!(table.lookup(b, atom(2)).map(|slot| slot.offset), Some(0));
        assert_eq!(table.lookup(b, atom(1)), None);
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
    fn changed_attributes_keep_every_name_in_its_slot() {
        let mut table = ShapeTable::new();
        for count in [1u32, 3, 9, 64] {
            let shapes = chain(&mut table, ShapeId::DENSE_ARRAY, 0..count);
            let shape = shapes[shapes.len() - 1];
            let frozen = table
                .with_attributes(shape, |_, _| PropertyFlags::ENUMERABLE)
                .expect("frozen");
            let again = table
                .with_attributes(shape, |_, _| PropertyFlags::ENUMERABLE)
                .expect("again");
            assert_eq!(frozen, again);
            assert_ne!(frozen, shape);
            assert_eq!(table.with_attributes(shape, |_, old| old), Some(shape));
            for name in 0..count {
                let slot = table.lookup(frozen, atom(name)).expect("name");
                assert_eq!(u32::from(slot.offset), name);
                assert_eq!(slot.flags, PropertyFlags::ENUMERABLE);
                let old = table.lookup(shape, atom(name)).expect("name");
                assert_eq!(old.flags, PropertyFlags::DEFAULT);
            }
        }
        let shapes = chain(&mut table, ShapeId::EMPTY, 0..100);
        let changed = table.with_attributes(shapes[100], |_, _| PropertyFlags::NONE);
        assert_eq!(changed, Some(ShapeId::DICT));
        let same = table.with_attributes(ShapeId::DICT, |_, old| old);
        assert_eq!(same, Some(ShapeId::DICT));
    }

    #[test]
    fn repeated_computed_keys_promote_past_sixteen_while_unique_stay_dict() {
        let mut table = ShapeTable::new();
        let flags = PropertyFlags::DEFAULT;
        let mut base = ShapeId::EMPTY;
        for index in 0..u32::from(MAX_COMPUTED_SHAPE_PROPS) {
            base = table.transition(base, atom(index), flags);
        }
        assert_eq!(table.shape(base).map(Shape::prop_count), Some(16));
        for k in 100..105u32 {
            assert_eq!(table.transition_computed(base, atom(k)), ShapeId::DICT);
        }
        let k17 = atom(200);
        assert_eq!(table.transition_computed(base, k17), ShapeId::DICT);
        let s17 = table.transition_computed(base, k17);
        assert!(s17.is_dynamic());
        assert_eq!(table.transition_computed(base, k17), s17);
        assert_eq!(table.lookup(s17, k17).map(|slot| slot.offset), Some(16));
        for b in 1..MAX_REPEATED_COMPUTED_BRANCHES {
            let name = atom(300 + u32::from(b));
            assert_eq!(table.transition_computed(base, name), ShapeId::DICT);
            assert!(table.transition_computed(base, name).is_dynamic());
        }
        let overflow = atom(400);
        assert_eq!(table.transition_computed(base, overflow), ShapeId::DICT);
        assert_eq!(table.transition_computed(base, overflow), ShapeId::DICT);
        let mut full = ShapeId::EMPTY;
        for index in 0..u32::from(MAX_SHAPE_PROPS) {
            full = table.transition(full, atom(500 + index), flags);
        }
        let extra = atom(700);
        assert_eq!(table.transition_computed(full, extra), ShapeId::DICT);
        assert_eq!(table.transition_computed(full, extra), ShapeId::DICT);
        assert!(!table.admit_computed(full, extra));
        let cleared = atom(800);
        assert_eq!(table.transition_computed(s17, cleared), ShapeId::DICT);
        table.clear_pending_computed();
        assert_eq!(table.transition_computed(s17, cleared), ShapeId::DICT);
        assert!(table.transition_computed(s17, cleared).is_dynamic());
        let slow = atom(850);
        assert!(!table.admit_computed(s17, slow));
        assert!(table.admit_computed(s17, slow));
    }
}
