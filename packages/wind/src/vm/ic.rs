// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.

use crate::atom::Atom;
use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry, PicTable};
use crate::heap::{FLAG_CLEAN, FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::platform::math;
use crate::value::{ElementsId, ObjectId, OverflowId, ShapeId, Value};

use super::Vm;
use super::prop_policy::{
    allows_fast_transition_raw, creates_on_first_use, is_global, is_kind_computed_atom,
};
use super::property::write_own_slot;

mod accessors;
mod index_cache;
mod mega;
mod proto_cache;
#[cfg(test)]
mod addition_tests;
#[cfg(test)]
mod length_tests;
#[cfg(test)]
mod tests;

use accessors::{eval_accessor_fast, eval_own_pic, eval_proto_pic};
pub(crate) use accessors::{
    Entered, OWN_ACCESSOR_PAIR_BIT, PicGetAccessor, PicSetAccessor, cached_getter, cached_setter,
    pic_accessor_slot, pic_get_accessor, pic_set_accessor, probe_shape_getter, record_shape_getter,
    store_accessor_slot,
};
pub(super) use accessors::{fast_native_getter_tag, typed_length_fill};
use accessors::{pic_typed_length, view_elsewhere};
pub(crate) use index_cache::{inherits_no_index, inherits_no_index_at, inherits_no_index_push};
pub(super) use proto_cache::NO_HOLDER;
pub(crate) use proto_cache::{
    Found, GETTER_SLOTS, NATIVE_AB_BYTE_LENGTH, NATIVE_DV_BYTE_LENGTH, NATIVE_MAP_SIZE,
    NATIVE_SET_SIZE, ProtoCache, accessor as proto_accessor, accessor_target_at,
    accessor_target_ordinary, describe, ensure_clean_add_proto, find, inherited,
    is_absent_in_shape, lookup, note_getter_miss, place, place_inline, probe_has_on_proto,
    probe_or_search, probe_ordinary_getter_set, probe_place, record_accessor, watch,
};
pub(super) use super::ic_cold::{get_elem_by_name, set_elem_by_name};
pub(crate) use super::ic_cold::{get_elem_slow, get_prop_ic, read_prop_ic, set_elem_slow, set_prop_ic};

/// Raw pinned pointers used by the out-of-line cache-hit fast path.
#[derive(Clone, Copy)]
pub(crate) struct RawView {
    pub cells: *mut u64,
    pub pics: *const PicTable,
}

/// Whether a site found a property of the object itself. The cells of two objects with one shape
/// can differ in size, so neither kind says on which side of the end of the cell the value is.
#[inline(always)]
pub(super) fn is_own(aux: u32) -> bool {
    let kind = aux & 0xFF;
    kind == IcKind::OwnInline as u32 || kind == IcKind::OwnOverflow as u32
}

/// Whether a site can have found an accessor, so the miss path has to ask for one.
#[inline(always)]
pub(crate) fn may_have_accessor(aux: u32) -> bool {
    let kind = aux & 0xFF;
    kind == IcKind::Accessor as u32
        || kind == IcKind::Polymorphic as u32
        || kind == IcKind::Megamorphic as u32
}

/// No property has the value `EMPTY`, so it can stand for `None` when a function returns. An
/// `Option<Value>` does not fit in the one result of a Wasm function and would go through memory.
#[inline(always)]
pub(super) fn answer(value: Value) -> Option<Value> {
    (!value.is_empty()).then_some(value)
}

#[inline(always)]
#[allow(
    unsafe_code,
    reason = "reads live object header word through raw cells pointer"
)]
pub(super) fn header_word(cells: *mut u64, id: ObjectId, word: u32) -> u64 {
    debug_assert!(word < 4);
    // SAFETY: `id` is a live object whose 4-word header fits in `cells` (`trim_pages` drops
    // only trailing free pages), `word < 4`, and no `cells` reallocation ran since capture.
    unsafe { *cells.add((view_cell_base(id) + word) as usize) }
}

/// Reads property number `slot` of an object with a shape that has it. `word3` is the last word
/// of its header, which says how many properties are in the cell.
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "reads bounds-checked own property slot through raw cells pointer"
)]
pub(super) fn own_value(vm: &Vm, cells: *mut u64, id: ObjectId, word3: u64, slot: u32) -> Value {
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    if slot >= inline_cap {
        let Some(buffer) = OverflowId::from_raw((header_word(cells, id, 1) >> 32) as u32) else {
            return Value::EMPTY;
        };
        return vm.heap.outside_value_at(buffer, slot - inline_cap);
    }
    let word_index = view_cell_base(id) + 4 + slot;
    // SAFETY: `id` is live (`trim_pages` keeps its page), no `cells` reallocation ran since
    // capture, and `slot < inline_cap` bounds `4 + slot` within the cell's fixed slab class.
    Value::from_bits(unsafe { *cells.add(word_index as usize) })
}

/// Whether the fast path may write to an object with this last header word. The caches depend on
/// a prototype, and the collector has to hear of the first write to an old object.
#[inline(always)]
fn admits_write(vm: &mut Vm, cells: &mut *mut u64, id: ObjectId, word3: u64) -> bool {
    if word3 & u64::from(FLAG_IS_PROTO | FLAG_CLEAN) == 0 {
        return true;
    }
    if !vm.heap.admit_write(id) {
        return false;
    }
    *cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    true
}

