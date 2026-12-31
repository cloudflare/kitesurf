// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shortcuts for objects that keep all their properties in a shape or dictionary. Most objects
//! do, and the general paths first rule out everything else at every step.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::proxy::{cache_trap, probe_cached_trap};
use crate::heap::{
    FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, ObjHeader, ObjectKind, ProxyData,
};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};

use super::Vm;
use super::call_cold::{is_private_atom, private_raw_atom};
use super::ic::{may_add, place, place_inline, probe_has_on_proto, probe_or_search, probe_place};
use super::property::{add_property, close_gap, own_private, read_own_slot, write_own_slot};
use super::property_cold::convert_to_dict;

/// Whether `proto` and its chain have no `atom` property and no exotic or global object.
/// Uses the shared prototype cache so callers pay one probe after the first call.
pub(crate) fn lacks_inherited(vm: &mut Vm, proto: ObjectId, atom: Atom) -> bool {
    super::ic::inherited(vm, proto, atom).is_undefined()
}

#[cfg(test)]
mod tests;

/// Parses canonical dense-array indices 0..99 from static or two-digit ASCII strings
/// so Reflect fast paths avoid interning a temporary atom on every access.
#[inline(always)]
pub(crate) fn dense_index_of_string(
    strings: &crate::string::StringArena,
    text: StringId,
) -> Option<u32> {
    let digit = text.0.wrapping_sub(u32::from(b'0') + 1);
    if digit < 10 {
        return Some(digit);
    }
    if text.is_gc_managed()
        && let Some(crate::string::JsStringData::AsciiShort { hi, bytes, .. }) = strings.get(text)
        && (*hi >> 4) == 2
        && bytes[0] > b'0'
        && bytes[0] <= b'9'
        && bytes[1].is_ascii_digit()
    {
        return Some(u32::from(bytes[0] - b'0') * 10 + u32::from(bytes[1] - b'0'));
    }
    None
}

/// An own property. The value of an accessor is its getter.
/// It is a snapshot: a call can change the object before the property is used.
#[derive(Clone, Copy)]
pub(crate) struct NamedProperty {
    pub(crate) name: Atom,
    pub(crate) flags: PropertyFlags,
    pub(crate) value: Value,
}

/// The properties of one object. Lists of up to eight, which most are, need no allocation.
/// The values are not rooted, so they are only valid while the object holds them.
pub(crate) type Properties = SmallVec<[NamedProperty; 8]>;

/// Whether only the shape or dictionary of this object can hold a property called `atom`. An
/// element answers to an index as well, and it takes precedence over a name.
fn holds_by_name(vm: &Vm, header: ObjHeader, atom: Atom) -> bool {
    header.kind == ObjectKind::Ordinary
        && header.shape != ShapeId::PROXY
        && (header.elements.is_none() || vm.atoms.index_of(atom).is_none())
}

fn accepts_writes(flags: PropertyFlags) -> bool {
    flags.is_writable() && !flags.is_accessor()
}

#[inline(always)]
fn own_with_header(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
) -> Option<(PropertyFlags, Value)> {
    if header.shape == ShapeId::DICT {
        let entry = vm.heap.dicts.get_raw(header.aux)?.get(atom)?;
        return Some((entry.flags, entry.value));
    }
    let slot = match probe_place(vm, header.shape, atom) {
        Some(cached) => cached?,
        None => vm.heap.shapes.lookup(header.shape, atom)?,
    };
    Some((slot.flags, read_own_slot(vm, id, header, slot.offset)))
}

#[inline(always)]
fn own_with_header_cached(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
) -> Option<(PropertyFlags, Value)> {
    if header.shape == ShapeId::DICT {
        let entry = vm.heap.dicts.get_raw(header.aux)?.get(atom)?;
        return Some((entry.flags, entry.value));
    }
    let slot = place_inline(vm, header.shape, atom)?;
    Some((slot.flags, read_own_slot(vm, id, header, slot.offset)))
}

/// Reads a property of `id` or its prototypes, or finds that there is none. The outer `None`
/// means that a getter or an exotic object has to decide.
pub(crate) fn read(vm: &Vm, id: ObjectId, atom: Atom) -> Option<Option<Value>> {
    if is_private_atom(atom) {
        return None;
    }
    let mut current = Some(id);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if !holds_by_name(vm, header, atom) {
            return None;
        }
        if let Some((flags, value)) = own_with_header(vm, id, header, atom) {
            let plain = !flags.is_accessor() && !value.is_empty();
            return plain.then_some(Some(value));
        }
        current = header.proto;
    }
    Some(None)
}

