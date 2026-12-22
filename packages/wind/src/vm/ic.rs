// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.

use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry, PicTable};
use crate::heap::{FLAG_CLEAN, FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::dispatch_cold::Pin;
use super::property::{typed_view, write_own_slot};
use super::Vm;

mod proto_cache;
#[cfg(test)]
mod addition_tests;
#[cfg(test)]
mod length_tests;
#[cfg(test)]
mod tests;

use proto_cache::Accessor;
pub(crate) use proto_cache::{
    Found, ProtoCache, answered_by_kind, describe, find, inherits_no_index, inherits_no_index_at,
    lookup, place, watch,
};
pub(crate) use super::ic_cold::{get_elem_slow, get_prop_ic, read_prop_ic, set_elem_slow, set_prop_ic};

/// Raw pinned pointers used by the out-of-line cache-hit fast path.
#[derive(Clone, Copy)]
pub(crate) struct RawView {
    pub cells: *mut u64,
    pub pics: *const PicTable,
}

/// Applies a cached inline PIC property write without re-entering the IC.
#[inline(never)]
pub(crate) fn fast_pic_set(
    vm: &mut Vm,
    view: RawView,
    cache: InlineCache,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let base = view_cell_base(id);
    let table_index = cache.slot_or_pic;
    // SAFETY: base..base+3 are inside cells; verify_chunk bounds the PIC index
    // and alloc_pic publishes a table before storing the polymorphic cache.
    let (shape_word, word3) = unsafe {
        (
            *view.cells.add(base as usize),
            *view.cells.add((base + 3) as usize),
        )
    };
    if word3 & u64::from(FLAG_IS_PROTO | FLAG_CLEAN) != 0 && !vm.heap.admit_write(id) {
        return false;
    }
    // SAFETY: table_index < pics.len per verify_chunk and alloc_pic ordering.
    let table = unsafe { &*view.pics.add(table_index as usize) };
    let shape = shape_word as u32;
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    for index in 0..usize::from(table.len) {
        let Some(entry) = table.entries.get(index) else {
            break;
        };
        if entry.shape.0 != shape {
            continue;
        }
        match entry.aux & 0xFF {
            kind if kind == IcKind::OwnInline as u32 => {
                if entry.slot_or_target & 0x8000_0000 != 0 || (entry.aux >> 8) & 1 == 0 {
                    continue;
                }
                let slot = entry.slot_or_target & 0x7FFF;
                let word_index = base + 4 + slot;
                if slot >= inline_cap {
                    continue;
                }
                // SAFETY: the shape matched and inline_cap bounds the slot.
                unsafe { *view.cells.add(word_index as usize) = value.to_bits() };
                return true;
            }
            kind if kind == IcKind::TransitionInline as u32 => {
                let offset = entry.aux >> 8;
                if offset > 0xFF || offset >= inline_cap {
                    continue;
                }
                if word3 & u64::from(FLAG_EXTENSIBLE) == 0 {
                    continue;
                }
                if !defines && !may_add(vm, proto, cache.atom) {
                    return false;
                }
                let word_index = base + 4 + offset;
                let next_shape = u64::from(entry.slot_or_target);
                // SAFETY: the shape matched and inline_cap bounds the slot.
                unsafe {
                    *view.cells.add(base as usize) =
                        (shape_word & 0xFFFF_FFFF_0000_0000) | next_shape;
                    *view.cells.add(word_index as usize) = value.to_bits();
                }
                return true;
            }
            _ => {
                let outside = InlineCache {
                    atom: cache.atom,
                    shape: entry.shape,
                    slot_or_pic: entry.slot_or_target,
                    aux: entry.aux,
                };
                if set_outside(vm, outside, id, value, defines) {
                    return true;
                }
            }
        }
    }
    false
}

#[inline(always)]
fn view_cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}