/// Overwrites property number `slot` of an object with a shape that has it. All overwrites of
/// the fast path end here, in the cell or outside, after `admits_write` has allowed them.
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "writes bounds-checked own property slot through raw cells pointer"
)]
fn store_own(
    vm: &mut Vm,
    cells: *mut u64,
    id: ObjectId,
    word3: u64,
    slot: u32,
    value: Value,
) -> bool {
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    if slot >= inline_cap {
        let Some(buffer) = OverflowId::from_raw((header_word(cells, id, 1) >> 32) as u32) else {
            return false;
        };
        return vm.heap.set_outside_at(buffer, slot - inline_cap, value);
    }
    let word_index = view_cell_base(id) + 4 + slot;
    // SAFETY: `id` is live, `admits_write` refreshed `cells` and notified the write barrier,
    // and `slot < inline_cap` bounds `4 + slot` within the cell's fixed slab class.
    unsafe { *cells.add(word_index as usize) = value.to_bits() };
    true
}

#[inline(always)]
pub(super) fn leaf_get_prop(vm: &Vm, ic: &InlineCache, pics: &[PicTable], obj: Value) -> Value {
    let Some(id) = obj.as_object() else {
        return Value::EMPTY;
    };
    let cells = vm.heap.cells.as_ptr() as *mut u64;
    let slot_aux = ic.slot_aux;
    let aux = slot_aux as u32;
    let kind = aux & 0xFF;
    if is_own(aux) {
        return view_own_id(vm, cells, ic.shape, slot_aux, id);
    }
    if kind == IcKind::ArrayLength as u32 {
        let shape_word = header_word(cells, id, 0);
        if (shape_word as u32) != ic.shape.0 || ic.shape == ShapeId::DICT {
            return Value::EMPTY;
        }
        let word3 = header_word(cells, id, 3);
        if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
            return Value::EMPTY;
        }
        let len = match ElementsId::from_raw(header_word(cells, id, 1) as u32) {
            Some(elements) => vm.heap.elements.len(elements),
            None => 0,
        };
        return Value::from_u32(len);
    }
    leaf_get_prop_other(vm, cells, ic, pics, id, slot_aux)
}

#[inline(never)]
fn leaf_get_prop_other(
    vm: &Vm,
    cells: *mut u64,
    ic: &InlineCache,
    pics: &[PicTable],
    id: ObjectId,
    slot_aux: u64,
) -> Value {
    let aux = slot_aux as u32;
    let kind = aux & 0xFF;
    if kind == IcKind::ProtoConst as u32 {
        let shape_word = header_word(cells, id, 0);
        if (shape_word as u32) != ic.shape.0 {
            return Value::EMPTY;
        }
        let Some(proto) = ObjectId::from_raw((shape_word >> 32) as u32) else {
            return Value::EMPTY;
        };
        if header_word(cells, proto, 0) as u32 != (slot_aux >> 32) as u32 {
            return Value::EMPTY;
        }
        let word3 = header_word(cells, proto, 3);
        return own_value(vm, cells, proto, word3, aux >> 8);
    }
    if kind != IcKind::Polymorphic as u32 {
        return Value::EMPTY;
    }
    let Some(table) = pics.get(((slot_aux >> 32) as u32) as usize) else {
        return Value::EMPTY;
    };
    let shape_word = header_word(cells, id, 0);
    let shape = shape_word as u32;
    let e0 = table.shape_aux[0];
    if e0 as u32 == shape {
        let e_aux = (e0 >> 32) as u32;
        if is_own(e_aux) {
            let word3 = header_word(cells, id, 3);
            return own_value(vm, cells, id, word3, table.slot_or_target[0] & 0x7FFF);
        }
    }
    let e1 = table.shape_aux[1];
    if e1 == PicEntry::EMPTY_SHAPE_AUX {
        return Value::EMPTY;
    }
    if e1 as u32 == shape {
        let e_aux = (e1 >> 32) as u32;
        if is_own(e_aux) {
            let word3 = header_word(cells, id, 3);
            return own_value(vm, cells, id, word3, table.slot_or_target[1] & 0x7FFF);
        }
    }
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    for index in 0..table.shape_aux.len() {
        let shape_aux = table.shape_aux[index];
        if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
        if shape_aux as u32 != shape {
            continue;
        }
        let e_aux = (shape_aux >> 32) as u32;
        let e_kind = e_aux & 0xFF;
        if is_own(e_aux) {
            let word3 = header_word(cells, id, 3);
            return own_value(vm, cells, id, word3, table.slot_or_target[index] & 0x7FFF);
        }
        if e_kind == IcKind::ArrayLength as u32 {
            let word3 = header_word(cells, id, 3);
            if shape != ShapeId::DICT.0 && ((word3 >> 16) & 0xFF) == ObjectKind::Array as u64 {
                let len = match ElementsId::from_raw(header_word(cells, id, 1) as u32) {
                    Some(elements) => vm.heap.elements.len(elements),
                    None => 0,
                };
                return Value::from_u32(len);
            }
            return Value::EMPTY;
        }
        if e_kind == IcKind::ProtoConst as u32 {
            let Some(proto) = proto else {
                return Value::EMPTY;
            };
            let holder = table.slot_or_target[index];
            if holder != proto_cache::NO_HOLDER.0 && header_word(cells, proto, 0) as u32 == holder {
                let word3 = header_word(cells, proto, 3);
                return own_value(vm, cells, proto, word3, e_aux >> 8);
            }
            return Value::EMPTY;
        }
        return Value::EMPTY;
    }
    Value::EMPTY
}

#[inline(always)]
pub(super) fn leaf_find_writable_own(
    vm: &Vm,
    ic: &InlineCache,
    pics: &[PicTable],
    target: Value,
) -> Option<(ObjectId, ShapeId, u32)> {
    let id = target.as_object()?;
    let cells = vm.heap.cells.as_ptr() as *mut u64;
    let shape = header_word(cells, id, 0) as u32;
    let slot_aux = ic.slot_aux;
    let aux = slot_aux as u32;
    if is_own(aux) {
        if aux & (1 << 8) != 0 && shape == ic.shape.0 {
            return Some((id, ic.shape, ((slot_aux >> 32) as u32) & 0x7FFF));
        }
        return None;
    }
    if (aux & 0xFF) == IcKind::Polymorphic as u32 {
        return leaf_find_writable_pic(ic, pics, id, shape);
    }
    None
}