fn read_dense_array(vm: &mut Vm, header: ObjHeader, atom: Atom) -> Option<Value> {
    if atom == Atom::LENGTH {
        let len = header
            .elements
            .map_or(0, |elements| vm.heap.elements.len(elements));
        return Some(Value::from_u32(len));
    }
    if let Some(index) = vm.atoms.index_of(atom) {
        let value = header
            .elements
            .and_then(|elements| vm.heap.elements.get_elem(elements, index))?;
        return (!value.is_empty()).then_some(value);
    }
    let Some(proto) = header.proto else {
        return Some(Value::UNDEFINED);
    };
    let found = probe_or_search(vm, proto, atom);
    (!found.is_empty()).then_some(found)
}

/// Reads a data property of `id` directly and caches inherited prototype-chain hits.
/// Returns `None` when an accessor, exotic object, or array hole needs the general path.
pub(crate) fn read_cached(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<Value> {
    if is_private_atom(atom) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        return read_dense_array(vm, header, atom);
    }
    if !holds_by_name(vm, header, atom) {
        return None;
    }
    if let Some((flags, value)) = own_with_header_cached(vm, id, header, atom) {
        let plain = !flags.is_accessor() && !value.is_empty();
        return plain.then_some(value);
    }
    let Some(proto) = header.proto else {
        return Some(Value::UNDEFINED);
    };
    let found = probe_or_search(vm, proto, atom);
    (!found.is_empty()).then_some(found)
}

const TRAP_NO_DEFINE: u8 = 0xE;

#[inline(always)]
fn trap_index(atom: Atom) -> Option<usize> {
    match atom {
        Atom::GET => Some(0),
        Atom::SET => Some(1),
        Atom::HAS => Some(2),
        Atom::DELETE_PROPERTY => Some(3),
        Atom::OWN_KEYS => Some(4),
        Atom::GET_OWN_PROPERTY_DESCRIPTOR => Some(5),
        _ => None,
    }
}

/// Reads `handler.get` from the cached inline slot when `handler`'s shape still matches.
/// Populates the cache on first hit; returns `None` when the general path must run.
#[inline(always)]
pub(crate) fn read_get_trap(vm: &mut Vm, payload: u32, data: ProxyData) -> Option<Option<Value>> {
    read_trap_slot(vm, payload, data, 0, Atom::GET)
}

#[inline(always)]
pub(crate) fn read_set_trap(vm: &mut Vm, payload: u32, data: ProxyData) -> Option<Option<Value>> {
    read_trap_slot(vm, payload, data, 1, Atom::SET)
}

#[inline(always)]
pub(crate) fn read_has_trap(vm: &mut Vm, payload: u32, data: ProxyData) -> Option<Option<Value>> {
    read_trap_slot(vm, payload, data, 2, Atom::HAS)
}

#[inline(always)]
pub(crate) fn read_delete_trap(
    vm: &mut Vm,
    payload: u32,
    data: ProxyData,
) -> Option<Option<Value>> {
    read_trap_slot(vm, payload, data, 3, Atom::DELETE_PROPERTY)
}

/// Reads any proxy trap from `ProxyData`'s inline slot cache or plain prototype cache.
/// Returns `None` only when an accessor or exotic handler requires the general `get_trap`.
#[inline(always)]
pub(crate) fn read_trap(
    vm: &mut Vm,
    payload: u32,
    data: ProxyData,
    atom: Atom,
) -> Option<Option<Value>> {
    if let Some(idx) = trap_index(atom) {
        return read_trap_slot(vm, payload, data, idx, atom);
    }
    let handler_id = data.handler.as_object()?;
    let trap = read_cached(vm, handler_id, atom)?;
    Some((!trap.is_nullish()).then_some(trap))
}

