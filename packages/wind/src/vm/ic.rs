// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.

use crate::atom::Atom;
use crate::compiler::bytecode::{IcKind, InlineCache, PicTable};
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::dispatch_cold::Pin;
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

/// Direct-mapped side table entry for non-inline prototype property reads.
#[derive(Clone, Copy)]
pub(crate) struct ProtoCacheEntry {
    pub shape: u32,
    pub proto_raw: u32,
    pub atom: u32,
    pub epoch: u32,
    pub cached_val: Value,
    pub valid: bool,
}

impl ProtoCacheEntry {
    pub(crate) const EMPTY: Self = Self {
        shape: 0,
        proto_raw: 0,
        atom: 0,
        epoch: 0,
        cached_val: Value::UNDEFINED,
        valid: false,
    };
}

pub(crate) const PROTO_CACHE_LEN: usize = 32;
/// Prototype object ids fit in the low 28 bits of `InlineCache::slot_or_pic`.
pub(crate) const PROTO_RAW_MASK: u32 = 0x0FFF_FFFF;
/// Slot nibble meaning the prototype property is not in an inline slot.
pub(crate) const PROTO_SLOT_NONE: u16 = 0x000F;

/// Packs a prototype target and its inline slot nibble into `slot_or_pic`.
#[inline]
pub(crate) fn pack_proto_target(proto_raw: u32, slot: Option<u16>) -> u32 {
    let nibble = match slot {
        Some(offset) if offset < 8 => u32::from(offset),
        _ => u32::from(PROTO_SLOT_NONE),
    };
    (proto_raw & PROTO_RAW_MASK) | (nibble << 28)
}

fn proto_cache_index(cache: InlineCache) -> usize {
    let mixed = cache.atom.as_u32()
        ^ cache.shape.0.rotate_left(7)
        ^ cache.slot_or_pic.wrapping_mul(0x9E37_79B1);
    (mixed as usize) & (PROTO_CACHE_LEN - 1)
}

fn resolve_proto_get(vm: &mut Vm, cache: InlineCache, proto: Option<ObjectId>) -> Option<Value> {
    let proto_raw = cache.slot_or_pic & PROTO_RAW_MASK;
    if !proto_epoch_matches(vm, proto_raw, cache.aux_meta()) {
        return None;
    }
    let proto_id = ObjectId::from_raw(proto_raw)?;
    if !proto_owner_matches(vm, proto, proto_id, cache.atom) {
        return None;
    }
    let index = proto_cache_index(cache);
    let cached = vm.proto_cache[index];
    if cached.valid
        && cached.shape == cache.shape.0
        && cached.proto_raw == proto_raw
        && cached.atom == cache.atom.as_u32()
        && cached.epoch == cache.aux_meta()
    {
        return Some(cached.cached_val);
    }
    let (proto_shape, proto_aux, inline_cap) = vm.heap.shape_aux_cap_of(proto_id);
    let value = if proto_shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(proto_aux)?;
        let entry = dict.get(cache.atom)?;
        if entry.flags.is_accessor() {
            return None;
        }
        entry.value
    } else {
        let slot = vm.heap.shapes.lookup(proto_shape, cache.atom)?;
        if slot.offset < u16::from(inline_cap) {
            vm.heap.inline_value(proto_id, slot.offset as u8)
        } else {
            let values = vm.heap.overflows.get_raw(proto_aux)?;
            values
                .get(usize::from(slot.offset - u16::from(inline_cap)))
                .copied()?
        }
    };
    vm.proto_cache[index] = ProtoCacheEntry {
        shape: cache.shape.0,
        proto_raw,
        atom: cache.atom.as_u32(),
        epoch: cache.aux_meta(),
        cached_val: value,
        valid: true,
    };
    Some(value)
}

/// Resolves a cached `ProtoConst` read against `proto`, guarding the epoch.
#[inline(always)]
pub(crate) fn fast_proto_get(
    vm: &mut Vm,
    cache: InlineCache,
    proto: Option<ObjectId>,
) -> Option<Value> {
    resolve_proto_get(vm, cache, proto)
}