#[inline(never)]
fn leaf_find_writable_pic(
    ic: &InlineCache,
    pics: &[PicTable],
    id: ObjectId,
    shape: u32,
) -> Option<(ObjectId, ShapeId, u32)> {
    let table = pics.get(((ic.slot_aux >> 32) as u32) as usize)?;
    for index in 0..table.shape_aux.len() {
        let shape_aux = table.shape_aux[index];
        if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
        if shape_aux as u32 != shape {
            continue;
        }
        let e_aux = (shape_aux >> 32) as u32;
        if is_own(e_aux) && (e_aux >> 8) & 1 != 0 {
            return Some((id, ShapeId(shape), table.slot_or_target[index] & 0x7FFF));
        }
        return None;
    }
    None
}

#[inline(always)]
pub(super) fn leaf_store_own(
    vm: &mut Vm,
    id: ObjectId,
    expected_shape: ShapeId,
    slot: u32,
    value: Value,
) -> bool {
    let mut cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    if header_word(cells, id, 0) as u32 != expected_shape.0 {
        return false;
    }
    let word3 = header_word(cells, id, 3);
    if word3 & u64::from(FLAG_IS_PROTO) != 0 {
        return false;
    }
    admits_write(vm, &mut cells, id, word3) && store_own(vm, cells, id, word3, slot, value)
}

/// Extracts one matching PIC entry so the chunk borrow ends before the VM is mutated.
/// Out-of-range table indices return `None`, leaving the caller to fall back to the slow path.
#[inline(always)]
fn next_pic_match(
    vm: &Vm,
    pic_index: u32,
    shape: u32,
    mut index: usize,
) -> Option<(usize, u64, u32)> {
    let table = super::dispatch_cold::active_chunk_body(vm)
        .pics
        .get(pic_index as usize)?;
    while index < table.shape_aux.len() {
        let shape_aux = table.shape_aux[index];
        if shape_aux as u32 == shape {
            return Some((index, shape_aux, table.slot_or_target[index]));
        }
        if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
            break;
        }
        index += 1;
    }
    None
}

/// Applies a cached inline PIC property write without re-entering the IC.
#[inline(never)]
#[allow(
    unsafe_code,
    reason = "writes inline transition shape and slot through reloaded cells pointer"
)]
pub(crate) fn fast_pic_set(
    vm: &mut Vm,
    cells: *mut u64,
    pic_index: u32,
    atom: Atom,
    id_and_defines: u32,
    value: Value,
) -> bool {
    let defines = id_and_defines >> 31 != 0;
    let Some(id) = ObjectId::from_raw(id_and_defines & 0x7FFF_FFFF) else {
        return false;
    };
    let (shape_word, word3) = (header_word(cells, id, 0), header_word(cells, id, 3));
    let mut cells = cells;
    if !admits_write(vm, &mut cells, id, word3) {
        return false;
    }
    let shape = shape_word as u32;
    let inline_cap = ((word3 >> 24) & 0xFF) as u32;
    let mut transition = None;
    let mut index = 0usize;
    while let Some((hit_index, shape_aux, slot_or_target)) =
        next_pic_match(vm, pic_index, shape, index)
    {
        index = hit_index + 1;
        let aux = (shape_aux >> 32) as u32;
        match aux & 0xFF {
            kind if is_own(kind) => {
                let slot = slot_or_target & 0x7FFF;
                if (aux >> 8) & 1 != 0 && store_own(vm, cells, id, word3, slot, value) {
                    return true;
                }
            }
            kind if kind == IcKind::TransitionInline as u32 => {
                let offset = aux >> 8;
                if offset <= 0xFF && offset < inline_cap {
                    transition = Some((offset, slot_or_target));
                    break;
                }
            }
            kind if kind == IcKind::TransitionOverflow as u32
                || kind == IcKind::Dictionary as u32 =>
            {
                // `set_elsewhere_pic` can move `vm.heap.cells`, so exit instead of looping.
                // Any later entry for this shape falls back to the slow path on `false`.
                return set_elsewhere_pic(vm, atom, shape_aux, slot_or_target, id, value, defines);
            }
            _ => {}
        }
    }
    let Some((offset, next_shape)) = transition else {
        return false;
    };
    debug_assert!(super::property_cold::atom_index(vm, atom).is_none());
    if word3 & u64::from(FLAG_EXTENSIBLE) == 0 {
        return false;
    }
    if ((word3 >> 16) & 0xFF) as u8 != ObjectKind::Ordinary as u8
        && !allows_fast_transition_raw(vm, word3, atom)
    {
        return false;
    }
    let proto_raw = (shape_word >> 32) as u32;
    if !defines
        && !vm.heap.shapes.is_clean_add_proto(proto_raw)
        && !may_add_miss(vm, proto_raw, atom)
    {
        return false;
    }
    let base = view_cell_base(id);
    let word_index = base + 4 + offset;
    let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    // SAFETY: `id` is live, `admits_write` ran the barrier, and `offset < inline_cap`
    // bounds the slot; `cells` is read from `vm.heap.cells` after `may_add_miss`.
    unsafe {
        *cells.add(base as usize) = (shape_word & 0xFFFF_FFFF_0000_0000) | u64::from(next_shape);
        *cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline(always)]
fn view_cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}