#[inline(always)]
fn read_trap_slot(
    vm: &mut Vm,
    payload: u32,
    data: ProxyData,
    idx: usize,
    atom: Atom,
) -> Option<Option<Value>> {
    let handler_id = data.handler.as_object()?;
    let slot = data.trap_slot(idx);
    let g = handler_id.raw() as usize;
    if let Some(cells) = vm.heap.cells.get(g..)
        && let Some(&[hg0, hg1]) = cells.first_chunk::<2>()
        && ((hg1[1] >> 16) & 0xFF) == ObjectKind::Ordinary as u64
    {
        let shape = ShapeId(hg0[0] as u32);
        if slot < TRAP_NO_DEFINE && shape.0 == data.handler_shape.0 {
            let slot = usize::from(slot);
            let trap = cells
                .get(2 + (slot >> 1))
                .map(|cell| Value::from_bits(cell[slot & 1]))?;
            return Some((!trap.is_nullish()).then_some(trap));
        }
        if let Some(trap) = probe_cached_trap(vm, handler_id.raw(), idx, hg0[0]) {
            return Some(trap);
        }
    }
    read_trap_slow(vm, payload, handler_id, idx, atom)
}

fn record_handler_trap_slot(vm: &mut Vm, payload: u32, shape: ShapeId, idx: usize, offset: u8) {
    let Some(mut entry) = vm.heap.proxies.get_raw_mut_same_bytes(payload) else {
        return;
    };
    if entry.handler_shape != shape {
        entry.trap_slots = [0xFF; 3];
        entry.handler_shape = shape;
    }
    entry.set_trap_slot(idx, offset);
}

#[cold]
#[inline(never)]
fn read_trap_slow(
    vm: &mut Vm,
    payload: u32,
    handler_id: ObjectId,
    idx: usize,
    atom: Atom,
) -> Option<Option<Value>> {
    let hh = vm.heap.header(handler_id);
    let plain_handler = hh.kind == ObjectKind::Ordinary
        && (hh.shape == ShapeId::EMPTY || hh.shape.is_dynamic())
        && hh.elements.is_none();
    if plain_handler {
        if let Some(slot) = vm.heap.shapes.lookup(hh.shape, atom) {
            let inline_ok = !slot.flags.is_accessor()
                && slot.offset < u16::from(hh.inline_cap)
                && slot.offset < u16::from(TRAP_NO_DEFINE);
            if inline_ok {
                record_handler_trap_slot(vm, payload, hh.shape, idx, slot.offset as u8);
                let trap = vm.heap.inline_value(handler_id, slot.offset as u8);
                return Some((!trap.is_nullish()).then_some(trap));
            }
        } else if let Some(trap) = read_cached(vm, handler_id, atom) {
            let shape_proto =
                u64::from(hh.shape.0) | (u64::from(hh.proto.map_or(0, ObjectId::raw)) << 32);
            cache_trap(vm, handler_id.raw(), idx, shape_proto, trap);
            return Some((!trap.is_nullish()).then_some(trap));
        }
    }
    let trap = read_cached(vm, handler_id, atom)?;
    Some((!trap.is_nullish()).then_some(trap))
}

/// Whether a definition on `receiver` forwards directly to `target`, caching the absence of
/// define traps in `ProxyData` slot 5 guarded by `handler_shape` and `global_proto_epoch`.
#[inline]
pub(crate) fn proxy_defines_on(vm: &mut Vm, receiver: Value, target: ObjectId) -> bool {
    let Some(recv_id) = receiver.as_object() else {
        return false;
    };
    let (kind, raw) = vm.heap.kind_payload_of(recv_id);
    if kind != ObjectKind::Proxy {
        return false;
    }
    let Some(&data) = vm.heap.proxies.get_raw(raw) else {
        return false;
    };
    if data.revoked || data.target.as_object() != Some(target) {
        return false;
    }
    let Some(handler_id) = data.handler.as_object() else {
        return false;
    };
    if data.trap_slot(5) == TRAP_NO_DEFINE
        && let Some(obj_proto) = vm.intrinsics.object_proto
        && vm.proto_cache.proxy_define_clear_epoch == vm.heap.shapes.global_proto_epoch()
        && let Some(&[hg0, hg1]) = vm
            .heap
            .cells
            .get(handler_id.raw() as usize..)
            .and_then(|s| s.first_chunk::<2>())
        && hg0[0] == (u64::from(data.handler_shape.0) | (u64::from(obj_proto.raw()) << 32))
        && ((hg1[1] >> 16) & 0xFF) == ObjectKind::Ordinary as u64
    {
        return true;
    }
    proxy_defines_on_slow(vm, raw, handler_id)
}

