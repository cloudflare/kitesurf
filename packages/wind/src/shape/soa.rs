// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Hot and cold halves of one shape node, split so lookups and walks touch only hot fields.

use alloc::boxed::Box;

use super::{PropSlot, PropertyFlags, ShapeLookup, Transitions};
use super::{SHAPE_ALL_CONFIGURABLE, SHAPE_ALL_PLAIN_DATA};
use crate::atom::Atom;
use crate::value::ShapeId;

pub(super) const UNSET_SHAPE: u32 = u32::MAX;

/// Hot fields of one shape node: parent link, added property, and cached flags.
#[derive(Clone, Copy, Debug)]
pub struct ShapeHot {
    pub(super) parent: Option<ShapeId>,
    pub(super) atom: Atom,
    pub(super) slot: PropSlot,
    pub(super) prop_count: u16,
    pub(super) flags: u8,
}

/// Public shape handle kept for callers of `ShapeTable::shape`.
pub type Shape = ShapeHot;

/// Cold fields of one shape node: branch count, transition tree, and cached lookup.
#[derive(Debug)]
pub(super) struct ShapeCold {
    pub(super) computed_branches: u16,
    pub(super) freeze_shape: u32,
    pub(super) transitions: Transitions,
    pub(super) lookup: Option<Box<ShapeLookup>>,
}

impl ShapeHot {
    pub(super) fn reserved() -> Self {
        Self {
            parent: None,
            atom: Atom::INVALID,
            slot: PropSlot {
                offset: 0,
                flags: PropertyFlags::NONE,
            },
            prop_count: 0,
            flags: SHAPE_ALL_CONFIGURABLE
                | SHAPE_ALL_PLAIN_DATA
                | super::flags::SHAPE_ALL_WRITABLE_DATA,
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

impl ShapeCold {
    pub(super) fn reserved() -> Self {
        Self {
            computed_branches: 0,
            freeze_shape: UNSET_SHAPE,
            transitions: Transitions::None,
            lookup: None,
        }
    }
}

/// Cloned out of line so `Heap::clone` does not inline shape transition and lookup loops.
/// Keeping those loops separate stops snapshot cloning from exhausting V8's tiering budget.
impl Clone for ShapeCold {
    #[inline(never)]
    fn clone(&self) -> Self {
        Self {
            computed_branches: self.computed_branches,
            freeze_shape: self.freeze_shape,
            transitions: self.transitions.clone(),
            lookup: self.lookup.clone(),
        }
    }
}

const _: () = assert!(core::mem::size_of::<ShapeHot>() <= 20);
const _: () = assert!(core::mem::size_of::<ShapeCold>() <= 40);
