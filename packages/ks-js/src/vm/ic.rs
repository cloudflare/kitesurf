// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.

use crate::compiler::bytecode::{IcKind, InlineCache, PicTable};
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::Vm;
use super::property;

pub(crate) use super::ic_cold::{get_elem_slow, get_global_ic, get_prop_ic, set_elem_slow, set_prop_ic};

pub(crate) fn is_length_atom(vm: &Vm, atom: crate::atom::Atom) -> bool {
    property::atom_text_is(vm, atom, "length")
}

pub(super) fn proto_epoch_matches(vm: &Vm, proto_raw: u32, expected: u32) -> bool {
    let bucket = proto_raw as usize & 15;
    vm.heap.shapes.proto_epoch(bucket) == expected
}

/// Direct-mapped side table entry for prototype method reads.
#[derive(Clone, Copy)]
pub(crate) struct ProtoCacheEntry {
    pub shape: u32,
    pub proto_raw: u32,
    pub atom: u32,
    pub epoch: u32,
    pub slot: u16,
    pub valid: bool,
}

impl ProtoCacheEntry {
    pub(crate) const EMPTY: Self = Self {
        shape: 0,
        proto_raw: 0,
        atom: 0,
        epoch: 0,
        slot: 0,
        valid: false,
    };
}

pub(crate) const PROTO_CACHE_LEN: usize = 128;

fn proto_cache_index(cache: InlineCache) -> usize {
    let mixed = cache.atom.as_u32()
        ^ cache.shape.0.rotate_left(7)
        ^ cache.slot_or_pic.wrapping_mul(0x9E37_79B1);
    (mixed as usize) & (PROTO_CACHE_LEN - 1)
}

fn resolve_proto_get(
    vm: &Vm,
    cache: InlineCache,
    proto: Option<ObjectId>,
) -> Option<(Value, Option<u16>)> {
    let proto_raw = cache.slot_or_pic;
    if !proto_epoch_matches(vm, proto_raw, cache.aux_meta()) {
        return None;
    }
    let proto_id = ObjectId::from_raw(proto_raw)?;
    if !proto_in_chain(vm, proto, proto_id) {
        return None;
    }
    let (proto_shape, proto_aux, inline_cap) = vm.heap.shape_aux_cap_of(proto_id);
    if proto_shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(proto_aux)?;
        let entry = dict.get(cache.atom)?;
        if entry.flags.is_accessor() {
            return None;
        }
        return Some((entry.value, None));
    }
    let slot = vm.heap.shapes.lookup(proto_shape, cache.atom)?;
    if slot.offset < u16::from(inline_cap) {
        return Some((
            vm.heap.inline_value(proto_id, slot.offset as u8),
            Some(slot.offset),
        ));
    }
    let values = vm.heap.overflows.get_raw(proto_aux)?;
    let value = values
        .get(usize::from(slot.offset - u16::from(inline_cap)))
        .copied()?;
    Some((value, None))
}

/// Resolves a cached `ProtoConst` read against `proto`, guarding the epoch.
#[inline(always)]
pub(crate) fn fast_proto_get(
    vm: &Vm,
    cache: InlineCache,
    proto: Option<ObjectId>,
) -> Option<Value> {
    resolve_proto_get(vm, cache, proto).map(|resolved| resolved.0)
}

#[inline]
pub(crate) fn proto_in_chain(vm: &Vm, start: Option<ObjectId>, target: ObjectId) -> bool {
    let mut current = start;
    let mut hops = 0u32;
    while let Some(id) = current {
        if id == target {
            return true;
        }
        current = vm.heap.proto_of(id);
        hops += 1;
        if hops > 64 {
            break;
        }
    }
    false
}

/// Raw pinned pointers used by the out-of-line cache-hit fast path.
#[derive(Clone, Copy)]
pub(crate) struct RawView {
    pub cells: *mut u64,
    pub pics: *const PicTable,
}

/// Applies a cached inline PIC property write without re-entering the IC.
#[inline(never)]
pub(crate) fn fast_pic_set(view: RawView, cache: InlineCache, id: ObjectId, value: Value) -> bool {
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
    if word3 & u64::from(FLAG_IS_PROTO) != 0 {
        return false;
    }
    // SAFETY: table_index < pics.len per verify_chunk and alloc_pic ordering.
    let table = unsafe { &*view.pics.add(table_index as usize) };
    let shape = shape_word as u32;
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
            _ => {}
        }
    }
    false
}