#[inline(always)]
fn fast_transition_set(
    vm: &mut Vm,
    pin: &Pin,
    cache: InlineCache,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let offset = cache.aux >> 8;
    let base = view_cell_base(id);
    let word_index = base + 4 + offset;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    let (word0, word3) = unsafe {
        let word0 = *pin.cells.add(base as usize);
        if (word0 as u32) != cache.shape.0 {
            return false;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        (word0, word3)
    };
    let flags = word3 & u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO);
    if flags != u64::from(FLAG_EXTENSIBLE) || offset >= ((word3 >> 24) & 0xFF) as u32 {
        return false;
    }
    let proto = ObjectId::from_raw((word0 >> 32) as u32);
    if !defines && !may_add(vm, proto, cache.atom) {
        return false;
    }
    if word3 & u64::from(FLAG_CLEAN) != 0 {
        vm.heap.record_write(id);
    }
    // SAFETY: the shape and inline capacity were checked above and may_add
    // never reallocates or moves the cell.
    unsafe {
        let next_shape = u64::from(cache.slot_or_pic);
        *pin.cells.add(base as usize) = (word0 & 0xFFFF_FFFF_0000_0000) | next_shape;
        *pin.cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline]
pub(super) fn may_add(vm: &mut Vm, proto: Option<ObjectId>, atom: crate::atom::Atom) -> bool {
    match proto {
        Some(proto) => proto_cache::inherited_allows_addition(vm, proto, atom),
        None => true,
    }
}

#[inline(always)]
pub(super) fn fast_set_prop(
    vm: &mut Vm,
    pin: &Pin,
    cache: InlineCache,
    target: Value,
    value: Value,
    defines: bool,
) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let kind = cache.aux & 0xFF;
    if kind == IcKind::OwnInline as u32 {
        fast_own_inline_set(vm, pin, cache, id, value)
    } else if kind == IcKind::TransitionInline as u32 {
        fast_transition_set(vm, pin, cache, id, value, defines)
    } else if kind == IcKind::Polymorphic as u32 {
        fast_pic_set(vm, pin.raw(), cache, id, value, defines)
    } else {
        set_outside(vm, cache, id, value, defines)
    }
}

/// Writes a property outside the cell of its object, as all after the eighth are. Large objects
/// keep most of their state there, and the slow path would look the name up every time.
#[inline(never)]
fn set_outside(vm: &mut Vm, cache: InlineCache, id: ObjectId, value: Value, defines: bool) -> bool {
    let kind = cache.aux & 0xFF;
    if kind == IcKind::OwnOverflow as u32 {
        cache.aux & (1 << 8) != 0 && overwrite_outside(vm, cache, id, value)
    } else if kind == IcKind::TransitionOverflow as u32 {
        add_outside(vm, cache, id, value, defines)
    } else {
        // Only a site for a name that no kind of object treats differently has this bit.
        // A definition can also change what kind of property it is, so it stays out.
        let named = kind == IcKind::Megamorphic as u32 && cache.aux_meta() != 0;
        named && !defines && overwrite_by_name(vm, id, cache.atom, value)
    }
}

/// The new shape is stored last, when the value is already in its place. Objects whose kind
/// has rules of its own for new properties are left to the slow path.
fn add_outside(vm: &mut Vm, cache: InlineCache, id: ObjectId, value: Value, defines: bool) -> bool {
    let header = vm.heap.header(id);
    let checked = FLAG_EXTENSIBLE | FLAG_IS_PROTO;
    let plain =
        header.kind == ObjectKind::Ordinary || (header.kind == ObjectKind::Array && !defines);
    if header.shape != cache.shape || header.flags & checked != FLAG_EXTENSIBLE || !plain {
        return false;
    }
    if !defines && !may_add(vm, header.proto, cache.atom) {
        return false;
    }
    if write_own_slot(vm, id, cache.aux_meta() as u16, value).is_err() {
        return false;
    }
    vm.heap.set_shape(id, ShapeId(cache.slot_or_pic));
    true
}

