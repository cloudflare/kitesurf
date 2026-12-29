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
/// Header flag on `ObjectKind::Closure`: `payload` bits hold `UpvalListId`, or with `FLAG_BOUND`
/// a target `ObjectId` and `[this, arg0]` in granule +2; `inline_cap = 0` keeps writes off it.
pub(crate) const FLAG_INLINE_UPVALS: u16 = 1 << 13;
/// Header flag on `ObjectKind::NativeFn`: `payload` low 32 bits hold a promise `ObjectId`
/// directly (no `NativeSlots` arena slot), armed while the promise has `uses == 0`.
pub(crate) const FLAG_INLINE_RESOLVING: u16 = 1 << 13;
/// Header flag on `ObjectKind::Array`: 1..=4 elements live in the cell's inline slots.
/// `elements` is `None`, `aux_u32` holds length, unused slots hold `EMPTY`; spills on write.
pub(crate) const FLAG_INLINE_ELEMENTS: u16 = 1 << 14;
/// Header flag: dynamic function constructor that reads `newTarget.prototype` itself.
pub const FLAG_DYNAMIC_CTOR: u16 = 1 << 15;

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
    /// Internal 32-byte cell packing `(getter_id, setter_id)` in `payload`.
    AccessorPair,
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
            22 => Self::AccessorPair,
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
    /// Inline property slot capacity (`0`, `2`, `4`, `6`, or `8`).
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
}

