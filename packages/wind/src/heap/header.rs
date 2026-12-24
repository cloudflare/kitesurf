// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 32-byte object header layout, kind tags, and attribute flags.
//! Every cell in the heap starts with this header before any inline slots.

use crate::host::HostHandle;
use crate::value::{ElementsId, ObjectId, ShapeId};

/// Header flag: object is extensible.
pub const FLAG_EXTENSIBLE: u16 = 1 << 0;
/// Header flag: object is frozen.
pub const FLAG_FROZEN: u16 = 1 << 1;
/// Header flag: object is sealed.
pub const FLAG_SEALED: u16 = 1 << 2;
/// Header flag: the object is old and was not written to since the last collection. `ObjHeader`
/// never shows it, because copies of a header are written to other objects and much later.
pub(crate) const FLAG_CLEAN: u16 = 1 << 3;
/// Header flag: object is callable.
pub const FLAG_CALLABLE: u16 = 1 << 4;
/// Header flag: object is a constructor.
pub const FLAG_CTOR: u16 = 1 << 5;
/// Header flag: object has exotic behavior.
pub const FLAG_EXOTIC: u16 = 1 << 6;
/// Header flag: object can appear on a prototype chain.
pub const FLAG_IS_PROTO: u16 = 1 << 7;
/// Header flag: object carries one of the hidden stack-trace slots.
pub const FLAG_TRACE: u16 = 1 << 9;
/// Header flag: object is an ECMAScript Error instance.
pub const FLAG_ERROR: u16 = 1 << 10;
/// Header flag on `ObjectKind::Ordinary`: internal direct-eval variable object.
/// Pairs with `ObjectKind::Ordinary` because bit 11 is `VIEW_TRACKING` on typed arrays.
pub(crate) const FLAG_VAR_OBJECT: u16 = 1 << 11;
/// Header flag on `ObjectKind::Array`: `elements` is shared with `payload`'s owner array.
/// Every write must copy the buffer, clear this bit and zero `payload` before mutating.
pub(crate) const FLAG_SHARED_ELEMENTS: u16 = 1 << 12;
/// Header flag: dynamic function constructor that reads `newTarget.prototype` itself.
pub const FLAG_DYNAMIC_CTOR: u16 = 1 << 15;
/// Shift of the two-bit cell-element tag in `ObjHeader::flags` for arrays.
pub(crate) const CELL_ELEM_SHIFT: u16 = 13;
/// Mask of the two-bit cell-element tag in `ObjHeader::flags`.
pub(crate) const FLAG_CELL_ELEM_MASK: u16 = 3 << CELL_ELEM_SHIFT;
/// Cell-element tag: dense `i32` elements packed two per `u64` word.
pub(crate) const CELL_ELEM_I32: u8 = 1;
/// Cell-element tag: dense canonical `f64` elements, one per `u64` word.
pub(crate) const CELL_ELEM_F64: u8 = 2;
/// Cell-element tag: dense boxed `Value` elements, one per `u64` word.
pub(crate) const CELL_ELEM_VALUES: u8 = 3;
/// Packed `((word3 >> 13) & 0x7FF)` value for `ObjectKind::Array` + `CELL_ELEM_I32`.
/// Subtracting this lets hot paths test `Array`, bit 15 == 0, and tag `1..=3` at once.
pub(crate) const CELL_ARRAY_TAG_BASE: u32 = ((ObjectKind::Array as u32) << 3) | 1;

