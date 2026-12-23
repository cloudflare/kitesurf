// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-cache population, slow property reads/writes, and metadata helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::{
    IcKind, InlineCache, Opcode, PicEntry, PicTable, decode_a, decode_c, decode_op,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{ObjectKind, ObjHeader};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::ic::{
    Entered, Found, answered_by_kind, cached_getter, describe, find, may_add, may_have_accessor,
};
use super::call::{
    enter_get, enter_get_element, enter_getter, enter_set, enter_set_element, enter_setter,
};
use super::call_cold::is_private_atom;
use super::private_ops::{self, PrivateSite};
use super::dispatch::bool_value;
use super::upvalue::creates_on_first_use;
use super::{OpResult, Vm};
use super::{exception, property};

const OVERFLOW_BIT: u32 = 1 << 31;
const SLOT_MASK: u32 = !OVERFLOW_BIT;
const PIC_CAPACITY: usize = 8;

pub(super) fn load_ic(vm: &Vm, chunk: ChunkId, index: usize) -> Option<InlineCache> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.ics.get(index).copied()
}

pub(super) fn store_ic(vm: &mut Vm, chunk: ChunkId, index: usize, cache: InlineCache) {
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
        10 => IcKind::Dictionary,
        11 => IcKind::StringMember,
        12 => IcKind::Accessor,
        13 => IcKind::TypedLength,
        14 => IcKind::TransitionOverflow,
        _ => IcKind::Uninitialized,
    }
}

fn entry_meta(entry: &PicEntry) -> u32 {
    entry.aux >> 8
}

fn make_entry(shape: ShapeId, slot_or_target: u32, aux: u32) -> PicEntry {
    PicEntry {
        shape,
        slot_or_target,
        aux,
    }
}

/// One shape can need two entries: its objects differ in inline capacity, and a site that
/// reads an inherited value before shadowing it needs both the read and the addition.
fn same_case(existing: &PicEntry, entry: &PicEntry) -> bool {
    existing.shape == entry.shape && entry_kind(existing) == entry_kind(entry)
}

pub(super) fn add_pic_entry(
    vm: &mut Vm,
    chunk: ChunkId,
    cache: InlineCache,
    entry: PicEntry,
) -> InlineCache {
    let current = make_entry(cache.shape, cache.slot_or_pic, cache.aux);
    let single = match cache.kind() {
        // Starting over with a new table would leak one each time the site filled it again.
        // A full site stays full, and named reads go through the shared lookup instead.
        IcKind::Megamorphic => return cache,
        IcKind::Uninitialized
        | IcKind::HostDirect
        | IcKind::StringLength
        | IcKind::StringMember => true,
        IcKind::Polymorphic => false,
        _ => same_case(&current, &entry),
    };
    if single {
        return InlineCache {
            atom: cache.atom,
            shape: entry.shape,
            slot_or_pic: entry.slot_or_target,
            aux: entry.aux,
        };
    }
    let polymorphic = cache.kind() == IcKind::Polymorphic;
    let mut table = PicTable::default();
    if polymorphic {
        table = load_pic(vm, chunk, cache.slot_or_pic).unwrap_or_default();
    } else {
        table.entries[0] = current;
        table.len = 1;
    }
    let len = usize::from(table.len);
    let known = table.entries[..len]
        .iter()
        .position(|existing| same_case(existing, &entry));
    let position = known.unwrap_or(len);
    let mut next = cache;
    next.shape = ShapeId::EMPTY;
    if position >= PIC_CAPACITY {
        next.slot_or_pic = 0;
        let named = u32::from(!answered_by_kind(vm, cache.atom));
        next.aux = pack_kind(IcKind::Megamorphic) | (named << 8);
        return next;
    }
    // A site often runs while objects are being filled, and sees their final shape last. That is
    // the one it goes on to meet, so the newest entry is the first one to be compared.
    table.entries[..=position].rotate_right(1);
    table.entries[0] = entry;
    table.len = table.len.max(position as u8 + 1);
    if polymorphic {
        store_pic(vm, chunk, cache.slot_or_pic, &table);
    } else {
        let Some(index) = alloc_pic(vm, chunk, &table) else {
            return cache;
        };
        next.slot_or_pic = index;
    }
    next.aux = pack_kind(IcKind::Polymorphic);
    next
}