#[inline(always)]
#[allow(
    unsafe_code,
    reason = "reads header and writes inline transition slot through cells pointer"
)]
fn fast_transition_set(
    vm: &mut Vm,
    cells: *mut u64,
    ic_index: u8,
    slot_aux: u64,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let aux = slot_aux as u32;
    let slot_or_pic = (slot_aux >> 32) as u32;
    let offset = aux >> 8;
    let base = view_cell_base(id);
    let word_index = base + 4 + offset;
    let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
    // SAFETY: `id` is a live object whose 4-word header fits in `cells` (`trim_pages` drops
    // only trailing free pages), and no `cells` reallocation ran since `cells` was captured.
    let (word0, word3) = unsafe {
        let word0 = *cells.add(base as usize);
        if (word0 as u32) != shape.0 {
            return false;
        }
        let word3 = *cells.add((base + 3) as usize);
        (word0, word3)
    };
    let flags = word3 & u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO);
    if flags != u64::from(FLAG_EXTENSIBLE) || offset >= ((word3 >> 24) & 0xFF) as u32 {
        return false;
    }
    if ((word3 >> 16) & 0xFF) as u8 != ObjectKind::Ordinary as u8 {
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        debug_assert!(super::property_cold::atom_index(vm, atom).is_none());
        if !allows_fast_transition_raw(vm, word3, atom) {
            return false;
        }
    }
    let proto_raw = (word0 >> 32) as u32;
    let mut cells = cells;
    if !defines && !vm.heap.shapes.is_clean_add_proto(proto_raw) {
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        debug_assert!(super::property_cold::atom_index(vm, atom).is_none());
        if !may_add(vm, ObjectId::from_raw(proto_raw), atom) {
            return false;
        }
        cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    }
    if word3 & u64::from(FLAG_CLEAN) != 0 {
        vm.heap.record_write(id);
        cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    }
    // SAFETY: `id` is live, `offset < inline_cap`, and `cells` was reloaded after any call
    // (`may_add` or `record_write`) that could reallocate `vm.heap.cells`.
    unsafe {
        let next_shape = u64::from(slot_or_pic);
        *cells.add(base as usize) = (word0 & 0xFFFF_FFFF_0000_0000) | next_shape;
        *cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline(never)]
fn may_add_miss(vm: &mut Vm, proto_raw: u32, atom: Atom) -> bool {
    may_add(vm, ObjectId::from_raw(proto_raw), atom)
}

#[inline(always)]
pub(crate) fn may_add(vm: &mut Vm, proto: Option<ObjectId>, atom: crate::atom::Atom) -> bool {
    match proto {
        Some(proto) => proto_cache::inherited_allows_addition(vm, proto, atom),
        None => true,
    }
}

#[inline(always)]
pub(super) fn fast_set_prop(
    vm: &mut Vm,
    view: RawView,
    ic_index: u8,
    slot_aux: u64,
    target: Value,
    value: Value,
    defines: bool,
) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let aux = slot_aux as u32;
    let kind = aux & 0xFF;
    if is_own(aux) {
        fast_own_set(vm, view.cells, ic_index, slot_aux, id, value)
    } else if kind == IcKind::TransitionInline as u32 {
        fast_transition_set(vm, view.cells, ic_index, slot_aux, id, value, defines)
    } else if kind == IcKind::Polymorphic as u32 {
        let pic_index = (slot_aux >> 32) as u32;
        debug_assert!(id.raw() < (1 << 31));
        let id_and_defines = id.raw() | (u32::from(defines) << 31);
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        fast_pic_set(vm, view.cells, pic_index, atom, id_and_defines, value)
    } else if kind == IcKind::TransitionOverflow as u32
        || kind == IcKind::Dictionary as u32
        || kind == IcKind::Megamorphic as u32
    {
        set_elsewhere_ic(vm, ic_index, id, value, defines)
    } else {
        false
    }
}

#[inline(never)]
fn set_elsewhere_ic(vm: &mut Vm, ic_index: u8, id: ObjectId, value: Value, defines: bool) -> bool {
    let cache = *super::dispatch_cold::active_ic(vm, ic_index);
    set_elsewhere(vm, cache, id, value, defines)
}

/// Handles polymorphic overflow, dictionary, and megamorphic writes out of `fast_pic_set`.
/// Outlining keeps `fast_pic_set` small while letting `set_elsewhere_ic` inline `add_outside`.
#[cold]
#[inline(never)]
fn set_elsewhere_pic(
    vm: &mut Vm,
    atom: Atom,
    shape_aux: u64,
    slot_or_target: u32,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let outside = InlineCache::with_fields(
        atom,
        ShapeId(shape_aux as u32),
        slot_or_target,
        (shape_aux >> 32) as u32,
    );
    set_elsewhere(vm, outside, id, value, defines)
}

/// Adds a property outside the cell of its object, or overwrites one by name.
/// Inlined into `set_elsewhere_ic` and `set_elsewhere_pic` so `cache` stays in registers.
#[inline(always)]
fn set_elsewhere(
    vm: &mut Vm,
    cache: InlineCache,
    id: ObjectId,
    value: Value,
    defines: bool,
) -> bool {
    let kind = cache.aux() & 0xFF;
    if kind == IcKind::TransitionOverflow as u32 {
        add_outside(vm, cache, id, value, defines)
    } else if kind == IcKind::Dictionary as u32 {
        !defines && overwrite_dictionary(vm, id, cache.atom, value)
    } else {
        // Only a site for a name that no kind of object treats differently has this bit.
        // A definition can also change what kind of property it is, so it stays out.
        let named = kind == IcKind::Megamorphic as u32 && cache.aux_meta() != 0;
        let can_add = cache.aux_meta() & 2 != 0;
        named && !defines && mega::write_by_name(vm, id, cache.atom, value, can_add)
    }
}

