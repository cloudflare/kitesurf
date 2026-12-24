// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline-cache population, slow property reads/writes, and metadata helpers.

use crate::atom::Atom;
use crate::compiler::bytecode::{
    IcKind, InlineCache, Opcode, PicEntry, PicTable, decode_a, decode_c, decode_op,
};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, ObjHeader};
use crate::host::{HostHandle, HostHooks};
use crate::shape::{PropSlot, PropertyFlags};
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::ic::{
    Entered, Found, answered_by_kind, cached_getter, describe, find, may_add, may_have_accessor,
};
use super::call::{call_getter, enter_get, enter_get_direct, enter_getter, enter_set, enter_setter};
use super::call_cold::is_private_atom;
use super::private_ops::{self, PrivateSite};
use super::upvalue::creates_on_first_use;
use super::{OpResult, Vm};
use super::{exception, property};

const OVERFLOW_BIT: u32 = 1 << 31;
const SLOT_MASK: u32 = !OVERFLOW_BIT;
const PIC_CAPACITY: usize = 8;
mod elements;
pub(super) use elements::{get_elem_by_name, set_elem_by_name};
pub(crate) use elements::{get_elem_slow, set_elem_slow};
use elements::set_elsewhere;

#[inline]
pub(super) fn load_ic(vm: &Vm, chunk: ChunkId, index: usize) -> Option<InlineCache> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.ics.get(index).copied()
}

#[inline]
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

fn store_next(vm: &mut Vm, chunk: ChunkId, ic_index: usize, cache: InlineCache) -> InlineCache {
    store_ic(vm, chunk, ic_index, cache);
    cache
}

#[derive(Clone, Copy)]
struct IcWrite {
    chunk: ChunkId,
    index: usize,
    cache: InlineCache,
}

impl IcWrite {
    fn store(self, vm: &mut Vm, cache: InlineCache) -> InlineCache {
        store_ic(vm, self.chunk, self.index, cache);
        cache
    }

    fn store_changed(self, vm: &mut Vm, current: InlineCache, next: InlineCache) {
        if next.atom != current.atom
            || next.shape != current.shape
            || next.slot_or_pic != current.slot_or_pic
            || next.aux != current.aux
        {
            self.store(vm, next);
        }
    }

    fn once(self, vm: &mut Vm, shape: ShapeId, slot_or_pic: u32, aux: u32) {
        if self.cache.kind() == IcKind::Uninitialized {
            let next = InlineCache {
                shape,
                slot_or_pic,
                aux,
                ..self.cache
            };
            self.store(vm, next);
        }
    }
}

fn load_pic(vm: &Vm, chunk: ChunkId, index: u32) -> Option<PicTable> {
    let body = vm.chunks.get(chunk)?.as_resident()?;
    body.pics.get(index as usize).cloned()
}

fn store_pic(vm: &mut Vm, chunk: ChunkId, index: u32, table: PicTable) {
    if let Some(body) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
        && let Some(slot) = body.pics.get_mut(index as usize)
    {
        *slot = table;
    }
}

fn alloc_pic(vm: &mut Vm, chunk: ChunkId, table: PicTable) -> Option<u32> {
    let body = vm.chunks.get_mut(chunk)?.as_resident_mut()?;
    let index = body.pics.len() as u32;
    body.pics.push(table);
    Some(index)
}

fn pack_kind(kind: IcKind) -> u32 {
    kind as u32
}

fn entry_kind(entry: &PicEntry) -> IcKind {
    IcKind::from_raw((entry.aux & 0xFF) as u8)
}

fn make_entry(shape: ShapeId, slot_or_target: u32, aux: u32) -> PicEntry {
    PicEntry {
        shape,
        slot_or_target,
        aux,
    }
}

#[derive(Clone, Copy)]
struct ObjectView {
    id: ObjectId,
    kind: ObjectKind,
    payload: u32,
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
        | IcKind::StringMember
        | IcKind::NumberMember => true,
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
    let mut table = if polymorphic {
        load_pic(vm, chunk, cache.slot_or_pic).unwrap_or_default()
    } else {
        let mut table = PicTable::default();
        table.entries[0] = current;
        table.len = 1;
        table
    };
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
        store_pic(vm, chunk, cache.slot_or_pic, table);
    } else {
        let Some(index) = alloc_pic(vm, chunk, table) else {
            return cache;
        };
        next.slot_or_pic = index;
    }
    next.aux = pack_kind(IcKind::Polymorphic);
    next
}

