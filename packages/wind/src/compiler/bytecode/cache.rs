// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What an instruction remembers about the objects it met. The code of a function owns these
//! caches, so they are dropped and stored together with it.

use crate::atom::Atom;
use crate::value::{ShapeId, SymbolId};

/// Parameterized CacheIR-style IC entry kinds, plus the packed inline-cache records
/// that remember the shapes and slots a site has seen.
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
    /// A built-in shortcut inherited from an object's prototype, guarded by the global epoch.
    ProtoShortcut = 16,
    /// A built-in shortcut stored directly on a permanent static built-in object,
    /// guarded by `proto_write_epoch` and the object id.
    OwnShortcut = 17,
    /// Getter-only own accessor stored directly in an ordinary shape slot.
    /// `slot_or_pic` holds the slot offset, and `shape_getters` caches the resolved target.
    OwnAccessor = 18,
    /// Indexes a cached inherited JS method target in `CallCache::methods`.
    /// Guarded by the receiver shape, prototype epoch, and code eviction epoch.
    ProtoMethod = 19,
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
            16 => Self::ProtoShortcut,
            17 => Self::OwnShortcut,
            18 => Self::OwnAccessor,
            19 => Self::ProtoMethod,
            _ => Self::Uninitialized,
        }
    }
}

/// Fixed slot count of `CallCache`'s inherited-method side table for `IcKind::ProtoMethod`.
/// Lives in `bytecode::cache` so the VM, verifier, and standalone Kani proofs share one bound.
pub(crate) const METHOD_LEN: usize = 512;

/// 16-byte power-of-2 inline cache slot with the kind and slot in one 64-bit load.
/// The low half of `slot_aux` is `aux`; the high half is `slot_or_pic`.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug)]
pub struct InlineCache {
    pub atom: Atom,
    pub shape: ShapeId,
    pub slot_aux: u64,
}

const _: () = assert!(core::mem::size_of::<InlineCache>() == 16);

impl InlineCache {
    #[inline(always)]
    pub const fn pack_slot_aux(slot_or_pic: u32, aux: u32) -> u64 {
        (aux as u64) | ((slot_or_pic as u64) << 32)
    }

    /// Set in the name of a private member's cache. Each evaluation of a class makes a new key, so
    /// the other bits name the captured variable that holds it, and above that how it is used.
    pub(crate) const PRIVATE_NAME: u32 = 0x6800_0000;

    /// Returns the place of the key if this is the cache of a private member.
    #[inline]
    pub(crate) const fn private_place(&self) -> Option<u32> {
        match self.atom.symbol_id() {
            Some(SymbolId(name)) if name & Self::PRIVATE_NAME == Self::PRIVATE_NAME => {
                Some(name & !Self::PRIVATE_NAME)
            }
            _ => None,
        }
    }

    /// Creates an uninitialized IC slot for `atom`, with no shape or cached kind yet.
    /// Its packed `slot_aux` stays zero until the first miss fills the site.
    #[inline(always)]
    pub const fn new(atom: Atom) -> Self {
        Self {
            atom,
            shape: ShapeId::EMPTY,
            slot_aux: 0,
        }
    }

    #[inline(always)]
    pub const fn with_fields(atom: Atom, shape: ShapeId, slot_or_pic: u32, aux: u32) -> Self {
        Self {
            atom,
            shape,
            slot_aux: Self::pack_slot_aux(slot_or_pic, aux),
        }
    }

    #[inline(always)]
    pub const fn aux(&self) -> u32 {
        self.slot_aux as u32
    }

    #[inline(always)]
    pub const fn slot_or_pic(&self) -> u32 {
        (self.slot_aux >> 32) as u32
    }

    /// Returns the `IcKind` stored in the low byte of `aux`.
    /// Unknown raw values decode as `Uninitialized`.
    #[inline(always)]
    pub const fn kind(&self) -> IcKind {
        IcKind::from_raw((self.slot_aux & 0xFF) as u8)
    }

