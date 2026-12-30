// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Properties under a key that the program has computed. An object that a page uses as a map gets
//! here with every access, so this asks only what can matter for a plain object or an array.

use core::num::NonZeroI32;

use super::Vm;
use super::call_cold::is_private_atom;
use super::dispatch_cold::Pin;
use super::ic::{
    element_value_to_index, may_add, place, place_inline, probe_has_on_proto, probe_or_search,
};
use super::plain_object;
use super::prop_policy::{is_exotic_raw, is_global};
use super::property::{add_computed, own_private, read_own_slot, store_element, write_own_slot};
use super::property_cold::remove_dense_element;
use super::string_key::{enter_string, find_string_atom};
use crate::atom::Atom;
use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::compiler::bytecode::decode_bx;
use crate::heap::{
    FLAG_CLEAN, FLAG_EXTENSIBLE, FLAG_IS_PROTO, FLAG_SHARED_ELEMENTS, ObjHeader, ObjectKind,
};
use crate::shape::PropertyFlags;
use crate::value::{ElementsId, ObjectId, OverflowId, ShapeId, StringId, SymbolId, Value};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_place_tests;

const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();

/// A key that needs no conversion. Programs often ask for one that nothing has, so looking for
/// it stores no name.
#[derive(Clone, Copy)]
struct Name {
    /// `None` if no object ever had a property of this name.
    atom: Option<Atom>,
    kind: NameKind,
}

#[derive(Clone, Copy)]
enum NameKind {
    Index(u32),
    Text(StringId),
    Symbol,
}

enum Found {
    Value(Value),
    /// There is a property, but the general path has to compute what it is.
    Computed,
    Missing,
}

impl Name {
    #[inline]
    fn of(vm: &mut Vm, key: Value) -> Option<Self> {
        if let Some(text) = key.as_string() {
            return Some(Self {
                atom: find_string_atom(vm, text),
                kind: NameKind::Text(text),
            });
        }
        if let Some(symbol) = key.as_symbol() {
            let atom = Atom::from_symbol(symbol);
            return (!is_private_atom(atom)).then_some(Self {
                atom: Some(atom),
                kind: NameKind::Symbol,
            });
        }
        let index = element_value_to_index(vm, key)?;
        let number = i32::try_from(index).ok()?;
        let digits = &mut [0; INT_DIGITS];
        Some(Self {
            atom: vm.atoms.find_bytes(int_digits(number, 10, digits)),
            kind: NameKind::Index(index),
        })
    }

    /// The position of the element that this key names. Most objects have no elements, so nobody
    /// needs to know it for them.
    fn index(self, vm: &Vm) -> Option<u32> {
        match self.kind {
            NameKind::Index(index) => Some(index),
            NameKind::Text(text) => text_index(vm, text),
            NameKind::Symbol => None,
        }
    }
}

fn text_index(vm: &Vm, text: StringId) -> Option<u32> {
    let strings = &vm.heap.strings;
    if strings.len(text) > 10 {
        return None;
    }
    strings.with_key_text(text, parse_index)
}

fn parse_index(text: &[u8]) -> Option<u32> {
    let (&first, rest) = text.split_first()?;
    if first == b'0' && !rest.is_empty() {
        return None;
    }
    let index = text.iter().try_fold(0u32, |index, &byte| {
        let digit = char::from(byte).to_digit(10)?;
        index.checked_mul(10)?.checked_add(digit)
    })?;
    (index != u32::MAX).then_some(index)
}

fn is_plain(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Ordinary && header.shape != ShapeId::PROXY
}

/// Ordinary reads cover every kind without exotic property lookup rules.
/// Arrays stay included because `find_own` leaves `length` to the general path.
fn is_readable(header: &ObjHeader) -> bool {
    header.shape != ShapeId::PROXY
        && matches!(
            header.kind,
            ObjectKind::Ordinary
                | ObjectKind::Array
                | ObjectKind::Date
                | ObjectKind::RegExp
                | ObjectKind::Map
                | ObjectKind::Set
                | ObjectKind::WeakMap
                | ObjectKind::WeakSet
                | ObjectKind::WeakRef
                | ObjectKind::FinalizationRegistry
                | ObjectKind::Promise
                | ObjectKind::Generator
                | ObjectKind::ArrayBuffer
        )
}

