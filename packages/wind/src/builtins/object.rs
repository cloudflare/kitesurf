// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Object` builtins and shared property-descriptor helpers.
use crate::atom::{Atom, format_u32, format_usize};
use crate::error::{ErrorKind, error_parts};
use crate::heap::{ElementsKind, FLAG_EXTENSIBLE, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::platform::math;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property, set_element, set_property};
use alloc::borrow::Cow;

use super::{
    FALSE, R, TRUE, arg, array_len, ctor, err, fresh_object, make_array_owned, proxy, sval,
    with_roots,
};

// Once a closure has real length and name properties, a missing one was deleted.
// Synthesizing it again would hide the inherited value and undo that deletion.
pub(crate) const CLOSURE_META_FLAG: u16 = 1 << 14;
#[rustfmt::skip]
mod imp {
use super::*;
use alloc::format;
use alloc::borrow::ToOwned;
use alloc::vec::Vec;
use crate::builtins::meta::{self, MethodSpec};
use super::keys::{own_keys, own_keys_into, KeyFilter};
use super::integrity::{
    object_freeze, object_is_frozen, object_is_sealed, object_prevent_extensions, object_seal,
};
const ENUM: PropertyFlags = PropertyFlags::ENUMERABLE;
pub(super) const CONF: PropertyFlags = PropertyFlags::CONFIGURABLE;
pub(super) const WRITE: PropertyFlags = PropertyFlags::WRITABLE;
const METHOD_FLAGS: PropertyFlags = WRITE.union(CONF);
const META_FLAGS: PropertyFlags = CONF;
const DATA_DEFAULT: PropertyFlags = PropertyFlags::DEFAULT;
const PROTO_PREFIX: &str = "Object prototype may only be an Object or null: ";
const NOT_ITERABLE_SUFFIX: &str =
    " is not iterable (cannot read property Symbol(Symbol.iterator))";
pub(crate) type Host<'a> = &'a mut dyn HostHooks<Vm>;
/// Partial property descriptor used by `Object.defineProperty` and friends.
#[derive(Clone, Copy, Default)]
pub(crate) struct Desc {
    pub value: Option<Value>, pub get: Option<Value>, pub set: Option<Value>,
    pub writable: Option<bool>, pub enumerable: Option<bool>, pub configurable: Option<bool>,
}
impl Desc {
    pub(super) fn accessor(&self) -> bool { self.get.is_some() || self.set.is_some() }
    /// Builds a full data descriptor from attribute flags.
    pub(crate) fn data(value: Value, flags: PropertyFlags) -> Self { Self { value: Some(value), writable: Some(flags.is_writable()), enumerable: Some(flags.contains(ENUM)), configurable: Some(flags.contains(CONF)), ..Self::default() } }
}
impl From<PropDesc> for Desc {
    fn from(desc: PropDesc) -> Self {
        Self { value: desc.value, get: desc.get, set: desc.set, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable }
    }
}
impl From<&Desc> for PropDesc {
    fn from(desc: &Desc) -> Self {
        Self { value: desc.value, get: desc.get, set: desc.set, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable }
    }
}
/// One own property entry read from a shape, dictionary, or elements store.
#[derive(Clone, Copy)]
pub(crate) struct OwnEntry { pub flags: PropertyFlags, pub value: Value, pub setter: Value }
/// Canonical property key after ToPropertyKey, split by storage kind.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyKind { Index(u32), Atom(Atom) }
/// Returns true when `value` is a callable object, including callable proxies.
pub(crate) fn is_callable(vm: &Vm, value: Value) -> bool { proxy::is_callable_value(vm, value) }
pub(super) fn convert_dict(vm: &mut Vm, id: ObjectId) -> R<()> { crate::builtins::reflect::ensure_dict(vm, id).map(|_| ()) }
pub(crate) fn bump_proto(vm: &mut Vm, id: ObjectId) { if vm.heap.header(id).flags & crate::heap::FLAG_IS_PROTO != 0 { vm.heap.shapes.bump_proto_for_object(id); } }
/// Adds the properties that the object has had all along, but that nothing has looked for yet.
/// Closures and boxed strings only get some of theirs when that happens.
pub(super) fn complete(vm: &mut Vm, id: ObjectId) -> R<()> { crate::vm::materialize_closure_meta(vm, id) }
/// Reads one own property entry without consulting the prototype chain.
pub(crate) fn own_entry(vm: &Vm, id: ObjectId, atom: Atom) -> Option<OwnEntry> {
    let h = vm.heap.header(id);
    if h.shape == ShapeId::DICT {
        let e = vm.heap.dicts.get_raw(h.aux)?.get(atom)?;
        return Some(OwnEntry { flags: e.flags, value: e.value, setter: e.setter });
    }
    let slot = vm.heap.shapes.lookup(h.shape, atom)?;
    let raw = crate::vm::property::read_own_slot(vm, id, h, slot.offset);
    let (value, setter) = if slot.flags.is_accessor() {
        crate::vm::property::read_shaped_accessor(vm, slot.flags, raw)
    } else {
        (raw, Value::UNDEFINED)
    };
    Some(OwnEntry { flags: slot.flags.without_accessor_pair(), value, setter })
}
pub(crate) fn element_value(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> { let value = vm.heap.elements.get_elem(vm.heap.elements_of(id)?, index)?; (!value.is_empty()).then_some(value) }
pub(super) fn index_atom(vm: &mut Vm, index: u32) -> Atom { vm.atoms.intern_u32(index) }
pub(crate) fn key_atom(vm: &mut Vm, key: KeyKind) -> Atom {
    match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom }
}
fn remove_element(vm: &mut Vm, id: ObjectId, index: u32) -> R<()> {
    if let Some(mut kind) = vm.heap.own_elements(id).and_then(|e| vm.heap.elements.get_mut(e)) {
        if matches!(
            &*kind,
            ElementsKind::PackedI32(_)
                | ElementsKind::PackedF64(_)
                | ElementsKind::InlineI32 { .. }
                | ElementsKind::InlineValue(_)
        ) {
            kind.promote_to_values();
        }
        match &mut *kind { ElementsKind::PackedValues(values) => { if let Some(slot) = values.get_mut(index as usize) { *slot = Value::EMPTY; } } ElementsKind::Sparse(map) => { map.remove(&index); } _ => {} }
    }
    bump_proto(vm, id); Ok(())
}
pub(crate) fn parse_index_string(text: &str) -> Option<u32> { if text.is_empty() || text.len() > 10 || (text != "0" && text.starts_with('0')) || !text.bytes().all(|b| b.is_ascii_digit()) { return None; } let index = text.parse::<u32>().ok()?; (index != u32::MAX).then_some(index) }
// Most arguments objects have an ordinary kind, so they are told apart by their hidden length,
// callee and Symbol.iterator properties.
fn is_arguments_object(vm: &mut Vm, id: ObjectId) -> bool {
    let h = vm.heap.header(id); if !matches!(h.kind, ObjectKind::Ordinary | ObjectKind::Arguments) || h.proto != vm.intrinsics.object_proto { return false; }
    let Some(length) = own_entry(vm, id, Atom::LENGTH) else { return false; }; let Some(callee) = own_entry(vm, id, Atom::CALLEE) else { return false; };
    let iter_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_ITERATOR); let Some(iterator) = own_entry(vm, id, iter_atom) else { return false; };
    !length.flags.contains(ENUM) && !length.flags.is_accessor() && length.value.as_i32().is_some() && !callee.flags.contains(ENUM) && !iterator.flags.contains(ENUM)
}
pub(crate) fn builtin_tag(vm: &mut Vm, host: Host<'_>, value: Value) -> R<&'static str> {
    let Some(id) = value.as_object() else {
        return Ok(if value.is_string() { "String" } else if value.is_number() { "Number" } else if value.is_bool() { "Boolean" } else { "Object" });
    };
    if crate::builtins::array::is_array_value(vm, host, value)? { return Ok("Array"); }
    if is_callable(vm, value) { return Ok("Function"); }
    let header = vm.heap.header(id);
    Ok(match header.kind {
        ObjectKind::Arguments => "Arguments",
        ObjectKind::RegExp => "RegExp",
        ObjectKind::Date => "Date",
        ObjectKind::Ordinary if crate::builtins::error::is_error_object(vm, id) => "Error",
        ObjectKind::Ordinary if is_arguments_object(vm, id) => "Arguments",
        _ => crate::builtins::number::boxed_tag_name(vm, id).unwrap_or("Object"),
    })
}
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_stdlib_tags(vm: &mut Vm, host: Host<'_>) {
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    for (name, text) in [("Map", "Map"), ("Set", "Set"), ("WeakMap", "WeakMap"), ("WeakSet", "WeakSet"), ("Promise", "Promise"), ("BigInt", "BigInt")] {
        let Some(ctor) = get_global(vm, name) else { continue }; let proto_atom = Atom::PROTOTYPE;
        let Ok(proto) = get_property(vm, host, ctor, proto_atom) else { continue }; let Some(proto_id) = proto.as_object() else { continue };
        let value = sval(vm, text); vm.root_temp(value); let _ = define_data(vm, proto_id, tag_atom, value, PropertyFlags::CONFIGURABLE);
    }
}
/// Converts a property key with ToPropertyKey, preserving Symbol results.
pub fn property_key_atom(vm: &mut Vm, host: Host<'_>, key: Value) -> R<Atom> {
    crate::vm::ops::value_to_atom(vm, host, key)
}
/// Converts a runtime property key into an indexed or atom key.
pub(crate) fn key_kind(vm: &mut Vm, host: Host<'_>, key: Value) -> R<KeyKind> {
    if let Some(symbol) = key.as_symbol() { return Ok(KeyKind::Atom(Atom::from_symbol(symbol))); }
    if let Some(index) = key.as_i32() && let Ok(index) = u32::try_from(index) && index != u32::MAX { return Ok(KeyKind::Index(index)); }
    if key.is_f64() {
        let n = key.as_f64_unchecked();
        if n.is_finite() && n >= 0.0 && math::fract(n) == 0.0 && n <= f64::from(u32::MAX - 1) { return Ok(KeyKind::Index(n as u32)); }
    }
    let atom = property_key_atom(vm, host, key)?;
    if atom.is_symbol() { return Ok(KeyKind::Atom(atom)); }
    let index = vm.atoms.resolve(atom).and_then(parse_index_string);
    Ok(index.map_or(KeyKind::Atom(atom), KeyKind::Index))
}
/// Converts a canonical key back to its JavaScript value form.
pub(crate) fn key_value(vm: &mut Vm, key: KeyKind) -> Value {
    match key {
        KeyKind::Index(index) => {
            let mut buf = [0u8; 20];
            sval(vm, format_usize(index as usize, &mut buf))
        }
        KeyKind::Atom(atom) => crate::vm::atom_key_value(vm, atom),
    }
}
pub(crate) fn own_enumerable_keys(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Vec<Value>> {
    let Some(id) = target.as_object() else { return Ok(Vec::new()) };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host {
        let handle = header.host_handle();
        let all_keys = host.host_own_keys(vm, handle)?;
        return with_roots(vm, |vm| {
            for &key in &all_keys {
                vm.root_temp(key);
            }
            let mut out = Vec::new();
            for &key in &all_keys {
                if !key.is_string() {
                    continue;
                }
                let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? else {
                    continue;
                };
                if desc.enumerable == Some(true) {
                    out.push(key);
                }
            }
            Ok(out)
        });
    }
    if is_proxy_header(header) {
        let candidates = proxy::proxy_own_keys(vm, host, id)?;
        return with_roots(vm, |vm| {
            for &key in &candidates {
                vm.root_temp(key);
            }
            let mut out = Vec::with_capacity(candidates.len());
            for &key in &candidates {
                if key.is_symbol() {
                    continue;
                }
                let Some(desc) = crate::vm::get_own_property_desc(vm, host, target, key)? else {
                    continue;
                };
                if desc.enumerable.unwrap_or(false) {
                    out.push(key);
                }
            }
            Ok(out)
        });
    }
    // Typed array elements live outside the element storage walked below, and an index past
    // a shrunken or detached buffer no longer names a property.
    crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
    let mut out = Vec::new();
    own_keys_into(vm, id, true, false, KeyFilter::StringsOnly, &mut out)?;
    Ok(out)
}
fn own_key_entry(vm: &mut Vm, id: ObjectId, key: KeyKind) -> Option<OwnEntry> {
    match key {
        KeyKind::Index(index) => {
            let h = vm.heap.header(id);
            if let Some((flags, value)) = crate::vm::arguments::mapped_props(vm, id, index) {
                return Some(OwnEntry { flags, value, setter: Value::UNDEFINED });
            }
            if let Some(value) = element_value(vm, id, index).or_else(|| crate::vm::typed_array_get(vm, id, index)) {
                return Some(OwnEntry {
                    flags: crate::vm::property_cold::element_flags(h),
                    value,
                    setter: Value::UNDEFINED,
                });
            }
            let atom = index_atom(vm, index);
            own_entry(vm, id, atom)
        }
        KeyKind::Atom(atom) => own_entry(vm, id, atom),
    }
}
use super::descriptor::entry_from_desc;
pub(super) use super::descriptor::{fresh_entry, merge_desc};
pub(crate) fn store_entry(vm: &mut Vm, id: ObjectId, atom: Atom, entry: OwnEntry) -> R<()> {
    if crate::vm::property::store_in_shape(vm, id, atom, entry.flags, entry.value, entry.setter) {
        return Ok(());
    }
    if entry.flags.is_accessor()
        && super::descriptor::store_accessor_in_shape(
            vm, id, atom, entry.flags, entry.value, entry.setter,
        )
    {
        return Ok(());
    }
    convert_dict(vm, id)?;
    let is_array = vm.heap.header(id).kind == ObjectKind::Array;
    let len_atom = is_array.then_some(Atom::LENGTH);
    let len = if is_array { super::array_len(vm, id) } else { 0 };
    let raw = vm.heap.header(id).aux;
    let replaced = {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else { return Err(err(ErrorKind::InternalError, "invalid dictionary object")); };
        let replaced = dict.insert(atom, entry.flags, entry.value, entry.setter);
        if let Some(la) = len_atom && la != atom && !dict.contains_key(la) { dict.insert(la, WRITE, Value::from_number(f64::from(len)), Value::UNDEFINED); }
        replaced
    };
    if replaced.is_some_and(|old| old.flags.is_accessor()) {
        vm.heap.shapes.bump_own_accessor_epoch();
    }
    bump_proto(vm, id);
    Ok(())
}
/// 10.4.4.3 [[DefineOwnProperty]] for a mapped `arguments` index.
pub(crate) fn define_mapped_index(vm: &mut Vm, id: ObjectId, index: u32, desc: &Desc) -> R<bool> {
    let atom = index_atom(vm, index);
    let Some((flags, current)) = crate::vm::arguments::mapped_props(vm, id, index) else {
        return Ok(false);
    };
    let cur = OwnEntry { flags, value: current, setter: Value::UNDEFINED };
    let Some(merged) = merge_desc(vm, cur, desc) else { return Ok(false); };
    if let Some(value) = desc.value {
        crate::vm::arguments::write_mapped(vm, id, index, value);
    }
    if desc.accessor() || desc.writable == Some(false) {
        crate::vm::arguments::clear_mapping(vm, id, index);
        store_entry(vm, id, atom, merged)?;
        return Ok(true);
    }
    if merged.flags == DATA_DEFAULT {
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(vm.heap.header(id).aux) {
            dict.remove(atom);
        }
        bump_proto(vm, id);
    } else {
        store_entry(vm, id, atom, merged)?;
    }
    Ok(true)
}
fn sync_array_length(vm: &mut Vm, id: ObjectId, len: u32) {
    let atom = Atom::LENGTH;
    let h = vm.heap.header(id);
    if h.shape != ShapeId::DICT { return; }
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(h.aux) && let Some(e) = dict.get_mut(atom) { e.value = Value::from_number(f64::from(len)); }
}
fn define_atom(vm: &mut Vm, id: ObjectId, atom: Atom, desc: &Desc) -> R<bool> {
    complete(vm, id)?;
    if let Some(index) = crate::vm::property_cold::atom_index(vm, atom) {
        if crate::vm::arguments::is_mapped(vm, id, index) {
            return define_mapped_index(vm, id, index, desc);
        }
        convert_dict(vm, id)?;
    }
    let entry = match own_entry(vm, id, atom) {
        Some(cur) => match merge_desc(vm, cur, desc) { Some(v) => v, None => return Ok(false) },
        None if vm.heap.header(id).flags & FLAG_EXTENSIBLE == 0 => return Ok(false),
        None => fresh_entry(desc),
    };
    store_entry(vm, id, atom, entry)?;
    Ok(true)
}
pub(crate) fn define_index(vm: &mut Vm, id: ObjectId, index: u32, desc: &Desc) -> R<bool> {
    if crate::vm::arguments::is_mapped(vm, id, index) {
        return define_mapped_index(vm, id, index, desc);
    }
    let h = vm.heap.header(id);
    let is_array = h.kind == ObjectKind::Array;
    if is_array && index >= super::array_len(vm, id) { let len_atom = Atom::LENGTH; if !crate::builtins::object::array_length::array_length_writable(vm, id, len_atom) { return Ok(false); } }
    let atom = index_atom(vm, index);
    if let Some(value) = element_value(vm, id, index) {
        let Some(merged) = merge_desc(vm, OwnEntry { flags: crate::vm::property_cold::element_flags(vm.heap.header(id)), value, setter: Value::UNDEFINED }, desc) else { return Ok(false) };
        if merged.flags == DATA_DEFAULT && let Some(elements) = vm.heap.own_elements(id) {
            vm.heap.elements.set_elem(elements, index, merged.value);
            bump_proto(vm, id);
            return Ok(true);
        }
        remove_element(vm, id, index)?;
        store_entry(vm, id, atom, merged)?;
        return Ok(true);
    }
    let plain = !desc.accessor() && desc.writable == Some(true) && desc.enumerable == Some(true) && desc.configurable == Some(true);
    if !plain || own_entry(vm, id, atom).is_some() {
        let ok = define_atom(vm, id, atom, desc)?;
        if ok && is_array && index >= super::array_len(vm, id) { if index < crate::builtins::MAX_DENSE_ARRAY_LEN { crate::builtins::object::array_length::size_array_storage(vm, id, index + 1)?; } sync_array_length(vm, id, index + 1); }
        return Ok(ok);
    }
    if vm.heap.header(id).flags & FLAG_EXTENSIBLE == 0 { return Ok(false); }
    let elements = match vm.heap.own_elements(id) {
        Some(e) => e,
        None => {
            let e = vm.heap.alloc_elements(ElementsKind::Empty);
            let mut next = vm.heap.header(id);
            next.elements = Some(e);
            vm.heap.set_header(id, &next);
            e
        }
    };
    vm.heap.elements.set_elem(elements, index, desc.value.unwrap_or(Value::UNDEFINED));
    if is_array { sync_array_length(vm, id, super::array_len(vm, id)); }
    bump_proto(vm, id); Ok(true)
}
/// Defines or updates one own property using ordinary property semantics.
pub(crate) fn define_own(vm: &mut Vm, host: Host<'_>, id: ObjectId, key: KeyKind, desc: &Desc) -> R<bool> {
    if vm.global_object == Some(id) {
        let atom = key_atom(vm, key); let prop_desc = prop_desc(desc);
        if let Some(defined) = crate::vm::define_on_window(vm, host, id, atom, &prop_desc)? { return Ok(defined); }
    }
    complete(vm, id)?; let header = vm.heap.header(id);
    if is_proxy_header(header) || header.kind == ObjectKind::Host {
        let atom = key_atom(vm, key); let prop_desc = prop_desc(desc); let is_proxy = is_proxy_header(header);
        return with_roots(vm, |vm| {
            for value in [desc.value, desc.get, desc.set].into_iter().flatten() { vm.root_temp(value); }
            if is_proxy { proxy::proxy_define_own_property(vm, host, id, atom, &prop_desc) }
            else { crate::builtins::reflect::object_define_own(vm, host, Value::from_object(id), atom, &prop_desc) }
        });
    }
    if header.kind == ObjectKind::TypedArray {
        let atom = key_atom(vm, key);
        if crate::vm::property::is_integer_indexed(vm, id) && crate::vm::property::canonical_numeric_index(vm, atom).is_some() {
            let prop_desc = prop_desc(desc);
            return with_roots(vm, |vm| {
                for value in [desc.value, desc.get, desc.set].into_iter().flatten() { vm.root_temp(value); }
                crate::builtins::reflect::define_typed_numeric(vm, host, id, atom, &prop_desc)
            });
        }
    }
    match key {
        KeyKind::Index(index) => define_index(vm, id, index, desc),
        KeyKind::Atom(atom) => {
            if atom == Atom::LENGTH && vm.heap.kind_of(id) == ObjectKind::Array { return crate::builtins::object::array_length::define_array_length(vm, host, id, atom, desc); }
            let defined = define_atom(vm, id, atom, desc)?;
            if defined { crate::vm::sync_global_definition(vm, id, atom); }
            Ok(defined)
        }
    }
}
pub(super) fn prop_desc(desc: &Desc) -> PropDesc {
    PropDesc { value: desc.value, get: desc.get, set: desc.set, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable }
}
/// Defines a data property on `id` with explicit attributes.
pub(crate) fn define_data(vm: &mut Vm, id: ObjectId, atom: Atom, value: Value, flags: PropertyFlags) -> R<bool> { define_atom(vm, id, atom, &Desc::data(value, flags)) }
/// Defines an accessor property with explicit enumerable/configurable flags.
pub(crate) fn define_accessor(vm: &mut Vm, id: ObjectId, atom: Atom, get: Value, set: Value, enumerable: bool, configurable: bool) -> R<bool> {
    let desc = Desc { get: Some(get), set: Some(set), enumerable: Some(enumerable), configurable: Some(configurable), ..Desc::default() };
    define_atom(vm, id, atom, &desc)
}
/// Looks up a global binding value by name.
pub(crate) fn get_global(vm: &mut Vm, name: &str) -> Option<Value> { let atom = vm.atoms.intern(name); vm.global_binding(atom).map(|b| b.value).filter(|v| !v.is_undefined()) }
/// Sets own `name` and `length` properties on a function object.
pub(crate) fn set_function_meta(vm: &mut Vm, func: Value, name: &str, length: u32) {
    let Some(id) = func.as_object() else { return };
    let (name_atom, length_atom) = (Atom::NAME, Atom::LENGTH);
    let _ = define_data(vm, id, length_atom, Value::from_i32(length as i32), META_FLAGS);
    let value = sval(vm, name); let _ = define_data(vm, id, name_atom, value, META_FLAGS);
}
/// Registers a native method and defines it with method attributes.
pub(crate) fn add_method(
    vm: &mut Vm,
    target: Value,
    name: &'static str,
    func: NativeFnPtr,
    length: u32,
) {
    let mut host = crate::DefaultHost;
    let spec = MethodSpec::named(name, func, length);
    let _ = meta::install_method_one(vm, &mut host, target, spec);
}
pub(crate) fn add_accessor(vm: &mut Vm, target: Value, name: &str, getter: Option<NativeFnPtr>, setter: Option<NativeFnPtr>) {
    let Some(id) = target.as_object() else { return };
    let atom = vm.atoms.intern(name);
    let mut make = |func: NativeFnPtr, prefix: &str, len: u32| { let native = vm.register_native(atom, func); set_function_meta(vm, native, &format!("{prefix} {name}"), len); native };
    let get = getter.map_or(Value::UNDEFINED, |f| make(f, "get", 0));
    let set = setter.map_or(Value::UNDEFINED, |f| make(f, "set", 1));
    let _ = define_accessor(vm, id, atom, get, set, false, true);
}
pub(crate) fn b(value: bool) -> Value { if value { TRUE } else { FALSE } }
/// Requires `value` to be an object, throwing a TypeError otherwise.
pub(crate) fn require_object(value: Value, message: &str) -> R<ObjectId> { value.as_object().ok_or_else(|| err(ErrorKind::TypeError, message)) }
pub(super) fn nn(value: Value) -> R<Value> { if value.is_nullish() { return Err(err(ErrorKind::TypeError, "Cannot convert undefined or null to object")); } Ok(value) }
pub(super) fn own_get(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<Value> {
    match key { KeyKind::Index(i) => crate::vm::get_element(vm, host, target, Value::from_number(f64::from(i))), KeyKind::Atom(atom) => get_property(vm, host, target, atom) }
}
pub(super) fn own_set(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind, value: Value) -> R<bool> {
    match key { KeyKind::Index(i) => set_element(vm, host, target, Value::from_number(f64::from(i)), value, true), KeyKind::Atom(atom) => set_property(vm, host, target, atom, value, true) }
}
pub(crate) fn str_idx(vm: &mut Vm, id: StringId, index: u32) -> Value {
    let unit = vm.heap.string_code_unit_for_index(id, index).unwrap_or(0);
    let id = if unit <= 0xFF { vm.heap.strings.intern_latin1(&[unit as u8]) } else { vm.heap.strings.intern_utf16(&[unit]) };
    Value::from_string(id)
}
pub(crate) fn is_proxy_header(header: ObjHeader) -> bool {
    crate::vm::property_cold::is_proxy_object(header)
}
fn host_keys(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> R<Vec<KeyKind>> {
    let handle = vm.heap.header(id).host_handle();
    let values = host.host_own_keys(vm, handle)?;
    with_roots(vm, |vm| {
        for &value in &values { vm.root_temp(value); }
        let mut keys = Vec::with_capacity(values.len());
        for &value in &values {
            let key = key_kind(vm, host, value)?;
            if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
            keys.push(key);
        }
        Ok(keys)
    })
}
fn proxy_keys(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> R<Vec<KeyKind>> {
    let values = proxy::proxy_own_keys(vm, host, id)?;
    with_roots(vm, |vm| {
        for &value in &values { vm.root_temp(value); }
        let mut keys = Vec::with_capacity(values.len());
        for &value in &values {
            let key = key_kind(vm, host, value)?;
            if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
            keys.push(key);
        }
        Ok(keys)
    })
}
pub(super) fn own_lookup(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<Option<OwnEntry>> {
    let Some(id) = target.as_object() else {
        let Some(string_id) = target.as_string() else { return Ok(None) };
        let len = vm.heap.strings.len(string_id);
        return Ok(match key {
            KeyKind::Index(index) if index < len => Some(OwnEntry { flags: ENUM, value: str_idx(vm, string_id, index), setter: Value::UNDEFINED }),
            KeyKind::Atom(atom) if vm.atoms.resolve(atom).is_some_and(|t| t == "length") => Some(OwnEntry { flags: PropertyFlags::NONE, value: Value::from_i32(len as i32), setter: Value::UNDEFINED }),
            _ => None,
        });
    };
    let header = vm.heap.header(id);
    if let KeyKind::Atom(atom) = key
        && header.kind == ObjectKind::Ordinary
        && !is_proxy_header(header)
        && vm.global_object != Some(id)
        && (header.elements.is_none() || crate::vm::property_cold::atom_index(vm, atom).is_none())
    {
        return Ok(own_entry(vm, id, atom));
    }
    if !is_proxy_header(header) && header.kind != ObjectKind::Host && header.kind != ObjectKind::TypedArray && matches!(key, KeyKind::Index(_)) && vm.global_object != Some(id) {
        if matches!(header.kind, ObjectKind::Closure | ObjectKind::BoxedString) { complete(vm, id)?; }
        return Ok(own_key_entry(vm, id, key));
    }
    let atom = key_atom(vm, key);
    if let Some(desc) = crate::builtins::reflect::object_get_own_descriptor(vm, host, target, atom)? { return Ok(Some(entry_from_desc(&desc))); }
    if vm.global_object == Some(id) && crate::vm::property::is_window_backed(vm, id, atom)
        && let Some(proto) = vm.heap.header(id).proto && vm.heap.header(proto).kind == ObjectKind::Host
    {
        let handle = vm.heap.header(proto).host_handle();
        return with_roots(vm, |vm| {
            let value = key_value(vm, key); vm.root_temp(value);
            let desc = host.host_get_own_prop_desc(vm, handle, value)?;
            Ok(desc.map(|desc| entry_from_desc(&desc)))
        });
    }
    Ok(None)
}
pub(super) fn own_key_list(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Vec<KeyKind>> {
    let target = nn(target)?;
    let Some(id) = target.as_object() else {
        let Some(string_id) = target.as_string() else { return Ok(Vec::new()) };
        let len = vm.heap.strings.len(string_id);
        vm.charge_work(u64::from(len))?;
        let mut keys = Vec::new();
        if keys.try_reserve_exact(len as usize + 1).is_err() {
            return Err(err(ErrorKind::RangeError, "Invalid array length"));
        }
        keys.extend((0..len).map(KeyKind::Index));
        keys.push(KeyKind::Atom(Atom::LENGTH));
        return Ok(keys);
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host { return host_keys(vm, host, id); }
    if is_proxy_header(header) { return proxy_keys(vm, host, id); }
    crate::builtins::typed_array::view::sync_view_buffer(vm, host, id);
    Ok(own_keys(vm, id))
}
fn filter_symbol_keys(keys: Vec<KeyKind>, symbols: bool) -> Vec<KeyKind> {
    keys.into_iter().filter(|key| match key { KeyKind::Index(_) => !symbols, KeyKind::Atom(atom) => atom.is_symbol() == symbols }).collect()
}
pub(super) fn keys_of(vm: &mut Vm, host: Host<'_>, target: Value, symbols: bool) -> R<Vec<KeyKind>> {
    Ok(filter_symbol_keys(own_key_list(vm, host, target)?, symbols))
}
pub(crate) fn object_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if crate::builtins::number::is_construct_call(vm, this, object_ctor) && crate::vm::context_new_target(vm, this).is_some() { let proto = crate::builtins::number::new_target_prototype(vm, host, this, vm.intrinsics.object_proto)?; return with_roots(vm, |vm| Ok(Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, proto)))); }
    let source = arg(args, 0); if source.is_object() { return Ok(source); }
    if !source.is_nullish() { let boxed = crate::builtins::number::box_primitive(vm, host, source)?; if !boxed.is_undefined() { return Ok(boxed); } }
    with_roots(vm, |vm| Ok(Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto))))
}
pub(super) fn is_host_object(vm: &Vm, target: Value) -> bool { target.as_object().is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Host) }
fn object_keys(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { keys_fast(vm, host, args) }
fn object_values(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { collect_kinds(vm, host, args, 1) }
fn object_entries(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { collect_kinds(vm, host, args, 2) }
fn object_assign(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { assign(vm, host, args) }
fn property_name<'a>(vm: &'a Vm, key: KeyKind, buf: &'a mut [u8; 10]) -> Cow<'a, str> {
    match key {
        KeyKind::Index(index) => Cow::Borrowed(format_u32(index, buf)),
        KeyKind::Atom(atom) => match atom.symbol_id() {
            Some(symbol) => Cow::Owned(crate::builtins::describe::value_text(vm, Value::from_symbol(symbol))),
            None => Cow::Borrowed(vm.atoms.resolve(atom).unwrap_or("")),
        },
    }
}
fn define_error(vm: &mut Vm, host: Host<'_>, id: ObjectId, key: KeyKind) -> R<crate::error::JsError> {
    let header = vm.heap.header(id);
    let opaque = header.kind == ObjectKind::Proxy || header.kind == ObjectKind::Host || header.shape == ShapeId::PROXY;
    let missing = !opaque && own_lookup(vm, host, Value::from_object(id), key)?.is_none();
    let mut buf = [0u8; 10];
    let name = property_name(vm, key, &mut buf);
    let name = name.as_ref();
    if missing && header.flags & FLAG_EXTENSIBLE == 0 {
        return Ok(error_parts(
            ErrorKind::TypeError,
            &[
                "Cannot define property ",
                name,
                ", object is not extensible",
            ],
        ));
    }
    Ok(error_parts(ErrorKind::TypeError, &["Cannot redefine property: ", name]))
}
#[optimize(size)]
fn collect_props(vm: &mut Vm, host: Host<'_>, props: Value) -> R<Vec<(KeyKind, Desc)>> {
    let props = nn(props)?;
    let mut pending = Vec::new();
    vm.root_temp(props);
    let keys = own_key_list(vm, host, props)?;
    for &key in &keys {
        if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
    }
    for key in keys {
        let Some(entry) = own_lookup(vm, host, props, key)? else { continue };
        if !entry.flags.contains(ENUM) { continue; }
        let atom = key_atom(vm, key);
        let desc_value = crate::builtins::reflect::object_get(vm, host, props, atom, props)?;
        vm.root_temp(desc_value);
        let desc = to_desc(vm, host, desc_value)?;
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        pending.push((key, desc));
    }
    Ok(pending)
}
#[optimize(size)]
fn define_props(vm: &mut Vm, host: Host<'_>, target: ObjectId, props: Value) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(target));
        let pending = collect_props(vm, host, props)?;
        for (key, desc) in pending {
            if !define_fast(vm, host, target, key, &desc)? {
                return Err(define_error(vm, host, target, key)?);
            }
        }
        Ok(())
    })
}
fn create_class_for_props(
    vm: &Vm,
    proto: Option<ObjectId>,
    pending: &[(KeyKind, Desc)],
) -> SlabClass {
    let mut named: u16 = 0;
    for (key, desc) in pending {
        match key {
            KeyKind::Atom(_) => named = named.saturating_add(1),
            KeyKind::Index(_) => {
                let plain = !desc.accessor()
                    && desc.writable == Some(true)
                    && desc.enumerable == Some(true)
                    && desc.configurable == Some(true);
                if !plain {
                    return SlabClass::Class0;
                }
            }
        }
    }
    crate::vm::class_for_create(vm, proto, (named > 0).then_some(named))
}
#[inline(never)]
#[optimize(size)]
fn create_with_props(
    vm: &mut Vm,
    host: Host<'_>,
    proto_value: Value,
    proto: Option<ObjectId>,
    props: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(proto_value);
        let pending = collect_props(vm, host, props)?;
        let class = create_class_for_props(vm, proto, &pending);
        let id = fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto);
        let value = Value::from_object(id);
        vm.root_temp(value);
        for (key, desc) in pending {
            if !define_fast(vm, host, id, key, &desc)? {
                return Err(define_error(vm, host, id, key)?);
            }
        }
        Ok(value)
    })
}
fn create(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let proto_value = arg(args, 0);
    let proto = if proto_value.is_null() {
        None
    } else if let Some(id) = proto_value.as_object() {
        Some(id)
    } else {
        let text = crate::builtins::describe::value_text(vm, proto_value);
        return Err(error_parts(ErrorKind::TypeError, &[PROTO_PREFIX, text.as_str()]));
    };
    let props = arg(args, 1);
    if !props.is_undefined() {
        return create_with_props(vm, host, proto_value, proto, props);
    }
    let class = crate::vm::class_for_create(vm, proto, None);
    let id = fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto);
    Ok(Value::from_object(id))
}
fn object_create(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { create(vm, host, args) }
#[optimize(size)]
fn object_define_property(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    let id = require_object(target, "Object.defineProperty called on non-object")?;
    let key = key_kind(vm, host, arg(args, 1))?;
    with_roots(vm, |vm| {
        if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
        let desc = to_desc(vm, host, arg(args, 2))?;
        if !define_fast(vm, host, id, key, &desc)? { return Err(define_error(vm, host, id, key)?); }
        Ok(target)
    })
}
#[optimize(size)]
fn object_define_properties(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0); let id = require_object(target, "Object.defineProperties called on non-object")?;
    define_props(vm, host, id, arg(args, 1))?; Ok(target)
}
#[optimize(size)]
fn object_from_entries(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let iterable = arg(args, 0);
    if iterable.as_object().is_none() {
        let text = crate::builtins::describe::call_site_text(vm, iterable);
        return Err(error_parts(ErrorKind::TypeError, &[text.as_str(), NOT_ITERABLE_SUFFIX]));
    }
    if let Some(result) = copy::from_entries_fast(vm, host, iterable)? {
        return Ok(result);
    }
    with_roots(vm, |vm| {
        vm.root_temp(iterable);
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let result = Value::from_object(id); vm.root_temp(result);
        crate::builtins::collections::for_each_iterable(vm, &mut *host, iterable, |vm, host, entry| {
            vm.root_temp(entry);
            if !entry.is_object() {
                let text = crate::builtins::describe::value_text(vm, entry);
                return Err(error_parts(
                    ErrorKind::TypeError,
                    &[
                        "Iterator value ",
                        text.as_str(),
                        " is not an entry object",
                    ],
                ));
            }
            let key_value = crate::vm::get_element(vm, host, entry, Value::from_i32(0))?; vm.root_temp(key_value);
            let item = crate::vm::get_element(vm, host, entry, Value::from_i32(1))?; vm.root_temp(item);
            let key = key_kind(vm, host, key_value)?;
            if !define_own(vm, host, id, key, &Desc::data(item, DATA_DEFAULT))? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
            Ok(())
        })?; Ok(result)
    })
}
static DATA_DESC_SHAPE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static ACCESSOR_DESC_SHAPE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[inline(always)]
fn is_desc_shape(vm: &Vm, id: ShapeId, first: Atom, second: Atom) -> bool {
    let shapes = &vm.heap.shapes;
    let Some(s3) = shapes.shape(id) else { return false };
    if s3.last_atom() != Atom::CONFIGURABLE || s3.last_slot().flags != DATA_DEFAULT {
        return false;
    }
    let Some(s2) = s3.parent().and_then(|p| shapes.shape(p)) else { return false };
    if s2.last_atom() != Atom::ENUMERABLE || s2.last_slot().flags != DATA_DEFAULT {
        return false;
    }
    let Some(s1) = s2.parent().and_then(|p| shapes.shape(p)) else { return false };
    if s1.last_atom() != second || s1.last_slot().flags != DATA_DEFAULT {
        return false;
    }
    let Some(s0) = s1.parent().and_then(|p| shapes.shape(p)) else { return false };
    s0.last_atom() == first
        && s0.last_slot().flags == DATA_DEFAULT
        && s0.parent() == Some(ShapeId::EMPTY)
}