#[cold]
#[inline(never)]
fn proxy_defines_on_slow(vm: &mut Vm, raw: u32, handler_id: ObjectId) -> bool {
    let hh = vm.heap.header(handler_id);
    if hh.kind == ObjectKind::Ordinary
        && hh.shape.is_dynamic()
        && hh.proto == vm.intrinsics.object_proto
        && vm
            .heap
            .shapes
            .lookup(hh.shape, Atom::GET_OWN_PROPERTY_DESCRIPTOR)
            .is_none()
        && vm
            .heap
            .shapes
            .lookup(hh.shape, Atom::DEFINE_PROPERTY)
            .is_none()
        && object_proto_lacks_define_traps(vm)
    {
        if let Some(mut entry) = vm.heap.proxies.get_raw_mut_same_bytes(raw) {
            if entry.handler_shape != hh.shape {
                entry.trap_slots = [0xFF; 3];
                entry.handler_shape = hh.shape;
            }
            entry.set_trap_slot(5, TRAP_NO_DEFINE);
        }
        return true;
    }
    read_cached(vm, handler_id, Atom::GET_OWN_PROPERTY_DESCRIPTOR).is_some_and(Value::is_nullish)
        && read_cached(vm, handler_id, Atom::DEFINE_PROPERTY).is_some_and(Value::is_nullish)
}

fn object_proto_lacks_define_traps(vm: &mut Vm) -> bool {
    let epoch = vm.heap.shapes.global_proto_epoch();
    if vm.proto_cache.proxy_define_clear_epoch == epoch {
        return true;
    }
    let Some(proto) = vm.intrinsics.object_proto else {
        return false;
    };
    let header = vm.heap.header(proto);
    let clear = header.flags & FLAG_IS_PROTO != 0
        && read(vm, proto, Atom::GET_OWN_PROPERTY_DESCRIPTOR) == Some(None)
        && read(vm, proto, Atom::DEFINE_PROPERTY) == Some(None);
    if clear {
        vm.proto_cache.proxy_define_clear_epoch = epoch;
    }
    clear
}

fn has_dense_array(vm: &Vm, header: ObjHeader, atom: Atom) -> bool {
    if atom == Atom::LENGTH {
        return true;
    }
    vm.atoms
        .index_of(atom)
        .and_then(|index| vm.heap.elements.get_elem(header.elements?, index))
        .is_some_and(|value| !value.is_empty())
}

/// Reports whether `id` or its prototypes own `atom` without calling traps, distinguishing
/// an existing `undefined` property from a missing one. `None` leaves it to the slow path.
pub(crate) fn has_cached(vm: &mut Vm, id: ObjectId, atom: Atom) -> Option<bool> {
    if is_private_atom(atom) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        if has_dense_array(vm, header, atom) {
            return Some(true);
        }
    } else {
        if !holds_by_name(vm, header, atom) {
            return None;
        }
        if let Some((_, value)) = own_with_header_cached(vm, id, header, atom) {
            return (!value.is_empty()).then_some(true);
        }
    }
    let Some(proto) = header.proto else {
        return Some(false);
    };
    probe_has_on_proto(vm, proto, atom)
}

/// Looks up own property flags through the shape slot cache without reading the slot value.
/// Dictionary objects probe their own table directly.
#[inline(always)]
fn own_flags_cached(vm: &mut Vm, header: ObjHeader, atom: Atom) -> Option<PropertyFlags> {
    if header.shape == ShapeId::DICT {
        return vm
            .heap
            .dicts
            .get_raw(header.aux)?
            .get(atom)
            .map(|entry| entry.flags);
    }
    place(vm, header.shape, atom).map(|slot| slot.flags)
}