/// Finds a property of an object or its prototypes. `None` means that one of them, or the key,
/// follows rules of its own.
#[inline(never)]
fn find(vm: &mut Vm, start: ObjectId, key: Value) -> Option<Found> {
    let mut id = start;
    let mut header = vm.heap.header(id);
    if !is_readable(&header) {
        return None;
    }
    let name = Name::of(vm, key)?;
    loop {
        if let Some(found) = find_own(vm, id, &header, name) {
            return Some(found);
        }
        let Some(proto) = header.proto else {
            return Some(Found::Missing);
        };
        id = proto;
        header = vm.heap.header(id);
        if !is_readable(&header) {
            return None;
        }
    }
}

#[inline]
fn find_own(vm: &mut Vm, id: ObjectId, header: &ObjHeader, name: Name) -> Option<Found> {
    if let Some(elements) = header.elements
        && let Some(index) = name.index(vm)
        && let Some(value) = vm.heap.elements.get_elem(elements, index)
        && !value.is_empty()
    {
        return Some(Found::Value(value));
    }
    let atom = name.atom?;
    if header.kind == ObjectKind::Array && atom == Atom::LENGTH {
        return Some(Found::Computed);
    }
    let (flags, value) = if header.shape == ShapeId::DICT {
        let entry = vm.heap.dicts.get_raw(header.aux)?.get(atom)?;
        (entry.flags, entry.value)
    } else {
        let slot = place(vm, header.shape, atom)?;
        (slot.flags, read_own_slot(vm, id, *header, slot.offset))
    };
    Some(if flags.is_accessor() || value.is_empty() {
        Found::Computed
    } else {
        Found::Value(value)
    })
}

/// Reads an overflow slot outside the object's inline cell without bloating `get_elem_by_name`.
/// Returns `Value::EMPTY` for uninitialized slots so callers fall back to the general path.
#[inline(never)]
fn read_outside_slot(vm: &Vm, object: ObjectId, index: u32) -> Value {
    let value = vm
        .heap
        .outside_value(object, index)
        .unwrap_or(Value::UNDEFINED);
    if value.is_empty() {
        Value::EMPTY
    } else {
        value
    }
}

#[inline(always)]
fn read_slot_fast(vm: &Vm, object: ObjectId, g: usize, inline_cap: u16, offset: u16) -> Value {
    if offset < inline_cap {
        let base = g << 1;
        return vm
            .heap
            .cells
            .as_flattened()
            .get(base + 4 + usize::from(offset))
            .copied()
            .map_or(Value::EMPTY, Value::from_bits);
    }
    read_outside_slot(vm, object, u32::from(offset) - u32::from(inline_cap))
}

/// Reads `object[text]` on an ordinary object, or returns `Value::EMPTY` with nothing changed.
/// Inlined into `get_elem_by_name` so cached text reads pay one load and one 64-bit compare.
#[inline(always)]
pub(super) fn read_text(vm: &mut Vm, object: ObjectId, key: Value, text: StringId) -> Value {
    let g = object.raw() as usize;
    let flat = vm.heap.cells.as_flattened();
    let base = g << 1;
    let Some(&[w0, w1, _, w3]) = flat.get(base..).and_then(|s| s.first_chunk::<4>()) else {
        return Value::EMPTY;
    };
    let shape = ShapeId(w0 as u32);
    let elements = w1 as u32;
    let w3_lo = w3 as u32;
    if (((w3_lo & 0x00FF_0000) ^ ((ObjectKind::Ordinary as u32) << 16)) | elements) != 0 {
        return read_slow(vm, object, key);
    }
    if shape.0.wrapping_sub(ShapeId::FIRST_DYNAMIC)
        < crate::string::MAX_CACHED_SHAPE - ShapeId::FIRST_DYNAMIC
    {
        let inline_cap = (w3_lo >> 24) as u16;
        if let Some(offset) = vm.heap.strings.text_places.find(shape, text) {
            if offset < inline_cap {
                return flat
                    .get(base + 4 + usize::from(offset))
                    .copied()
                    .map_or(Value::EMPTY, Value::from_bits);
            }
            if offset == crate::string::MISSING_OFFSET {
                if vm
                    .heap
                    .strings
                    .text_places
                    .missing_valid((w0 >> 32) as u32, vm.heap.shapes.global_proto_epoch_u32())
                {
                    return Value::UNDEFINED;
                }
                return read_dynamic_miss(vm, object, g, shape, inline_cap, key, text);
            }
            if let Some(buffer) = crate::value::OverflowId::from_raw((w1 >> 32) as u32) {
                let index = usize::from(offset) - usize::from(inline_cap);
                debug_assert!(index < buffer.room());
                return flat
                    .get(buffer.first() + index)
                    .copied()
                    .map_or(Value::EMPTY, Value::from_bits);
            }
            return read_outside_slot(vm, object, u32::from(offset) - u32::from(inline_cap));
        }
        return read_dynamic_miss(vm, object, g, shape, inline_cap, key, text);
    }
    if shape == ShapeId::DICT {
        return read_dict(vm, object, (w1 >> 32) as u32, key, text);
    }
    if shape.is_dynamic() {
        return read_dynamic_miss(vm, object, g, shape, (w3_lo >> 24) as u16, key, text);
    }
    read_slow(vm, object, key)
}

