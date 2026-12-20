// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Parameterized CacheIR-style inline caches for property, element, and global access.

use crate::compiler::bytecode::{IcKind, InlineCache, PicEntry, PicTable};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ElementsId, ObjectId, ShapeId, Value};

use super::{OpResult, Vm};
use super::{exception, property};

const OVERFLOW_BIT: u32 = 1 << 31;
const SLOT_MASK: u32 = !OVERFLOW_BIT;
const PIC_CAPACITY: usize = 8;

fn load_ic(vm: &Vm, chunk: ChunkId, index: usize) -> Option<InlineCache> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.ics.get(index).copied()
}

fn store_ic(vm: &mut Vm, chunk: ChunkId, index: usize, cache: InlineCache) {
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
        && let Some(slot) = body.ics.get_mut(index)
    {
        *slot = cache;
    }
}

fn load_pic(vm: &Vm, chunk: ChunkId, index: u32) -> Option<PicTable> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.pics.get(index as usize).cloned()
}

fn store_pic(vm: &mut Vm, chunk: ChunkId, index: u32, table: &PicTable) {
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
        && let Some(slot) = body.pics.get_mut(index as usize)
    {
        *slot = table.clone();
    }
}

fn alloc_pic(vm: &mut Vm, chunk: ChunkId, table: &PicTable) -> Option<u32> {
    let body = vm.chunks.get_mut(chunk)?.as_resident_mut()?;
    let index = body.pics.len() as u32;
    body.pics.push(table.clone());
    Some(index)
}

fn slot_offset(cache: &InlineCache) -> u16 {
    (cache.slot_or_pic & SLOT_MASK) as u16
}

fn overflow_slot(cache: &InlineCache) -> bool {
    cache.slot_or_pic & OVERFLOW_BIT != 0
}

fn pack_kind(kind: IcKind) -> u32 {
    kind as u32
}

fn entry_kind(entry: &PicEntry) -> IcKind {
    let raw = (entry.aux & 0xFF) as u8;
    match raw {
        1 => IcKind::OwnInline,
        2 => IcKind::OwnOverflow,
        3 => IcKind::ProtoConst,
        4 => IcKind::TransitionInline,
        5 => IcKind::ArrayLength,
        6 => IcKind::StringLength,
        7 => IcKind::HostDirect,
        8 => IcKind::Polymorphic,
        9 => IcKind::Megamorphic,
        _ => IcKind::Uninitialized,
    }
}

fn entry_meta(entry: &PicEntry) -> u32 {
    entry.aux >> 8
}

pub(crate) fn is_length_atom(vm: &Vm, atom: crate::atom::Atom) -> bool {
    property::atom_text_is(vm, atom, "length")
}

fn read_own_value(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    offset: u16,
    overflow: bool,
) -> Option<Value> {
    if !overflow {
        return Some(vm.heap.inline_value(id, offset as u8));
    }
    let inline = u16::from(header.inline_cap);
    if offset < inline {
        return None;
    }
    vm.heap
        .overflows
        .get_raw(header.aux)
        .and_then(|values| values.get((offset - inline) as usize).copied())
}

fn proto_epoch_matches(vm: &Vm, proto_raw: u32, expected: u32) -> bool {
    let bucket = proto_raw as usize & 15;
    vm.heap.shapes.proto_epoch(bucket) == expected
}

fn try_fast_get(vm: &Vm, cache: InlineCache, id: ObjectId, header: ObjHeader) -> Option<Value> {
    if cache.shape != header.shape {
        return None;
    }
    match cache.kind() {
        IcKind::OwnInline if !overflow_slot(&cache) => {
            Some(vm.heap.inline_value(id, slot_offset(&cache) as u8))
        }
        IcKind::ArrayLength if header.kind == ObjectKind::Array => Some(Value::from_number(
            f64::from(property::array_length(vm, id)),
        )),
        IcKind::ProtoConst => fast_proto_get(vm, cache, header.proto),
        _ => None,
    }
}

/// Resolves a cached `ProtoConst` read against `proto`, guarding the epoch.
#[inline]
pub(crate) fn fast_proto_get(
    vm: &Vm,
    cache: InlineCache,
    proto: Option<ObjectId>,
) -> Option<Value> {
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
        return Some(entry.value);
    }
    let slot = vm.heap.shapes.lookup(proto_shape, cache.atom)?;
    if slot.offset < u16::from(inline_cap) {
        return Some(vm.heap.inline_value(proto_id, slot.offset as u8));
    }
    let values = vm.heap.overflows.get_raw(proto_aux)?;
    values
        .get(usize::from(slot.offset - u16::from(inline_cap)))
        .copied()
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