#[inline(always)]
fn view_cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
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
    if cache.slot_or_pic & 0x8000_0000 == 0 {
        return None;
    }
    let offset = (cache.slot_or_pic & 0x7FFF) as u16;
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
    let inline_cap = ((word3 >> 24) & 0xFF) as u16;
    if offset < inline_cap {
        return None;
    }
    let aux = (word1 >> 32) as u32;
    let values = vm.heap.overflows.get_raw(aux)?;
    values.get(usize::from(offset - inline_cap)).copied()
}

#[inline(never)]
fn view_array_length(view: RawView, vm: &Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let base = view_cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    unsafe {
        let shape_word = *view.cells.add(base as usize);
        if (shape_word as u32) != cache.shape.0 {
            return None;
        }
        let word3 = *view.cells.add((base + 3) as usize);
        if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
            return None;
        }
        let word1 = *view.cells.add((base + 1) as usize);
        let length =
            ElementsId::from_raw(word1 as u32).map_or(0, |elements| vm.heap.elements.len(elements));
        Some(Value::from_number(f64::from(length)))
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
    let proto_raw = (shape_word >> 32) as u32;
    let proto = ObjectId::from_raw(proto_raw);
    let index = proto_cache_index(cache);
    let entry = vm.proto_cache[index];
    if entry.valid
        && cache.slot_or_pic == proto_raw
        && entry.shape == cache.shape.0
        && entry.proto_raw == proto_raw
        && entry.atom == cache.atom.as_u32()
        && entry.epoch == cache.aux_meta()
        && proto_epoch_matches(vm, proto_raw, entry.epoch)
    {
        let proto_id = proto?;
        let slot_base = view_cell_base(proto_id) + 4 + u32::from(entry.slot);
        // SAFETY: the entry was published after resolving this inline slot on
        // the same prototype generation; the receiver's direct prototype is
        // that same live object and the slot stays inside its cell.
        let value = unsafe { Value::from_bits(*view.cells.add(slot_base as usize)) };
        return Some(value);
    }
    let (value, slot) = resolve_proto_get(vm, cache, proto)?;
    if let Some(offset) = slot
        && cache.slot_or_pic == proto_raw
    {
        vm.proto_cache[index] = ProtoCacheEntry {
            shape: cache.shape.0,
            proto_raw,
            atom: cache.atom.as_u32(),
            epoch: cache.aux_meta(),
            slot: offset,
            valid: true,
        };
    }
    Some(value)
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
                let proto_raw = entry.slot_or_target;
                if vm.heap.shapes.proto_epoch(proto_raw as usize & 15) != entry.aux >> 8 {
                    continue;
                }
                let Some(target) = ObjectId::from_raw(proto_raw) else {
                    continue;
                };
                if proto_in_chain(vm, proto, target) {
                    return Some(entry.cached_val);
                }
            }
            kind if kind == IcKind::ArrayLength as u32 => {
                if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 {
                    continue;
                }
                let length = ElementsId::from_raw(word1 as u32)
                    .map_or(0, |elements| vm.heap.elements.len(elements));
                return Some(Value::from_number(f64::from(length)));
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
        if kind == IcKind::Polymorphic as u32 {
            return view_pic_get(view, vm, cache, id);
        }
        if kind == IcKind::OwnOverflow as u32 {
            return view_own_overflow(view, vm, cache, id);
        }
        if kind == IcKind::ArrayLength as u32 {
            return view_array_length(view, vm, cache, id);
        }
        return None;
    }
    let id = obj.as_string()?;
    if kind == IcKind::StringLength as u32 {
        let length = vm.heap.strings.len(id);
        return Some(Value::from_number(f64::from(length)));
    }
    None
}

#[inline(always)]
pub(crate) fn element_value_to_index(vm: &Vm, key: Value) -> Option<u32> {
    if let Some(index) = key.as_i32() {
        return u32::try_from(index).ok();
    }
    if key.is_f64() {
        let number = key.as_f64_unchecked();
        if number.is_finite() && number >= 0.0 && number.fract() == 0.0 && number <= u32::MAX as f64
        {
            return Some(number as u32);
        }
    }
    let _ = (key, vm);
    None
}