/// Overwrites an ordinary property at a site that has met too many shapes to remember them.
/// An assignment to the global object also has to reach the binding of that name.
fn overwrite_by_name(vm: &mut Vm, id: ObjectId, atom: crate::atom::Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.flags & FLAG_IS_PROTO != 0
        || vm.global_object == Some(id)
    {
        return false;
    }
    match place(vm, header.shape, atom) {
        Some(slot) if slot.flags.is_writable() && !slot.flags.is_accessor() => {
            write_own_slot(vm, id, slot.offset, value).is_ok()
        }
        _ => false,
    }
}

fn overwrite_outside(vm: &mut Vm, cache: InlineCache, id: ObjectId, value: Value) -> bool {
    let header = vm.heap.header(id);
    if header.shape != cache.shape || header.flags & FLAG_IS_PROTO != 0 {
        return false;
    }
    let index = (cache.slot_or_pic & 0x7FFF).checked_sub(u32::from(header.inline_cap));
    let values = vm.heap.overflows.get_raw_mut_same_bytes(header.aux);
    match index.zip(values) {
        Some((index, mut values)) if (index as usize) < values.len() => {
            values[index as usize] = value;
            true
        }
        _ => false,
    }
}

#[inline(always)]
fn fast_own_inline_set(
    vm: &mut Vm,
    pin: &Pin,
    cache: InlineCache,
    id: ObjectId,
    value: Value,
) -> bool {
    if cache.aux & (1 << 8) == 0 {
        return false;
    }
    let slot = cache.slot_or_pic & 0x7FFF;
    let base = view_cell_base(id);
    let word_index = base + 4 + slot;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let shape_word = *pin.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return false;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        if word3 & u64::from(FLAG_IS_PROTO | FLAG_CLEAN) != 0 && !vm.heap.admit_write(id) {
            return false;
        }
        if slot >= ((word3 >> 24) & 0xFF) as u32 {
            return false;
        }
        *pin.cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline]
fn view_own_inline(view: RawView, cache: InlineCache, id: ObjectId) -> Option<Value> {
    if cache.slot_or_pic & 0x8000_0000 != 0 {
        return None;
    }
    let slot = cache.slot_or_pic & 0x7FFF;
    let base = view_cell_base(id);
    let word_index = base + 4 + slot;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let shape_word = *view.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return None;
        }
        let word3 = *view.cells.add((base + 3) as usize);
        if slot >= ((word3 >> 24) & 0xFF) as u32 {
            return None;
        }
        Some(Value::from_bits(*view.cells.add(word_index as usize)))
    }
}

#[inline(never)]
fn view_own_overflow(view: RawView, vm: &Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let base = view_cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let (shape_word, word1, word3) = unsafe {
        (
            *view.cells.add(base as usize),
            *view.cells.add((base + 1) as usize),
            *view.cells.add((base + 3) as usize),
        )
    };
    if (shape_word as u32) != cache.shape.0 {
        return None;
    }
    // An object of this shape with a larger cell can have the property inside. Its index wraps
    // around then, and one comparison with the length rules out that case too.
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    let index = (cache.slot_or_pic & 0x7FFF).wrapping_sub(inline_cap);
    let values = vm.heap.overflows.get_raw((word1 >> 32) as u32)?;
    values.get(index as usize).copied()
}

#[inline(never)]
fn view_array_length(view: RawView, vm: &Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let base = view_cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    unsafe {
        let shape_word = *view.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 || cache.shape == ShapeId::DICT {
            return None;
        }
        let word3 = *view.cells.add((base + 3) as usize);
        if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
            return None;
        }
        let word1 = *view.cells.add((base + 1) as usize);
        let length =
            ElementsId::from_raw(word1 as u32).map_or(0, |elements| vm.heap.elements.len(elements));
        Some(Value::from_u32(length))
    }
}

/// Every typed array has its length in its view, wherever it inherits the `length` accessor
/// from. Callers have checked its shape, which would show a property of that name.
#[inline(never)]
fn typed_length(vm: &Vm, id: ObjectId) -> Option<Value> {
    let view = typed_view(vm, id)?;
    (view.kind != crate::realm::TYPED_DATA_VIEW).then(|| Value::from_u32(view.length))
}