/// Resolves a dynamic-shape text read on cache miss and records non-accessor own slot offsets.
/// Kept out of line so `get_elem_by_name` stays small and spill-free on cache hits.
#[inline(never)]
fn read_dynamic_miss(
    vm: &mut Vm,
    object: ObjectId,
    g: usize,
    shape: ShapeId,
    inline_cap: u16,
    key: Value,
    text: StringId,
) -> Value {
    let gc = vm.heap.gc_count() as u32;
    if let Some(offset) = vm.name_lists.hint_slot(shape, text, gc) {
        vm.heap.strings.text_places.insert(shape, text, offset);
        return read_slot_fast(vm, object, g, inline_cap, offset);
    }
    if let Some(atom) = vm.heap.strings.key_atom(text)
        && let Some(slot) = place(vm, shape, atom)
    {
        if slot.flags.is_accessor() {
            return Value::EMPTY;
        }
        vm.heap.strings.text_places.insert(shape, text, slot.offset);
        return read_slot_fast(vm, object, g, inline_cap, slot.offset);
    }
    match find(vm, object, key) {
        Some(Found::Value(value)) => value,
        Some(Found::Missing) => {
            if shape.0 < crate::string::MAX_CACHED_SHAPE
                && let Some(proto_id) = vm.heap.header(object).proto
                && Some(proto_id) == vm.intrinsics.object_proto
            {
                super::ic::watch(vm, proto_id, None);
                let epoch = vm.fresh_global_proto_epoch_u32();
                vm.heap
                    .strings
                    .text_places
                    .insert_missing(shape, text, proto_id.raw(), epoch);
            }
            Value::UNDEFINED
        }
        Some(Found::Computed) | None => Value::EMPTY,
    }
}

/// Reads an own dictionary entry out of line so `keyed::read` keeps its small frame on dynamic
/// shapes while dictionary hits still skip `find` and `Name::of`.
#[inline(never)]
fn read_dict(vm: &mut Vm, object: ObjectId, aux: u32, key: Value, text: StringId) -> Value {
    if let Some((epoch, pos)) = vm
        .name_lists
        .hint_dict(aux, text, vm.heap.gc_count() as u32)
        && let Some(dict) = vm.heap.dicts.get_raw(aux)
        && dict.layout_epoch() == epoch
        && let Some(entry) = dict.slots().get(pos as usize)
        && !entry.flags.is_accessor()
        && !entry.value.is_empty()
    {
        return entry.value;
    }
    if let Some(atom) = vm.heap.strings.key_atom(text)
        && let Some(entry) = vm.heap.dicts.get_raw(aux).and_then(|dict| dict.get(atom))
    {
        return if entry.flags.is_accessor() || entry.value.is_empty() {
            Value::EMPTY
        } else {
            entry.value
        };
    }
    read_slow(vm, object, key)
}