    /// Packs `kind` (low 8 bits) and `meta` (upper 24 bits) into `aux`.
    /// The kind fits one byte so callers can test it with a single mask.
    #[inline(always)]
    pub const fn pack_aux(kind: IcKind, meta: u32) -> u32 {
        (kind as u32) | (meta << 8)
    }

    /// Extracts the upper 24-bit metadata field from `aux`.
    /// The low byte belongs to the kind and is not part of the metadata.
    #[inline(always)]
    pub const fn aux_meta(&self) -> u32 {
        (self.slot_aux as u32) >> 8
    }

    #[inline(always)]
    pub fn set_slot_or_pic(&mut self, slot_or_pic: u32) {
        self.slot_aux = Self::pack_slot_aux(slot_or_pic, self.aux());
    }

    #[inline(always)]
    pub fn set_aux(&mut self, aux: u32) {
        self.slot_aux = Self::pack_slot_aux(self.slot_or_pic(), aux);
    }

    #[inline(always)]
    pub fn set_slot_aux(&mut self, slot_or_pic: u32, aux: u32) {
        self.slot_aux = Self::pack_slot_aux(slot_or_pic, aux);
    }
}

/// Single entry passed when populating a polymorphic inline cache bucket.
/// `shape_aux` packs the shape in its low half and `aux` in its high half.
#[derive(Clone, Copy, Debug)]
pub struct PicEntry {
    pub shape_aux: u64,
    pub slot_or_target: u32,
}

impl PicEntry {
    pub const EMPTY_SHAPE_AUX: u64 = u32::MAX as u64;
    pub const EMPTY: Self = Self {
        shape_aux: Self::EMPTY_SHAPE_AUX,
        slot_or_target: 0,
    };

    #[inline(always)]
    pub const fn new(shape: ShapeId, slot_or_target: u32, aux: u32) -> Self {
        Self {
            shape_aux: (shape.0 as u64) | ((aux as u64) << 32),
            slot_or_target,
        }
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.shape_aux == Self::EMPTY_SHAPE_AUX
    }

    #[inline(always)]
    pub const fn shape(&self) -> ShapeId {
        ShapeId(self.shape_aux as u32)
    }

    #[inline(always)]
    pub const fn aux(&self) -> u32 {
        (self.shape_aux >> 32) as u32
    }
}

/// Fixed 8-entry polymorphic inline cache table packed in 96 bytes (SoA).
/// Empty sentinels terminate `shape_aux`, avoiding a length field and per-entry padding.
#[repr(C, align(8))]
#[derive(Clone, Debug)]
pub struct PicTable {
    pub shape_aux: [u64; 8],
    pub slot_or_target: [u32; 8],
}

const _: () = assert!(core::mem::size_of::<PicTable>() == 96);

impl PicTable {
    #[inline]
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.shape_aux
            .iter()
            .position(|&sa| sa == PicEntry::EMPTY_SHAPE_AUX)
            .unwrap_or(self.shape_aux.len())
    }

    #[inline(always)]
    pub const fn entry(&self, index: usize) -> PicEntry {
        PicEntry {
            shape_aux: self.shape_aux[index],
            slot_or_target: self.slot_or_target[index],
        }
    }

    #[inline(always)]
    pub fn set_entry(&mut self, index: usize, entry: PicEntry) {
        self.shape_aux[index] = entry.shape_aux;
        self.slot_or_target[index] = entry.slot_or_target;
    }

    #[inline]
    pub fn insert_front(&mut self, position: usize, entry: PicEntry) {
        self.shape_aux[..=position].rotate_right(1);
        self.slot_or_target[..=position].rotate_right(1);
        self.set_entry(0, entry);
    }
}

impl Default for PicTable {
    fn default() -> Self {
        Self {
            shape_aux: [PicEntry::EMPTY_SHAPE_AUX; 8],
            slot_or_target: [0; 8],
        }
    }
}