/// Whether `target` has a property of its own called `key`, or `None` when it is exotic or
/// the key needs a conversion.
pub(crate) fn has_own(vm: &mut Vm, target: Value, key: Value) -> Option<bool> {
    let Some(id) = target.as_object() else {
        return has_own_primitive(target, key);
    };
    let Some(str_id) = key.as_string() else {
        return has_own_other(vm, id, key);
    };
    let (word0, word1, word3) = vm.heap.array_header_words(id)?;
    let is_plain = vm.global_object != Some(id)
        && ((word3 >> 16) & 0xFF) == ObjectKind::Ordinary as u64
        && word1 as u32 == 0;
    if !is_plain {
        return has_own_other(vm, id, key);
    }
    let shape = ShapeId(word0 as u32);
    let cacheable = shape.0.wrapping_sub(ShapeId::FIRST_DYNAMIC)
        < crate::string::MAX_CACHED_SHAPE - ShapeId::FIRST_DYNAMIC;
    if cacheable && vm.heap.strings.text_places.find(shape, str_id).is_some() {
        return Some(true);
    }
    if shape == ShapeId::EMPTY {
        return Some(false);
    }
    if shape == ShapeId::PROXY {
        return None;
    }
    let Some(atom) = super::ops::find_string_atom(vm, str_id) else {
        return Some(false);
    };
    if shape == ShapeId::DICT {
        return Some(
            vm.heap
                .dicts
                .get_raw((word1 >> 32) as u32)?
                .get(atom)
                .is_some(),
        );
    }
    let slot = match probe_place(vm, shape, atom) {
        Some(found) => found,
        None => place(vm, shape, atom),
    };
    let Some(slot) = slot else {
        return Some(false);
    };
    if cacheable && !slot.flags.is_accessor() {
        vm.heap
            .strings
            .text_places
            .insert(shape, str_id, slot.offset);
    }
    Some(true)
}

#[inline(never)]
fn has_own_primitive(target: Value, key: Value) -> Option<bool> {
    if target.is_nullish() || target.is_string() || key.is_object() {
        return None;
    }
    Some(false)
}

#[inline(never)]
fn has_own_other(vm: &mut Vm, id: ObjectId, key: Value) -> Option<bool> {
    if vm.global_object == Some(id) {
        return None;
    }
    let header = vm.heap.header(id);
    if header.shape == ShapeId::PROXY
        || matches!(
            header.kind,
            ObjectKind::Proxy
                | ObjectKind::Host
                | ObjectKind::TypedArray
                | ObjectKind::Arguments
                | ObjectKind::BoxedString
        )
    {
        return None;
    }
    if let Some(int) = key.as_i32() {
        return has_own_i32(vm, header, int);
    }
    let atom = if let Some(str_id) = key.as_string() {
        super::ops::find_string_atom(vm, str_id)
    } else {
        Some(Atom::from_symbol(key.as_symbol()?))
    };
    let Some(atom) = atom else {
        return (header.elements.is_none() && header.kind != ObjectKind::RegExp).then_some(false);
    };
    has_own_atom(vm, header, atom)
}

fn has_own_i32(vm: &Vm, header: ObjHeader, int: i32) -> Option<bool> {
    let index = u32::try_from(int).ok()?;
    if header
        .elements
        .and_then(|e| vm.heap.elements.get_elem(e, index))
        .is_some_and(|v| !v.is_empty())
    {
        return Some(true);
    }
    let no_index_prop = header.shape == ShapeId::EMPTY
        || (header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY);
    no_index_prop.then_some(false)
}

fn has_own_atom(vm: &mut Vm, header: ObjHeader, atom: Atom) -> Option<bool> {
    if header.kind == ObjectKind::Array {
        if atom == Atom::LENGTH {
            return Some(true);
        }
        if let Some(index) = vm.atoms.index_of(atom)
            && header
                .elements
                .and_then(|e| vm.heap.elements.get_elem(e, index))
                .is_some_and(|v| !v.is_empty())
        {
            return Some(true);
        }
        if header.shape == ShapeId::DENSE_ARRAY || header.shape == ShapeId::EMPTY {
            return Some(false);
        }
        return Some(own_flags_cached(vm, header, atom).is_some());
    }
    if header.kind == ObjectKind::RegExp
        && !atom.is_symbol()
        && vm
            .atoms
            .resolve(atom)
            .is_some_and(|text| text == "lastIndex")
    {
        return Some(true);
    }
    if matches!(
        header.kind,
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
    ) && matches!(atom, Atom::LENGTH | Atom::NAME | Atom::PROTOTYPE)
    {
        return None;
    }
    if header.elements.is_some()
        && let Some(index) = vm.atoms.index_of(atom)
        && header
            .elements
            .and_then(|e| vm.heap.elements.get_elem(e, index))
            .is_some_and(|v| !v.is_empty())
    {
        return Some(true);
    }
    if header.shape == ShapeId::EMPTY {
        return Some(false);
    }
    Some(own_flags_cached(vm, header, atom).is_some())
}