#[inline]
fn proto_has_own(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    let header = vm.heap.header(id);
    if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) {
        return true;
    }
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|dict| dict.get(atom).is_some());
    }
    vm.heap.shapes.lookup(header.shape, atom).is_some()
}

/// Returns `true` when `target` is the first prototype owning `atom` from `start`.
#[inline(always)]
pub(crate) fn proto_owner_matches(
    vm: &Vm,
    start: Option<ObjectId>,
    target: ObjectId,
    atom: Atom,
) -> bool {
    let mut current = start;
    let mut hops = 0u32;
    while let Some(id) = current {
        if id == target {
            return true;
        }
        if proto_has_own(vm, id, atom) {
            return false;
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

#[inline(always)]
fn fast_transition_set(pin: &Pin, cache: InlineCache, id: ObjectId, value: Value) -> bool {
    let offset = cache.aux >> 8;
    let base = view_cell_base(id);
    let word_index = base + 4 + offset;
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; the shape check and inline_cap bound the slot inside the cell.
    unsafe {
        let word0 = *pin.cells.add(base as usize);
        if (word0 as u32) != cache.shape.0 {
            return false;
        }
        let word3 = *pin.cells.add((base + 3) as usize);
        let flags = word3 & u64::from(FLAG_EXTENSIBLE | FLAG_IS_PROTO);
        if flags != u64::from(FLAG_EXTENSIBLE) {
            return false;
        }
        if offset >= ((word3 >> 24) & 0xFF) as u32 {
            return false;
        }
        let next_shape = u64::from(cache.slot_or_pic);
        *pin.cells.add(base as usize) = (word0 & 0xFFFF_FFFF_0000_0000) | next_shape;
        *pin.cells.add(word_index as usize) = value.to_bits();
    }
    true
}

#[inline(always)]
pub(super) fn fast_set_prop(pin: &Pin, cache: InlineCache, target: Value, value: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let kind = cache.aux & 0xFF;
    if kind == IcKind::OwnInline as u32 {
        fast_own_inline_set(pin, cache, id, value)
    } else if kind == IcKind::TransitionInline as u32 {
        fast_transition_set(pin, cache, id, value)
    } else if kind == IcKind::Polymorphic as u32 {
        fast_pic_set(pin.raw(), cache, id, value)
    } else {
        false
    }
}

#[inline(always)]
fn fast_own_inline_set(pin: &Pin, cache: InlineCache, id: ObjectId, value: Value) -> bool {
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
        if word3 & u64::from(FLAG_IS_PROTO) != 0 {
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
    let direct_raw = (shape_word >> 32) as u32;
    let receiver_proto = ObjectId::from_raw(direct_raw);
    let packed = cache.slot_or_pic;
    let target_raw = packed & PROTO_RAW_MASK;
    let slot = (packed >> 28) as u16;
    if slot < 8
        && let Some(target) = ObjectId::from_raw(target_raw)
        && (target_raw == direct_raw || proto_owner_matches(vm, receiver_proto, target, cache.atom))
        && vm.heap.shapes.proto_epoch(target_raw as usize & 15) == cache.aux_meta()
    {
        let slot_base = view_cell_base(target) + 4 + u32::from(slot);
        // SAFETY: the packed slot was published for a live prototype at this
        // epoch and the target is reachable from the receiver chain.
        let value = unsafe { Value::from_bits(*view.cells.add(slot_base as usize)) };
        return Some(value);
    }
    resolve_proto_get(vm, cache, receiver_proto)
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
                if proto_owner_matches(vm, proto, target, cache.atom) {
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
        if kind == IcKind::ArrayLength as u32 {
            return view_array_length(view, vm, cache, id);
        }
        if kind == IcKind::Polymorphic as u32 {
            return view_pic_get(view, vm, cache, id);
        }
        if kind == IcKind::OwnOverflow as u32 {
            return view_own_overflow(view, vm, cache, id);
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