/// Reads what the cell of the object says little about. One call for all of these keeps the
/// main loop small, which contains the function that calls this one.
#[inline(never)]
fn view_elsewhere(vm: &mut Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    match cache.kind() {
        IcKind::Dictionary if vm.heap.shape_of(id) == ShapeId::DICT => lookup(vm, id, cache.atom),
        IcKind::Megamorphic if cache.aux_meta() != 0 => lookup(vm, id, cache.atom),
        IcKind::TypedLength if vm.heap.shape_of(id) == cache.shape => typed_length(vm, id),
        _ => None,
    }
}

#[inline(always)]
fn view_proto_get(view: RawView, vm: &mut Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let base = view_cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let shape_word = unsafe { *view.cells.add(base as usize) };
    if (shape_word as u32) != cache.shape.0 {
        return None;
    }
    let start = ObjectId::from_raw((shape_word >> 32) as u32)?;
    let holder = ShapeId(cache.slot_or_pic);
    proto_cache::from_prototype(vm, start, cache.atom, holder, cache.aux_meta())
}

#[inline(always)]
fn view_pic_get(view: RawView, vm: &mut Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let base = view_cell_base(id);
    let table_index = cache.slot_or_pic;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; verify_chunk bounds the PIC index.
    let (shape_word, word1, word3) = unsafe {
        (
            *view.cells.add(base as usize),
            *view.cells.add((base + 1) as usize),
            *view.cells.add((base + 3) as usize),
        )
    };
    // SAFETY: table_index < pics.len per verify_chunk and alloc_pic ordering.
    let table = unsafe { &*view.pics.add(table_index as usize) };
    let shape = shape_word as u32;
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    let len = usize::from(table.len);
    for index in 0..len {
        let Some(entry) = table.entries.get(index) else {
            break;
        };
        if entry.shape.0 != shape {
            continue;
        }
        match entry.aux & 0xFF {
            kind if kind == IcKind::OwnInline as u32 => {
                if entry.slot_or_target & 0x8000_0000 != 0 {
                    continue;
                }
                let slot = entry.slot_or_target & 0x7FFF;
                let word_index = base + 4 + slot;
                if slot >= ((word3 >> 24) & 0xFF) as u32 {
                    continue;
                }
                // SAFETY: the shape matched and inline_cap bounds the slot.
                let bits = unsafe { *view.cells.add(word_index as usize) };
                return Some(Value::from_bits(bits));
            }
            kind if kind == IcKind::OwnOverflow as u32 => {
                if entry.slot_or_target & 0x8000_0000 == 0 {
                    continue;
                }
                let offset = (entry.slot_or_target & 0x7FFF) as u16;
                let inline_cap = ((word3 >> 24) & 0xFF) as u16;
                if offset < inline_cap {
                    continue;
                }
                let aux = (word1 >> 32) as u32;
                let Some(values) = vm.heap.overflows.get_raw(aux) else {
                    continue;
                };
                if let Some(value) = values.get(usize::from(offset - inline_cap)) {
                    return Some(*value);
                }
            }
            kind if kind == IcKind::ProtoConst as u32 => {
                let holder = ShapeId(entry.slot_or_target);
                let offset = entry.aux >> 8;
                return proto_cache::from_prototype(vm, proto?, cache.atom, holder, offset);
            }
            kind if kind == IcKind::Dictionary as u32 => return lookup(vm, id, cache.atom),
            kind if kind == IcKind::ArrayLength as u32 => {
                if shape == ShapeId::DICT.0 || ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
                    continue;
                }
                let length = ElementsId::from_raw(word1 as u32)
                    .map_or(0, |elements| vm.heap.elements.len(elements));
                return Some(Value::from_u32(length));
            }
            kind if kind == IcKind::TypedLength as u32 => {
                if let Some(length) = typed_length(vm, id) {
                    return Some(length);
                }
            }
            _ => {}
        }
    }
    None
}