/// Whether the own property `atom` of `target` leaves a proxy trap free to answer anything.
/// Only properties that cannot be configured restrict the answer.
pub(crate) fn allows_any_answer(vm: &Vm, target: Value, atom: Atom) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        return header.flags & (FLAG_FROZEN | FLAG_SEALED) == 0 && atom != Atom::LENGTH;
    }
    if !holds_by_name(vm, header, atom) {
        return false;
    }
    if header.shape == ShapeId::EMPTY {
        return true;
    }
    if header.shape.is_dynamic()
        && header.flags & (FLAG_FROZEN | FLAG_SEALED) == 0
        && vm.heap.shapes.all_configurable(header.shape)
    {
        return true;
    }
    let flags = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .and_then(|dict| dict.get(atom))
            .map(|entry| entry.flags)
    } else {
        vm.heap
            .shapes
            .lookup(header.shape, atom)
            .map(|slot| slot.flags)
    };
    flags.is_none_or(|flags| flags.contains(PropertyFlags::CONFIGURABLE))
}

/// Whether `target` has no non-configurable non-writable data or unsettable accessor
/// property, so any `get` or `set` trap result satisfies proxy invariants.
#[inline(always)]
pub(crate) fn target_allows_any_get_set(vm: &Vm, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    if vm.global_object == Some(id) {
        return false;
    }
    let Some(&[g0, g1]) = vm
        .heap
        .cells
        .get(id.raw() as usize..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return false;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let flags = word3 as u16;
    if flags & (FLAG_FROZEN | FLAG_SEALED) != 0 {
        return false;
    }
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Ordinary as u8 {
        return shape == ShapeId::EMPTY
            || (shape.is_dynamic() && vm.heap.shapes.all_configurable(shape));
    }
    if kind == ObjectKind::Array as u8 {
        return shape == ShapeId::DENSE_ARRAY
            || shape == ShapeId::EMPTY
            || (shape.is_dynamic() && vm.heap.shapes.all_configurable(shape));
    }
    (kind == ObjectKind::Map as u8 || kind == ObjectKind::Set as u8)
        && g0[1] as u32 == 0
        && (shape == ShapeId::EMPTY
            || (shape.is_dynamic() && vm.heap.shapes.all_configurable(shape)))
}

/// Whether `target` is extensible and cannot have a non-configurable own `atom`, so a
/// falsish `has` or truish `deleteProperty` trap result satisfies proxy invariants.
#[inline(always)]
pub(crate) fn target_allows_any_has_delete(vm: &Vm, target: Value, atom: Atom) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    if vm.global_object == Some(id) {
        return false;
    }
    let Some(&[g0, g1]) = vm
        .heap
        .cells
        .get(id.raw() as usize..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return false;
    };
    let word3 = g1[1];
    let flags = word3 as u16;
    if flags & (FLAG_EXTENSIBLE | FLAG_FROZEN | FLAG_SEALED) != FLAG_EXTENSIBLE {
        return false;
    }
    let shape = ShapeId(g0[0] as u32);
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if kind == ObjectKind::Array as u8 {
        return atom != Atom::LENGTH
            && (shape == ShapeId::DENSE_ARRAY
                || shape == ShapeId::EMPTY
                || (shape.is_dynamic() && vm.heap.shapes.all_configurable(shape)));
    }
    (kind == ObjectKind::Ordinary as u8
        || kind == ObjectKind::Map as u8
        || kind == ObjectKind::Set as u8)
        && (g0[1] as u32 == 0 || kind == ObjectKind::Ordinary as u8)
        && (shape == ShapeId::EMPTY
            || (shape.is_dynamic() && vm.heap.shapes.all_configurable(shape)))
}

/// Whether `target` is an unfrozen dense array, whose `length` is always writable.
/// Writable non-configurable data properties never violate proxy `get` or `set` invariants.
#[inline]
pub(crate) fn is_writable_dense_array(vm: &Vm, target: Value) -> bool {
    target.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        header.kind == ObjectKind::Array
            && header.shape == ShapeId::DENSE_ARRAY
            && header.flags & FLAG_FROZEN == 0
    })
}

/// Assigns `value` when that calls nothing and is allowed. Otherwise it returns false and has
/// changed nothing, and the caller has to find out why.
pub(crate) fn assign(vm: &mut Vm, id: ObjectId, atom: Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if !holds_by_name(vm, header, atom) || is_private_atom(atom) || vm.global_object == Some(id) {
        return false;
    }
    if let Some(written) = overwrite(vm, id, header, atom, value) {
        return written;
    }
    header.is_extensible()
        && (may_add(vm, header.proto, atom) || adds_freely(vm, header.proto, atom))
        && add_property(vm, id, atom, PropertyFlags::DEFAULT, value).is_ok()
}