pub(super) fn describe_own_get(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<(IcKind, u32, bool)> {
    let slot = vm.heap.shapes.lookup(header.shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    // Global bindings mirror the global object, and only the slow path updates both. A fast
    // write would leave the binding behind.
    let writable = slot.flags.is_writable() && vm.global_object != Some(id);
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

fn describe_get(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<PicEntry> {
    if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, atom) {
        // `x = x + 1` reads and writes through one slot, so the read must record what the
        // write needs. Otherwise the write finds a filled slot it cannot use, every time.
        let aux = pack_kind(kind) | (u32::from(writable) << 8);
        return Some(make_entry(header.shape, slot, aux));
    }
    if header.kind == ObjectKind::Array && header.shape != ShapeId::DICT && atom == Atom::LENGTH {
        let aux = pack_kind(IcKind::ArrayLength);
        return Some(make_entry(header.shape, 0, aux));
    }
    if atom == Atom::LENGTH && header.shape != ShapeId::DICT && property::is_integer_indexed(vm, id)
    {
        let aux = pack_kind(IcKind::TypedLength);
        return Some(make_entry(header.shape, 0, aux));
    }
    if header.shape == ShapeId::DICT {
        let by_kind = header.kind != ObjectKind::Ordinary || header.elements.is_some();
        if is_private_atom(atom) || (by_kind && answered_by_kind(vm, atom)) {
            return None;
        }
        let kind = match find(vm, id, atom)? {
            Found::Data(_) => IcKind::Dictionary,
            Found::Accessor(_) => IcKind::Accessor,
        };
        return Some(make_entry(ShapeId::DICT, 0, pack_kind(kind)));
    }
    if header.kind == ObjectKind::Proxy || property::shape_has_prop(vm, header.shape, atom) {
        return None;
    }
    if creates_on_first_use(vm, header, atom) {
        return None;
    }
    let (kind, holder, offset) = describe(vm, header.proto?, atom)?;
    // A function shares its shape with other objects until something asks for one of these. The
    // site would then find the property of a prototype, or none, where the function has its own.
    let created_later = atom == Atom::NAME || atom == Atom::PROTOTYPE;
    if created_later && kind == IcKind::ProtoConst {
        return None;
    }
    let aux = pack_kind(kind) | (u32::from(offset) << 8);
    Some(make_entry(header.shape, holder.0, aux))
}

/// Describes the setter that an assignment has just called. Every write to a dictionary gets
/// here too, so own data is ruled out before anything that takes longer.
fn describe_setter(vm: &mut Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Option<PicEntry> {
    let own = property::own_private(vm, id, atom);
    let stored = own.is_some_and(|(flags, _, _)| !flags.is_accessor());
    if stored || atom == Atom::LENGTH || vm.global_object == Some(id) {
        return None;
    }
    describe_get(vm, id, header, atom).filter(|entry| entry_kind(entry) == IcKind::Accessor)
}

fn populate_get_ic(vm: &mut Vm, chunk: ChunkId, ic_index: usize, cache: InlineCache, id: ObjectId) {
    let header = vm.heap.header(id);
    if let Some(entry) = describe_get(vm, id, header, cache.atom) {
        let next = add_pic_entry(vm, chunk, cache, entry);
        store_ic(vm, chunk, ic_index, next);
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
    defines: bool,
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
            if !defines && !may_add(vm, header.proto, cache.atom) {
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
    atom: crate::atom::Atom,
    defines: bool,
) -> bool {
    for index in 0..usize::from(table.len) {
        let entry = table.entries[index];
        if entry.shape != header.shape {
            continue;
        }
        match entry_kind(&entry) {
            // A read can fill the entry for a property that must not be written.
            // The first metadata bit says whether this one may be.
            IcKind::OwnInline | IcKind::OwnOverflow if entry_meta(&entry) & 1 != 0 => {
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
                if !defines && !may_add(vm, header.proto, atom) {
                    return false;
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

/// Describes the property that an assignment has just added, if that is all it did. A setter
/// could have added others as well, and a site that skipped to the same shape would lose them.
fn describe_addition(
    vm: &Vm,
    before: ShapeId,
    before_inline: u8,
    header: ObjHeader,
    atom: Atom,
) -> Option<PicEntry> {
    if !header.shape.is_dynamic() || header.flags & crate::heap::FLAG_IS_PROTO != 0 {
        return None;
    }
    let shape = vm.heap.shapes.shape(header.shape)?;
    let slot = shape.last_slot();
    if shape.parent() != Some(before)
        || shape.last_atom() != atom
        || slot.flags != PropertyFlags::DEFAULT
    {
        return None;
    }
    let kind = if slot.offset < u16::from(before_inline) {
        IcKind::TransitionInline
    } else if matches!(header.kind, ObjectKind::Ordinary | ObjectKind::Array) {
        IcKind::TransitionOverflow
    } else {
        return None;
    };
    let aux = pack_kind(kind) | (u32::from(slot.offset) << 8);
    Some(make_entry(before, header.shape.0, aux))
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
    // A new property of the global object is also a new binding, which only the slow path makes.
    // No other object has a shape like it, so it is enough not to remember any for this one.
    if vm.global_object != Some(id)
        && let Some(entry) = describe_addition(vm, before_shape, before_inline, header, atom)
    {
        let next = add_pic_entry(vm, chunk, cache, entry);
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
    if let Some(entry) = describe_setter(vm, id, header, atom) {
        let next = add_pic_entry(vm, chunk, cache, entry);
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    if header.shape == ShapeId::DICT
        && vm.global_object != Some(id)
        && let Some(entry) = property::own_private(vm, id, atom)
        && !entry.0.is_accessor()
        && entry.0.is_writable()
    {
        let next = InlineCache {
            shape: ShapeId::DICT,
            slot_or_pic: 0,
            aux: pack_kind(IcKind::Dictionary),
            ..cache
        };
        store_ic(vm, chunk, ic_index, next);
        return next;
    }
    cache
}

pub(super) fn error_outcome(vm: &mut Vm, instr_pc: u32, error: JsError) -> OpResult {
    exception::raise_error(vm, instr_pc, error)
}

#[allow(clippy::too_many_arguments)]
/// Reads a property for `GetPropIc`. A getter may have become the top frame, and `Caught` lets
/// the loop continue there.
#[inline(always)]
pub(crate) fn read_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    obj: Value,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    // Getters can read each other without a single call, and setters can assign to each other. All
    // that this needs is still in the registers of the instruction.
    vm.safe_point(host);
    let Some(chunk) = vm.top_frame().map(|frame| frame.chunk) else {
        return OpResult::Unhandled;
    };
    let ic_index = usize::from(decode_c(word));
    let dest = decode_a(word);
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "inline cache index out of range"),
        );
    };
    if let Some(site) = PrivateSite::of(cache, chunk, ic_index, instr_pc) {
        return private_ops::read(vm, host, site, obj, Some(dest));
    }
    let entered = if may_have_accessor(cache.aux) {
        match enter_getter(vm, cache, obj, dest, instr_pc) {
            Entered::Entered => return OpResult::Caught,
            other => other,
        }
    } else {
        Entered::Absent
    };
    get_prop_ic_with(vm, host, chunk, ic_index, cache, obj, instr_pc, entered)
}

pub(crate) fn get_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    obj: Value,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    let cache = load_ic(vm, chunk, ic_index);
    if let Some(site) = cache.and_then(|c| PrivateSite::of(c, chunk, ic_index, instr_pc)) {
        return private_ops::read(vm, host, site, obj, None);
    }
    let Some(cache) = cache else {
        return error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "inline cache index out of range"),
        );
    };
    let entered = if may_have_accessor(cache.aux) {
        cached_getter(vm, cache, obj).map_or(Entered::Absent, Entered::Failed)
    } else {
        Entered::Absent
    };
    get_prop_ic_with(vm, host, chunk, ic_index, cache, obj, instr_pc, entered)
}

#[allow(clippy::too_many_arguments)]
fn get_prop_ic_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    obj: Value,
    instr_pc: u32,
    entered: Entered,
) -> OpResult {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::ReadMiss);
    if let Some(id) = obj.as_string()
        && cache.atom == Atom::LENGTH
    {
        // Replacing another entry here would discard it each time a site alternates between
        // strings and arrays. The array entry already names `length`, so it serves both.
        if cache.kind() == IcKind::Uninitialized {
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
        if header.kind == ObjectKind::Host {
            if cache.kind() == IcKind::Uninitialized {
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
        if header.kind == ObjectKind::Proxy
            && let Some(result) = enter_get(vm, obj, cache.atom, instr_pc)
        {
            return result;
        }
        if cache.atom == Atom::LENGTH
            && let Some(length) = super::upvalue::unasked_length(vm, header)
        {
            return OpResult::Value(length);
        }
        if let Entered::Failed(getter) = entered {
            if !property::is_callable(vm, getter) {
                return OpResult::Value(Value::UNDEFINED);
            }
            return match vm.call_value(getter, obj, &[], host) {
                Ok(value) => OpResult::Value(value),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        return match property::get_property(vm, host, obj, cache.atom) {
            Ok(value) => {
                let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
                populate_get_ic(vm, chunk, ic_index, fresh, id);
                OpResult::Value(value)
            }
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    match property::get_property(vm, host, obj, cache.atom) {
        Ok(value) => {
            if obj.is_string()
                && cache.kind() == IcKind::Uninitialized
                && !answered_by_kind(vm, cache.atom)
            {
                let mut next = cache;
                next.aux = pack_kind(IcKind::StringMember);
                store_ic(vm, chunk, ic_index, next);
            }
            OpResult::Value(value)
        }
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// Reads `object[key]` when that calls nothing, or a character of a string. `EMPTY` leaves the
/// read to `get_elem_slow`. An `Option` or a result would go through memory.
#[inline(never)]
pub(super) fn get_elem_by_name(vm: &mut Vm, object: Value, key: Value) -> Value {
    let found = match object.as_object() {
        Some(id) => super::keyed::read(vm, id, key),
        None => super::fast_ops::string_char(vm, object, key),
    };
    found.unwrap_or(Value::EMPTY)
}

/// Assigns `object[key] = value` when that calls nothing and is allowed. Otherwise it returns
/// false and has changed nothing. A write to the global object also has to reach its binding.
#[inline(never)]
pub(super) fn set_elem_by_name(vm: &mut Vm, object: Value, key: Value, value: Value) -> bool {
    let id = object
        .as_object()
        .filter(|&id| vm.global_object != Some(id));
    id.is_some_and(|id| super::keyed::write(vm, id, key, value))
}

#[inline(never)]
pub(crate) fn get_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: Value,
    mut key: Value,
    key_slot: Option<usize>,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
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
    read_element(vm, host, obj, key, instr_pc)
}

/// Reads what `keyed::read` leaves alone: getters, exotic objects, primitives and keys that had to
/// be converted. Plain objects never get here, so they do not pay for the check for a proxy.
#[inline(never)]
fn read_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    key: Value,
    instr_pc: u32,
) -> OpResult {
    if is_proxy(vm, object) {
        // Traps can use each other's proxies without a call, just like getters.
        vm.safe_point(host);
        if let Some(result) = enter_get_element(vm, object, key, instr_pc) {
            return result;
        }
    }
    match property::get_element(vm, host, object, key) {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

fn is_proxy(vm: &Vm, object: Value) -> bool {
    object
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Proxy)
}

/// The same for an assignment that `keyed::write` leaves alone. Those to arrays are among them,
/// which grow or have holes.
#[inline(never)]
fn write_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    strict: bool,
    instr_pc: u32,
) -> OpResult {
    if is_proxy(vm, target) {
        vm.safe_point(host);
        if let Some(result) = enter_set_element(vm, target, key, value, instr_pc) {
            return result;
        }
    }
    match property::set_element(vm, host, target, key, value, strict) {
        Ok(_) => OpResult::Value(Value::TRUE),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[inline(never)]
pub(crate) fn set_elem_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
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
    write_element(vm, host, target, key, value, strict, instr_pc)
}

/// Assigns to an object of the embedder or to a proxy. The assignments to all other objects need
/// none of this, and should not have to make room for it on the stack.
#[inline(never)]
fn set_elsewhere(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    (chunk, ic_index): (ChunkId, usize),
    cache: InlineCache,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    let strict = is_strict_frame(vm);
    let header = target.as_object().map(|id| vm.heap.header(id));
    let written = if let Some(header) = header.filter(|header| header.kind == ObjectKind::Host) {
        if cache.kind() == IcKind::Uninitialized {
            let mut next = cache;
            next.shape = header.shape;
            next.slot_or_pic = 0;
            next.aux = pack_kind(IcKind::HostDirect);
            store_ic(vm, chunk, ic_index, next);
        }
        let written = host.host_set_prop(vm, header.host_handle(), target, cache.atom, value);
        match written {
            Ok(false) if strict => Err(JsError::new(
                ErrorKind::TypeError,
                "cannot set property on host object",
            )),
            other => other,
        }
    } else {
        if let Some(result) = enter_set(vm, target, cache.atom, value, instr_pc) {
            return result;
        }
        property::set_property(vm, host, target, cache.atom, value, strict)
    };
    match written {
        Ok(written) => OpResult::Value(bool_value(written)),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// An object literal always defines on a new object. A class field can meet anything that a
/// constructor returned, and then the definition has to follow the rules of that object.
fn defines_in_place(vm: &Vm, target: Value, atom: crate::atom::Atom) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    let special = match header.kind {
        ObjectKind::Host | ObjectKind::Proxy | ObjectKind::TypedArray => true,
        ObjectKind::RegExp | ObjectKind::Arguments => true,
        ObjectKind::Array => atom == Atom::LENGTH,
        _ => header.shape == ShapeId::PROXY || vm.global_object == Some(id),
    };
    if special || !header.is_extensible() || creates_on_first_use(vm, header, atom) {
        return false;
    }
    let existing = property::own_private(vm, id, atom);
    existing.is_none_or(|(flags, _, _)| flags == PropertyFlags::DEFAULT)
}

#[inline(always)]
pub(crate) fn set_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    target: Value,
    value: Value,
    instr_pc: u32,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    vm.safe_point(host);
    let Some(chunk) = vm.top_frame().map(|frame| frame.chunk) else {
        return OpResult::Unhandled;
    };
    let ic_index = usize::from(decode_c(word));
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return error_outcome(
            vm,
            instr_pc,
            JsError::new(ErrorKind::InternalError, "inline cache index out of range"),
        );
    };
    let defines = decode_op(word) == Opcode::DefinePropIc;
    if let Some(site) = PrivateSite::of(cache, chunk, ic_index, instr_pc) {
        return match defines {
            true => private_ops::define(vm, site, target, value),
            false => private_ops::write(vm, host, site, target, value),
        };
    }
    let strict = is_strict_frame(vm);
    // A definition replaces an accessor, but it can share its cache with an assignment.
    let entered = if !defines && may_have_accessor(cache.aux) {
        match enter_setter(vm, cache, target, value, instr_pc) {
            Entered::Entered => return OpResult::Caught,
            other => other,
        }
    } else {
        Entered::Absent
    };
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::WriteMiss);
    if defines && !defines_in_place(vm, target, cache.atom) {
        let key = property::atom_key_value(vm, cache.atom);
        let flags = PropertyFlags::DEFAULT.0;
        return match super::reflect_api::define_member(vm, host, target, key, value, flags) {
            Ok(()) => OpResult::Value(Value::TRUE),
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    if let Some(id) = target.as_object() {
        let header = vm.heap.header(id);
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) {
            let site = (chunk, ic_index);
            return set_elsewhere(vm, host, site, cache, target, value, instr_pc);
        }
        if !defines
            && let Entered::Failed(setter) = entered
            && property::is_callable(vm, setter)
        {
            return match vm.call_value(setter, target, &[value], host) {
                Ok(_) => OpResult::Value(Value::TRUE),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
        let hit = match cache.kind() {
            IcKind::Polymorphic => load_pic(vm, chunk, cache.slot_or_pic).is_some_and(|table| {
                try_pic_set(vm, &table, id, header, value, cache.atom, defines)
            }),
            _ => try_mono_set(vm, cache, id, header, value, defines),
        };
        if hit {
            if super::cold_ops::is_global_object(vm, target) {
                super::cold_ops::sync_global_write(vm, cache.atom, value);
            }
            return OpResult::Value(Value::TRUE);
        }
        let before_shape = header.shape;
        let before_inline = header.inline_cap;
        vm.heap.shapes.prepare_named(before_shape, cache.atom);
        let write = if defines {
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