/// Resolves a cached property hit without touching the chunk IC slot.
#[inline(always)]
pub(crate) fn fast_get_other(
    vm: &mut Vm,
    view: RawView,
    cache: InlineCache,
    obj: Value,
) -> Option<Value> {
    let kind = cache.aux & 0xFF;
    if let Some(id) = obj.as_object() {
        if kind == IcKind::ProtoConst as u32 {
            return view_proto_get(view, vm, cache, id);
        }
        if kind == IcKind::OwnInline as u32 {
            return view_own_inline(view, cache, id);
        }
        if kind == IcKind::ArrayLength as u32 {
            return view_array_length(view, vm, cache, id);
        }
        if kind == IcKind::Polymorphic as u32 {
            return view_pic_get(view, vm, cache, id);
        }
        if kind == IcKind::OwnOverflow as u32 {
            return view_own_overflow(view, vm, cache, id);
        }
        return view_elsewhere(vm, cache, id);
    }
    let id = obj.as_string()?;
    if kind == IcKind::StringLength as u32 || kind == IcKind::ArrayLength as u32 {
        return Some(Value::from_u32(vm.heap.strings.len(id)));
    }
    let start = vm.intrinsics.string_proto?;
    let inherited = kind == IcKind::StringMember as u32
        || (kind != IcKind::Uninitialized as u32 && !answered_by_kind(vm, cache.atom));
    if inherited {
        proto_cache::inherited(vm, start, cache.atom)
    } else {
        None
    }
}

/// Returns the accessor that `cache` promises for objects like this one. The chunk of the
/// running frame has to own the cache, because that is where its table is.
fn cached_accessor(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Accessor> {
    let kind = cache.kind();
    if !matches!(
        kind,
        IcKind::Accessor | IcKind::Polymorphic | IcKind::Megamorphic
    ) {
        return None;
    }
    let id = object.as_object()?;
    let shape = vm.heap.shape_of(id);
    let expected = match kind {
        IcKind::Accessor => cache.shape == shape,
        IcKind::Megamorphic => cache.aux_meta() != 0,
        _ => {
            let body = vm.chunks.get(vm.frames.last()?.chunk)?.as_resident()?;
            let table = body.pics.get(cache.slot_or_pic as usize)?;
            let promises = |entry: &PicEntry| {
                entry.shape == shape && entry.aux & 0xFF == IcKind::Accessor as u32
            };
            let len = usize::from(table.len);
            table.entries.iter().take(len).any(promises)
        }
    };
    if !expected {
        return None;
    }
    // `caller` and `arguments` of all functions share one function that throws, as getter and as
    // setter. The general path knows the functions for which it has to answer instead.
    proto_cache::accessor(vm, id, cache.atom, kind == IcKind::Megamorphic)
        .filter(|found| found.getter.to_bits() != found.setter.to_bits())
}

pub(crate) fn cached_getter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    cached_accessor(vm, cache, object).map(|accessor| accessor.getter)
}

/// An assignment to the global object can also change a binding outside of it. The general path
/// takes care of that, so it keeps all assignments to that object.
pub(crate) fn cached_setter(vm: &mut Vm, cache: InlineCache, object: Value) -> Option<Value> {
    if object.as_object() == vm.global_object {
        return None;
    }
    cached_accessor(vm, cache, object).map(|accessor| accessor.setter)
}

#[inline(always)]
pub(crate) fn element_value_to_index(vm: &Vm, key: Value) -> Option<u32> {
    if let Some(index) = key.as_i32() {
        return u32::try_from(index).ok();
    }
    if key.is_f64() {
        let number = key.as_f64_unchecked();
        if (0.0..f64::from(u32::MAX)).contains(&number) && number.fract() == 0.0 {
            return Some(number as u32);
        }
    }
    let _ = (key, vm);
    None
}