/// Writes an own property if it accepts that, and tells whether it did. Returns `None` when
/// the object has no property called `atom`.
pub(super) fn overwrite(
    vm: &mut Vm,
    id: ObjectId,
    header: ObjHeader,
    atom: Atom,
    value: Value,
) -> Option<bool> {
    if header.shape == ShapeId::DICT {
        let mut dict = vm
            .heap
            .dicts
            .get_raw_mut_storing(header.aux, Value::UNDEFINED)?;
        let status = dict.overwrite_data(atom, value);
        drop(dict);
        if status >= 0 {
            if value.is_gc_managed() {
                vm.heap.dicts.note_write_at(header.aux, status as usize);
            }
            if header.flags & FLAG_IS_PROTO != 0 {
                vm.heap.shapes.bump_proto_for_object(id);
            }
            return Some(true);
        }
        return match status {
            crate::shape::DictObject::WRITE_SAME => Some(true),
            crate::shape::DictObject::WRITE_REJECTED => Some(false),
            _ => None,
        };
    }
    let slot = place(vm, header.shape, atom)?;
    if !accepts_writes(slot.flags) {
        return Some(false);
    }
    let is_proto = header.flags & FLAG_IS_PROTO != 0;
    if is_proto && read_own_slot(vm, id, header, slot.offset).to_bits() == value.to_bits() {
        return Some(true);
    }
    let written = write_own_slot(vm, id, slot.offset, value).is_ok();
    if written && is_proto {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Some(written)
}

/// Whether no object from `start` up has a say in adding `atom` to one that inherits from it.
/// A setter, a read-only value or an exotic object has.
fn adds_freely(vm: &Vm, start: Option<ObjectId>, atom: Atom) -> bool {
    let mut current = start;
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if !holds_by_name(vm, header, atom) {
            return false;
        }
        if let Some((flags, _, _)) = own_private(vm, id, atom) {
            return accepts_writes(flags);
        }
        current = header.proto;
    }
    true
}