#[inline(never)]
pub(super) fn read_slow(vm: &mut Vm, object: ObjectId, key: Value) -> Value {
    if let Some(text) = key.as_string()
        && let Some(index) = vm.name_lists.hint_index(text, vm.heap.gc_count() as u32)
    {
        let g = object.raw() as usize;
        if let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) {
            let shape = ShapeId(g0[0] as u32);
            let elements = g0[1] as u32;
            let kind = ((g1[1] >> 16) & 0xFF) as u8;
            if elements != 0
                && (kind == ObjectKind::Ordinary as u8 || kind == ObjectKind::Array as u8)
                && shape != ShapeId::PROXY
                && let Some(elems_id) = crate::value::ElementsId::from_raw(elements)
                && let Some(value) = vm.heap.elements.get_elem(elems_id, index)
                && !value.is_empty()
            {
                return value;
            }
        }
    }
    match find(vm, object, key) {
        Some(Found::Value(value)) => value,
        Some(Found::Missing) => Value::UNDEFINED,
        Some(Found::Computed) | None => Value::EMPTY,
    }
}
#[inline(never)]
pub(super) fn has(vm: &mut Vm, object: ObjectId, key: Value) -> Option<bool> {
    Some(!matches!(find(vm, object, key)?, Found::Missing))
}
/// Writes an own data slot using the already-loaded inline capacity and overflow handle,
/// skipping `write_own_slot` when an inline slot or presized overflow buffer already fits.
#[inline(always)]
fn write_slot_fast(
    vm: &mut Vm,
    id: ObjectId,
    aux: u32,
    flags: u16,
    inline_cap: u16,
    offset: u16,
    value: Value,
) -> bool {
    if offset < inline_cap {
        if value.is_gc_managed() {
            vm.heap.set_inline_value(id, offset as u8, value);
        } else {
            vm.heap.set_inline_primitive(id, offset as u8, value);
        }
        return true;
    }
    let index = offset - inline_cap;
    if let Some(buffer) = OverflowId::from_raw(aux)
        && usize::from(index) < buffer.room()
    {
        if value.is_gc_managed() && flags & FLAG_CLEAN != 0 {
            vm.heap.record_write(id);
        }
        return vm.heap.set_outside_at(buffer, u32::from(index), value);
    }
    write_own_slot(vm, id, offset, value).is_ok()
}
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn write_dynamic_slot(
    vm: &mut Vm,
    id: ObjectId,
    g: usize,
    aux: u32,
    flags: u16,
    inline_cap: u16,
    slot: crate::shape::PropSlot,
    value: Value,
) -> bool {
    if !slot.flags.is_writable() || slot.flags.is_accessor() {
        return false;
    }
    if flags & FLAG_IS_PROTO != 0 {
        if read_slot_fast(vm, id, g, inline_cap, slot.offset).to_bits() == value.to_bits() {
            return true;
        }
        let written = write_slot_fast(vm, id, aux, flags, inline_cap, slot.offset, value);
        if written {
            vm.heap.shapes.bump_proto_for_object(id);
        }
        return written;
    }
    write_slot_fast(vm, id, aux, flags, inline_cap, slot.offset, value)
}
#[cold]
#[inline(never)]
fn may_add_proto(vm: &mut Vm, proto_raw: u32, atom: Atom) -> bool {
    may_add(vm, ObjectId::from_raw(proto_raw), atom)
}
#[cold]
#[inline(never)]
fn ensure_clean_add_proto_raw(vm: &mut Vm, proto_raw: u32) -> bool {
    ObjectId::from_raw(proto_raw).is_some_and(|proto| super::ic::ensure_clean_add_proto(vm, proto))
}
/// Adds a known non-index text property along a recorded default-flag transition without
/// touching `write_slow` or `add_computed`; guards match `ic::mega::write_by_name`.
#[inline(never)]
fn add_known_transition(
    vm: &mut Vm,
    id: ObjectId,
    word0: u64,
    aux_word3: u64,
    text_atom: u64,
    value: Value,
) -> bool {
    let shape = ShapeId(word0 as u32);
    let proto_raw = (word0 >> 32) as u32;
    let aux = aux_word3 as u32;
    let flags = (aux_word3 >> 32) as u16;
    let inline_cap = (aux_word3 >> 56) as u16;
    let text = StringId(text_atom as u32);
    let atom_bits = (text_atom >> 32) as u32;
    let maybe_proto = atom_bits & (1 << 31) != 0;
    let atom = Atom(atom_bits & !(1 << 31));
    if flags & (FLAG_EXTENSIBLE | FLAG_IS_PROTO) == FLAG_EXTENSIBLE
        && let Some(next) = vm
            .heap
            .shapes
            .find_transition(shape, atom, PropertyFlags::DEFAULT)
        && let Some(next_shape) = vm.heap.shapes.shape(next)
    {
        let offset = next_shape.last_slot().offset;
        if proto_raw != 0 {
            if maybe_proto && vm.atoms.resolve(atom) == Some("__proto__") {
                return false;
            }
            if !vm.heap.shapes.is_clean_add_proto(proto_raw) && !may_add_proto(vm, proto_raw, atom)
            {
                return false;
            }
        }
        if !write_slot_fast(vm, id, aux, flags, inline_cap, offset, value) {
            return false;
        }
        if flags & FLAG_CLEAN == 0 {
            vm.heap.set_shape_admitted(id, next);
        } else {
            vm.heap.set_shape(id, next);
        }
        return true;
    }
    add_known_named(vm, id, text, atom, value)
}
/// Stores a small non-negative integer key on an extensible ordinary object without formatting
/// the index or walking a clean prototype chain.
#[inline(never)]
fn write_small_index(
    vm: &mut Vm,
    object: ObjectId,
    word0: u64,
    elems_flags: u64,
    index: u32,
    value: Value,
) -> bool {
    let flags = (elems_flags >> 32) as u16;
    if flags & (FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_SHARED_ELEMENTS) != FLAG_EXTENSIBLE {
        return false;
    }
    let shape = ShapeId(word0 as u32);
    if shape.is_dynamic() {
        let Some(atom) = Atom::of_static(StringId(1 + u32::from(b'0') + index)) else {
            return false;
        };
        if vm.heap.shapes.lookup(shape, atom).is_some() {
            return false;
        }
    } else if shape != ShapeId::EMPTY {
        return false;
    }
    let proto_raw = (word0 >> 32) as u32;
    if proto_raw != 0
        && !vm.heap.shapes.is_clean_add_proto(proto_raw)
        && !ensure_clean_add_proto_raw(vm, proto_raw)
    {
        return false;
    }
    if let Some(elems_id) = ElementsId::from_raw(elems_flags as u32)
        && vm.heap.elements.set_elem(elems_id, index, value)
    {
        return true;
    }
    store_element(vm, object, index, value);
    true
}
/// Adds a property whose atom is already known and absent on `id`, skipping `enter_string`
/// and a second own-property lookup while checking prototype additions via `ProtoCache`.
#[inline(never)]
fn add_known_named(vm: &mut Vm, id: ObjectId, text: StringId, atom: Atom, value: Value) -> bool {
    let header = vm.heap.header(id);
    if !header.is_extensible() {
        return false;
    }
    let name = Name {
        atom: Some(atom),
        kind: NameKind::Text(text),
    };
    let allowed = may_add(vm, header.proto, atom) || accept_addition(vm, header.proto, name);
    allowed && add_computed(vm, id, header, atom, value).is_ok()
}
#[inline(never)]
fn write_named_id(vm: &mut Vm, object: ObjectId, text: StringId, value: Value) -> bool {
    let header = vm.heap.header(object);
    write_named(vm, object, header, text, value)
}
#[inline(never)]
fn write_slow(vm: &mut Vm, object: ObjectId, key: Value, value: Value) -> bool {
    let header = vm.heap.header(object);
    if !is_plain(&header) {
        return false;
    }
    match key.as_string() {
        Some(text) => write_named(vm, object, header, text, value),
        None => write_element(vm, object, header, key, value),
    }
}
/// Overwrites an existing dictionary entry in one arena borrow, or routes misses to addition.
/// Keeps `keyed::write` small while avoiding `ObjHeader` decoding and repeated dict lookups.
#[inline(never)]
fn write_dict_atom(
    vm: &mut Vm,
    object: ObjectId,
    aux: u32,
    flags: u16,
    text: StringId,
    atom: Atom,
    value: Value,
) -> bool {
    let status = vm
        .heap
        .dicts
        .get_raw_mut_storing(aux, Value::UNDEFINED)
        .map(|mut dict| dict.overwrite_data(atom, value));
    let Some(status) = status else {
        return write_named_id(vm, object, text, value);
    };
    if status >= 0 {
        if value.is_gc_managed() {
            vm.heap.dicts.note_write_at(aux, status as usize);
        }
        if flags & FLAG_IS_PROTO != 0 {
            vm.heap.shapes.bump_proto_for_object(object);
        }
        return true;
    }
    if status == crate::shape::DictObject::WRITE_SAME {
        return true;
    }
    if status == crate::shape::DictObject::WRITE_REJECTED {
        return false;
    }
    add_known_named(vm, object, text, atom, value)
}
/// Assigns `object[key] = value` if that calls nothing and is allowed. Otherwise this returns
/// false and has changed nothing. The caller has made sure that it is not the global object.
#[inline(always)]
pub(super) fn write(vm: &mut Vm, object: ObjectId, key: Value, value: Value) -> bool {
    let g = object.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return false;
    };
    let shape = ShapeId(g0[0] as u32);
    let elements = g0[1] as u32;
    let word3 = g1[1];
    let kind = ((word3 >> 16) & 0xFF) as u8;
    let flags = word3 as u16;
    let Some(text) = key.as_string() else {
        if let Some(symbol) = key.as_symbol() {
            return write_symbol(vm, object, symbol, value);
        }
        if kind == ObjectKind::Ordinary as u8
            && let Some(idx) = key.as_i32()
            && (0..10).contains(&idx)
            && write_small_index(
                vm,
                object,
                g0[0],
                u64::from(elements) | (u64::from(flags) << 32),
                idx as u32,
                value,
            )
        {
            return true;
        }
        return write_slow(vm, object, key, value);
    };
    if kind == ObjectKind::Ordinary as u8
        && let Some((atom, maybe_proto)) = vm.heap.strings.non_index_key_atom(text)
    {
        debug_assert!(vm.atoms.index_of(atom).is_none());
        debug_assert!(!atom.is_symbol());
        let aux = (g0[1] >> 32) as u32;
        if shape == ShapeId::DICT {
            return write_dict_atom(vm, object, aux, flags, text, atom, value);
        }
        let inline_cap = ((word3 >> 24) & 0xFF) as u16;
        if shape.is_dynamic()
            && let Some(slot) = place_inline(vm, shape, atom)
        {
            return write_dynamic_slot(vm, object, g, aux, flags, inline_cap, slot, value);
        }
        if shape == ShapeId::EMPTY || shape.is_dynamic() {
            let aux_word3 = u64::from(aux) | (u64::from(word3 as u32) << 32);
            let atom_bits = atom.0 | (u32::from(maybe_proto) << 31);
            let text_atom = u64::from(text.0) | (u64::from(atom_bits) << 32);
            return add_known_transition(vm, object, g0[0], aux_word3, text_atom, value);
        }
    }
    write_slow(vm, object, key, value)
}
fn write_named(vm: &mut Vm, id: ObjectId, header: ObjHeader, text: StringId, value: Value) -> bool {
    if header.elements.is_some() && text_index(vm, text).is_some() {
        return false;
    }
    let (atom, is_new) = enter_string(vm, text);
    if !is_new
        && header.shape != ShapeId::EMPTY
        && let Some(written) = plain_object::overwrite(vm, id, header, atom, value)
    {
        return written;
    }
    if !header.is_extensible() {
        return false;
    }
    let name = Name {
        atom: (!is_new).then_some(atom),
        kind: NameKind::Text(text),
    };
    let allowed = if is_new {
        accept_addition(vm, header.proto, name)
    } else {
        may_add(vm, header.proto, atom) || accept_addition(vm, header.proto, name)
    };
    allowed && add_computed(vm, id, header, atom, value).is_ok()
}
/// Stores an element. An index can also be the name of a property, and then the general path has
/// to decide about it.
fn write_element(vm: &mut Vm, id: ObjectId, header: ObjHeader, key: Value, value: Value) -> bool {
    if !key.is_number() || !header.is_extensible() {
        return false;
    }
    let Some(name) = Name::of(vm, key) else {
        return false;
    };
    let NameKind::Index(index) = name.kind else {
        return false;
    };
    if owns_name(vm, id, name) || !accept_addition(vm, header.proto, name) {
        return false;
    }
    store_element(vm, id, index, value);
    true
}
fn owns_name(vm: &Vm, id: ObjectId, name: Name) -> bool {
    name.atom
        .is_some_and(|atom| own_private(vm, id, atom).is_some())
}
/// Whether no object from `start` up has a say in adding `name` to one that inherits from it. A
/// setter, a read-only value or an exotic object has, and elements can be frozen.
fn accept_addition(vm: &Vm, start: Option<ObjectId>, name: Name) -> bool {
    let mut current = start;
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if !is_plain(&header) || header.elements.is_some() && name.index(vm).is_some() {
            return false;
        }
        let own = name.atom.and_then(|atom| own_private(vm, id, atom));
        if let Some((flags, _, _)) = own {
            return flags.is_writable() && !flags.is_accessor();
        }
        current = header.proto;
    }
    true
}
/// Deletes `target[key]`. False means that nothing has changed, and then the general path knows
/// whether that is an error. The caller has made sure that this is not the global object.
#[inline(never)]
pub(super) fn delete(vm: &mut Vm, target: Value, key: Value) -> bool {
    let plain = target
        .as_object()
        .map(|id| (id, vm.heap.header(id)))
        .filter(|(_, header)| is_plain(header));
    let Some((id, header)) = plain else {
        return false;
    };
    let Some(name) = Name::of(vm, key) else {
        return false;
    };
    if let Some(index) = header.elements.and_then(|_| name.index(vm)) {
        return !owns_name(vm, id, name) && matches!(remove_dense_element(vm, id, index), Ok(true));
    }
    // No object has a property of a name that was never stored.
    // So there is nothing to delete then.
    name.atom
        .is_none_or(|atom| plain_object::delete(vm, id, atom, false) == Some(true))
}
/// The same for a name in the source, of which there are few. Objects that lose one of those
/// can share a new shape and stay fast to read.
pub(super) fn delete_named(vm: &mut Vm, target: Value, atom: Atom) -> bool {
    let id = target.as_object();
    id.and_then(|id| plain_object::delete(vm, id, atom, true)) == Some(true)
}
fn plain_ancestor(vm: &Vm, pid: ObjectId) -> Option<ObjHeader> {
    if is_global(vm, pid) {
        return None;
    }
    let h = vm.heap.header(pid);
    let plain = h.kind == ObjectKind::Ordinary && h.elements.is_none() && h.shape != ShapeId::PROXY;
    plain.then_some(h)
}
fn proto_lookup(vm: &mut Vm, proto: Option<ObjectId>, atom: Option<Atom>) -> Option<bool> {
    let mut current = proto;
    while let Some(pid) = current {
        let h = plain_ancestor(vm, pid)?;
        if let Some(atom) = atom {
            let found = if h.shape.is_dynamic() {
                place(vm, h.shape, atom).is_some()
            } else if h.shape == ShapeId::DICT {
                vm.heap.dicts.get_raw(h.aux)?.contains_key(atom)
            } else {
                false
            };
            if found {
                return Some(true);
            }
        }
        current = h.proto;
    }
    Some(false)
}
#[inline(never)]
pub(super) fn in_op_in_loop(vm: &mut Vm, pin: Pin, word: u32, payload: u32) -> Option<NonZeroI32> {
    let key = pin.reg(usize::from(payload as u8));
    if let Some(symbol) = key.as_symbol() {
        return in_symbol_in_loop(vm, pin, word, payload, symbol);
    }
    let target = pin.reg(usize::from((payload >> 8) as u8));
    let id = target.as_object()?;
    if is_global(vm, id) {
        return None;
    }
    let text = key.as_string()?;
    let g = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(g..)?.first_chunk::<2>()?;
    let shape = ShapeId(g0[0] as u32);
    let elements = g0[1] as u32;
    let word3 = g1[1];
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if kind != ObjectKind::Ordinary as u8 || elements != 0 || shape == ShapeId::PROXY {
        return None;
    }
    let atom = match vm.heap.strings.key_atom(text) {
        Some(atom) => Some(atom),
        None => {
            let gc = vm.heap.gc_count() as u32;
            let atoms_live = vm.atoms.live_len() as u32;
            if vm.name_lists.is_missing_atom(text, gc, atoms_live) {
                None
            } else {
                let found = find_string_atom(vm, text);
                if found.is_none() {
                    vm.name_lists.note_missing_atom(text, gc, atoms_live);
                }
                found
            }
        }
    };
    let dst = usize::from(decode_bx(word) as u8);
    let Some(atom) = atom else {
        let proto = ObjectId::from_raw((g0[0] >> 32) as u32);
        if proto.is_none_or(|p| crate::vm::name_lists::is_known_empty_for_in_proto(vm, p)) {
            pin.set_reg(dst, Value::FALSE);
            return Some(STEP_TWO);
        }
        proto_lookup(vm, proto, None)?;
        pin.set_reg(dst, Value::FALSE);
        return Some(STEP_TWO);
    };
    if shape.is_dynamic() && place(vm, shape, atom).is_some() {
        pin.set_reg(dst, Value::TRUE);
        return Some(STEP_TWO);
    }
    if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if vm.heap.dicts.get_raw(aux)?.contains_key(atom) {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    }
    let proto = ObjectId::from_raw((g0[0] >> 32) as u32);
    let found = proto_lookup(vm, proto, Some(atom))?;
    pin.set_reg(dst, if found { Value::TRUE } else { Value::FALSE });
    Some(STEP_TWO)
}
/// Reads `id[symbol]` for non-exotic objects through `ProtoCache`'s shape and prototype tables.
/// Accessors, proxies, host objects, private names, and globals return `Value::EMPTY`.
#[inline(never)]
pub(super) fn read_symbol(vm: &mut Vm, id: ObjectId, symbol: SymbolId) -> Value {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || is_global(vm, id) {
        return Value::EMPTY;
    }
    let g = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return Value::EMPTY;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if is_exotic_raw(shape, kind) {
        return Value::EMPTY;
    }
    if shape.is_dynamic() {
        if let Some(slot) = place_inline(vm, shape, atom) {
            if slot.flags.is_accessor() {
                return Value::EMPTY;
            }
            return read_slot_fast(vm, id, g, ((word3 >> 24) & 0xFF) as u16, slot.offset);
        }
    } else if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if let Some(entry) = vm.heap.dicts.get_raw(aux).and_then(|d| d.get(atom)) {
            return if entry.flags.is_accessor() || entry.value.is_empty() {
                Value::EMPTY
            } else {
                entry.value
            };
        }
    } else if shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY {
        return Value::EMPTY;
    }
    let Some(proto) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        return Value::UNDEFINED;
    };
    probe_or_search(vm, proto, atom)
}