/// The new shape is stored last, when the value is already in its place.
/// Objects whose kind has rules of its own for new properties are left to the slow path.
#[inline(always)]
fn add_outside(vm: &mut Vm, cache: InlineCache, id: ObjectId, value: Value, defines: bool) -> bool {
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return false;
    };
    let flags = word3 as u16;
    let kind = ((word3 >> 16) & 0xFF) as u8;
    let checked = FLAG_EXTENSIBLE | FLAG_IS_PROTO;
    let plain = kind == ObjectKind::Ordinary as u8 || (kind == ObjectKind::Array as u8 && !defines);
    if (word0 as u32) != cache.shape.0 || flags & checked != FLAG_EXTENSIBLE || !plain {
        return false;
    }
    if !defines {
        let proto_raw = (word0 >> 32) as u32;
        if !vm.heap.shapes.is_clean_add_proto(proto_raw) && !may_add_miss(vm, proto_raw, cache.atom)
        {
            return false;
        }
    }
    let offset = cache.aux_meta() as u16;
    let inline_cap = ((word3 >> 24) & 0xFF) as u16;
    if let Some(index) = offset.checked_sub(inline_cap)
        && let Some(buffer) = crate::value::OverflowId::from_raw((word1 >> 32) as u32)
        && usize::from(index) < buffer.room()
    {
        if flags & FLAG_CLEAN != 0 {
            vm.heap.record_write(id);
        }
        if !vm.heap.set_outside_at(buffer, u32::from(index), value) {
            return false;
        }
        vm.heap.set_shape_admitted(id, ShapeId(cache.slot_or_pic()));
        return true;
    }
    if write_own_slot(vm, id, offset, value).is_err() {
        return false;
    }
    vm.heap.set_shape(id, ShapeId(cache.slot_or_pic()));
    true
}

/// Overwrites a writable data property of an ordinary dictionary. A prototype keeps its slow
/// path on a changed value so the epoch bumps, and the global object must sync its binding.
fn overwrite_dictionary(vm: &mut Vm, id: ObjectId, atom: crate::atom::Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.shape != ShapeId::DICT || is_global(vm, id) {
        return false;
    }
    if header.elements.is_some() && super::property_cold::atom_index(vm, atom).is_some() {
        return false;
    }
    let dicts = &mut vm.heap.dicts;
    let Some(place) = dicts
        .get_raw(header.aux)
        .and_then(|dict| dict.position(atom))
    else {
        return false;
    };
    if header.flags & FLAG_IS_PROTO != 0 {
        return dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.slots().get(place))
            .is_some_and(|entry| {
                entry.atom == atom
                    && !entry.flags.is_accessor()
                    && entry.flags.is_writable()
                    && entry.value.to_bits() == value.to_bits()
            });
    }
    let Some(mut dict) = dicts.get_raw_mut_storing_at(header.aux, place, value) else {
        return false;
    };
    let Some(entry) = dict.entry_mut(place) else {
        return false;
    };
    if entry.atom != atom || entry.flags.is_accessor() || !entry.flags.is_writable() {
        return false;
    }
    entry.value = value;
    true
}

#[inline(always)]
fn fast_own_set(
    vm: &mut Vm,
    cells: *mut u64,
    ic_index: u8,
    slot_aux: u64,
    id: ObjectId,
    value: Value,
) -> bool {
    let aux = slot_aux as u32;
    if aux & (1 << 8) == 0 {
        return false;
    }
    let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
    if header_word(cells, id, 0) as u32 != shape.0 {
        return false;
    }
    let (word3, slot) = (
        header_word(cells, id, 3),
        ((slot_aux >> 32) as u32) & 0x7FFF,
    );
    let mut cells = cells;
    admits_write(vm, &mut cells, id, word3) && store_own(vm, cells, id, word3, slot, value)
}

/// Reads a property that the site found in the object itself. Large objects keep most of their
/// state outside their cell, which costs three more loads here and no call.
#[inline(always)]
fn view_own_id(vm: &Vm, cells: *mut u64, shape: ShapeId, slot_aux: u64, id: ObjectId) -> Value {
    if header_word(cells, id, 0) as u32 != shape.0 {
        return Value::EMPTY;
    }
    let slot = ((slot_aux >> 32) as u32) & 0x7FFF;
    own_value(vm, cells, id, header_word(cells, id, 3), slot)
}

#[inline(always)]
pub(super) fn view_own(
    vm: &Vm,
    cells: *mut u64,
    shape: ShapeId,
    slot_aux: u64,
    obj: Value,
) -> Value {
    let Some(id) = obj.as_object() else {
        return Value::EMPTY;
    };
    view_own_id(vm, cells, shape, slot_aux, id)
}

/// Reads `obj[key]` from the last `for-in` step's slot hint without calling `get_elem_by_name`.
/// Returns `Value::EMPTY` on any miss so the general keyed lookup runs untouched.
#[inline(always)]
pub(super) fn view_for_in_hint(vm: &Vm, obj: Value, key: Value) -> Value {
    let Some(text) = key.as_string() else {
        return Value::EMPTY;
    };
    let hint_sk = vm.name_lists.hint_shape_key();
    if (hint_sk >> 32) as u32 != text.0 {
        return Value::EMPTY;
    }
    let Some(id) = obj.as_object() else {
        return Value::EMPTY;
    };
    let cells = vm.heap.cells.as_ptr() as *mut u64;
    if header_word(cells, id, 0) as u32 != hint_sk as u32 {
        return Value::EMPTY;
    }
    let Some(offset) = vm.name_lists.hint_offset_if_gc(vm.heap.gc_count() as u32) else {
        return Value::EMPTY;
    };
    if (header_word(cells, id, 1) as u32) != 0 {
        return Value::EMPTY;
    }
    let word3 = header_word(cells, id, 3);
    if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 {
        return Value::EMPTY;
    }
    own_value(vm, cells, id, word3, u32::from(offset))
}