#[cold]
#[inline(never)]
fn resolve_desc_shape(
    vm: &mut Vm,
    cache: &core::sync::atomic::AtomicU32,
    first: Atom,
    second: Atom,
) -> ShapeId {
    let mut shape = ShapeId::EMPTY;
    for atom in [first, second, Atom::ENUMERABLE, Atom::CONFIGURABLE] {
        shape = vm.heap.shapes.transition_engine(shape, atom, DATA_DEFAULT);
    }
    cache.store(shape.0, core::sync::atomic::Ordering::Relaxed);
    shape
}

#[inline(always)]
fn cached_desc_shape(
    vm: &mut Vm,
    cache: &core::sync::atomic::AtomicU32,
    first: Atom,
    second: Atom,
) -> ShapeId {
    let cached = ShapeId(cache.load(core::sync::atomic::Ordering::Relaxed));
    if cached.0 != 0 && is_desc_shape(vm, cached, first, second) {
        cached
    } else {
        resolve_desc_shape(vm, cache, first, second)
    }
}

#[inline(always)]
fn alloc_desc_fast(vm: &mut Vm, flags: PropertyFlags, value: Value, setter: Value) -> Value {
    #[cfg(feature = "gc_zeal")]
    {
        entry_object(vm, OwnEntry { flags: flags.without_accessor_pair(), value, setter })
    }
    #[cfg(not(feature = "gc_zeal"))]
    {
        let e = if flags.contains(ENUM) { TRUE } else { FALSE };
        let c = if flags.contains(CONF) { TRUE } else { FALSE };
        let (shape, slot0, slot1) = if flags.is_accessor() {
            let s = cached_desc_shape(vm, &ACCESSOR_DESC_SHAPE, Atom::GET, Atom::SET);
            (s, value, setter)
        } else {
            let s = cached_desc_shape(vm, &DATA_DESC_SHAPE, Atom::VALUE, Atom::WRITABLE);
            let w = if flags.is_writable() { TRUE } else { FALSE };
            (s, value, w)
        };
        let obj = vm.heap.alloc_ordinary_empty_fast(SlabClass::Class2, vm.intrinsics.object_proto);
        vm.heap.set_shape_admitted(obj, shape);
        vm.heap.set_inline_fresh(obj, 0, slot0);
        vm.heap.set_inline_fresh(obj, 1, slot1);
        vm.heap.set_inline_fresh(obj, 2, e);
        vm.heap.set_inline_fresh(obj, 3, c);
        Value::from_object(obj)
    }
}