/// Kind-specific object behavior stored in `ObjHeader::kind`.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ObjectKind {
    /// Unallocated or swept cell; discriminant zero matches zeroed pages.
    Free = 0,
    /// Ordinary object.
    Ordinary,
    /// Dense or sparse array.
    Array,
    /// JS closure.
    Closure,
    /// Native builtin function.
    NativeFn,
    /// Bound function wrapper.
    BoundFn,
    /// Native V8 host object or function.
    Host,
    /// JS `Proxy` exotic object.
    Proxy,
    /// `Date` instance.
    Date,
    /// `RegExp` instance.
    RegExp,
    /// `Map` instance.
    Map,
    /// `Set` instance.
    Set,
    /// `WeakMap` instance.
    WeakMap,
    /// `WeakSet` instance.
    WeakSet,
    /// `WeakRef` instance.
    WeakRef,
    /// `FinalizationRegistry` instance.
    FinalizationRegistry,
    /// `Promise` instance.
    Promise,
    /// Generator or async generator instance.
    Generator,
    /// `ArrayBuffer` instance.
    ArrayBuffer,
    /// `TypedArray` or `DataView` instance.
    TypedArray,
    /// Mapped `arguments` object with parameter cells.
    Arguments,
    /// `String` object that has not stored its characters as properties.
    BoxedString,
}

impl ObjectKind {
    /// Returns the one-byte discriminant.
    #[inline(always)]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Decodes a kind byte, mapping unknown values to `Free`.
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Ordinary,
            2 => Self::Array,
            3 => Self::Closure,
            4 => Self::NativeFn,
            5 => Self::BoundFn,
            6 => Self::Host,
            7 => Self::Proxy,
            8 => Self::Date,
            9 => Self::RegExp,
            10 => Self::Map,
            11 => Self::Set,
            12 => Self::WeakMap,
            13 => Self::WeakSet,
            14 => Self::WeakRef,
            15 => Self::FinalizationRegistry,
            16 => Self::Promise,
            17 => Self::Generator,
            18 => Self::ArrayBuffer,
            19 => Self::TypedArray,
            20 => Self::Arguments,
            21 => Self::BoxedString,
            _ => Self::Free,
        }
    }
}

/// Fixed 32-byte object header stored in the first two granules of a cell.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ObjHeader {
    /// Hidden class; reserved sentinels select host, proxy, and dict paths.
    pub shape: ShapeId,
    /// `[[Prototype]]`; `None` is `null`.
    pub proto: Option<ObjectId>,
    /// Indexed elements storage; `None` allocates nothing.
    pub elements: Option<ElementsId>,
    /// `OverflowId` of the values outside the cell, or a dictionary id when the shape is `DICT`.
    /// An object keeps its buffer when it loses properties, so this can be set without need.
    pub aux: u32,
    /// Kind-specific inline payload (host handle, closure slot, or `Date` bits).
    pub payload: u64,
    /// `FLAG_*` attribute bits.
    pub flags: u16,
    /// Kind-specific behavior.
    pub kind: ObjectKind,
    /// Inline property slot capacity (`0`, `2`, `4`, or `8`).
    pub inline_cap: u8,
    /// Secondary kind-specific field.
    pub aux_u32: u32,
}

const _: () = assert!(core::mem::size_of::<ObjHeader>() == 32);

impl ObjHeader {
    /// Builds an extensible header of `kind` with no properties or elements.
    pub const fn new(kind: ObjectKind) -> Self {
        Self {
            shape: ShapeId::EMPTY,
            proto: None,
            elements: None,
            aux: 0,
            payload: 0,
            flags: FLAG_EXTENSIBLE,
            kind,
            inline_cap: 0,
            aux_u32: 0,
        }
    }

    /// Returns `true` when the object is extensible.
    #[inline(always)]
    pub const fn is_extensible(&self) -> bool {
        self.flags & FLAG_EXTENSIBLE != 0
    }

    /// Returns the native host handle stored in `payload`.
    #[inline(always)]
    pub const fn host_handle(&self) -> HostHandle {
        HostHandle::new(self.payload as u32)
    }

    /// Returns the cell-element tag of an array, or zero for other objects.
    #[inline(always)]
    pub(crate) const fn cell_elem_tag(&self) -> u8 {
        if matches!(self.kind, ObjectKind::Array) {
            ((self.flags >> CELL_ELEM_SHIFT) & 3) as u8
        } else {
            0
        }
    }

    /// Returns whether the object stores elements in an arena or in its cell slab.
    #[inline(always)]
    pub(crate) const fn has_elements(&self) -> bool {
        self.elements.is_some() || self.cell_elem_tag() != 0
    }
}