#[inline(never)]
#[allow(
    unsafe_code,
    reason = "reads live array header words through raw cells pointer"
)]
fn view_array_length(cells: *mut u64, vm: &Vm, shape: ShapeId, id: ObjectId) -> Value {
    let base = view_cell_base(id);
    // SAFETY: `id` is a live object whose 4-word header fits in `cells`; `trim_pages` only
    // drops trailing free pages on full GC, and no allocation runs while `cells` is held.
    unsafe {
        let shape_word = *cells.add(base as usize);
        if (shape_word as u32) != shape.0 || shape == ShapeId::DICT {
            return Value::EMPTY;
        }
        let word3 = *cells.add((base + 3) as usize);
        if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
            return Value::EMPTY;
        }
        let word1 = *cells.add((base + 1) as usize);
        let length = match ElementsId::from_raw(word1 as u32) {
            Some(elements) => vm.heap.elements.len(elements),
            None => 0,
        };
        Value::from_u32(length)
    }
}

/// Reads a property of a dictionary object. `EMPTY` leaves the read to the general path.
#[inline(never)]
#[allow(
    unsafe_code,
    reason = "reads live dictionary header words through raw cells pointer"
)]
fn view_dictionary(vm: &mut Vm, cells: *mut u64, atom: Atom, id: ObjectId) -> Value {
    let base = view_cell_base(id);
    // SAFETY: `id` is a live object whose 4-word header fits in `cells` (`trim_pages` drops
    // only trailing free pages), and no `cells` reallocation runs before these three loads.
    let (word0, word1, word3) = unsafe {
        (
            *cells.add(base as usize),
            *cells.add(base as usize + 1),
            *cells.add(base as usize + 3),
        )
    };
    if word0 as u32 != ShapeId::DICT.0
        || !super::prop_policy::dict_cache_allows(((word3 >> 16) & 0xFF) as u8)
    {
        return Value::EMPTY;
    }
    let Some(dict) = vm.heap.dicts.get_raw((word1 >> 32) as u32) else {
        return Value::EMPTY;
    };
    if let Some(entry) = dict.get(atom) {
        if entry.flags.is_accessor() || entry.value.is_empty() {
            return Value::EMPTY;
        }
        return entry.value;
    }
    // A closure or boxed string creates some names on first use; the general path does that.
    if creates_on_first_use(vm, vm.heap.header(id), atom) {
        return Value::EMPTY;
    }
    // Not own: the shared table answers for the chain above, as `find_by_name` does.
    match ObjectId::from_raw((word0 >> 32) as u32) {
        Some(start) => proto_cache::inherited(vm, start, atom),
        None => Value::UNDEFINED,
    }
}

/// While the first prototype keeps the shape the site saw, the slot holds the current value,
/// so that needs neither an epoch nor a mark that would slow writes to the prototype.
#[inline(always)]
fn view_proto_get(
    cells: *mut u64,
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    id: ObjectId,
) -> Value {
    let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
    let shape_word = header_word(cells, id, 0);
    if (shape_word as u32) != shape.0 {
        return Value::EMPTY;
    }
    let Some(start) = ObjectId::from_raw((shape_word >> 32) as u32) else {
        return Value::EMPTY;
    };
    if header_word(cells, start, 0) as u32 == (slot_aux >> 32) as u32 {
        let word3 = header_word(cells, start, 3);
        return own_value(vm, cells, start, word3, (slot_aux as u32) >> 8);
    }
    let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
    proto_cache::inherited(vm, start, atom)
}

/// Checks the first two PIC slots for an own property without a loop or stack check.
/// Non-own entries and slots beyond the first two fall back to `view_pic_rest`.
#[inline(always)]
#[allow(
    unsafe_code,
    reason = "indexes verifier-bounded PIC table through raw pics pointer"
)]
fn view_pic_get(
    view: RawView,
    vm: &mut Vm,
    atom: Atom,
    table_index: u32,
    recv: Value,
    id: ObjectId,
) -> Value {
    let shape = header_word(view.cells, id, 0) as u32;
    let start_idx = 'scan: {
        // SAFETY: `table_index < pics.len()` per `verify_chunk` and `alloc_pic`; the active
        // frame pins `ChunkBody`, and `'scan` does not mutate `vm.chunks` or `body.pics`.
        let table = unsafe { &*view.pics.add(table_index as usize) };
        let e0 = table.shape_aux[0];
        let (slot_idx, shape_aux) = if e0 as u32 == shape {
            (0usize, e0)
        } else {
            let e1 = table.shape_aux[1];
            if e1 as u32 == shape {
                (1usize, e1)
            } else if e1 == PicEntry::EMPTY_SHAPE_AUX {
                return Value::EMPTY;
            } else {
                break 'scan 2usize;
            }
        };
        if is_own((shape_aux >> 32) as u32) {
            let word3 = header_word(view.cells, id, 3);
            let value = own_value(
                vm,
                view.cells,
                id,
                word3,
                table.slot_or_target[slot_idx] & 0x7FFF,
            );
            if !value.is_empty() {
                return value;
            }
        }
        slot_idx
    };
    view_pic_rest(vm, view.cells, table_index, atom, recv, start_idx)
}