/// Resolves a prototype own data property value from its raw object id.
fn resolve_proto_value(vm: &Vm, proto_raw: u32, atom: crate::atom::Atom) -> Option<Value> {
    let proto = ObjectId::from_raw(proto_raw)?;
    let (proto_shape, proto_aux, inline_cap) = vm.heap.shape_aux_cap_of(proto);
    if proto_shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(proto_aux)?;
        let entry = dict.get(atom)?;
        if entry.flags.is_accessor() {
            return None;
        }
        return Some(entry.value);
    }
    let slot = vm.heap.shapes.lookup(proto_shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    if slot.offset < u16::from(inline_cap) {
        return Some(vm.heap.inline_value(proto, slot.offset as u8));
    }
    vm.heap
        .overflows
        .get_raw(proto_aux)?
        .get(usize::from(slot.offset - u16::from(inline_cap)))
        .copied()
}

fn try_mono_get(vm: &Vm, cache: InlineCache, id: ObjectId, header: ObjHeader) -> Option<Value> {
    if cache.shape != header.shape {
        return None;
    }
    match cache.kind() {
        IcKind::OwnInline => let_read_inline(vm, id, cache),
        IcKind::OwnOverflow => {
            if !overflow_slot(&cache) {
                return None;
            }
            read_own_value(vm, id, header, slot_offset(&cache), true)
        }
        IcKind::ProtoConst => fast_proto_get(vm, cache, header.proto),
        IcKind::ArrayLength => {
            if header.kind == ObjectKind::Array {
                Some(Value::from_number(f64::from(property::array_length(
                    vm, id,
                ))))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn let_read_inline(vm: &Vm, id: ObjectId, cache: InlineCache) -> Option<Value> {
    let offset = slot_offset(&cache);
    if overflow_slot(&cache) {
        return None;
    }
    Some(vm.heap.inline_value(id, offset as u8))
}

fn try_pic_get(vm: &Vm, table: &PicTable, id: ObjectId, header: ObjHeader) -> Option<Value> {
    for index in 0..usize::from(table.len) {
        let entry = table.entries[index];
        if entry.shape != header.shape {
            continue;
        }
        match entry_kind(&entry) {
            IcKind::OwnInline => {
                if let Some(value) = vm
                    .heap
                    .get_inline(id, (entry.slot_or_target & SLOT_MASK) as u8)
                {
                    return Some(value);
                }
            }
            IcKind::OwnOverflow => {
                let offset = (entry.slot_or_target & SLOT_MASK) as u16;
                if let Some(value) = read_own_value(vm, id, header, offset, true) {
                    return Some(value);
                }
            }
            IcKind::ProtoConst => {
                let proto_raw = entry.slot_or_target;
                if !proto_epoch_matches(vm, proto_raw, entry_meta(&entry)) {
                    continue;
                }
                let Some(proto) = ObjectId::from_raw(proto_raw) else {
                    continue;
                };
                if proto_in_chain(vm, header.proto, proto) {
                    return Some(entry.cached_val);
                }
            }
            IcKind::ArrayLength if header.kind == ObjectKind::Array => {
                return Some(Value::from_number(f64::from(property::array_length(
                    vm, id,
                ))));
            }
            _ => {}
        }
    }
    None
}

fn make_entry(shape: ShapeId, slot_or_target: u32, aux: u32) -> PicEntry {
    PicEntry {
        shape,
        slot_or_target,
        aux,
        cached_val: Value::UNDEFINED,
    }
}

fn mono_to_entry(vm: &Vm, cache: InlineCache) -> PicEntry {
    let mut entry = make_entry(cache.shape, cache.slot_or_pic, cache.aux);
    if cache.kind() == IcKind::ProtoConst
        && let Some(value) = resolve_proto_value(vm, cache.slot_or_pic, cache.atom)
    {
        entry.cached_val = value;
    }
    entry
}

fn add_pic_entry(vm: &mut Vm, chunk: ChunkId, cache: InlineCache, entry: PicEntry) -> InlineCache {
    let mut table = if cache.kind() == IcKind::Polymorphic {
        load_pic(vm, chunk, cache.slot_or_pic).unwrap_or_default()
    } else {
        let mut fresh = PicTable::default();
        if cache.kind() != IcKind::Uninitialized {
            fresh.entries[0] = mono_to_entry(vm, cache);
            fresh.len = 1;
        }
        fresh
    };
    for index in 0..usize::from(table.len) {
        let existing = &mut table.entries[index];
        if existing.shape != entry.shape {
            continue;
        }
        if entry_kind(existing) == IcKind::ProtoConst
            && existing.slot_or_target != entry.slot_or_target
        {
            continue;
        }
        *existing = entry;
        let pic_index = if cache.kind() == IcKind::Polymorphic {
            cache.slot_or_pic
        } else {
            let Some(index) = alloc_pic(vm, chunk, &table) else {
                return cache;
            };
            index
        };
        store_pic(vm, chunk, pic_index, &table);
        let mut next = cache;
        next.shape = ShapeId::EMPTY;
        next.slot_or_pic = pic_index;
        next.aux = pack_kind(IcKind::Polymorphic);
        return next;
    }
    if usize::from(table.len) >= PIC_CAPACITY {
        let mut megamorphic = cache;
        megamorphic.shape = ShapeId::EMPTY;
        megamorphic.slot_or_pic = 0;
        megamorphic.aux = pack_kind(IcKind::Megamorphic);
        return megamorphic;
    }
    table.entries[usize::from(table.len)] = entry;
    table.len += 1;
    let pic_index = if cache.kind() == IcKind::Polymorphic {
        cache.slot_or_pic
    } else {
        let Some(index) = alloc_pic(vm, chunk, &table) else {
            return cache;
        };
        index
    };
    store_pic(vm, chunk, pic_index, &table);
    let mut next = cache;
    next.shape = ShapeId::EMPTY;
    next.slot_or_pic = pic_index;
    next.aux = pack_kind(IcKind::Polymorphic);
    next
}

fn describe_own_get(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<(IcKind, u32, bool)> {
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    let _ = id;
    let writable = slot.flags.is_writable();
    let inline = slot.offset < u16::from(header.inline_cap);
    if inline {
        Some((IcKind::OwnInline, u32::from(slot.offset), writable))
    } else {
        Some((
            IcKind::OwnOverflow,
            u32::from(slot.offset) | OVERFLOW_BIT,
            writable,
        ))
    }
}

fn describe_proto_get(vm: &Vm, header: ObjHeader, atom: crate::atom::Atom) -> Option<(u32, u32)> {
    let mut current = header.proto;
    while let Some(proto) = current {
        let proto_header = vm.heap.header(proto);
        if proto_header.flags & crate::heap::FLAG_IS_PROTO == 0 {
            return None;
        }
        if proto_header.shape == ShapeId::DICT {
            if let Some(dict) = vm.heap.dicts.get_raw(proto_header.aux)
                && let Some(entry) = dict.get(atom)
            {
                if entry.flags.is_accessor() {
                    return None;
                }
                let expected = vm.heap.shapes.proto_epoch(proto.raw() as usize & 15);
                return Some((proto.raw(), expected));
            }
            current = proto_header.proto;
            continue;
        }
        if let Some(slot) = vm.heap.shapes.lookup(proto_header.shape, atom) {
            if slot.flags.is_accessor() {
                return None;
            }
            let expected = vm.heap.shapes.proto_epoch(proto.raw() as usize & 15);
            return Some((proto.raw(), expected));
        }
        current = proto_header.proto;
    }
    None
}

fn populate_get_ic(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
) -> InlineCache {
    let atom = cache.atom;
    if let Some((kind, slot, _writable)) = describe_own_get(vm, id, header, atom) {
        let entry_aux = pack_kind(kind);
        if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = header.shape;
            next.slot_or_pic = slot;
            next.aux = entry_aux;
            store_ic(vm, chunk, ic_index, next);
            return next;
        }
        let entry = make_entry(header.shape, slot, entry_aux);
        let next = add_pic_entry(vm, chunk, cache, entry);
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    if header.kind == ObjectKind::Array && is_length_atom(vm, atom) {
        let entry = make_entry(header.shape, 0, pack_kind(IcKind::ArrayLength));
        let next = if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = header.shape;
            next.slot_or_pic = 0;
            next.aux = pack_kind(IcKind::ArrayLength);
            next
        } else {
            add_pic_entry(vm, chunk, cache, entry)
        };
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    if let Some((proto_raw, epoch)) = describe_proto_get(vm, header, atom) {
        let entry_aux = IcKind::ProtoConst as u32 | (epoch << 8);
        let mut entry = make_entry(header.shape, proto_raw, entry_aux);
        entry.cached_val = value;
        let next = if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = header.shape;
            next.slot_or_pic = proto_raw;
            next.aux = entry_aux;
            next
        } else {
            add_pic_entry(vm, chunk, cache, entry)
        };
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    cache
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

#[inline]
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

#[inline]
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

#[inline]
fn view_proto_get(view: RawView, vm: &Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
    let base = view_cell_base(id);
    // SAFETY: ObjectId granules come from alloc_object cells, which never
    // shrink; header words lie inside the object's cell.
    let shape_word = unsafe { *view.cells.add(base as usize) };
    if (shape_word as u32) != cache.shape.0 {
        return None;
    }
    let proto = ObjectId::from_raw((shape_word >> 32) as u32);
    fast_proto_get(vm, cache, proto)
}

fn view_pic_get(view: RawView, vm: &Vm, cache: InlineCache, id: ObjectId) -> Option<Value> {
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
#[inline(never)]
pub(crate) fn fast_get_other(
    vm: &Vm,
    view: RawView,
    cache: InlineCache,
    obj: Value,
) -> Option<Value> {
    if let Some(id) = obj.as_object() {
        return match cache.kind() {
            IcKind::OwnInline => view_own_inline(view, cache, id),
            IcKind::OwnOverflow => view_own_overflow(view, vm, cache, id),
            IcKind::ArrayLength => view_array_length(view, vm, cache, id),
            IcKind::ProtoConst => view_proto_get(view, vm, cache, id),
            IcKind::Polymorphic => view_pic_get(view, vm, cache, id),
            _ => None,
        };
    }
    let id = obj.as_string()?;
    if cache.kind() == IcKind::StringLength {
        let length = vm.heap.strings.len(id);
        return Some(Value::from_number(f64::from(length)));
    }
    None
}

/// Executes `GetPropIc`, updating the cache slot on miss.
pub(crate) fn get_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    obj: Value,
    instr_pc: u32,
) -> OpResult {
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return exception::raise_error(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "inline cache index out of range"),
        );
    };
    if let Some(id) = obj.as_string()
        && is_length_atom(vm, cache.atom)
    {
        if cache.kind() != IcKind::StringLength {
            let mut next = cache;
            next.shape = ShapeId::EMPTY;
            next.slot_or_pic = 0;
            next.aux = pack_kind(IcKind::StringLength);
            store_ic(vm, chunk, ic_index, next);
        }
        let length = vm.heap.strings.len(id);
        return OpResult::Value(Value::from_number(f64::from(length)));
    }
    if let Some(id) = obj.as_object() {
        let header = vm.heap.header(id);
        if let Some(value) = try_fast_get(vm, cache, id, header) {
            return OpResult::Value(value);
        }
        if header.kind == ObjectKind::Host {
            if cache.kind() != IcKind::HostDirect {
                let mut next = cache;
                next.shape = header.shape;
                next.slot_or_pic = 0;
                next.aux = pack_kind(IcKind::HostDirect);
                store_ic(vm, chunk, ic_index, next);
            }
            return match host.host_get_prop(vm, header.host_handle(), obj, cache.atom) {
                Ok(value) => OpResult::Value(value),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        match cache.kind() {
            IcKind::Polymorphic => {
                if let Some(table) = load_pic(vm, chunk, cache.slot_or_pic)
                    && let Some(value) = try_pic_get(vm, &table, id, header)
                {
                    return OpResult::Value(value);
                }
            }
            _ => {
                if let Some(value) = try_mono_get(vm, cache, id, header) {
                    return OpResult::Value(value);
                }
            }
        }
        return match property::get_property(vm, host, obj, cache.atom) {
            Ok(value) => {
                let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
                let _ = populate_get_ic(vm, chunk, ic_index, fresh, id, vm.heap.header(id), value);
                OpResult::Value(value)
            }
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    match property::get_property(vm, host, obj, cache.atom) {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

fn bump_if_proto(vm: &mut Vm, id: ObjectId) {
    if vm.heap.header(id).flags & crate::heap::FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
}

fn try_mono_set(
    vm: &mut Vm,
    cache: InlineCache,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
) -> bool {
    if cache.shape != header.shape {
        return false;
    }
    match cache.kind() {
        IcKind::OwnInline => {
            let Some(slot) = vm.heap.shapes.lookup(header.shape, cache.atom) else {
                return false;
            };
            if slot.flags.is_accessor() || !slot.flags.is_writable() {
                return false;
            }
            let offset = slot_offset(&cache);
            if property::write_own_slot(vm, id, offset, value).is_err() {
                return false;
            }
            bump_if_proto(vm, id);
            true
        }
        IcKind::OwnOverflow => {
            if !overflow_slot(&cache) {
                return false;
            }
            let Some(slot) = vm.heap.shapes.lookup(header.shape, cache.atom) else {
                return false;
            };
            if slot.flags.is_accessor() || !slot.flags.is_writable() {
                return false;
            }
            let offset = slot_offset(&cache);
            if property::write_own_slot(vm, id, offset, value).is_err() {
                return false;
            }
            bump_if_proto(vm, id);
            true
        }
        IcKind::TransitionInline => {
            if header.flags & crate::heap::FLAG_EXTENSIBLE == 0 {
                return false;
            }
            let next_shape = ShapeId(cache.slot_or_pic);
            let offset = cache.aux_meta() as u16;
            if offset >= u16::from(header.inline_cap) {
                return false;
            }
            let mut next_header = header;
            next_header.shape = next_shape;
            vm.heap.set_header(id, &next_header);
            if vm.heap.set_inline(id, offset as u8, value) {
                bump_if_proto(vm, id);
                return true;
            }
            false
        }
        _ => false,
    }
}

fn try_pic_set(
    vm: &mut Vm,
    table: &PicTable,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
) -> bool {
    for index in 0..usize::from(table.len) {
        let entry = table.entries[index];
        if entry.shape != header.shape {
            continue;
        }
        match entry_kind(&entry) {
            IcKind::OwnInline => {
                let offset = (entry.slot_or_target & SLOT_MASK) as u16;
                if property::write_own_slot(vm, id, offset, value).is_ok() {
                    bump_if_proto(vm, id);
                    return true;
                }
            }
            IcKind::OwnOverflow => {
                let offset = (entry.slot_or_target & SLOT_MASK) as u16;
                if property::write_own_slot(vm, id, offset, value).is_ok() {
                    bump_if_proto(vm, id);
                    return true;
                }
            }
            IcKind::TransitionInline => {
                let next_shape = ShapeId(entry.slot_or_target);
                let offset = entry_meta(&entry) as u16;
                let mut next_header = header;
                next_header.shape = next_shape;
                vm.heap.set_header(id, &next_header);
                if vm.heap.set_inline(id, offset as u8, value) {
                    bump_if_proto(vm, id);
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn is_strict_frame(vm: &Vm) -> bool {
    vm.frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT))
}

fn populate_set_ic(
    vm: &mut Vm,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    before_shape: ShapeId,
    before_inline: u8,
    id: ObjectId,
) -> InlineCache {
    let header = vm.heap.header(id);
    let atom = cache.atom;
    let transitionable = before_shape != header.shape
        && before_shape != ShapeId::DICT
        && before_shape != ShapeId::HOST_OBJ
        && before_shape != ShapeId::HOST_FN
        && before_shape != ShapeId::PROXY
        && header.shape.is_dynamic()
        && header.flags & crate::heap::FLAG_IS_PROTO == 0
        && !property::shape_has_prop(vm, before_shape, atom);
    if transitionable
        && let Some(slot) = vm.heap.shapes.lookup(header.shape, atom)
        && !slot.flags.is_accessor()
        && slot.flags == PropertyFlags::DEFAULT
        && slot.offset < u16::from(before_inline)
    {
        let aux = IcKind::TransitionInline as u32 | (u32::from(slot.offset) << 8);
        let entry = make_entry(before_shape, header.shape.0, aux);
        let next = if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = before_shape;
            next.slot_or_pic = header.shape.0;
            next.aux = aux;
            next
        } else {
            add_pic_entry(vm, chunk, cache, entry)
        };
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, atom) {
        let entry_aux = pack_kind(kind) | if writable { 1 << 8 } else { 0 };
        if cache.kind() == IcKind::Uninitialized
            || (cache.kind() == IcKind::TransitionInline && cache.shape == before_shape)
        {
            let mut next = cache;
            next.shape = header.shape;
            next.slot_or_pic = slot;
            next.aux = entry_aux;
            store_ic(vm, chunk, ic_index, next);
            return next;
        }
        let entry = make_entry(header.shape, slot, entry_aux);
        let next = add_pic_entry(vm, chunk, cache, entry);
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    cache
}

/// Executes `SetPropIc`, updating the cache slot on miss.
pub(crate) fn set_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return exception::raise_error(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "inline cache index out of range"),
        );
    };
    let strict = is_strict_frame(vm);
    if let Some(id) = target.as_object() {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            if cache.kind() != IcKind::HostDirect {
                let mut next = cache;
                next.shape = header.shape;
                next.slot_or_pic = 0;
                next.aux = pack_kind(IcKind::HostDirect);
                store_ic(vm, chunk, ic_index, next);
            }
            return match host.host_set_prop(vm, header.host_handle(), target, cache.atom, value) {
                Ok(true) => OpResult::Value(Value::TRUE),
                Ok(false) if strict => exception::raise_error(
                    vm,
                    instr_pc,
                    JsError::new(ErrorKind::TypeError, "cannot set property on host object"),
                ),
                Ok(false) => OpResult::Value(Value::FALSE),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        let hit = match cache.kind() {
            IcKind::Polymorphic => load_pic(vm, chunk, cache.slot_or_pic)
                .is_some_and(|table| try_pic_set(vm, &table, id, header, value)),
            _ => try_mono_set(vm, cache, id, header, value),
        };
        if hit {
            return OpResult::Value(Value::TRUE);
        }
        let before_shape = header.shape;
        let before_inline = header.inline_cap;
        let result = match property::set_property(vm, host, target, cache.atom, value, strict) {
            Ok(result) => result,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        if result {
            let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
            let _ = populate_set_ic(vm, chunk, ic_index, fresh, before_shape, before_inline, id);
        }
        return OpResult::Value(if result { Value::TRUE } else { Value::FALSE });
    }
    match property::set_property(vm, host, target, cache.atom, value, strict) {
        Ok(true) => OpResult::Value(Value::TRUE),
        Ok(false) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

fn chunk_atom(vm: &Vm, chunk: ChunkId, index: u16) -> Result<crate::atom::Atom, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .and_then(|body| body.atoms.get(usize::from(index)).copied())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "atom index out of range"))
}

fn get_global_value(
    vm: &mut Vm,
    atom: crate::atom::Atom,
    instr_pc: u32,
) -> Result<Value, OpResult> {
    match vm.global_binding(atom) {
        Some(binding) if binding.defined => Ok(binding.value),
        Some(_) => {
            let name = vm.atoms.resolve(atom).unwrap_or("<global>").to_owned();
            Err(exception::raise_error(
                vm,
                instr_pc,
                JsError::new(
                    ErrorKind::ReferenceError,
                    format!("Cannot access '{name}' before initialization"),
                ),
            ))
        }
        None => {
            let name = vm.atoms.resolve(atom).unwrap_or("<global>").to_owned();
            Err(exception::raise_error(
                vm,
                instr_pc,
                JsError::new(ErrorKind::ReferenceError, format!("{name} is not defined")),
            ))
        }
    }
}

pub(crate) fn get_global_ic(
    vm: &mut Vm,
    chunk: ChunkId,
    atom_index: u16,
    instr_pc: u32,
) -> OpResult {
    let atom = match chunk_atom(vm, chunk, atom_index) {
        Ok(atom) => atom,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    match get_global_value(vm, atom, instr_pc) {
        Ok(value) => OpResult::Value(value),
        Err(result) => result,
    }
}

pub(crate) fn get_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    key: Value,
    instr_pc: u32,
) -> OpResult {
    match property::get_element(vm, host, obj, key) {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn set_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    let strict = vm
        .frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT));
    match property::set_element(vm, host, target, key, value, strict) {
        Ok(_) => OpResult::Value(Value::TRUE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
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
