// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What an instruction remembers about the objects it met. The code of a function owns these
//! caches, so they are dropped and stored together with it.

use crate::atom::Atom;
use crate::value::ShapeId;

/// Parameterized CacheIR-style IC entry kinds.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum IcKind {
    #[default]
    Uninitialized = 0,
    OwnInline = 1,
    OwnOverflow = 2,
    ProtoConst = 3,
    TransitionInline = 4,
    ArrayLength = 5,
    StringLength = 6,
    HostDirect = 7,
    Polymorphic = 8,
    Megamorphic = 9,
    Dictionary = 10,
    /// A name that a string never has itself, unlike `length` and its indices. Every string
    /// shares one prototype, so the lookup needs nothing but the name.
    StringMember = 11,
    /// The object has or inherits an accessor. The site keeps no function, because the getter
    /// and the setter share it, and either can be replaced while the shape stays the same.
    Accessor = 12,
    /// The `length` of a typed array, which is not among its properties. The shape only says
    /// that nobody has given the object another one.
    TypedLength = 13,
    /// Adds a property that does not fit in the cell of its object. Constructors with many
    /// fields do this for all but the first few.
    TransitionOverflow = 14,
    /// A property inherited from `Number.prototype`. Every primitive number shares
    /// that prototype, so the lookup needs nothing beyond the name.
    NumberMember = 15,
}

impl IcKind {
    /// Converts the low byte of a packed `aux` field back into an `IcKind`.
    /// Unknown values map to `Uninitialized`.
    #[inline]
    pub const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::OwnInline,
            2 => Self::OwnOverflow,
            3 => Self::ProtoConst,
            4 => Self::TransitionInline,
            5 => Self::ArrayLength,
            6 => Self::StringLength,
            7 => Self::HostDirect,
            8 => Self::Polymorphic,
            9 => Self::Megamorphic,
            10 => Self::Dictionary,
            11 => Self::StringMember,
            12 => Self::Accessor,
            13 => Self::TypedLength,
            14 => Self::TransitionOverflow,
            15 => Self::NumberMember,
            _ => Self::Uninitialized,
        }
    }
}

/// 16-byte power-of-2 inline cache slot (zero STLF stalls).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct InlineCache {
    pub atom: Atom,
    pub shape: ShapeId,
    pub slot_or_pic: u32,
    pub aux: u32,
}

const _: () = assert!(core::mem::size_of::<InlineCache>() == 16);

impl InlineCache {
    /// Creates an uninitialized IC slot for `atom`.
    #[inline]
    pub const fn new(atom: Atom) -> Self {
        Self {
            atom,
            shape: ShapeId::EMPTY,
            slot_or_pic: 0,
            aux: 0,
        }
    }

    /// Returns the `IcKind` stored in the low byte of `aux`.
    #[inline]
    pub const fn kind(&self) -> IcKind {
        IcKind::from_raw((self.aux & 0xFF) as u8)
    }

    /// Packs `kind` (low 8 bits) and `meta` (upper 24 bits) into `aux`.
    #[inline]
    pub const fn pack_aux(kind: IcKind, meta: u32) -> u32 {
        (kind as u32) | (meta << 8)
    }

    /// Extracts the upper 24-bit metadata field from `aux`.
    #[inline]
    pub const fn aux_meta(&self) -> u32 {
        self.aux >> 8
    }
}

/// Single entry inside an 8-entry polymorphic inline cache bucket.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PicEntry {
    pub shape: ShapeId,
    pub slot_or_target: u32,
    pub aux: u32,
}

/// Fixed 8-entry polymorphic inline cache table.
#[derive(Clone, Debug)]
pub struct PicTable {
    pub len: u8,
    pub entries: [PicEntry; 8],
}

impl Default for PicTable {
    fn default() -> Self {
        Self {
            len: 0,
            entries: [PicEntry {
                shape: ShapeId::EMPTY,
                slot_or_target: 0,
                aux: 0,
            }; 8],
        }
    }
}