/// Deletes a property and tells whether it is gone. Returns `None` when the object is not plain.
/// A name from the source may lead to a new shape. Computed ones can be too many for that.
pub(crate) fn delete(vm: &mut Vm, id: ObjectId, atom: Atom, from_source: bool) -> Option<bool> {
    let mut header = vm.heap.header(id);
    if !holds_by_name(vm, header, atom) {
        return None;
    }
    let configurable = |flags: PropertyFlags| flags.contains(PropertyFlags::CONFIGURABLE);
    if header.shape != ShapeId::DICT {
        let Some(slot) = place(vm, header.shape, atom) else {
            return Some(true);
        };
        if !configurable(slot.flags) {
            return Some(false);
        }
        let mut next = vm.heap.shapes.without(header.shape, atom, from_source);
        if next.is_none() && !from_source && vm.heap.shapes.confirm_computed(header.shape, atom) {
            next = vm.heap.shapes.without(header.shape, atom, true);
        }
        if let Some(next) = next {
            if header.shape.is_dynamic()
                && !slot.flags.invalidates_prototype_ic()
                && let Some(shape_data) = vm.heap.shapes.shape(header.shape)
            {
                let last = shape_data.last_slot().offset;
                vm.name_lists
                    .insert_delete(header.shape, atom, next, slot.offset, last);
            }
            close_gap(vm, id, slot.offset, next).ok()?;
            if slot.flags.is_accessor() {
                vm.heap.shapes.bump_own_accessor_epoch();
            }
            return Some(true);
        }
        convert_to_dict(vm, id).ok()?;
        header = vm.heap.header(id);
    }
    let mut dict = vm.heap.dicts.get_raw_mut(header.aux)?;
    let removed = dict.remove_if(atom, configurable);
    drop(dict);
    if matches!(removed, Some(Ok(old)) if old.flags.is_accessor()) {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    if matches!(removed, Some(Ok(_))) && header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Some(!matches!(removed, Some(Err(_))))
}

/// Visits own properties from last to first until `visit` returns false, and tells whether it
/// saw them all. Objects with elements and exotic objects have others, too.
fn visit_own(vm: &Vm, id: ObjectId, visit: impl FnMut(NamedProperty) -> bool) -> bool {
    let header = vm.heap.header(id);
    let elements = header.elements.and_then(|raw| vm.heap.elements.get(raw));
    if header.kind != ObjectKind::Ordinary
        || header.shape == ShapeId::PROXY
        || vm.global_object == Some(id)
        || elements.is_some_and(|elements| !elements.is_empty())
    {
        return false;
    }
    visit_stored(vm, id, header, visit)
}

fn visit_stored(
    vm: &Vm,
    id: ObjectId,
    header: ObjHeader,
    mut visit: impl FnMut(NamedProperty) -> bool,
) -> bool {
    if header.shape == ShapeId::DICT {
        let dict = vm.heap.dicts.get_raw(header.aux);
        let mut entries = dict.into_iter().flat_map(|dict| dict.iter()).rev();
        return entries.all(|entry| {
            visit(NamedProperty {
                name: entry.atom,
                flags: entry.flags,
                value: entry.value,
            })
        });
    }
    let mut cursor = header.shape;
    while cursor.is_dynamic() {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            return false;
        };
        let slot = shape.last_slot();
        let property = NamedProperty {
            name: shape.last_atom(),
            flags: slot.flags,
            value: read_own_slot(vm, id, header, slot.offset),
        };
        if !visit(property) {
            return false;
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    true
}

/// Visits the own properties with a string name from last to first. Returns false for an object
/// that has elements, numeric names or internal slots, or whose keys something else decides.
fn visit_plain(vm: &Vm, id: ObjectId, mut visit: impl FnMut(NamedProperty)) -> bool {
    visit_own(vm, id, |property| {
        if property.name.is_symbol() {
            return private_raw_atom(property.name).is_none();
        }
        if vm.atoms.index_of(property.name).is_some() {
            return false;
        }
        visit(property);
        true
    })
}

/// Whether a shape or dictionary holds all names of this object. That includes arrays, except
/// for their `length`, and says nothing about elements.
pub(crate) fn stores_names(vm: &Vm, id: ObjectId, header: ObjHeader) -> bool {
    let plain_kind = matches!(
        header.kind,
        ObjectKind::Ordinary | ObjectKind::Array | ObjectKind::NativeFn
    ) || (header.kind == ObjectKind::Closure
        && header.flags & crate::builtins::object::CLOSURE_META_FLAG != 0);
    plain_kind && header.shape != ShapeId::PROXY && vm.global_object != Some(id)
}

/// Visits the string names of an object that stores them, from last to first, until `visit`
/// returns false. The caller has to take care of elements and of names that are indices.
pub(crate) fn visit_names(
    vm: &Vm,
    id: ObjectId,
    mut visit: impl FnMut(NamedProperty) -> bool,
) -> bool {
    let header = vm.heap.header(id);
    stores_names(vm, id, header)
        && visit_stored(vm, id, header, |property| {
            // Hidden slots are named by symbols too and are never keys. They must not end this, as
            // `Array.prototype` has one and so has the prototype of every class with fields.
            property.name.is_symbol() || visit(property)
        })
}

/// Returns the enumerable own properties of `id` in order, or `None` when it is not plain.
/// Symbols are left out.
pub(crate) fn enumerable_properties(vm: &Vm, id: ObjectId) -> Option<Properties> {
    let mut found = Properties::new();
    let plain = visit_plain(vm, id, |property| {
        if property.flags.contains(PropertyFlags::ENUMERABLE) {
            found.push(property);
        }
    });
    found.reverse();
    plain.then_some(found)
}

/// The atom and slot offset of every property of a plain dynamic shape, oldest first.
pub(crate) fn plain_slots(vm: &Vm, shape: ShapeId) -> Option<SmallVec<[(Atom, u16); 8]>> {
    vm.heap.shapes.plain_spread_count(shape)?;
    let props = crate::vm::property_cold::shape_props(vm, shape);
    Some(
        props
            .into_iter()
            .map(|(atom, offset, _)| (atom, offset))
            .collect(),
    )
}

/// Returns all own properties of `id` in the order of its keys, for a copy. Returns `None` when
/// that order is another one than they were added in, or when the object is not plain.
pub(crate) fn own_properties(vm: &Vm, id: ObjectId) -> Option<Properties> {
    let mut found = Properties::new();
    let plain = visit_own(vm, id, |property| {
        if is_private_atom(property.name) {
            return true;
        }
        found.push(property);
        !property.name.is_symbol() && vm.atoms.index_of(property.name).is_none()
    });
    found.reverse();
    plain.then_some(found)
}