fn describe_slot(vm: &Vm, id: ObjectId, header: ObjHeader, slot: PropSlot) -> (IcKind, u32, bool) {
    // Global bindings mirror the global object, and only the slow path updates both. A fast
    // write would leave the binding behind.
    let writable = slot.flags.is_writable() && vm.global_object != Some(id);
    let offset = u32::from(slot.offset);
    if slot.offset < u16::from(header.inline_cap) {
        (IcKind::OwnInline, offset, writable)
    } else {
        (IcKind::OwnOverflow, offset | OVERFLOW_BIT, writable)
    }
}

fn own_entry(vm: &Vm, id: ObjectId, header: ObjHeader, slot: PropSlot) -> PicEntry {
    // `x = x + 1` reads and writes through one slot, so the read must record what the
    // write needs. Otherwise the write finds a filled slot it cannot use, every time.
    let (kind, slot_bits, writable) = describe_slot(vm, id, header, slot);
    let aux = pack_kind(kind) | (u32::from(writable) << 8);
    make_entry(header.shape, slot_bits, aux)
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
    Some(describe_slot(vm, id, header, slot))
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn describe_dict(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<PicEntry> {
    let by_kind = header.kind != ObjectKind::Ordinary || header.elements.is_some();
    if is_private_atom(atom) || (by_kind && answered_by_kind(vm, atom)) {
        return None;
    }
    let kind = match find(vm, id, atom)? {
        Found::Data(_) => IcKind::Dictionary,
        Found::Accessor(_) => IcKind::Accessor,
    };
    let slot = if kind == IcKind::Accessor {
        u32::MAX
    } else {
        0
    };
    Some(make_entry(ShapeId::DICT, slot, pack_kind(kind)))
}

fn describe_get(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: crate::atom::Atom,
) -> Option<PicEntry> {
    let own = vm.heap.shapes.lookup(header.shape, atom);
    if let Some(slot) = own
        && !slot.flags.is_accessor()
    {
        return Some(own_entry(vm, id, header, slot));
    }
    if header.kind == ObjectKind::Array && header.shape != ShapeId::DICT && atom == Atom::LENGTH {
        let aux = pack_kind(IcKind::ArrayLength);
        return Some(make_entry(header.shape, 0, aux));
    }
    if atom == Atom::LENGTH
        && header.shape == ShapeId::EMPTY
        && property::is_integer_indexed(vm, id)
        && super::ic::typed_length_fill(vm, id)
    {
        let aux = pack_kind(IcKind::TypedLength);
        return Some(make_entry(header.shape, 0, aux));
    }
    if header.shape == ShapeId::DICT {
        return describe_dict(vm, id, header, atom);
    }
    if header.kind == ObjectKind::Proxy || own.is_some() {
        return None;
    }
    if creates_on_first_use(vm, header, atom) {
        return None;
    }
    let proto = header.proto?;
    let (kind, holder, offset) = describe(vm, proto, atom)?;
    if kind == IcKind::Accessor && super::ic::fast_native_getter_ready(vm, proto, atom) {
        return Some(make_entry(
            header.shape,
            0,
            pack_kind(IcKind::TypedLength) | (1 << 8),
        ));
    }
    // A function shares its shape with other objects until something asks for one of these. The
    // site would then find the property of a prototype, or none, where the function has its own.
    let created_later = atom == Atom::NAME || atom == Atom::PROTOTYPE;
    if created_later && kind == IcKind::ProtoConst {
        return None;
    }
    let aux = pack_kind(kind) | (u32::from(offset) << 8);
    Some(make_entry(header.shape, holder.0, aux))
}

#[derive(PartialEq, Eq)]
enum SetTry {
    Hit,
    Miss,
    Stop,
}

#[allow(clippy::too_many_arguments)]
fn try_set_entry(
    vm: &mut Vm,
    kind: IcKind,
    aux: u32,
    slot_or_target: u32,
    id: ObjectId,
    header: ObjHeader,
    value: Value,
    atom: Atom,
    defines: bool,
) -> SetTry {
    match kind {
        // A read can fill the entry for a property that must not be written.
        // The first metadata bit says whether this one may be.
        IcKind::OwnInline | IcKind::OwnOverflow if (aux >> 8) & 1 != 0 => {
            let offset = (slot_or_target & SLOT_MASK) as u16;
            if property::read_own_slot(vm, id, header, offset).to_bits() == value.to_bits() {
                return SetTry::Hit;
            }
            if property::write_own_slot(vm, id, offset, value).is_ok() {
                property::bump_proto_if_needed(vm, id);
                SetTry::Hit
            } else {
                SetTry::Miss
            }
        }
        IcKind::TransitionInline => {
            let next_shape = ShapeId(slot_or_target);
            let offset = (aux >> 8) as u16;
            if header.flags & crate::heap::FLAG_EXTENSIBLE == 0
                || offset >= u16::from(header.inline_cap)
            {
                return SetTry::Miss;
            }
            if !super::ic::can_transition(vm, header.kind, header.flags, atom)
                || (!defines && !may_add(vm, header.proto, atom))
            {
                return SetTry::Stop;
            }
            let mut next_header = header;
            next_header.shape = next_shape;
            vm.heap.set_header(id, &next_header);
            if vm.heap.set_inline(id, offset as u8, value) {
                property::bump_proto_if_needed(vm, id);
                SetTry::Hit
            } else {
                SetTry::Miss
            }
        }
        _ => SetTry::Miss,
    }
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
    // A new property of the global object is also a new binding, which only the slow path makes.
    // No other object has a shape like it, so it is enough not to remember any for this one.
    let can_add = vm.global_object != Some(id)
        && header.shape.is_dynamic()
        && header.flags & crate::heap::FLAG_IS_PROTO == 0
        && super::property_cold::atom_index(vm, atom).is_none();
    if can_add && let Some(shape) = vm.heap.shapes.shape(header.shape) {
        let slot = shape.last_slot();
        let added = shape.parent() == Some(before_shape)
            && shape.last_atom() == atom
            && slot.flags == PropertyFlags::DEFAULT;
        let kind = if slot.offset < u16::from(before_inline) {
            Some(IcKind::TransitionInline)
        } else if matches!(header.kind, ObjectKind::Ordinary | ObjectKind::Array) {
            Some(IcKind::TransitionOverflow)
        } else {
            None
        };
        if added && let Some(kind) = kind {
            let aux = pack_kind(kind) | (u32::from(slot.offset) << 8);
            let entry = make_entry(before_shape, header.shape.0, aux);
            let next = add_pic_entry(vm, chunk, cache, entry);
            return store_next(vm, chunk, ic_index, next);
        }
    }
    if let Some((kind, slot, writable)) = describe_own_get(vm, id, header, atom) {
        let aux = pack_kind(kind) | (u32::from(writable) << 8);
        let mono = cache.kind() == IcKind::Uninitialized
            || (cache.kind() == IcKind::TransitionInline && cache.shape == before_shape);
        if mono {
            let next = InlineCache {
                shape: header.shape,
                slot_or_pic: slot,
                aux,
                ..cache
            };
            return store_next(vm, chunk, ic_index, next);
        }
        let entry = make_entry(header.shape, slot, aux);
        let next = add_pic_entry(vm, chunk, cache, entry);
        return store_next(vm, chunk, ic_index, next);
    }
    let stored =
        property::own_private(vm, id, atom).is_some_and(|(flags, _, _)| !flags.is_accessor());
    if !stored
        && atom != Atom::LENGTH
        && vm.global_object != Some(id)
        && let Some(entry) =
            describe_get(vm, id, header, atom).filter(|entry| entry_kind(entry) == IcKind::Accessor)
    {
        let next = add_pic_entry(vm, chunk, cache, entry);
        return store_next(vm, chunk, ic_index, next);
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
        return store_next(vm, chunk, ic_index, next);
    }
    cache
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn read_private_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    site: PrivateSite,
    obj: Value,
    dest: Option<u8>,
) -> OpResult {
    private_ops::read(vm, host, site, obj, dest)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn read_host_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ic: IcWrite,
    view: ObjectView,
    obj: Value,
    atom: Atom,
    instr_pc: u32,
) -> OpResult {
    let shape = vm.heap.shape_of(view.id);
    ic.once(vm, shape, 0, pack_kind(IcKind::HostDirect));
    match host.host_get_prop(vm, HostHandle::new(view.payload), obj, atom) {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn call_failed_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    getter: Value,
    obj: Value,
    instr_pc: u32,
) -> OpResult {
    call_getter(vm, host, getter, obj, instr_pc)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn prop_ic_common(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: Option<ChunkId>,
    ic_index: usize,
    obj: Value,
    instr_pc: u32,
    dest: u8,
    live: bool,
) -> OpResult {
    super::call::store_pc(vm, instr_pc + 1);
    if live {
        // Getters can read each other without a single call, and setters can assign to each other.
        vm.safe_point(host);
    }
    let chunk = match chunk {
        Some(chunk) => chunk,
        None => match vm.top_frame() {
            Some(frame) => frame.chunk,
            None => return OpResult::Unhandled,
        },
    };
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return exception::throw(
            vm,
            instr_pc,
            ErrorKind::InternalError,
            "inline cache index out of range",
        );
    };
    if let Some(site) = PrivateSite::of(cache, chunk, ic_index, instr_pc) {
        return read_private_prop(vm, host, site, obj, live.then_some(dest));
    }
    let object = obj.as_object().map(|id| {
        let (kind, payload) = vm.heap.kind_payload_of(id);
        ObjectView { id, kind, payload }
    });
    if live
        && let Some(view) = object
        && view.kind == ObjectKind::Proxy
        && let Some(result) =
            enter_get_direct(vm, obj, view.payload, cache.atom, dest, instr_pc + 1)
    {
        return result;
    }
    let entered = if object.is_some() && may_have_accessor(cache.aux) {
        if live {
            match enter_getter(vm, host, cache, obj, dest, instr_pc, chunk, ic_index) {
                Entered::Entered => return OpResult::Caught,
                Entered::Done(result) => return result,
                other => other,
            }
        } else {
            cached_getter(vm, cache, obj).map_or(Entered::Absent, Entered::Failed)
        }
    } else {
        Entered::Absent
    };
    get_prop_ic_with(
        vm,
        host,
        chunk,
        ic_index,
        cache,
        obj,
        object,
        instr_pc,
        entered,
        live.then_some(dest),
    )
}

/// Reads a property for `GetPropIc`. A getter may have become the top frame, and `Caught` lets
/// the loop continue there.
#[inline(always)]
pub(crate) fn read_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    obj: Value,
    pc: u32,
) -> OpResult {
    prop_ic_common(
        vm,
        host,
        None,
        usize::from(decode_c(word)),
        obj,
        pc,
        decode_a(word),
        true,
    )
}

pub(crate) fn get_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    obj: Value,
    pc: u32,
) -> OpResult {
    prop_ic_common(vm, host, Some(chunk), ic_index, obj, pc, 0, false)
}

fn primitive_member_kind(vm: &Vm, obj: Value, atom: Atom) -> Option<IcKind> {
    if answered_by_kind(vm, atom) {
        return None;
    }
    if obj.is_string() {
        return Some(IcKind::StringMember);
    }
    obj.is_number().then_some(IcKind::NumberMember)
}

/// Fills an own data property of a plain object without the general property walk.
/// A shape that holds the name is the whole answer when the object has no elements.
fn try_fill_own_get(
    vm: &mut Vm,
    chunk: ChunkId,
    ic: IcWrite,
    view: ObjectView,
    atom: Atom,
) -> Option<OpResult> {
    if !matches!(view.kind, ObjectKind::Ordinary | ObjectKind::Array)
        || is_private_atom(atom)
        || (view.kind == ObjectKind::Array && atom == Atom::LENGTH)
    {
        return None;
    }
    let shape = vm.heap.shape_of(view.id);
    if shape == ShapeId::DICT || shape == ShapeId::PROXY || !shape.is_dynamic() {
        return None;
    }
    let slot = vm.heap.shapes.lookup(shape, atom)?;
    if slot.flags.is_accessor() {
        return None;
    }
    let header = vm.heap.header(view.id);
    if header.elements.is_some() {
        return None;
    }
    let value = property::read_own_slot(vm, view.id, header, slot.offset);
    let entry = own_entry(vm, view.id, header, slot);
    let next = add_pic_entry(vm, chunk, ic.cache, entry);
    ic.store_changed(vm, ic.cache, next);
    Some(OpResult::Value(value))
}

#[allow(clippy::too_many_arguments)]
fn get_prop_ic_with(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    ic_index: usize,
    cache: InlineCache,
    obj: Value,
    object: Option<ObjectView>,
    instr_pc: u32,
    entered: Entered,
    dest: Option<u8>,
) -> OpResult {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::ReadMiss);
    let ic = IcWrite {
        chunk,
        index: ic_index,
        cache,
    };
    if let Some(id) = obj.as_string()
        && cache.atom == Atom::LENGTH
    {
        // Replacing another entry here would discard it each time a site alternates between
        // strings and arrays. The array entry already names `length`, so it serves both.
        ic.once(vm, ShapeId::EMPTY, 0, pack_kind(IcKind::StringLength));
        let length = vm.heap.strings.len(id);
        return OpResult::Value(Value::from_number(f64::from(length)));
    }
    if let Some(view) = object {
        if view.kind == ObjectKind::Host {
            return read_host_prop(vm, host, ic, view, obj, cache.atom, instr_pc);
        }
        if view.kind == ObjectKind::Proxy
            && let Some(result) = enter_get(vm, obj, cache.atom, dest, instr_pc + 1)
        {
            return result;
        }
        if cache.atom == Atom::LENGTH
            && let Some(length) = super::upvalue::unasked_length(vm, vm.heap.header(view.id))
        {
            ic.once(vm, ShapeId::EMPTY, 0, pack_kind(IcKind::TypedLength));
            return OpResult::Value(length);
        }
        if let Entered::Failed(getter) = entered {
            return call_failed_getter(vm, host, getter, obj, instr_pc);
        }
        if dest.is_some()
            && cache.kind() != IcKind::ProtoConst
            && let Some(result) = try_fill_own_get(vm, chunk, ic, view, cache.atom)
        {
            return result;
        }
    }
    match property::get_property(vm, host, obj, cache.atom) {
        Ok(value) => {
            if let Some(view) = object {
                let fresh = load_ic(vm, chunk, ic_index).unwrap_or(cache);
                let header = vm.heap.header(view.id);
                if let Some(entry) = describe_get(vm, view.id, header, fresh.atom) {
                    let next = add_pic_entry(vm, chunk, fresh, entry);
                    ic.store_changed(vm, fresh, next);
                }
            } else if cache.kind() == IcKind::Uninitialized
                && let Some(kind) = primitive_member_kind(vm, obj, cache.atom)
            {
                let mut next = cache;
                next.aux = pack_kind(kind);
                store_ic(vm, chunk, ic_index, next);
            }
            OpResult::Value(value)
        }
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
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
    let Some(frame) = vm.top_frame() else {
        return OpResult::Unhandled;
    };
    let chunk = frame.chunk;
    let ic_index = usize::from(decode_c(word));
    let Some(cache) = load_ic(vm, chunk, ic_index) else {
        return exception::throw(
            vm,
            instr_pc,
            ErrorKind::InternalError,
            "inline cache index out of range",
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
        match enter_setter(vm, cache, target, value, instr_pc, chunk, ic_index) {
            Entered::Entered => return OpResult::Caught,
            other => other,
        }
    } else {
        Entered::Absent
    };
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::WriteMiss);
    let target_id = target.as_object();
    let in_place = !defines || elements::defines_in_place(vm, target, cache.atom);
    if defines && !in_place {
        let key = property::atom_key_value(vm, cache.atom);
        let flags = PropertyFlags::DEFAULT.0;
        return match super::reflect_api::define_member(vm, host, target, key, value, flags) {
            Ok(()) => OpResult::Value(Value::TRUE),
            Err(error) => exception::raise_error(vm, instr_pc, error),
        };
    }
    if let Some(id) = target_id {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Proxy
            && let Some(result) = enter_set(vm, target, cache.atom, value, instr_pc + 1)
        {
            return result;
        }
        if matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy) {
            return set_elsewhere(vm, host, (chunk, ic_index), cache, target, value, instr_pc);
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
        let hit = if cache.kind() != IcKind::Polymorphic {
            if cache.shape != header.shape {
                false
            } else {
                let result = try_set_entry(
                    vm,
                    cache.kind(),
                    cache.aux,
                    cache.slot_or_pic,
                    id,
                    header,
                    value,
                    cache.atom,
                    defines,
                );
                result == SetTry::Hit
            }
        } else if let Some(table) = load_pic(vm, chunk, cache.slot_or_pic) {
            let mut hit = false;
            for index in 0..usize::from(table.len) {
                let entry = &table.entries[index];
                if entry.shape != header.shape {
                    continue;
                }
                let result = try_set_entry(
                    vm,
                    entry_kind(entry),
                    entry.aux,
                    entry.slot_or_target,
                    id,
                    header,
                    value,
                    cache.atom,
                    defines,
                );
                match result {
                    SetTry::Hit => {
                        hit = true;
                        break;
                    }
                    SetTry::Stop => break,
                    SetTry::Miss => {}
                }
            }
            hit
        } else {
            false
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