// Handles ordinary objects with string or symbol keys directly without ToPropertyKey or
// repeated shape-transition lookups, returning `Value::EMPTY` when the slow path is needed.
#[inline(never)]
pub(crate) fn get_own_property_descriptor_shortcut(
    vm: &mut Vm,
    target: Value,
    key: Value,
) -> Value {
    let Some(id) = target.as_object() else { return Value::EMPTY };
    if vm.global_object == Some(id) { return Value::EMPTY; }
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else { return Value::EMPTY };
    if ((word3 >> 16) & 0xFF) != ObjectKind::Ordinary as u64 || word1 as u32 != 0 {
        return Value::EMPTY;
    }
    let shape = ShapeId(word0 as u32);
    if shape == ShapeId::PROXY { return Value::EMPTY; }
    let atom = if let Some(str_id) = key.as_string() {
        let Some(found) = crate::vm::ops::find_string_atom(vm, str_id) else {
            return Value::UNDEFINED;
        };
        found
    } else if let Some(sym) = key.as_symbol() {
        Atom::from_symbol(sym)
    } else {
        return Value::EMPTY;
    };
    if shape == ShapeId::EMPTY { return Value::UNDEFINED; }
    if shape == ShapeId::DICT {
        let Some(dict) = vm.heap.dicts.get_raw((word1 >> 32) as u32) else { return Value::EMPTY };
        let Some(entry) = dict.get(atom).copied() else { return Value::UNDEFINED };
        return alloc_desc_fast(vm, entry.flags, entry.value, entry.setter);
    }
    let slot = match crate::vm::probe_place(vm, shape, atom) {
        Some(found) => found,
        None => crate::vm::place(vm, shape, atom),
    };
    let Some(slot) = slot else { return Value::UNDEFINED };
    let inline_cap = ((word3 >> 24) & 0xFF) as u16;
    let raw = if slot.offset < inline_cap {
        vm.heap.inline_value(id, slot.offset as u8)
    } else {
        crate::vm::property::read_own_slot(vm, id, vm.heap.header(id), slot.offset)
    };
    if slot.flags.is_accessor() {
        let (getter, setter) = crate::vm::property::read_shaped_accessor(vm, slot.flags, raw);
        alloc_desc_fast(vm, slot.flags, getter, setter)
    } else {
        alloc_desc_fast(vm, slot.flags, raw, Value::UNDEFINED)
    }
}

