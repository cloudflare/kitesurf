// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-cache population, slow property reads/writes, and metadata helpers.

use crate::compiler::bytecode::{IcKind, InlineCache, Opcode, PicEntry, PicTable, decode_c, decode_op};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::ic::{
    PROTO_RAW_MASK, is_length_atom, pack_proto_target, proto_epoch_matches, proto_owner_matches,
};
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

/// Reads the property at `offset`. Objects of one shape can have different inline capacities, so
/// the receiver decides whether the slot is inline, not the object that filled the cache.
fn read_own_value(vm: &Vm, id: ObjectId, header: ObjHeader, offset: u16) -> Option<Value> {
    let inline = u16::from(header.inline_cap);
    if offset < inline {
        return Some(vm.heap.inline_value(id, offset as u8));
    }
    vm.heap
        .overflows
        .get_raw(header.aux)
        .and_then(|values| values.get((offset - inline) as usize).copied())
}

fn try_fast_get(vm: &mut Vm, cache: InlineCache, id: ObjectId, header: ObjHeader) -> Option<Value> {
    if cache.shape != header.shape {
        return None;
    }
    match cache.kind() {
        IcKind::OwnInline => read_own_value(vm, id, header, slot_offset(&cache)),
        IcKind::ArrayLength if header.kind == ObjectKind::Array => Some(Value::from_number(
            f64::from(property::array_length(vm, id)),
        )),
        IcKind::ProtoConst => super::ic::fast_proto_get(vm, cache, header.proto),
        _ => None,
    }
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

fn try_mono_get(vm: &mut Vm, cache: InlineCache, id: ObjectId, header: ObjHeader) -> Option<Value> {
    if cache.shape != header.shape {
        return None;
    }
    match cache.kind() {
        IcKind::OwnInline | IcKind::OwnOverflow => {
            read_own_value(vm, id, header, slot_offset(&cache))
        }
        IcKind::ProtoConst => super::ic::fast_proto_get(vm, cache, header.proto),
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

fn try_pic_get(
    vm: &Vm,
    table: &PicTable,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<Value> {
    for index in 0..usize::from(table.len) {
        let entry = table.entries[index];
        if entry.shape != header.shape {
            continue;
        }
        match entry_kind(&entry) {
            IcKind::OwnInline | IcKind::OwnOverflow => {
                let offset = (entry.slot_or_target & SLOT_MASK) as u16;
                if let Some(value) = read_own_value(vm, id, header, offset) {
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
                if proto_owner_matches(vm, header.proto, proto, atom) {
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
    let target = if cache.kind() == IcKind::ProtoConst {
        cache.slot_or_pic & PROTO_RAW_MASK
    } else {
        cache.slot_or_pic
    };
    let mut entry = make_entry(cache.shape, target, cache.aux);
    if cache.kind() == IcKind::ProtoConst
        && let Some(value) = resolve_proto_value(vm, target, cache.atom)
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

fn describe_proto_get(
    vm: &Vm,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<(u32, u32, Option<u16>)> {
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
                return Some((proto.raw(), expected, None));
            }
            current = proto_header.proto;
            continue;
        }
        if let Some(slot) = vm.heap.shapes.lookup(proto_header.shape, atom) {
            if slot.flags.is_accessor() {
                return None;
            }
            let expected = vm.heap.shapes.proto_epoch(proto.raw() as usize & 15);
            let inline = (slot.offset < u16::from(proto_header.inline_cap)).then_some(slot.offset);
            return Some((proto.raw(), expected, inline));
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
    if header.kind == ObjectKind::Proxy
        || header.shape == ShapeId::DICT
        || vm.heap.shapes.lookup(header.shape, atom).is_some()
    {
        return cache;
    }
    // A new closure can share this shape while its own length and name are still lazy,
    // so an inherited result cached for one closure would hide them on the next.
    if header.kind == ObjectKind::Closure
        && matches!(vm.atoms.resolve(atom), Some("length" | "name"))
    {
        return cache;
    }
    if let Some((proto_raw, epoch, slot_offset)) = describe_proto_get(vm, header, atom) {
        let entry_aux = IcKind::ProtoConst as u32 | (epoch << 8);
        let mut entry = make_entry(header.shape, proto_raw, entry_aux);
        entry.cached_val = value;
        let next = if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = header.shape;
            next.slot_or_pic = pack_proto_target(proto_raw, slot_offset);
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
        IcKind::OwnInline | IcKind::OwnOverflow => {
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
                if header.flags & crate::heap::FLAG_EXTENSIBLE == 0
                    || offset >= u16::from(header.inline_cap)
                {
                    continue;
                }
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

pub(super) fn error_outcome(vm: &mut Vm, instr_pc: u32, error: JsError) -> OpResult {
    exception::raise_error(vm, instr_pc, error)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn get_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    obj: Value,
    instr_pc: u32,
) -> OpResult {
    let ks = super::op_stats::describe(vm, obj); vm.stats.slow("get_prop kind", ks);
    if let Some(cache) = vm.chunks.get(chunk).and_then(|c| c.as_resident()).and_then(|b| b.ics.get(ic_index)).copied() { vm.stats.slow("get_prop name", cache.atom.0); }
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return error_outcome(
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
                    && let Some(value) = try_pic_get(vm, &table, id, header, cache.atom)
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

fn chunk_atom(vm: &Vm, chunk: ChunkId, index: u16) -> Result<crate::atom::Atom, JsError> {
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .and_then(|body| body.atoms.get(usize::from(index)).copied())
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "atom index out of range"))
}

fn get_global_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: crate::atom::Atom,
    instr_pc: u32,
) -> Result<Value, OpResult> {
    match super::cold_ops::lookup_global(vm, host, atom) {
        Ok(super::cold_ops::GlobalLookup::Value(value)) => Ok(value),
        Ok(super::cold_ops::GlobalLookup::Tdz) => {
            let error = super::cold_ops::tdz_error(vm, atom);
            Err(exception::raise_error(vm, instr_pc, error))
        }
        Ok(super::cold_ops::GlobalLookup::Missing) => {
            let name = vm.atoms.resolve(atom).unwrap_or("<global>").to_owned();
            Err(exception::raise_error(
                vm,
                instr_pc,
                JsError::new(ErrorKind::ReferenceError, format!("{name} is not defined")),
            ))
        }
        Err(error) => Err(exception::raise_error(vm, instr_pc, error)),
    }
}

pub(crate) fn get_global_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    atom_index: u16,
    instr_pc: u32,
) -> OpResult {
    vm.stats.slow("get_global", 0);
    let atom = match chunk_atom(vm, chunk, atom_index) {
        Ok(atom) => atom,
        Err(error) => return exception::raise_error(vm, instr_pc, error),
    };
    match get_global_value(vm, host, atom, instr_pc) {
        Ok(value) => OpResult::Value(value),
        Err(result) => result,
    }
}

pub(crate) fn get_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    mut key: Value,
    key_slot: Option<usize>,
    instr_pc: u32,
) -> OpResult {
    let ks = super::op_stats::describe(vm, obj); vm.stats.slow("get_elem kind", ks); let kk = super::op_stats::describe(vm, key); vm.stats.slow("get_elem key", kk);
    if let Some(slot) = key_slot
        && key.is_object()
        && !obj.is_nullish()
    {
        key = match super::ops::to_property_key(vm, host, key) {
            Ok(value) => value,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        vm.regs[slot] = key;
    }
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
    let ks = super::op_stats::describe(vm, target); vm.stats.slow("set_elem kind", ks); let kk = super::op_stats::describe(vm, key); vm.stats.slow("set_elem key", kk);
    let strict = vm
        .frames
        .last()
        .is_some_and(|frame| frame.has_flag(super::frame::FRAME_IS_STRICT));
    if super::cold_ops::is_global_object(vm, target) {
        let atom = match super::ops::value_to_atom(vm, host, key) {
            Ok(atom) => atom,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        return match property::set_property(vm, host, target, atom, value, strict) {
            Ok(written) => {
                if written {
                    super::cold_ops::sync_global_write(vm, atom, value);
                }
                OpResult::Value(Value::TRUE)
            }
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    match property::set_element(vm, host, target, key, value, strict) {
        Ok(_) => OpResult::Value(Value::TRUE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

pub(crate) fn set_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    word: u32,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    let ks = super::op_stats::describe(vm, target); vm.stats.slow("set_prop kind", ks);
    let ic_index = usize::from(decode_c(word));
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return error_outcome(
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
            if super::cold_ops::is_global_object(vm, target) {
                super::cold_ops::sync_global_write(vm, cache.atom, value);
            }
            return OpResult::Value(Value::TRUE);
        }
        let before_shape = header.shape;
        let before_inline = header.inline_cap;
        let write = if decode_op(word) == Opcode::DefinePropIc {
            property::define_data_property(vm, host, id, cache.atom, value, PropertyFlags::DEFAULT)
        } else {
            property::set_property(vm, host, target, cache.atom, value, strict)
        };
        let result = match write {
            Ok(result) => result,
            Err(error) => return exception::raise_error(vm, instr_pc, error),
        };
        if result {
            if super::cold_ops::is_global_object(vm, target) {
                super::cold_ops::sync_global_write(vm, cache.atom, value);
            }
            let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
            let _ = populate_set_ic(vm, chunk, ic_index, fresh, before_shape, before_inline, id);
        }
        return OpResult::Value(if result { Value::TRUE } else { Value::FALSE });
    }
    match property::set_property(vm, host, target, cache.atom, value, strict) {
        Ok(true) => {
            if super::cold_ops::is_global_object(vm, target) {
                super::cold_ops::sync_global_write(vm, cache.atom, value);
            }
            OpResult::Value(Value::TRUE)
        }
        Ok(false) => OpResult::Value(Value::FALSE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[cfg(test)]
mod tests {
    /// Runs `body` for every ordered pair of ways to build `{ p: 1, q: 2 }`.
    fn for_each_pair(body: &str) -> String {
        let source = format!(
            "(() => {{ 'use strict'; \
             const make = [() => ({{ p: 1, q: 2 }}), () => ({{ ...{{ p: 1, q: 2 }} }}), \
                 () => {{ const o = {{}}; o.p = 1; o.q = 2; return o }}, \
                 () => Object.assign({{}}, {{ p: 1, q: 2 }}), () => JSON.parse('{{\"p\":1,\"q\":2}}'), \
                 () => {{ const {{ ...o }} = {{ p: 1, q: 2 }}; return o }}, \
                 () => new (class {{ p = 1; q = 2 }})]; \
             const bad = []; \
             make.forEach((a, i) => make.forEach((b, j) => {{ \
                 const got = (() => {{ {body} }})(); if (got !== 'ok') bad.push([i, j, got]) }})); \
             return bad.join(';') }})()"
        );
        crate::eval_fresh(&source).expect("eval")
    }

    #[test]
    fn cached_reads_find_slots_in_objects_built_another_way() {
        // A fresh function has an empty cache; `z` first makes the second one polymorphic.
        let reads = "const get = eval('(o) => o.p * 10 + o.q'); WARM get(a()); get(a()); \
                     const got = [get(b()), get(b()), get(a())].join(); \
                     return got === '12,12,12' ? 'ok' : got";
        assert_eq!(for_each_pair(&reads.replace("WARM", "")), "");
        assert_eq!(
            for_each_pair(&reads.replace("WARM", "get({ z: 0, p: 0, q: 0 });")),
            ""
        );
    }

    #[test]
    fn cached_writes_find_slots_in_objects_built_another_way() {
        let writes = "const set = eval('(o, v) => { o.p = v; o.q = v + 1 }'); WARM \
                      const x = a(), y = b(); set(x, 3); set(x, 4); set(y, 5); set(y, 6); \
                      const got = JSON.stringify([x, y]); \
                      return got === '[{\"p\":4,\"q\":5},{\"p\":6,\"q\":7}]' ? 'ok' : got";
        assert_eq!(for_each_pair(&writes.replace("WARM", "")), "");
        assert_eq!(
            for_each_pair(&writes.replace("WARM", "set({ z: 0, p: 0, q: 0 }, 1);")),
            ""
        );
    }

    #[test]
    fn cached_additions_respect_objects_that_cannot_grow() {
        let source = "(() => { const add = (o) => { o.p = 1 }; \
            for (let i = 0; i < 3; i++) { add({ a: 1 }); add({ b: 1 }) } \
            const out = []; \
            for (const o of [{ a: 1 }, { ...{ b: 1 } }]) { Object.preventExtensions(o); add(o); \
                out.push(JSON.stringify(o)) } \
            return out.join() })()";
        assert_eq!(
            crate::eval_fresh(source).expect("eval"),
            "{\"a\":1},{\"b\":1}"
        );
    }
}