/// Scans PIC slots from `start_idx` for a shape hit across own and inherited cache kinds.
/// Shared by `view_pic_rest` and `fast_method_object_rest` to avoid nested cold calls.
#[inline(always)]
fn view_pic_scan(
    vm: &mut Vm,
    cells: *mut u64,
    table_index: u32,
    atom: Atom,
    recv: Value,
    id: ObjectId,
    start_idx: usize,
) -> Value {
    let Some(table) = super::dispatch_cold::active_chunk_body(vm)
        .pics
        .get(table_index as usize)
    else {
        return Value::EMPTY;
    };
    let shape_word = header_word(cells, id, 0);
    let shape = shape_word as u32;
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    for index in start_idx..table.shape_aux.len() {
        let shape_aux = table.shape_aux[index];
        if shape_aux as u32 != shape {
            if shape_aux == PicEntry::EMPTY_SHAPE_AUX {
                break;
            }
            continue;
        }
        let aux = (shape_aux >> 32) as u32;
        match aux & 0xFF {
            kind if is_own(kind) => {
                let word3 = header_word(cells, id, 3);
                let value = own_value(vm, cells, id, word3, table.slot_or_target[index] & 0x7FFF);
                if !value.is_empty() {
                    return value;
                }
            }
            kind if kind == IcKind::ProtoConst as u32 => {
                let Some(proto) = proto else {
                    return Value::EMPTY;
                };
                let holder = table.slot_or_target[index];
                if holder != proto_cache::NO_HOLDER.0
                    && header_word(cells, proto, 0) as u32 == holder
                {
                    let proto_word3 = header_word(cells, proto, 3);
                    let value = own_value(vm, cells, proto, proto_word3, aux >> 8);
                    if !value.is_empty() {
                        return value;
                    }
                }
                return proto_cache::probe_or_search(vm, proto, atom);
            }
            kind if kind == IcKind::Dictionary as u32 => {
                return view_dictionary(vm, cells, atom, id);
            }
            kind if kind == IcKind::ArrayLength as u32 => {
                let word3 = header_word(cells, id, 3);
                if shape == ShapeId::DICT.0 || ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
                    continue;
                }
                let length = match ElementsId::from_raw(header_word(cells, id, 1) as u32) {
                    Some(elements) => vm.heap.elements.len(elements),
                    None => 0,
                };
                return Value::from_u32(length);
            }
            kind if kind == IcKind::TypedLength as u32 => {
                let value = pic_typed_length(vm, cells, aux, atom, id);
                if !value.is_empty() {
                    return value;
                }
            }
            kind if kind == IcKind::OwnAccessor as u32 => {
                let slot = table.slot_or_target[index];
                return eval_own_pic(
                    vm,
                    cells,
                    shape_word,
                    header_word(cells, id, 3),
                    atom,
                    recv,
                    id,
                    slot,
                    aux & OWN_ACCESSOR_PAIR_BIT != 0,
                );
            }
            kind if kind == IcKind::Accessor as u32 && aux > 0xFF => {
                let slot = table.slot_or_target[index];
                return eval_proto_pic(
                    vm,
                    cells,
                    shape_word,
                    header_word(cells, id, 3),
                    atom,
                    recv,
                    id,
                    slot,
                );
            }
            kind if kind == IcKind::Accessor as u32 && shape != ShapeId::DICT.0 => {
                return Value::EMPTY;
            }
            _ => {}
        }
    }
    Value::EMPTY
}

/// Scans PIC slots starting at `start_idx` for non-own cache kinds or slots beyond the first two.
/// Keeping the loop out of line avoids V8 loop stack checks and spills in `run_u32`.
#[inline(never)]
fn view_pic_rest(
    vm: &mut Vm,
    cells: *mut u64,
    table_index: u32,
    atom: Atom,
    recv: Value,
    start_idx: usize,
) -> Value {
    let Some(id) = recv.as_object() else {
        return Value::EMPTY;
    };
    view_pic_scan(vm, cells, table_index, atom, recv, id, start_idx)
}

#[inline(always)]
fn fast_get_object_rest(
    vm: &mut Vm,
    view: RawView,
    ic_index: u8,
    slot_aux: u64,
    kind: u32,
    recv: Value,
    id: ObjectId,
) -> Value {
    if is_own(kind) {
        let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
        return view_own_id(vm, view.cells, shape, slot_aux, id);
    }
    if kind == IcKind::ArrayLength as u32 {
        let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
        return view_array_length(view.cells, vm, shape, id);
    }
    if kind == IcKind::Polymorphic as u32 {
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        return view_pic_get(view, vm, atom, (slot_aux >> 32) as u32, recv, id);
    }
    match kind {
        k if k == IcKind::Dictionary as u32 => {
            let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
            view_dictionary(vm, view.cells, atom, id)
        }
        k if k == IcKind::OwnAccessor as u32
            || (k == IcKind::Accessor as u32 && (slot_aux as u32) > 0xFF) =>
        {
            eval_accessor_fast(vm, view.cells, ic_index, slot_aux, recv)
        }
        k if k == IcKind::Megamorphic as u32 || k == IcKind::TypedLength as u32 => {
            view_elsewhere(vm, view.cells, ic_index, slot_aux as u32, id)
        }
        _ => Value::EMPTY,
    }
}

#[inline(always)]
fn fast_get_primitive_rest(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    kind: u32,
    obj: Value,
) -> Value {
    let member_kind = if let Some(id) = obj.as_string() {
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        if atom == Atom::LENGTH && kind != IcKind::Uninitialized as u32 {
            return Value::from_u32(vm.heap.strings.len(id));
        }
        IcKind::StringMember as u32
    } else if obj.is_number() {
        IcKind::NumberMember as u32
    } else {
        return Value::EMPTY;
    };
    if kind == member_kind && slot_aux as u32 > 0xFF {
        let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
        if vm.heap.shapes.global_proto_epoch_u32() != shape.0 {
            return Value::EMPTY;
        }
        return ObjectId::from_raw((slot_aux >> 32) as u32)
            .map_or(Value::EMPTY, Value::from_object);
    }
    let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
    primitive_member_slow(vm, atom, kind, member_kind)
}

/// Looks up a member of a string or number that the cached shortcut did not answer.
#[cold]
#[inline(never)]
fn primitive_member_slow(vm: &mut Vm, atom: Atom, kind: u32, member_kind: u32) -> Value {
    let start = if member_kind == IcKind::StringMember as u32 {
        vm.intrinsics.string_proto
    } else {
        vm.intrinsics.number_proto
    };
    let Some(start) = start else {
        return Value::EMPTY;
    };
    let inherited = kind == member_kind
        || (kind != IcKind::Uninitialized as u32 && !is_kind_computed_atom(vm, atom));
    if inherited {
        proto_cache::inherited(vm, start, atom)
    } else {
        Value::EMPTY
    }
}

