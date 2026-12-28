// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property attribute bitflags, shape slot descriptors, and inline slab-class sizing helpers.
//! Kept separate from the transition tree so `shape.rs` stays within the 1,000-line file cap.

use core::ops::BitOr;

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

pub(super) const SHAPE_ALL_WRITABLE_DATA: u8 = 1 << 6;
const CLEAN_ADD_PROTOS: usize = 32;
const CLEAN_ADD_SHIFT: u32 = u32::BITS - (CLEAN_ADD_PROTOS as u32).trailing_zeros();
const DIRTY_ADD_TAG: u32 = 1 << 31;

/// Propagates `SHAPE_ALL_WRITABLE_DATA` when every non-private slot on a shape is writable
/// data, so clean-prototype verification never walks dynamic shape chains.
#[inline(always)]
pub(super) fn writable_data_flag(
    parent_flags: u8,
    atom: crate::atom::Atom,
    flags: PropertyFlags,
) -> u8 {
    let ok = parent_flags & SHAPE_ALL_WRITABLE_DATA != 0
        && (crate::vm::is_private_atom(atom) || (!flags.is_accessor() && flags.is_writable()));
    if ok { SHAPE_ALL_WRITABLE_DATA } else { 0 }
}

/// Direct-mapped cache of prototype ids verified clean (bit 31 clear) or dirty (bit 31 set)
/// for this epoch; `any` lets epoch bumps skip clearing when the table is empty.
#[derive(Clone, Debug)]
pub(crate) struct CleanAddProtos {
    ids: [u32; CLEAN_ADD_PROTOS],
    any: bool,
}

impl CleanAddProtos {
    pub(super) const EMPTY: Self = Self {
        ids: [0; CLEAN_ADD_PROTOS],
        any: false,
    };

    #[inline(always)]
    fn slot(proto_raw: u32) -> usize {
        (proto_raw.wrapping_mul(0x9E37_79B1) >> CLEAN_ADD_SHIFT) as usize
    }

    #[inline(always)]
    pub(super) fn is_clean(&self, proto_raw: u32) -> bool {
        self.ids[Self::slot(proto_raw)] == proto_raw
    }

    #[inline(always)]
    pub(super) fn is_known(&self, proto_raw: u32) -> bool {
        (self.ids[Self::slot(proto_raw)] & !DIRTY_ADD_TAG) == proto_raw
    }

    #[inline]
    pub(super) fn insert_clean(&mut self, proto: crate::value::ObjectId) {
        let raw = proto.raw();
        self.ids[Self::slot(raw)] = raw;
        self.any = true;
    }

    #[inline]
    pub(super) fn insert_dirty(&mut self, proto: crate::value::ObjectId) {
        let raw = proto.raw();
        self.ids[Self::slot(raw)] = raw | DIRTY_ADD_TAG;
        self.any = true;
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        if self.any {
            self.ids = [0; CLEAN_ADD_PROTOS];
            self.any = false;
        }
    }
}

impl super::ShapeTable {
    /// Reports whether every non-private property in `shape` is a writable data property.
    /// Maintained on shape creation so clean-prototype checks stay O(1) on dynamic shapes.
    #[inline(always)]
    pub(crate) fn is_all_writable_data(&self, shape: crate::value::ShapeId) -> bool {
        self.shape(shape)
            .is_some_and(|data| data.flags & SHAPE_ALL_WRITABLE_DATA != 0)
    }

    /// Reports whether `proto_raw` is cached as a clean addition prototype for this epoch.
    /// Dirty entries set bit 31 and miss; `0` (`null`) hits an empty slot or falls back.
    #[inline(always)]
    pub(crate) fn is_clean_add_proto(&self, proto_raw: u32) -> bool {
        self.clean_add.is_clean(proto_raw)
    }

    /// Reports whether `proto_raw` was already checked (clean or dirty) in this epoch.
    /// Stops dirty prototypes from re-walking their chain on every property name added.
    #[inline(always)]
    pub(crate) fn is_known_add_proto(&self, proto_raw: u32) -> bool {
        self.clean_add.is_known(proto_raw)
    }

    /// Records `proto` as verified clean after its entire prototype chain has been watched.
    /// Every subsequent prototype mutation or freeing GC sweep clears this table.
    #[inline]
    pub(crate) fn insert_clean_add_proto(&mut self, proto: crate::value::ObjectId) {
        self.clean_add.insert_clean(proto);
    }

    /// Records `proto` as dirty for this epoch so further misses skip chain verification.
    /// Cleared together with clean entries on every prototype-epoch bump or GC sweep.
    #[inline]
    pub(crate) fn insert_dirty_add_proto(&mut self, proto: crate::value::ObjectId) {
        self.clean_add.insert_dirty(proto);
    }

    #[inline(always)]
    pub(super) fn clear_proto_fast_caches(&mut self) {
        self.plain_array_word0 = super::INVALID_PLAIN_ARRAY_WORD0;
        self.clean_add.clear();
    }
}