/// Reads `str[symbol]` directly from `String.prototype` through `ProtoCache`.
/// Private names, accessors, and exotic prototypes return `Value::EMPTY` for the slow path.
#[inline(never)]
pub(super) fn read_string_symbol(vm: &mut Vm, symbol: SymbolId) -> Value {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) {
        return Value::EMPTY;
    }
    let Some(proto) = vm.intrinsics.string_proto else {
        return Value::UNDEFINED;
    };
    probe_or_search(vm, proto, atom)
}

/// Assigns `id[symbol] = value` for non-exotic objects without leaving the keyed path.
/// Setters, read-only slots, non-extensible adds, proxies, and hosts return `false`.
#[inline(never)]
pub(super) fn write_symbol(vm: &mut Vm, id: ObjectId, symbol: SymbolId, value: Value) -> bool {
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || is_global(vm, id) {
        return false;
    }
    let g = id.raw() as usize;
    let Some(&[g0, g1]) = vm.heap.cells.get(g..).and_then(|s| s.first_chunk::<2>()) else {
        return false;
    };
    let shape = ShapeId(g0[0] as u32);
    let word3 = g1[1];
    let flags = word3 as u16;
    let kind = ((word3 >> 16) & 0xFF) as u8;
    if is_exotic_raw(shape, kind) {
        return false;
    }
    if shape.is_dynamic()
        && let Some(slot) = place_inline(vm, shape, atom)
    {
        let inline_cap = ((word3 >> 24) & 0xFF) as u16;
        return write_dynamic_slot(
            vm,
            id,
            g,
            (g0[1] >> 32) as u32,
            flags,
            inline_cap,
            slot,
            value,
        );
    }
    if shape == ShapeId::DICT {
        return plain_object::assign(vm, id, atom, value);
    }
    if kind != ObjectKind::Ordinary as u8 {
        return false;
    }
    let header = vm.heap.header(id);
    header.is_extensible()
        && may_add(vm, header.proto, atom)
        && add_computed(vm, id, header, atom, value).is_ok()
}
/// Evaluates `symbol in target` inside `loop_ops::run` via `ProtoCache` without `exec_ext`.
/// Proxies, host objects, globals, non-object targets, and private names bail to `exec_ext`.
#[inline(never)]
fn in_symbol_in_loop(
    vm: &mut Vm,
    pin: Pin,
    word: u32,
    payload: u32,
    symbol: SymbolId,
) -> Option<NonZeroI32> {
    let id = pin.reg(usize::from((payload >> 8) as u8)).as_object()?;
    let atom = Atom::from_symbol(symbol);
    if is_private_atom(atom) || is_global(vm, id) {
        return None;
    }
    let g = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(g..)?.first_chunk::<2>()?;
    let shape = ShapeId(g0[0] as u32);
    let kind = ((g1[1] >> 16) & 0xFF) as u8;
    if is_exotic_raw(shape, kind) {
        return None;
    }
    let dst = usize::from(decode_bx(word) as u8);
    if shape.is_dynamic() {
        if place_inline(vm, shape, atom).is_some() {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    } else if shape == ShapeId::DICT {
        let aux = (g0[1] >> 32) as u32;
        if vm.heap.dicts.get_raw(aux)?.contains_key(atom) {
            pin.set_reg(dst, Value::TRUE);
            return Some(STEP_TWO);
        }
    } else if shape != ShapeId::EMPTY && shape != ShapeId::DENSE_ARRAY {
        return None;
    }
    let Some(proto) = ObjectId::from_raw((g0[0] >> 32) as u32) else {
        pin.set_reg(dst, Value::FALSE);
        return Some(STEP_TWO);
    };
    let found = probe_has_on_proto(vm, proto, atom)?;
    pin.set_reg(dst, crate::vm::dispatch_cold::bool_value(found));
    Some(STEP_TWO)
}