/// Resolves a cached property hit without touching the chunk IC slot.
#[inline(always)]
pub(crate) fn fast_get_other(
    vm: &mut Vm,
    view: RawView,
    ic_index: u8,
    slot_aux: u64,
    obj: Value,
) -> Value {
    let kind = (slot_aux as u32) & 0xFF;
    if let Some(id) = obj.as_object() {
        if kind == IcKind::ProtoConst as u32 {
            return view_proto_get(view.cells, vm, ic_index, slot_aux, id);
        }
        return fast_get_object_rest(vm, view, ic_index, slot_aux, kind, obj, id);
    }
    fast_get_primitive_rest(vm, ic_index, slot_aux, kind, obj)
}

#[derive(Clone, Copy)]
pub(crate) enum MethodHit {
    Direct(Value, u32),
    Callee(Value),
    ProtoMethod(ObjectId),
    Miss,
}

impl MethodHit {
    #[inline(always)]
    fn from_value(value: Value) -> Self {
        if value.is_empty() {
            Self::Miss
        } else {
            Self::Callee(value)
        }
    }
}

/// Handles rarer object IC kinds in `CallMethodIc` out of line so hot monomorphic checks stay
/// direct branches without eager `pics` loads or a jump table in `run_u32`.
#[inline(never)]
fn fast_method_object_rest(
    vm: &mut Vm,
    ic_index: u8,
    slot_aux: u64,
    recv: Value,
    id: ObjectId,
) -> Value {
    let kind = (slot_aux as u32) & 0xFF;
    let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
    if kind == IcKind::Polymorphic as u32 {
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        return view_pic_scan(vm, cells, (slot_aux >> 32) as u32, atom, recv, id, 0);
    }
    match kind {
        k if k == IcKind::Dictionary as u32 => {
            let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
            view_dictionary(vm, cells, atom, id)
        }
        k if k == IcKind::OwnAccessor as u32
            || (k == IcKind::Accessor as u32 && (slot_aux as u32) > 0xFF) =>
        {
            eval_accessor_fast(vm, cells, ic_index, slot_aux, recv)
        }
        k if k == IcKind::Megamorphic as u32 || k == IcKind::TypedLength as u32 => {
            view_elsewhere(vm, cells, ic_index, slot_aux as u32, id)
        }
        k if k == IcKind::ArrayLength as u32 => {
            let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
            view_array_length(cells, vm, shape, id)
        }
        _ => Value::EMPTY,
    }
}

#[inline(always)]
pub(crate) fn fast_method_get(vm: &mut Vm, ic_index: u8, slot_aux: u64, obj: Value) -> MethodHit {
    let kind = (slot_aux as u32) & 0xFF;
    if let Some(id) = obj.as_object() {
        if kind == IcKind::ProtoShortcut as u32 {
            let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
            let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            let word0 = header_word(cells, id, 0);
            let expected = u64::from(shape.0) | (((slot_aux >> 16) & 0xFFFF) << 32);
            if word0 == expected && vm.heap.shapes.proto_write_epoch() == (slot_aux >> 32) as u32 {
                return MethodHit::Direct(Value::EMPTY, ((slot_aux >> 8) & 0xFF) as u32);
            }
            return MethodHit::Miss;
        }
        if kind == IcKind::ProtoMethod as u32 {
            return MethodHit::ProtoMethod(id);
        }
        if kind == IcKind::ProtoConst as u32 {
            let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            return MethodHit::from_value(view_proto_get(cells, vm, ic_index, slot_aux, id));
        }
        if kind == IcKind::OwnShortcut as u32 {
            let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
            if id.raw() == shape.0 && vm.heap.shapes.proto_write_epoch() == (slot_aux >> 32) as u32
            {
                return MethodHit::Direct(Value::EMPTY, ((slot_aux >> 8) & 0xFF) as u32);
            }
            return MethodHit::Miss;
        }
        if is_own(kind) {
            let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
            let cells = vm.heap.cells.as_mut_ptr() as *mut u64;
            return MethodHit::from_value(view_own_id(vm, cells, shape, slot_aux, id));
        }
        return MethodHit::from_value(fast_method_object_rest(vm, ic_index, slot_aux, obj, id));
    }
    let member_kind = if let Some(id) = obj.as_string() {
        let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
        if atom == Atom::LENGTH && kind != IcKind::Uninitialized as u32 {
            return MethodHit::Callee(Value::from_u32(vm.heap.strings.len(id)));
        }
        IcKind::StringMember as u32
    } else if obj.is_number() {
        IcKind::NumberMember as u32
    } else {
        return MethodHit::Miss;
    };
    if kind == member_kind && slot_aux as u32 > 0xFF {
        let shape = super::dispatch_cold::active_ic(vm, ic_index).shape;
        if vm.heap.shapes.global_proto_epoch_u32() != shape.0 {
            return MethodHit::Miss;
        }
        let Some(id) = ObjectId::from_raw((slot_aux >> 32) as u32) else {
            return MethodHit::Miss;
        };
        let callee = Value::from_object(id);
        let sc = ((slot_aux >> 16) & 0xFF) as u32;
        return if sc >= 2 && sc != super::call::SHORTCUT_FN_CALL {
            MethodHit::Direct(callee, sc)
        } else {
            MethodHit::Callee(callee)
        };
    }
    let atom = super::dispatch_cold::active_ic(vm, ic_index).atom;
    MethodHit::from_value(primitive_member_slow(vm, atom, kind, member_kind))
}

#[inline(always)]
pub(crate) fn element_value_to_index(vm: &Vm, key: Value) -> Option<u32> {
    if let Some(index) = key.as_i32() {
        return u32::try_from(index).ok();
    }
    if key.is_f64() {
        let number = key.as_f64_unchecked();
        if (0.0..f64::from(u32::MAX)).contains(&number) && math::fract(number) == 0.0 {
            return Some(number as u32);
        }
    }
    let _ = (key, vm);
    None
}