#[optimize(size)]
fn object_get_own_property_descriptor(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    if let Some(id) = target.as_object() && vm.heap.kind_of(id) == ObjectKind::Host {
        let handle = vm.heap.header(id).host_handle(); let key = arg(args, 1);
        return with_roots(vm, |vm| {
            vm.root_temp(target); vm.root_temp(key);
            let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? else { return Ok(Value::UNDEFINED) };
            Ok(entry_object(vm, entry_from_desc(&desc)))
        });
    }
    let key = key_kind(vm, host, arg(args, 1))?;
    match own_lookup(vm, host, target, key)? { Some(entry) => Ok(entry_object(vm, entry)), None => Ok(Value::UNDEFINED) }
}
#[optimize(size)]
fn object_get_own_property_descriptors(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let result_id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let result = Value::from_object(result_id); vm.root_temp(result);
        let keys = own_key_list(vm, host, target)?;
        for &key in &keys {
            if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
        }
        let step_base = vm.heap.roots.len();
        for key in keys {
            vm.heap.roots.truncate(step_base);
            let Some(entry) = own_lookup(vm, host, target, key)? else { continue };
            let desc_obj = entry_object(vm, entry);
            vm.root_temp(desc_obj);
            match key {
                KeyKind::Atom(atom) => crate::vm::property::add_property(vm, result_id, atom, DATA_DEFAULT, desc_obj)?,
                KeyKind::Index(_) => { define_own(vm, host, result_id, key, &Desc::data(desc_obj, DATA_DEFAULT))?; }
            }
        }
        Ok(result)
    })
}
#[optimize(size)]
fn get_names(vm: &mut Vm, host: Host<'_>, args: &[Value], symbols: bool) -> R<Value> {
    super::keys::get_names(vm, host, args, symbols)
}
fn object_get_own_property_names(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { get_names(vm, host, args, false) }
fn object_get_own_property_symbols(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { get_names(vm, host, args, true) }

#[optimize(size)]
fn object_group_by(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let (items, callback) = (arg(args, 0), arg(args, 1));
    if !is_callable(vm, callback) || items.is_nullish() { return Err(err(ErrorKind::TypeError, "value is not iterable")); }
    with_roots(vm, |vm| {
        vm.root_temp(items); vm.root_temp(callback);
        let group = Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, None));
        let group_id = require_object(group, "invalid group")?; vm.root_temp(group);
        let mut index = 0i32;
        crate::builtins::collections::for_each_iterable(vm, host, items, |vm, host, item| {
            vm.root_temp(item);
            let key_value = vm.call_value(callback, Value::UNDEFINED, &[item, Value::from_i32(index)], host)?; index += 1;
            vm.root_temp(key_value); let key = key_kind(vm, host, key_value)?;
            let list = match own_lookup(vm, host, group, key)? {
                Some(entry) => entry.value,
                None => { let list = super::make_array_owned(vm, Vec::new())?; vm.root_temp(list); if !define_own(vm, host, group_id, key, &Desc::data(list, DATA_DEFAULT))? { return Err(err(ErrorKind::TypeError, "Cannot define group")); } list }
            };
            vm.root_temp(list); let list_id = require_object(list, "invalid group array")?;
            set_element(vm, host, list, Value::from_i32(super::array_len(vm, list_id) as i32), item, true)?; Ok(())
        })?;
        Ok(group)
    })
}
fn object_has_own(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    if let Some(found) = crate::vm::plain_object::has_own(vm, arg(args, 0), arg(args, 1)) { return Ok(b(found)); }
    let target = nn(arg(args, 0))?;
    let key = key_kind(vm, host, arg(args, 1))?;
    Ok(b(own_lookup(vm, host, target, key)?.is_some()))
}
fn object_is(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { Ok(b(proxy::same_value(vm, arg(args, 0), arg(args, 1)))) }
fn object_is_extensible(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let Some(id) = arg(args, 0).as_object() else { return Ok(FALSE) };
    Ok(b(crate::builtins::reflect::object_is_extensible(vm, host, Value::from_object(id))?))
}
pub(super) fn parse_proto(vm: &Vm, value: Value) -> R<Option<ObjectId>> {
    if value.is_null() { return Ok(None); }
    value.as_object().map(Some).ok_or_else(|| {
        let text = crate::builtins::describe::value_text(vm, value);
        error_parts(ErrorKind::TypeError, &[PROTO_PREFIX, text.as_str()])
    })
}
fn object_get_prototype_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { object_proto_value(vm, host, arg(args, 0)) }
fn proto_proto_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { object_proto_value(vm, host, this) }
fn proto_proto_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this = nn(this)?;
    let proto = match arg(args, 0) { value if value.is_null() => None, value => match value.as_object() { Some(id) => Some(id), None => return Ok(Value::UNDEFINED) } };
    if let Some(id) = this.as_object() && !set_proto(vm, host, id, proto)? { return Err(refused_proto(vm, id)); }
    Ok(Value::UNDEFINED)
}
fn proto_own_value(vm: &mut Vm, host: Host<'_>, this: Value, key: Value) -> R<Option<OwnEntry>> {
    let key = key_kind(vm, host, key)?;
    let this = nn(this)?;
    own_lookup(vm, host, this, key)
}
fn proto_has_own_property(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if let Some(found) = crate::vm::plain_object::has_own(vm, this, arg(args, 0)) { return Ok(b(found)); }
    Ok(b(proto_own_value(vm, host, this, arg(args, 0))?.is_some()))
}
fn proto_property_is_enumerable(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    Ok(b(proto_own_value(vm, host, this, arg(args, 0))?.is_some_and(|e| e.flags.contains(ENUM))))
}
fn proto_is_prototype_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(start) = arg(args, 0).as_object() else { return Ok(FALSE); };
    let wanted = nn(this)?;
    let wanted_id = wanted.as_object();
    with_roots(vm, |vm| {
        vm.root_temp(wanted);
        let found = for_each_proto(vm, host, start, false, |_vm, _host, proto| {
            Ok(if Some(proto) == wanted_id { ProtoStep::Done(()) } else { ProtoStep::Continue })
        })?;
        Ok(b(found.is_some()))
    })
}
#[optimize(size)]
fn legacy_define(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], getter: bool) -> R<Value> {
    let id = require_object(nn(this)?, "this is not an object")?; let func = arg(args, 1);
    if !is_callable(vm, func) { return Err(err(ErrorKind::TypeError, "accessor is not callable")); }
    let key = key_kind(vm, host, arg(args, 0))?;
    let desc = Desc { get: getter.then_some(func), set: (!getter).then_some(func), enumerable: Some(true), configurable: Some(true), ..Desc::default() };
    with_roots(vm, |vm| {
        if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
        if !define_own(vm, host, id, key, &desc)? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
        Ok(Value::UNDEFINED)
    })
}
fn proto_define_getter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { legacy_define(vm, host, this, args, true) }
fn proto_define_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { legacy_define(vm, host, this, args, false) }
#[optimize(size)]
fn legacy_lookup(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], getter: bool) -> R<Value> {
    let this = nn(this)?; let key = key_kind(vm, host, arg(args, 0))?;
    let Some(id) = this.as_object() else { return Ok(Value::UNDEFINED) };
    with_roots(vm, |vm| {
        if let KeyKind::Atom(atom) = key { vm.root_atom(atom); }
        let found = for_each_proto(vm, host, id, true, |vm, host, obj| {
            if let Some(entry) = own_lookup(vm, host, Value::from_object(obj), key)? {
                let out = if !entry.flags.is_accessor() {
                    Value::UNDEFINED
                } else if getter {
                    entry.value
                } else {
                    entry.setter
                };
                return Ok(ProtoStep::Done(out));
            }
            Ok(ProtoStep::Continue)
        })?;
        Ok(found.unwrap_or(Value::UNDEFINED))
    })
}
fn proto_lookup_getter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { legacy_lookup(vm, host, this, args, true) }
fn proto_lookup_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { legacy_lookup(vm, host, this, args, false) }
fn proto_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let this = nn(this)?; let atom = Atom::TO_STRING; let method = get_property(vm, host, this, atom)?;
    if !is_callable(vm, method) { return Err(err(ErrorKind::TypeError, "toString is not a function")); }
    vm.call_value(method, this, &[], host)
}
fn proto_value_of(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { let this = nn(this)?; if this.is_object() { Ok(this) } else { crate::builtins::number::box_primitive(vm, host, this) } }
fn proto_to_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    if this.is_undefined() { return Ok(sval(vm, "[object Undefined]")); }
    if this.is_null() { return Ok(sval(vm, "[object Null]")); }
    if is_host_object(vm, this) && let Some(tag) = host.host_call_builtin(vm, "Object", "toString", this, &[]) { return tag; }
    let builtin = builtin_tag(vm, host, this)?;
    let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let raw = get_property(vm, host, this, atom)?;
    let tag = match raw.as_string() {
        Some(string_id) => vm.heap.strings.to_rust_string_lossy(string_id),
        None => builtin.to_owned(),
    };
    Ok(sval(vm, &format!("[object {tag}]")))
}
const STATIC_METHODS: &[MethodSpec] = &[
    MethodSpec::named("assign", object_assign, 2),
    MethodSpec::named("create", object_create, 2),
    MethodSpec::named("defineProperty", object_define_property, 3),
    MethodSpec::named("defineProperties", object_define_properties, 2),
    MethodSpec::named("entries", object_entries, 1),
    MethodSpec::named("freeze", object_freeze, 1),
    MethodSpec::named("fromEntries", object_from_entries, 1),
    MethodSpec::named("getOwnPropertyDescriptor", object_get_own_property_descriptor, 2),
    MethodSpec::named("getOwnPropertyDescriptors", object_get_own_property_descriptors, 1),
    MethodSpec::named("getOwnPropertyNames", object_get_own_property_names, 1),
    MethodSpec::named("getOwnPropertySymbols", object_get_own_property_symbols, 1),
    MethodSpec::named("getPrototypeOf", object_get_prototype_of, 1),
    MethodSpec::named("groupBy", object_group_by, 2),
    MethodSpec::named("hasOwn", object_has_own, 2),
    MethodSpec::named("is", object_is, 2),
    MethodSpec::named("isExtensible", object_is_extensible, 1),
    MethodSpec::named("isFrozen", object_is_frozen, 1),
    MethodSpec::named("isSealed", object_is_sealed, 1),
    MethodSpec::named("keys", object_keys, 1),
    MethodSpec::named("preventExtensions", object_prevent_extensions, 1),
    MethodSpec::named("seal", object_seal, 1),
    MethodSpec::named("setPrototypeOf", object_set_prototype_of, 2),
    MethodSpec::named("values", object_values, 1),
];
const PROTO_METHODS: &[MethodSpec] = &[
    MethodSpec::named("__defineGetter__", proto_define_getter, 2),
    MethodSpec::named("__defineSetter__", proto_define_setter, 2),
    MethodSpec::named("__lookupGetter__", proto_lookup_getter, 1),
    MethodSpec::named("__lookupSetter__", proto_lookup_setter, 1),
    MethodSpec::named("hasOwnProperty", proto_has_own_property, 1),
    MethodSpec::named("isPrototypeOf", proto_is_prototype_of, 1),
    MethodSpec::named("propertyIsEnumerable", proto_property_is_enumerable, 1),
    MethodSpec::named("toLocaleString", proto_to_locale_string, 0),
    MethodSpec::named("toString", proto_to_string, 0),
    MethodSpec::named("valueOf", proto_value_of, 0),
];
/// Installs the full `Object` constructor, static methods, and prototype API.
#[optimize(size)]
#[inline(never)]
pub fn install_object_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let Some(object_proto) = intrinsics.object_proto.or(vm.intrinsics.object_proto) else { return };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let proto_value = Value::from_object(object_proto);
        let object_value = ctor(vm, &mut host, "Object", object_ctor, Some(object_proto));
        let Some(object_id) = object_value.as_object() else { return Ok(()) };
        intrinsics.object_ctor = Some(object_id);
        vm.intrinsics.object_ctor = Some(object_id);
        let prototype_atom = Atom::PROTOTYPE;
        let _ = define_data(vm, object_id, prototype_atom, proto_value, PropertyFlags::NONE);
        set_function_meta(vm, object_value, "Object", 1);
        let ctor_atom = Atom::CONSTRUCTOR;
        let _ = define_data(vm, object_proto, ctor_atom, object_value, METHOD_FLAGS); crate::builtins::number::install_boolean_builtins(vm, &mut host)?;
        meta::install_methods(vm, &mut host, object_value, STATIC_METHODS);
        meta::install_methods(vm, &mut host, proto_value, PROTO_METHODS);
        add_accessor(vm, proto_value, "__proto__", Some(proto_proto_getter), Some(proto_proto_setter));
        Ok(())
    });
}}
pub(crate) mod copy;
mod define_props;
pub(crate) mod descriptor;
mod integrity;
mod keys;
mod proto;
use copy::{assign, collect_kinds, keys_fast};
use descriptor::{define_fast, entry_object, to_desc};
pub(crate) use define_props::{create_shortcut, define_properties_shortcut};
pub(crate) use descriptor::store_accessor_in_shape;
pub(crate) use keys::{get_own_property_symbols_shortcut, own_keys, own_keys_into, KeyFilter};
pub(crate) use proto::{get_proto, is_prototype_of_shortcut, set_proto};
use proto::{ProtoStep, for_each_proto, object_proto_value, object_set_prototype_of, refused_proto};
pub use imp::install_object_builtins;
pub(crate) use imp::{
    element_value, Desc, KeyKind, add_accessor, add_method, b, builtin_tag, define_accessor,
    define_data, define_own, get_global, get_own_property_descriptor_shortcut, install_stdlib_tags,
    is_callable, is_proxy_header, key_kind, key_value, own_entry, own_enumerable_keys,
    parse_index_string, set_function_meta, str_idx,
};
pub use imp::property_key_atom;
pub(crate) use integrity::typed_array_prevent_extensions_blocked;
#[path = "array_length.rs"]
pub(crate) mod array_length;
#[cfg(test)]
#[path = "object_host_tests.rs"]
mod object_host_tests;
#[cfg(test)]
#[path = "object_model_tests.rs"]
mod object_model_tests;
#[cfg(test)]
#[path = "object_tests.rs"]
mod tests;
