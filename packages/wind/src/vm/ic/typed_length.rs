// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct header-word fast paths for `TypedArray.length`, `DataView.byteLength`,
//! stateless native getters, and megamorphic property reads (`view_elsewhere`).

use crate::atom::Atom;
use crate::builtins::typed_array::view::{FAST_DATA_VIEW, VIEW_OOB};
use crate::compiler::bytecode::{IcKind, InlineCache};
use crate::heap::ObjectKind;
use crate::value::{ObjectId, ShapeId, Value};

use super::super::property::typed_view;
use super::super::Vm;
use crate::vm::prop_policy::creates_on_first_use;
use super::{header_word, proto_cache};

const FAST_NATIVE_GETTER: u32 = 1;
const FAST_DV_BYTE_LENGTH: u32 = 2;
const READ_CACHE_LEN: usize = 256;

#[inline(always)]
fn read_cache_index(shape: ShapeId, atom: Atom) -> usize {
    ((shape.0 ^ atom.0.wrapping_mul(0x9E37_79B1)) as usize) & (READ_CACHE_LEN - 1)
}

/// Probes the direct-mapped own-data-slot cache. Shapes live forever, so a hit stays valid.
#[inline(always)]
fn probe_read_cache(vm: &Vm, shape: ShapeId, atom: Atom) -> Option<u16> {
    let entries = vm.read_cache.as_deref()?;
    let (cached_shape, cached_atom, slot) = entries[read_cache_index(shape, atom)];
    if cached_shape != shape.0 || cached_atom != atom.0 || slot == 0 {
        return None;
    }
    u16::try_from(slot - 1).ok()
}

fn remember_read_cache(vm: &mut Vm, shape: ShapeId, atom: Atom, slot: u16) {
    let entries = vm
        .read_cache
        .get_or_insert_with(|| Box::new([(0, 0, 0); READ_CACHE_LEN]));
    entries[read_cache_index(shape, atom)] = (shape.0, atom.0, u32::from(slot) + 1);
}