impl super::Heap {
    /// Allocates a `Date` cell directly from `free_heads[0]` with `time_bits` in `payload`.
    /// Callers must keep `proto` rooted because the cold fallback can grow slab pages.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_date_fast(&mut self, proto: ObjectId, time_bits: u64) -> ObjectId {
        let head = self.free_heads[0];
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1]) = self.cells.get_mut(head as usize..head as usize + 2)
        {
            let word0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto.raw()) << 32);
            let word3 = u64::from(FLAG_EXTENSIBLE) | (u64::from(ObjectKind::Date.as_u8()) << 16);
            self.free_heads[0] = g0[0] as u32;
            *g0 = [word0, 0];
            *g1 = [time_bits, word3];
            self.live_bytes += super::SlabClass::Class0.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
            return id;
        }
        self.alloc_date_slow(proto, time_bits)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_date_slow(&mut self, proto: ObjectId, time_bits: u64) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Date);
        header.proto = Some(proto);
        header.payload = time_bits;
        self.alloc_object(super::SlabClass::Class0, header)
    }

    /// Allocates an inline-pending `Promise` cell from `free_heads[0]` without an `ObjHeader`.
    /// Callers must keep `proto` rooted because the cold fallback can grow slab pages.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_inline_promise_fast(&mut self, proto: Option<ObjectId>) -> ObjectId {
        let head = self.free_heads[0];
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1]) = self.cells.get_mut(head as usize..head as usize + 2)
        {
            let proto_raw = proto.map_or(0, ObjectId::raw);
            let word0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto_raw) << 32);
            let word3 = u64::from(FLAG_EXTENSIBLE)
                | (u64::from(ObjectKind::Promise.as_u8()) << 16)
                | (u64::from(super::promise::PROMISE_INLINE_PENDING) << 32);
            self.free_heads[0] = g0[0] as u32;
            *g0 = [word0, 0];
            *g1 = [0, word3];
            self.live_bytes += super::SlabClass::Class0.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
            return id;
        }
        self.alloc_inline_promise_slow(proto)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_inline_promise_slow(&mut self, proto: Option<ObjectId>) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Promise);
        header.proto = proto;
        header.aux_u32 = super::promise::PROMISE_INLINE_PENDING;
        self.alloc_object(super::SlabClass::Class0, header)
    }

    /// Allocates an inline resolving `NativeFn` (`Class1`) directly from `free_heads[1]`.
    /// Stores `promise` in `payload` lo32 and `shortcut` in hi32, with `length = 1, name = ""`.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_resolving_fn_fast(
        &mut self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        fn_index: u32,
        promise: ObjectId,
        shortcut: u32,
    ) -> ObjectId {
        let head = self.free_heads[1];
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1, g2]) = self.cells.get_mut(head as usize..head as usize + 3)
        {
            let proto_raw = proto.map_or(0, ObjectId::raw);
            let flags = FLAG_EXTENSIBLE
                | FLAG_CALLABLE
                | crate::builtins::FLAG_NON_CONSTRUCTIBLE
                | FLAG_INLINE_RESOLVING;
            let word0 = u64::from(shape.0) | (u64::from(proto_raw) << 32);
            let word2 = u64::from(promise.raw()) | (u64::from(shortcut) << 32);
            let word3 = u64::from(flags)
                | (u64::from(ObjectKind::NativeFn.as_u8()) << 16)
                | (u64::from(super::SlabClass::Class1.inline_slots()) << 24)
                | (u64::from(fn_index) << 32);
            self.free_heads[1] = g0[0] as u32;
            *g0 = [word0, 0];
            *g1 = [word2, word3];
            *g2 = [
                crate::value::Value::from_i32(1).to_bits(),
                crate::value::Value::from_string(crate::value::StringId::EMPTY).to_bits(),
            ];
            self.live_bytes += super::SlabClass::Class1.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[1] = self.allocs_since_gc[1].saturating_add(1);
            return id;
        }
        self.alloc_resolving_fn_slow(shape, proto, fn_index, promise, shortcut)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_resolving_fn_slow(
        &mut self,
        shape: ShapeId,
        proto: Option<ObjectId>,
        fn_index: u32,
        promise: ObjectId,
        shortcut: u32,
    ) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::NativeFn);
        header.shape = shape;
        header.proto = proto;
        header.payload = u64::from(promise.raw()) | (u64::from(shortcut) << 32);
        header.flags |=
            FLAG_CALLABLE | crate::builtins::FLAG_NON_CONSTRUCTIBLE | FLAG_INLINE_RESOLVING;
        header.aux_u32 = fn_index;
        let id = self.alloc_object(super::SlabClass::Class1, header);
        self.set_inline_primitive(id, 0, crate::value::Value::from_i32(1));
        self.set_inline_value(
            id,
            1,
            crate::value::Value::from_string(crate::value::StringId::EMPTY),
        );
        id
    }

    /// Allocates a `Class0` cell with custom `payload` and `aux_u32` from `free_heads[0]`.
    /// Callers must keep `proto` rooted because the cold fallback can grow slab pages.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_class0_payload_fast(
        &mut self,
        kind: ObjectKind,
        proto: Option<ObjectId>,
        payload: u64,
        aux_u32: u32,
    ) -> ObjectId {
        let head = self.free_heads[0];
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1]) = self.cells.get_mut(head as usize..head as usize + 2)
        {
            let word0 =
                u64::from(ShapeId::EMPTY.0) | (u64::from(proto.map_or(0, ObjectId::raw)) << 32);
            let word3 = u64::from(FLAG_EXTENSIBLE)
                | (u64::from(kind.as_u8()) << 16)
                | (u64::from(aux_u32) << 32);
            self.free_heads[0] = g0[0] as u32;
            *g0 = [word0, 0];
            *g1 = [payload, word3];
            self.live_bytes += super::SlabClass::Class0.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[0] = self.allocs_since_gc[0].saturating_add(1);
            return id;
        }
        self.alloc_c0_payload_slow(kind, proto, payload, aux_u32)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_c0_payload_slow(
        &mut self,
        kind: ObjectKind,
        proto: Option<ObjectId>,
        payload: u64,
        aux_u32: u32,
    ) -> ObjectId {
        let mut header = ObjHeader::new(kind);
        header.proto = proto;
        header.payload = payload;
        header.aux_u32 = aux_u32;
        self.alloc_object(super::SlabClass::Class0, header)
    }

    /// Allocates an inline bound closure (`Class1` cell, `inline_cap = 0`) from `free_heads[1]`.
    /// Callers must keep `proto`, `target`, `this`, and `arg0` rooted across the cold fallback.
    #[cfg(not(feature = "gc_zeal"))]
    #[inline(always)]
    pub(crate) fn alloc_inline_bound_fast(
        &mut self,
        proto: Option<ObjectId>,
        payload: u64,
        flags: u16,
        length: u32,
        this_val: crate::value::Value,
        arg0: crate::value::Value,
    ) -> ObjectId {
        let head = self.free_heads[1];
        if let Some(id) = ObjectId::from_raw(head)
            && let Some([g0, g1, g2]) = self.cells.get_mut(head as usize..head as usize + 3)
        {
            let proto_raw = proto.map_or(0, ObjectId::raw);
            let word0 = u64::from(ShapeId::EMPTY.0) | (u64::from(proto_raw) << 32);
            let word3 = u64::from(flags)
                | (u64::from(ObjectKind::Closure.as_u8()) << 16)
                | (u64::from(length) << 32);
            self.free_heads[1] = g0[0] as u32;
            *g0 = [word0, 0];
            *g1 = [payload, word3];
            *g2 = [this_val.to_bits(), arg0.to_bits()];
            self.live_bytes += super::SlabClass::Class1.cell_bytes() as usize;
            self.alloc_count += 1;
            self.allocs_since_gc[1] = self.allocs_since_gc[1].saturating_add(1);
            return id;
        }
        self.alloc_inline_bound_slow(proto, payload, flags, length, this_val, arg0)
    }

    #[cfg(not(feature = "gc_zeal"))]
    #[cold]
    #[inline(never)]
    fn alloc_inline_bound_slow(
        &mut self,
        proto: Option<ObjectId>,
        payload: u64,
        flags: u16,
        length: u32,
        this_val: crate::value::Value,
        arg0: crate::value::Value,
    ) -> ObjectId {
        let mut header = ObjHeader::new(ObjectKind::Closure);
        header.proto = proto;
        header.payload = payload;
        header.flags = flags;
        header.aux_u32 = length;
        let id = self.alloc_object(super::SlabClass::Class1, header);
        if let Some([_, g1, g2]) = self.cells.get_mut(id.raw() as usize..id.raw() as usize + 3) {
            g1[1] &= !(0xFFu64 << 24);
            *g2 = [this_val.to_bits(), arg0.to_bits()];
        }
        id
    }
}