/// Every typed array has its length in its view when its lookup reaches the original getter.
/// Callers have checked its shape, which would show a property of that name.
#[inline(never)]
fn typed_length_slow(vm: &Vm, id: ObjectId, proto: Option<ObjectId>) -> Value {
    let Some(view) = typed_view(vm, id) else {
        return Value::EMPTY;
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW || !proto_cache::typed_length_valid(vm, proto) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let oob = header.flags & VIEW_OOB != 0;
    let detached = view.buffer.is_some_and(|buffer| {
        vm.heap.kind_of(buffer) == ObjectKind::ArrayBuffer
            && vm
                .heap
                .array_buffers
                .get_raw(vm.heap.header(buffer).payload as u32)
                .is_some_and(|data| data.is_detached())
    });
    if oob || detached {
        Value::ZERO
    } else {
        Value::from_u32(view.length)
    }
}

/// Whether `id` inherits `length` from the original getter on `%TypedArray%.prototype`.
/// Any own property before that object, or a replacement getter, keeps the fast path away.
pub(in super::super) fn typed_length_fill(vm: &mut Vm, id: ObjectId) -> bool {
    let Some(ta_proto) = vm.intrinsics.typed_array_proto else {
        return false;
    };
    let Some(original) = vm.intrinsics.typed_array_length_getter else {
        return false;
    };
    let Some(start) = vm.heap.header(id).proto else {
        return false;
    };
    let mut current = start;
    loop {
        let header = vm.heap.header(current);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            || header.shape == ShapeId::PROXY
        {
            return false;
        }
        let own = crate::vm::property::own_private(vm, current, Atom::LENGTH);
        if current == ta_proto {
            let valid = own.is_some_and(|(flags, getter, _)| {
                flags.is_accessor() && getter.as_object() == Some(original)
            });
            if valid {
                proto_cache::remember_typed_length(vm, start, ta_proto);
            }
            return valid;
        }
        if own.is_some() {
            return false;
        }
        let Some(next) = header.proto else {
            return false;
        };
        current = next;
    }
}

/// Classifies a cached stateless getter for `IcKind::TypedLength` metadata (`1` = generic,
/// `2` = direct `DataView.prototype.byteLength` on `DataView.prototype`).
pub(in super::super) fn fast_native_getter_tag(
    vm: &mut Vm,
    proto: ObjectId,
    atom: Atom,
) -> Option<u32> {
    let (callee, above) = proto_cache::probe_getter_entry(vm, proto, atom)?;
    let kind = super::super::call::fast_getter_kind(vm, callee.as_object()?);
    if kind == 0 {
        return None;
    }
    if kind == 2
        && !above
        && Some(proto) == vm.intrinsics.data_view_proto
        && vm.atoms.resolve(atom) == Some("byteLength")
    {
        proto_cache::remember_dv_byte_length(vm, proto);
        return Some(FAST_DV_BYTE_LENGTH);
    }
    Some(FAST_NATIVE_GETTER)
}

#[inline(always)]
fn fast_native_getter(vm: &Vm, id: ObjectId, proto: Option<ObjectId>, atom: Atom) -> Value {
    let Some(proto) = proto else {
        return Value::EMPTY;
    };
    let Some(callee) = proto_cache::probe_getter(vm, proto, atom).and_then(Value::as_object) else {
        return Value::EMPTY;
    };
    super::super::call::run_fast_getter(vm, callee, id)
}

#[inline(always)]
fn read_packed_view_len(
    vm: &Vm,
    cells: *mut u64,
    meta: u32,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> Value {
    let word3 = header_word(cells, id, 3);
    if ((word3 >> 16) & 0xFF) != ObjectKind::TypedArray as u64 {
        return Value::EMPTY;
    }
    let fast = (header_word(cells, id, 2) >> 32) as u32;
    if fast == 0 {
        return Value::EMPTY;
    }
    let is_dv = (fast & 0xF) == FAST_DATA_VIEW;
    let ok = if meta == 0 {
        !is_dv && proto_cache::typed_length_valid(vm, proto)
    } else {
        is_dv && proto_cache::dv_byte_length_valid(vm, proto)
    };
    if ok {
        Value::from_u32((word3 >> 32) as u32)
    } else {
        Value::EMPTY
    }
}

#[cold]
#[inline(never)]
fn read_typed_length_slow(
    vm: &Vm,
    aux: u32,
    atom: Atom,
    id: ObjectId,
    proto: Option<ObjectId>,
) -> Value {
    if aux >> 8 != 0 {
        return fast_native_getter(vm, id, proto, atom);
    }
    let header = vm.heap.header(id);
    if let Some(length) = super::super::upvalue::unasked_length(vm, header) {
        return length;
    }
    typed_length_slow(vm, id, proto)
}

#[inline(never)]
pub(super) fn pic_typed_length(
    vm: &Vm,
    cells: *mut u64,
    aux: u32,
    atom: Atom,
    id: ObjectId,
) -> Value {
    let proto = ObjectId::from_raw((header_word(cells, id, 0) >> 32) as u32);
    let meta = aux >> 8;
    if meta != FAST_NATIVE_GETTER {
        let value = read_packed_view_len(vm, cells, meta, id, proto);
        if !value.is_empty() {
            return value;
        }
    }
    read_typed_length_slow(vm, aux, atom, id, proto)
}

#[inline(never)]
pub(super) fn view_elsewhere(
    vm: &mut Vm,
    cells: *mut u64,
    cache: &InlineCache,
    aux: u32,
    id: ObjectId,
) -> Value {
    let kind = aux & 0xFF;
    if kind == IcKind::TypedLength as u32 {
        let word0 = header_word(cells, id, 0);
        if word0 as u32 != cache.shape.0 {
            return Value::EMPTY;
        }
        let proto = ObjectId::from_raw((word0 >> 32) as u32);
        let meta = aux >> 8;
        if meta != FAST_NATIVE_GETTER {
            let value = read_packed_view_len(vm, cells, meta, id, proto);
            if !value.is_empty() {
                return value;
            }
        }
        return read_typed_length_slow(vm, aux, cache.atom, id, proto);
    }
    if kind == IcKind::Megamorphic as u32 && aux >> 8 != 0 {
        let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
        find_by_name(vm, cells, id, cache.atom)
    } else {
        Value::EMPTY
    }
}

/// Dictionaries all have the same shape, and a full site has no room for another one. In both
/// cases the shape decides nothing, so the receiver itself is searched before its prototypes.
#[inline(never)]
pub(super) fn find_by_name(vm: &mut Vm, cells: *mut u64, id: ObjectId, atom: Atom) -> Value {
    let word0 = super::header_word(cells, id, 0);
    let word3 = super::header_word(cells, id, 3);
    let shape = ShapeId(word0 as u32);
    let kind_raw = (word3 >> 16) & 0xFF;
    if kind_raw == ObjectKind::Host as u64
        || kind_raw == ObjectKind::Proxy as u64
        || shape == ShapeId::PROXY
    {
        return Value::EMPTY;
    }
    if shape.is_dynamic() && atom != vm.atom_prototype {
        if let Some(slot) = probe_read_cache(vm, shape, atom) {
            return super::own_value(vm, cells, id, word3, u32::from(slot));
        }
        if let Some(slot) = proto_cache::place_inline(vm, shape, atom) {
            if slot.flags.is_accessor() {
                return Value::EMPTY;
            }
            if kind_raw == ObjectKind::Ordinary as u64 {
                remember_read_cache(vm, shape, atom, slot.offset);
            }
            let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            return super::own_value(vm, cells, id, word3, u32::from(slot.offset));
        }
        if kind_raw != ObjectKind::Ordinary as u64
            && creates_on_first_use(vm, vm.heap.header(id), atom)
        {
            return Value::EMPTY;
        }
        let found = match ObjectId::from_raw((word0 >> 32) as u32) {
            Some(start) => proto_cache::probe_or_search(vm, start, atom),
            None => Value::EMPTY,
        };
        if found.is_empty() {
            vm.proto_cache.last_absent = proto_cache::subject(shape.0, atom);
        }
        return found;
    }
    if shape == ShapeId::EMPTY {
        if kind_raw != ObjectKind::Ordinary as u64
            && creates_on_first_use(vm, vm.heap.header(id), atom)
        {
            return Value::EMPTY;
        }
        return match ObjectId::from_raw((word0 >> 32) as u32) {
            Some(start) => proto_cache::probe_or_search(vm, start, atom),
            None => Value::EMPTY,
        };
    }
    find_by_name_slow(vm, id, atom)
}

#[cold]
#[inline(never)]
fn find_by_name_slow(vm: &mut Vm, id: ObjectId, atom: Atom) -> Value {
    let header = vm.heap.header(id);
    let missing = match proto_cache::own_property(vm, id, header, atom) {
        proto_cache::Own::Found(proto_cache::Found::Data(value)) => return value,
        proto_cache::Own::Found(proto_cache::Found::Accessor(_)) | proto_cache::Own::Other => false,
        proto_cache::Own::Missing => true,
    };
    match header.proto {
        Some(start) if missing => proto_cache::probe_or_search(vm, start, atom),
        _ => Value::EMPTY,
    }
}
