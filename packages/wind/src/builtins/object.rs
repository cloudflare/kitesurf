// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Object` builtins and shared property-descriptor helpers.
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{
    ElementsKind, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjHeader, ObjectKind, SlabClass,
};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property, set_element, set_property};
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
const ENUM: PropertyFlags = PropertyFlags::ENUMERABLE;
const CONF: PropertyFlags = PropertyFlags::CONFIGURABLE;
const WRITE: PropertyFlags = PropertyFlags::WRITABLE;
const ACC: PropertyFlags = PropertyFlags::ACCESSOR;
const METHOD_FLAGS: PropertyFlags = WRITE.union(CONF);
const META_FLAGS: PropertyFlags = CONF;
const DATA_DEFAULT: PropertyFlags = PropertyFlags::DEFAULT;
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
/// One own property entry read from a shape, dictionary, or elements store.
#[derive(Clone, Copy)]
pub(crate) struct OwnEntry { pub flags: PropertyFlags, pub value: Value, pub setter: Value }
/// Canonical property key after ToPropertyKey, split by storage kind.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyKind { Index(u32), Atom(Atom) }
/// Returns true when `value` is a callable object, including callable proxies.
pub(crate) fn is_callable(vm: &Vm, value: Value) -> bool { proxy::is_callable_value(vm, value) }
fn convert_dict(vm: &mut Vm, id: ObjectId) -> R<()> { crate::builtins::reflect::ensure_dict(vm, id).map(|_| ()) }
pub(crate) fn bump_proto(vm: &mut Vm, id: ObjectId) { if vm.heap.header(id).flags & crate::heap::FLAG_IS_PROTO != 0 { vm.heap.shapes.bump_proto_for_object(id); } }
/// Adds the properties that the object has had all along, but that nothing has looked for yet.
/// Closures and boxed strings only get some of theirs when that happens.
fn complete(vm: &mut Vm, id: ObjectId) { crate::vm::materialize_closure_meta(vm, id); }
/// Reads one own property entry without consulting the prototype chain.
pub(crate) fn own_entry(vm: &Vm, id: ObjectId, atom: Atom) -> Option<OwnEntry> { let h = vm.heap.header(id); if h.shape == ShapeId::DICT { let e = vm.heap.dicts.get_raw(h.aux)?.get(atom)?; return Some(OwnEntry { flags: e.flags, value: e.value, setter: e.setter }); } let slot = vm.heap.shapes.lookup(h.shape, atom)?; Some(OwnEntry { flags: slot.flags, value: crate::vm::property::read_own_slot(vm, id, h, slot.offset), setter: Value::UNDEFINED }) }
fn index_flags(h: ObjHeader) -> PropertyFlags {
    let mut flags = ENUM; if h.flags & FLAG_FROZEN == 0 { flags = flags.union(WRITE); }
    if h.flags & (FLAG_FROZEN | FLAG_SEALED) == 0 { flags = flags.union(CONF); } flags
}
pub(crate) fn element_value(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> { let value = vm.heap.elements.get_elem(vm.heap.elements_of(id)?, index)?; (!value.is_empty()).then_some(value) }
fn index_atom(vm: &mut Vm, index: u32) -> Atom { vm.atoms.intern(&index.to_string()) }
fn remove_element(vm: &mut Vm, id: ObjectId, index: u32) -> R<()> {
    if let Some(mut kind) = vm.heap.own_elements(id).and_then(|e| vm.heap.elements.get_mut(e)) {
        if matches!(&*kind, ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_)) { kind.promote_to_values(); }
        match &mut *kind { ElementsKind::PackedValues(values) => { if let Some(slot) = values.get_mut(index as usize) { *slot = Value::EMPTY; } } ElementsKind::Sparse(map) => { map.remove(&index); } _ => {} }
    }
    bump_proto(vm, id); Ok(())
}
pub(crate) fn parse_index_string(text: &str) -> Option<u32> { if text.is_empty() || text.len() > 10 || (text != "0" && text.starts_with('0')) || !text.bytes().all(|b| b.is_ascii_digit()) { return None; } let index = text.parse::<u32>().ok()?; (index != u32::MAX).then_some(index) }
fn key_primitive(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        let exotic_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
        let exotic = crate::builtins::reflect::object_get(vm, host, value, exotic_atom, value)?;
        if !exotic.is_nullish() {
            if !is_callable(vm, exotic) { return Err(err(ErrorKind::TypeError, &format!("{} is not a function", crate::builtins::describe::call_site_text(vm, exotic)))); }
            vm.root_temp(exotic); let hint = sval(vm, "string"); vm.root_temp(hint);
            let result = vm.call_value(exotic, value, &[hint], host)?;
            return if result.is_object() { Err(err(ErrorKind::TypeError, "Cannot convert object to primitive value")) } else { Ok(result) };
        }
        for atom in [Atom::TO_STRING, Atom::VALUE_OF] { let method = crate::builtins::reflect::object_get(vm, host, value, atom, value)?; vm.root_temp(method); if is_callable(vm, method) { let result = vm.call_value(method, value, &[], host)?; if !result.is_object() { return Ok(result); } } }
        Err(err(ErrorKind::TypeError, "Cannot convert object to primitive value"))
    })
}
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
pub(crate) fn install_stdlib_tags(vm: &mut Vm, host: Host<'_>) {
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    for (name, text) in [("Map", "Map"), ("Set", "Set"), ("WeakMap", "WeakMap"), ("WeakSet", "WeakSet"), ("Promise", "Promise"), ("BigInt", "BigInt")] {
        let Some(ctor) = get_global(vm, name) else { continue }; let proto_atom = Atom::PROTOTYPE;
        let Ok(proto) = get_property(vm, host, ctor, proto_atom) else { continue }; let Some(proto_id) = proto.as_object() else { continue };
        let value = sval(vm, text); vm.root_temp(value); let _ = define_data(vm, proto_id, tag_atom, value, PropertyFlags::CONFIGURABLE);
    }
}
/// Converts a property key with ToPropertyKey, preserving Symbol results.
pub(crate) fn property_key_atom(vm: &mut Vm, host: Host<'_>, key: Value) -> R<Atom> {
    if let Some(symbol) = key.as_symbol() { return Ok(Atom::from_symbol(symbol)); }
    if let Some(id) = key.as_string() {
        return Ok(crate::vm::ops::string_to_atom(vm, id));
    }
    let primitive = if key.is_object() { key_primitive(vm, host, key)? } else { key };
    if let Some(symbol) = primitive.as_symbol() { return Ok(Atom::from_symbol(symbol)); }
    let text = crate::builtins::to_str(vm, host, primitive)?;
    Ok(crate::vm::ops::string_to_atom(vm, text))
}
/// Converts a runtime property key into an indexed or atom key.
pub(crate) fn key_kind(vm: &mut Vm, host: Host<'_>, key: Value) -> R<KeyKind> {
    if let Some(symbol) = key.as_symbol() { return Ok(KeyKind::Atom(Atom::from_symbol(symbol))); }
    if let Some(index) = key.as_i32() && let Ok(index) = u32::try_from(index) && index != u32::MAX { return Ok(KeyKind::Index(index)); }
    if key.is_f64() {
        let n = key.as_f64_unchecked();
        if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX - 1) { return Ok(KeyKind::Index(n as u32)); }
    }
    let atom = property_key_atom(vm, host, key)?;
    if atom.is_symbol() { return Ok(KeyKind::Atom(atom)); }
    let index = vm.atoms.resolve(atom).and_then(parse_index_string);
    Ok(index.map_or(KeyKind::Atom(atom), KeyKind::Index))
}
/// Converts a canonical key back to its JavaScript value form.
pub(crate) fn key_value(vm: &mut Vm, key: KeyKind) -> Value {
    match key {
        KeyKind::Index(index) => sval(vm, &index.to_string()),
        KeyKind::Atom(atom) => crate::vm::atom_key_value(vm, atom),
    }
}
/// Returns all own keys in spec order: indices, string names, then symbols.
pub(crate) fn own_keys(vm: &mut Vm, id: ObjectId) -> Vec<KeyKind> {
    complete(vm, id); let h = vm.heap.header(id);
    if h.kind == ObjectKind::Host { return Vec::new(); }
    let mut indices: Vec<u32> = Vec::new();
    if let Some(kind) = h.elements.and_then(|e| vm.heap.elements.get(e)) {
        match kind {
            ElementsKind::PackedI32(data) => indices.extend(0..data.len() as u32),
            ElementsKind::PackedF64(data) => indices.extend(0..data.len() as u32),
            ElementsKind::PackedValues(values) => { for (i, v) in values.iter().enumerate() { if !v.is_empty() { indices.push(i as u32); } } }
            ElementsKind::Sparse(map) => indices.extend(map.iter().filter(|(_, v)| !v.is_empty()).map(|(i, _)| *i)),
            ElementsKind::Empty => {}
        }
    }
    if h.kind == ObjectKind::Arguments {
        indices.extend(crate::vm::arguments::mapped_indices(vm, id));
    }
    indices.extend(0..crate::builtins::reflect::own_index_count(vm, id).unwrap_or(0));
    let atoms: Vec<Atom> = if h.shape == ShapeId::DICT {
        vm.heap.dicts.get_raw(h.aux).map(|d| d.iter().map(|e| e.atom).collect()).unwrap_or_default()
    } else {
        crate::builtins::reflect::shape_props(vm, h.shape).into_iter().map(|(a, _, _)| a).collect()
    };
    let mut strings: Vec<KeyKind> = Vec::new();
    if h.kind == ObjectKind::Array { strings.push(KeyKind::Atom(Atom::LENGTH)); }
    let mut symbols: Vec<KeyKind> = Vec::new();
    for atom in atoms {
        if crate::vm::is_private_atom(atom) { continue; }
        if atom.is_symbol() {
            symbols.push(KeyKind::Atom(atom));
            continue;
        }
        let index = vm.atoms.resolve(atom).and_then(parse_index_string);
        match index {
            Some(index) => indices.push(index),
            None if h.kind == ObjectKind::Array && vm.atoms.resolve(atom).is_some_and(|t| t == "length") => {}
            None => strings.push(KeyKind::Atom(atom)),
        }
    }
    let ordered: &[&str] = match h.kind { ObjectKind::Closure => &["length", "name"], ObjectKind::RegExp => &["lastIndex"], ObjectKind::NativeFn | ObjectKind::BoundFn => &["length", "name"], _ => &[] };
    if !ordered.is_empty() {
        let mut head = Vec::new(); let forced = h.kind == ObjectKind::RegExp;
        for name in ordered { let key = KeyKind::Atom(vm.atoms.intern(name)); if strings.contains(&key) || forced { strings.retain(|k| *k != key); head.push(key); } }
        head.extend(strings); strings = head;
    }
    indices.sort_unstable();
    indices.dedup();
    let mut keys: Vec<KeyKind> = indices.into_iter().map(KeyKind::Index).collect();
    keys.extend(strings);
    keys.extend(symbols);
    keys
}
fn own_key_entry(vm: &mut Vm, id: ObjectId, key: KeyKind) -> Option<OwnEntry> {
    match key {
        KeyKind::Index(index) => {
            let h = vm.heap.header(id);
            if let Some((flags, value)) = crate::vm::arguments::mapped_props(vm, id, index) {
                return Some(OwnEntry { flags, value, setter: Value::UNDEFINED });
            }
            if let Some(value) = element_value(vm, id, index).or_else(|| crate::vm::typed_array_get(vm, id, index)) { return Some(OwnEntry { flags: index_flags(h), value, setter: Value::UNDEFINED }); }
            let atom = index_atom(vm, index);
            own_entry(vm, id, atom)
        }
        KeyKind::Atom(atom) => own_entry(vm, id, atom),
    }
}
pub(crate) fn merge_desc(vm: &Vm, cur: OwnEntry, desc: &Desc) -> Option<OwnEntry> {
    let cur_acc = cur.flags.is_accessor();
    let desc_acc = desc.accessor();
    let desc_data = desc.value.is_some() || desc.writable.is_some();
    let generic = !desc_acc && !desc_data;
    let configurable = cur.flags.contains(CONF);
    let same = |a: Value, b: Value| proxy::same_value(vm, a, b);
    if !configurable {
        if desc.configurable == Some(true) || desc.enumerable.is_some_and(|v| v != cur.flags.contains(ENUM)) { return None; }
        if !generic {
            if desc_acc {
                if !cur_acc || desc.get.is_some_and(|v| !same(v, cur.value)) || desc.set.is_some_and(|v| !same(v, cur.setter)) { return None; }
            } else if cur_acc || (desc.writable == Some(true) && !cur.flags.is_writable()) || (!cur.flags.is_writable() && desc.value.is_some_and(|v| !same(v, cur.value))) { return None; }
        }
    }
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable.unwrap_or(cur.flags.contains(ENUM)) { flags = flags.union(ENUM); }
    if desc.configurable.unwrap_or(configurable) { flags = flags.union(CONF); }
    if generic {
        if cur_acc { return Some(OwnEntry { flags: flags.union(ACC), value: cur.value, setter: cur.setter }); }
        if cur.flags.is_writable() { flags = flags.union(WRITE); }
        return Some(OwnEntry { flags, value: cur.value, setter: Value::UNDEFINED });
    }
    if desc_acc {
        let (get, set) = if cur_acc { (desc.get.unwrap_or(cur.value), desc.set.unwrap_or(cur.setter)) } else { (desc.get.unwrap_or(Value::UNDEFINED), desc.set.unwrap_or(Value::UNDEFINED)) };
        return Some(OwnEntry { flags: flags.union(ACC), value: get, setter: set });
    }
    let writable = desc.writable.unwrap_or(!cur_acc && cur.flags.is_writable());
    if writable { flags = flags.union(WRITE); }
    let value = if cur_acc { desc.value.unwrap_or(Value::UNDEFINED) } else { desc.value.unwrap_or(cur.value) };
    Some(OwnEntry { flags, value, setter: Value::UNDEFINED })
}
fn fresh_entry(desc: &Desc) -> OwnEntry {
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable == Some(true) { flags = flags.union(ENUM); }
    if desc.configurable == Some(true) { flags = flags.union(CONF); }
    if desc.accessor() { return OwnEntry { flags: flags.union(ACC), value: desc.get.unwrap_or(Value::UNDEFINED), setter: desc.set.unwrap_or(Value::UNDEFINED) }; }
    if desc.writable == Some(true) { flags = flags.union(WRITE); }
    OwnEntry { flags, value: desc.value.unwrap_or(Value::UNDEFINED), setter: Value::UNDEFINED }
}
pub(crate) fn store_entry(vm: &mut Vm, id: ObjectId, atom: Atom, entry: OwnEntry) -> R<()> {
    if crate::vm::property::store_in_shape(vm, id, atom, entry.flags, entry.value) { return Ok(()); }
    convert_dict(vm, id)?;
    let is_array = vm.heap.header(id).kind == ObjectKind::Array;
    let len_atom = is_array.then_some(Atom::LENGTH);
    let len = if is_array { super::array_len(vm, id) } else { 0 };
    let raw = vm.heap.header(id).aux;
    {
        let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) else { return Err(err(ErrorKind::InternalError, "invalid dictionary object")); };
        dict.insert(atom, entry.flags, entry.value, entry.setter);
        if let Some(la) = len_atom && la != atom && !dict.contains_key(la) { dict.insert(la, WRITE, Value::from_number(f64::from(len)), Value::UNDEFINED); }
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
    complete(vm, id);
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
        let Some(merged) = merge_desc(vm, OwnEntry { flags: index_flags(vm.heap.header(id)), value, setter: Value::UNDEFINED }, desc) else { return Ok(false) };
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
        if ok && is_array && index >= super::array_len(vm, id) { if index < crate::builtins::MAX_DENSE_ARRAY_LEN { crate::builtins::object::array_length::size_array_storage(vm, id, index + 1); } sync_array_length(vm, id, index + 1); }
        return Ok(ok);
    }
    if vm.heap.header(id).flags & FLAG_EXTENSIBLE == 0 { return Ok(false); }
    let elements = match vm.heap.own_elements(id) { Some(e) => e, None => { let e = vm.heap.alloc_elements(ElementsKind::Empty); let mut next = vm.heap.header(id); next.elements = Some(e); vm.heap.set_header(id, &next); e } };
    vm.heap.elements.set_elem(elements, index, desc.value.unwrap_or(Value::UNDEFINED));
    if is_array { sync_array_length(vm, id, super::array_len(vm, id)); }
    bump_proto(vm, id); Ok(true)
}
/// Defines or updates one own property using ordinary property semantics.
pub(crate) fn define_own(vm: &mut Vm, host: Host<'_>, id: ObjectId, key: KeyKind, desc: &Desc) -> R<bool> {
    if vm.global_object == Some(id) {
        let atom = match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom };
        let prop_desc = PropDesc { value: desc.value, get: desc.get, set: desc.set, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable };
        if let Some(defined) = crate::vm::define_on_window(vm, host, id, atom, &prop_desc)? { return Ok(defined); }
    }
    complete(vm, id); let exotic = match vm.heap.header(id).kind { ObjectKind::TypedArray | ObjectKind::RegExp | ObjectKind::Host => true, _ => is_proxy_header(vm.heap.header(id)) };
    if exotic {
        let atom = match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom };
        let prop_desc = PropDesc { value: desc.value, get: desc.get, set: desc.set, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable };
        return with_roots(vm, |vm| { for value in [desc.value, desc.get, desc.set].into_iter().flatten() { vm.root_temp(value); } if is_proxy_header(vm.heap.header(id)) { proxy::proxy_define_own_property(vm, host, id, atom, &prop_desc) } else { crate::builtins::reflect::object_define_own(vm, host, Value::from_object(id), atom, &prop_desc) } });
    }
    match key {
        KeyKind::Index(index) => define_index(vm, id, index, desc),
        KeyKind::Atom(atom) => {
            if atom == Atom::LENGTH && vm.heap.kind_of(id) == ObjectKind::Array {
                return crate::builtins::object::array_length::define_array_length(
                    vm, host, id, atom, desc,
                );
            }
            let defined = define_atom(vm, id, atom, desc)?;
            if defined {
                crate::vm::sync_global_definition(vm, id, atom);
            }
            Ok(defined)
        }
    }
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
pub(crate) fn add_method(vm: &mut Vm, target: Value, name: &str, func: NativeFnPtr, length: u32) {
    let Some(id) = target.as_object() else { return };
    let atom = vm.atoms.intern(name); let native = vm.register_native(atom, func);
    set_function_meta(vm, native, name, length); let _ = define_data(vm, id, atom, native, METHOD_FLAGS);
}
pub(crate) fn add_accessor(vm: &mut Vm, target: Value, name: &str, getter: Option<NativeFnPtr>, setter: Option<NativeFnPtr>) {
    let Some(id) = target.as_object() else { return };
    let atom = vm.atoms.intern(name);
    let mut make = |func: NativeFnPtr, prefix: &str, len: u32| { let native = vm.register_native(atom, func); set_function_meta(vm, native, &format!("{prefix} {name}"), len); native };
    let get = getter.map_or(Value::UNDEFINED, |f| make(f, "get", 0));
    let set = setter.map_or(Value::UNDEFINED, |f| make(f, "set", 1));
    let _ = define_accessor(vm, id, atom, get, set, false, true);
}
fn b(value: bool) -> Value { if value { TRUE } else { FALSE } }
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
    let unit = vm.heap.strings.code_unit_for_index(id, index).unwrap_or(0);
    let id = if unit <= 0xFF { vm.heap.strings.intern_latin1(&[unit as u8]) } else { vm.heap.strings.intern_utf16(&[unit]) };
    Value::from_string(id)
}
fn is_proxy_header(header: ObjHeader) -> bool { header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY }
fn own_entry_from_desc(desc: PropDesc) -> OwnEntry {
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable.unwrap_or(false) { flags = flags.union(ENUM); }
    if desc.configurable.unwrap_or(false) { flags = flags.union(CONF); }
    if desc.is_accessor() { return OwnEntry { flags: flags.union(ACC), value: desc.get.unwrap_or(Value::UNDEFINED), setter: desc.set.unwrap_or(Value::UNDEFINED) }; }
    if desc.writable.unwrap_or(false) { flags = flags.union(WRITE); }
    OwnEntry { flags, value: desc.value.unwrap_or(Value::UNDEFINED), setter: Value::UNDEFINED }
}
fn host_keys(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> R<Vec<KeyKind>> {
    let handle = vm.heap.header(id).host_handle();
    let values = host.host_own_keys(vm, handle)?;
    with_roots(vm, |vm| {
        let mut keys = Vec::with_capacity(values.len());
        for value in &values { vm.root_temp(*value); keys.push(key_kind(vm, host, *value)?); }
        Ok(keys)
    })
}
fn proxy_keys(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> R<Vec<KeyKind>> {
    let values = proxy::proxy_own_keys(vm, host, id)?;
    with_roots(vm, |vm| {
        let mut keys = Vec::with_capacity(values.len());
        for value in &values { vm.root_temp(*value); keys.push(key_kind(vm, host, *value)?); }
        Ok(keys)
    })
}
pub(super) fn own_lookup(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<Option<OwnEntry>> {
    if let Some(id) = target.as_object() {
        let header = vm.heap.header(id);
        if is_proxy_header(header) {
            let atom = match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom };
            return Ok(proxy::proxy_get_own_property_descriptor(vm, host, id, atom)?.map(own_entry_from_desc));
        }
        if header.kind == ObjectKind::Host {
            let handle = header.host_handle();
            return with_roots(vm, |vm| {
                let value = key_value(vm, key);
                vm.root_temp(value);
                let desc = host.host_get_own_prop_desc(vm, handle, value)?;
                Ok(desc.map(own_entry_from_desc))
            });
        }
        if header.kind == ObjectKind::Array && let KeyKind::Atom(atom) = key && vm.atoms.resolve(atom).is_some_and(|t| t == "length") {
            let value = crate::vm::property::current_array_length(vm, id, header, atom);
            let flags = if crate::builtins::object::array_length::array_length_writable(vm, id, atom) { WRITE } else { PropertyFlags::NONE };
            return Ok(Some(OwnEntry { flags, value, setter: Value::UNDEFINED }));
        }
        if matches!(header.kind, ObjectKind::Closure | ObjectKind::BoxedString) { complete(vm, id); return Ok(own_key_entry(vm, id, key)); }
        if matches!(header.kind, ObjectKind::TypedArray | ObjectKind::RegExp) { let atom = match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom }; return with_roots(vm, |vm| { vm.root_temp(target); Ok(crate::builtins::reflect::object_get_own_descriptor(vm, host, target, atom)?.map(own_entry_from_desc)) }); }
        if let Some(entry) = own_key_entry(vm, id, key) { return Ok(Some(entry)); }
        if vm.global_object == Some(id) {
            let atom = match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom };
            if crate::vm::property::is_window_backed(vm, id, atom)
                && let Some(proto) = vm.heap.header(id).proto
                && vm.heap.header(proto).kind == ObjectKind::Host
            {
                let handle = vm.heap.header(proto).host_handle();
                return with_roots(vm, |vm| {
                    let value = key_value(vm, key);
                    vm.root_temp(value);
                    let desc = host.host_get_own_prop_desc(vm, handle, value)?;
                    Ok(desc.map(own_entry_from_desc))
                });
            }
        }
        return Ok(None);
    }
    let Some(string_id) = target.as_string() else { return Ok(None) };
    let len = vm.heap.strings.len(string_id);
    let entry = match key {
        KeyKind::Index(index) if index < len => Some(OwnEntry { flags: ENUM, value: str_idx(vm, string_id, index), setter: Value::UNDEFINED }),
        KeyKind::Atom(atom) if vm.atoms.resolve(atom).is_some_and(|t| t == "length") => Some(OwnEntry { flags: PropertyFlags::NONE, value: Value::from_i32(len as i32), setter: Value::UNDEFINED }),
        _ => None };
    Ok(entry)
}
pub(super) fn own_key_list(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Vec<KeyKind>> {
    let target = nn(target)?;
    let Some(id) = target.as_object() else {
        let Some(string_id) = target.as_string() else { return Ok(Vec::new()) };
        let mut keys: Vec<KeyKind> = (0..vm.heap.strings.len(string_id)).map(KeyKind::Index).collect();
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
fn property_name(vm: &Vm, key: KeyKind) -> String {
    match key {
        KeyKind::Index(index) => index.to_string(),
        KeyKind::Atom(atom) => match atom.symbol_id() {
            Some(symbol) => crate::builtins::describe::value_text(vm, Value::from_symbol(symbol)),
            None => vm.atoms.resolve(atom).unwrap_or("").to_owned(),
        },
    }
}
fn define_error(
    vm: &mut Vm,
    host: Host<'_>,
    id: ObjectId,
    key: KeyKind,
) -> R<crate::error::JsError> {
    let name = property_name(vm, key);
    let header = vm.heap.header(id);
    let opaque = header.kind == ObjectKind::Proxy
        || header.kind == ObjectKind::Host
        || header.shape == ShapeId::PROXY;
    let extensible = header.flags & FLAG_EXTENSIBLE != 0;
    let missing = if opaque {
        false
    } else {
        own_lookup(vm, host, Value::from_object(id), key)?.is_none()
    };
    if missing && !extensible {
        return Ok(err(
            ErrorKind::TypeError,
            &format!("Cannot define property {name}, object is not extensible"),
        ));
    }
    Ok(err(
        ErrorKind::TypeError,
        &format!("Cannot redefine property: {name}"),
    ))
}
fn collect_props(vm: &mut Vm, host: Host<'_>, props: Value) -> R<Vec<(KeyKind, Desc)>> {
    let props = nn(props)?;
    let mut pending = Vec::new();
    vm.root_temp(props);
    for key in own_key_list(vm, host, props)? {
        let Some(entry) = own_lookup(vm, host, props, key)? else { continue };
        if !entry.flags.contains(ENUM) { continue; }
        let atom = match key {
            KeyKind::Index(index) => index_atom(vm, index),
            KeyKind::Atom(atom) => atom,
        };
        let desc_value = crate::builtins::reflect::object_get(vm, host, props, atom, props)?;
        let desc = to_desc(vm, host, desc_value)?;
        for value in [desc.value, desc.get, desc.set].into_iter().flatten() {
            vm.root_temp(value);
        }
        pending.push((key, desc));
    }
    Ok(pending)
}
fn define_props(vm: &mut Vm, host: Host<'_>, target: ObjectId, props: Value) -> R<()> {
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_object(target));
        let pending = collect_props(vm, host, props)?;
        for (key, desc) in pending {
            if !define_own(vm, host, target, key, &desc)? {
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
        if desc.accessor() { return SlabClass::Class0; }
        match key {
            KeyKind::Atom(_) => named = named.saturating_add(1),
            KeyKind::Index(_) => {
                let plain = desc.writable == Some(true)
                    && desc.enumerable == Some(true)
                    && desc.configurable == Some(true);
                if !plain { return SlabClass::Class0; }
            }
        }
    }
    crate::vm::class_for_create(vm, proto, (named > 0).then_some(named))
}
#[inline(never)]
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
            if !define_own(vm, host, id, key, &desc)? {
                return Err(define_error(vm, host, id, key)?);
            }
        }
        Ok(value)
    })
}
fn create(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let proto_value = arg(args, 0);
    let proto = if proto_value.is_null() { None } else {
        let msg = format!(
            "Object prototype may only be an Object or null: {}",
            crate::builtins::describe::value_text(vm, proto_value),
        );
        Some(require_object(proto_value, &msg)?)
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
fn object_define_property(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    let id = require_object(target, "Object.defineProperty called on non-object")?;
    let (key, desc) = (key_kind(vm, host, arg(args, 1))?, to_desc(vm, host, arg(args, 2))?);
    if !define_fast(vm, host, id, key, &desc)? { return Err(define_error(vm, host, id, key)?); }
    Ok(target)
}
fn object_define_properties(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0); let id = require_object(target, "Object.defineProperties called on non-object")?;
    define_props(vm, host, id, arg(args, 1))?; Ok(target)
}
fn object_from_entries(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let iterable = arg(args, 0);
    let not_iterable = format!(
        "{} is not iterable (cannot read property Symbol(Symbol.iterator))",
        crate::builtins::describe::call_site_text(vm, iterable)
    );
    let _ = require_object(iterable, &not_iterable)?;
    with_roots(vm, |vm| {
        vm.root_temp(iterable);
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let result = Value::from_object(id); vm.root_temp(result);
        crate::builtins::collections::for_each_iterable(vm, &mut *host, iterable, |vm, host, entry| {
            vm.root_temp(entry);
            if !entry.is_object() { return Err(err(ErrorKind::TypeError, &format!("Iterator value {} is not an entry object", crate::builtins::describe::value_text(vm, entry)))); }
            let key_value = crate::vm::get_element(vm, host, entry, Value::from_i32(0))?; vm.root_temp(key_value);
            let item = crate::vm::get_element(vm, host, entry, Value::from_i32(1))?; vm.root_temp(item);
            let key = key_kind(vm, host, key_value)?;
            if !define_own(vm, host, id, key, &Desc::data(item, DATA_DEFAULT))? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
            Ok(())
        })?; Ok(result)
    })
}
fn object_get_own_property_descriptor(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    if let Some(id) = target.as_object() && vm.heap.kind_of(id) == ObjectKind::Host {
        let handle = vm.heap.header(id).host_handle(); let key = arg(args, 1);
        return with_roots(vm, |vm| {
            vm.root_temp(target); vm.root_temp(key);
            let Some(desc) = host.host_get_own_prop_desc(vm, handle, key)? else { return Ok(Value::UNDEFINED) };
            Ok(entry_object(vm, own_entry_from_desc(desc)))
        });
    }
    let key = key_kind(vm, host, arg(args, 1))?;
    match own_lookup(vm, host, target, key)? { Some(entry) => Ok(entry_object(vm, entry)), None => Ok(Value::UNDEFINED) }
}
fn object_get_own_property_descriptors(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let result_id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let result = Value::from_object(result_id); vm.root_temp(result);
        for key in own_key_list(vm, host, target)? {
            let Some(entry) = own_lookup(vm, host, target, key)? else { continue };
            let desc_obj = entry_object(vm, entry);
            vm.root_temp(desc_obj);
            define_own(vm, host, result_id, key, &Desc::data(desc_obj, DATA_DEFAULT))?;
        }
        Ok(result)
    })
}
fn get_names(vm: &mut Vm, host: Host<'_>, args: &[Value], symbols: bool) -> R<Value> {
    let target = arg(args, 0);
    let keys = keys_of(vm, host, target, symbols)?;
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(keys.len());
        for key in keys { let value = key_value(vm, key); vm.root_temp(value); values.push(value); }
        make_array_owned(vm, values)
    })
}
fn object_get_own_property_names(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { get_names(vm, host, args, false) }
fn object_get_own_property_symbols(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { get_names(vm, host, args, true) }
fn object_proto_value(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    if let Some(id) = value.as_object() {
        let header = vm.heap.header(id);
        if is_proxy_header(header) {
            let proto = proxy::proxy_get_prototype_of(vm, host, id)?;
            return Ok(proto.map_or(Value::NULL, Value::from_object));
        }
        if header.kind == ObjectKind::Host {
            let proto = host.host_get_proto(vm, header.host_handle())?;
            return Ok(proto.map_or(Value::NULL, Value::from_object));
        }
        return Ok(header.proto.map_or(Value::NULL, Value::from_object));
    }
    nn(value)?;
    let proto = if value.is_string() { vm.intrinsics.string_proto } else if value.is_number() { vm.intrinsics.number_proto } else if value.is_bool() { vm.intrinsics.boolean_proto } else if value.is_bigint() { vm.intrinsics.bigint_proto } else {
        if let Some(ctor_value) = get_global(vm, "Symbol") { let atom = Atom::PROTOTYPE; return get_property(vm, host, ctor_value, atom); }
        None
    };
    Ok(proto.map_or(Value::NULL, Value::from_object))
}
fn object_get_prototype_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { object_proto_value(vm, host, arg(args, 0)) }
fn parse_proto(vm: &Vm, value: Value) -> R<Option<ObjectId>> {
    if value.is_null() { return Ok(None); }
    value.as_object().map(Some).ok_or_else(|| err(ErrorKind::TypeError, &format!("Object prototype may only be an Object or null: {}", crate::builtins::describe::value_text(vm, value))))
}
fn ordinary_set_proto(vm: &mut Vm, id: ObjectId, proto: Option<ObjectId>) -> bool {
    if Some(id) == vm.intrinsics.object_proto { return proto.is_none(); }
    let h = vm.heap.header(id);
    if h.proto == proto { return true; }
    if h.flags & FLAG_EXTENSIBLE == 0 { return false; }
    let mut cursor = proto;
    while let Some(next) = cursor { if next == id { return false; } let header = vm.heap.header(next); if is_proxy_header(header) { break; } cursor = header.proto; }
    let mut next = h; next.proto = proto;
    vm.heap.set_header(id, &next);
    vm.heap.shapes.bump_all_proto_epochs();
    true
}
fn refused_proto(vm: &Vm, id: ObjectId) -> crate::error::JsError {
    let header = vm.heap.header(id);
    let text = if is_proxy_header(header) {
        "'setPrototypeOf' on proxy: trap returned falsish".to_owned()
    } else if Some(id) == vm.intrinsics.object_proto {
        "Immutable prototype object 'Object.prototype' cannot have their prototype set".to_owned()
    } else if header.flags & FLAG_EXTENSIBLE == 0 {
        let text = crate::builtins::describe::value_text(vm, Value::from_object(id));
        format!("{text} is not extensible")
    } else {
        "Cyclic __proto__ value".to_owned()
    };
    err(ErrorKind::TypeError, &text)
}
/// A page object keeps its prototype in the host. The wrapper notes it too, and answers for the
/// page once it is closed, because nothing tells the page about `preventExtensions`.
fn set_proto(vm: &mut Vm, host: Host<'_>, id: ObjectId, proto: Option<ObjectId>) -> R<bool> {
    let header = vm.heap.header(id);
    if is_proxy_header(header) { return proxy::proxy_set_prototype_of(vm, host, id, proto); }
    if header.kind != ObjectKind::Host || header.flags & FLAG_EXTENSIBLE == 0 { return Ok(ordinary_set_proto(vm, id, proto)); }
    if !host.host_set_proto(vm, header.host_handle(), proto)? { return Ok(false); }
    let mut next = vm.heap.header(id); next.proto = proto;
    vm.heap.set_header(id, &next);
    vm.heap.shapes.bump_all_proto_epochs();
    Ok(true)
}
fn object_set_prototype_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let proto = parse_proto(vm, arg(args, 1))?;
    let Some(id) = target.as_object() else { return Ok(target) };
    if !set_proto(vm, host, id, proto)? { return Err(refused_proto(vm, id)); }
    Ok(target)
}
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
    if is_proxy_header(vm.heap.header(id)) { return Ok(b(proxy::proxy_is_extensible(vm, host, id)?)); }
    let header = vm.heap.header(id);
    let yes = header.flags & FLAG_EXTENSIBLE != 0 && (header.kind != ObjectKind::Host || host.host_is_extensible(vm, header.host_handle())?);
    Ok(b(yes))
}
fn materialize_elements(vm: &mut Vm, id: ObjectId) {
    let h = vm.heap.header(id); if h.kind == ObjectKind::Array || h.elements.is_none() { return; }
    let _ = convert_dict(vm, id); let h = vm.heap.header(id); let Some(elements) = h.elements else { return; }; let flags = index_flags(h);
    for index in 0..vm.heap.elements.len(elements) { let Some(value) = vm.heap.elements.get_elem(elements, index) else { continue }; if value.is_empty() { continue; } let atom = vm.atoms.intern(&index.to_string()); if let Some(mut dict) = vm.heap.dicts.get_raw_mut(h.aux) { dict.insert(atom, flags, value, Value::UNDEFINED); } }
    let mut next = vm.heap.header(id); next.elements = None; vm.heap.set_header(id, &next);
}
fn typed_array_integrity(vm: &Vm, id: ObjectId) -> (bool, bool) {
    let h = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(h.payload as u32).copied() else { return (false, false); };
    if view.kind == crate::realm::TYPED_DATA_VIEW { return (false, false); }
    let Some(buffer) = view.buffer else { return (false, false); };
    let bh = vm.heap.header(buffer);
    if bh.kind != ObjectKind::ArrayBuffer { return (false, false); }
    // Flag bits mirror builtins/typed_array/view.rs (AB_RESIZABLE/AB_GROWABLE/VIEW_TRACKING).
    let blocked = bh.flags & (1 << 8) != 0 || (bh.flags & (1 << 10) != 0 && h.flags & (1 << 11) != 0);
    let live = !vm.heap.array_buffers.get_raw(bh.payload as u32).is_some_and(|d| d.detached);
    (blocked, view.length > 0 && live)
}
pub(crate) fn typed_array_prevent_extensions_blocked(vm: &Vm, id: ObjectId) -> bool { typed_array_integrity(vm, id).0 }
/// Moves mapped attributes into the dictionary before the seal/freeze flag sweep.
fn prepare_arguments_integrity(vm: &mut Vm, id: ObjectId, freeze: bool) {
    for index in crate::vm::arguments::mapped_indices(vm, id) {
        let Some((flags, value)) = crate::vm::arguments::mapped_props(vm, id, index) else {
            continue;
        };
        if freeze {
            crate::vm::arguments::clear_mapping(vm, id, index);
        }
        let atom = index_atom(vm, index);
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(vm.heap.header(id).aux) {
            dict.insert(atom, flags, value, Value::UNDEFINED);
        }
    }
}
/// Restricts all properties of an object that has only named ones, and keeps its shape. Code
/// that reads a frozen object often is common, and a dictionary would make it slower.
fn restrict_in_shape(vm: &mut Vm, id: ObjectId, restrict: impl Fn(Atom, PropertyFlags) -> PropertyFlags) -> bool {
    let h = vm.heap.header(id);
    matches!(h.kind, ObjectKind::Ordinary | ObjectKind::Closure | ObjectKind::NativeFn)
        && h.elements.is_none()
        && vm.global_object != Some(id)
        && crate::vm::property::change_attributes(vm, id, restrict)
}
fn set_integrity(vm: &mut Vm, host: Host<'_>, target: Value, freeze: bool, seal: bool) -> R<Value> {
    let Some(id) = target.as_object() else { return Ok(target) };
    if vm.heap.header(id).kind == ObjectKind::TypedArray {
        let (blocked, indices) = typed_array_integrity(vm, id);
        if blocked { return Err(err(ErrorKind::TypeError, "Cannot set integrity level on TypedArray")); }
        let mut h = vm.heap.header(id);
        h.flags &= !FLAG_EXTENSIBLE;
        vm.heap.set_header(id, &h);
        if (freeze || seal) && indices { return Err(err(ErrorKind::TypeError, "Cannot set integrity level on TypedArray")); }
    }
    if is_proxy_header(vm.heap.header(id)) {
        if let Some(d) = vm.heap.proxies.get_raw(vm.heap.header(id).payload as u32).copied() && !d.revoked && let Some(t) = d.target.as_object() { materialize_elements(vm, t); }
        if !proxy::proxy_prevent_extensions(vm, host, id)? { return Err(err(ErrorKind::TypeError, "Cannot prevent extensions")); }
        if !freeze && !seal { return Ok(target); }
        let keys = proxy::proxy_own_keys(vm, host, id)?;
        with_roots(vm, |vm| {
            for key in keys {
                vm.root_temp(key);
                let atom = match key_kind(vm, host, key)? { KeyKind::Index(i) => index_atom(vm, i), KeyKind::Atom(a) => a };
                let mut desc = Desc { configurable: Some(false), ..Desc::default() };
                if freeze {
                    let Some(current) = proxy::proxy_get_own_property_descriptor(vm, host, id, atom)? else { continue };
                    if !current.is_accessor() { desc.writable = Some(false); }
                }
                let prop = PropDesc { value: desc.value, get: desc.get, set: desc.set, writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable };
                if !proxy::proxy_define_own_property(vm, host, id, atom, &prop)? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
            }
            Ok(())
        })?;
        return Ok(target);
    }
    if freeze || seal {
        complete(vm, id); let synthetic: &[&str] = match vm.heap.header(id).kind { ObjectKind::RegExp => &["lastIndex"], _ => &[] };
        for name in synthetic { let atom = vm.atoms.intern(name); let _ = define_own(vm, host, id, KeyKind::Atom(atom), &Desc { configurable: Some(false), writable: freeze.then_some(false), ..Desc::default() })?; }
        if vm.heap.header(id).kind == ObjectKind::Arguments {
            prepare_arguments_integrity(vm, id, freeze);
        }
        let restrict = |atom: Atom, old: PropertyFlags| {
            if crate::vm::is_private_atom(atom) { return old; }
            let kept = if freeze && !old.is_accessor() { !(CONF.0 | WRITE.0) } else { !CONF.0 };
            PropertyFlags(old.0 & kept)
        };
        if !restrict_in_shape(vm, id, restrict) {
            convert_dict(vm, id)?;
            materialize_elements(vm, id);
            let raw = vm.heap.header(id).aux;
            if let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) {
                for entry in dict.iter_mut() { entry.flags = restrict(entry.atom, entry.flags); }
            }
        }
    }
    let mut h = vm.heap.header(id);
    h.flags &= !FLAG_EXTENSIBLE;
    if seal || freeze { h.flags |= FLAG_SEALED; }
    if freeze { h.flags |= FLAG_FROZEN; }
    vm.heap.set_header(id, &h);
    if seal || freeze { bump_proto(vm, id); }
    Ok(target)
}
fn object_prevent_extensions(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { set_integrity(vm, host, arg(args, 0), false, false) }
fn object_seal(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { set_integrity(vm, host, arg(args, 0), false, true) }
fn object_freeze(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { set_integrity(vm, host, arg(args, 0), true, true) }
fn integrity_check(vm: &mut Vm, host: Host<'_>, target: Value, frozen: bool) -> R<bool> {
    let Some(id) = target.as_object() else { return Ok(true) };
    let h = vm.heap.header(id);
    if is_proxy_header(h) {
        if proxy::proxy_is_extensible(vm, host, id)? { return Ok(false); }
        for key in proxy::proxy_own_keys(vm, host, id)? {
            vm.root_temp(key);
            let atom = match key_kind(vm, host, key)? { KeyKind::Index(i) => index_atom(vm, i), KeyKind::Atom(a) => a };
            if let Some(desc) = proxy::proxy_get_own_property_descriptor(vm, host, id, atom)? && (desc.configurable.unwrap_or(false) || (frozen && !desc.is_accessor() && desc.writable.unwrap_or(false))) { return Ok(false); }
        }
        return Ok(true);
    }
    if h.flags & FLAG_EXTENSIBLE != 0 || (h.kind == ObjectKind::Host && host.host_is_extensible(vm, h.host_handle())?) { return Ok(false); }
    for key in own_key_list(vm, host, target)? {
        let Some(entry) = own_lookup(vm, host, target, key)? else { continue };
        if entry.flags.contains(CONF) || (frozen && !entry.flags.is_accessor() && entry.flags.is_writable()) { return Ok(false); }
    }
    Ok(true)
}
fn object_is_sealed(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { Ok(b(integrity_check(vm, host, arg(args, 0), false)?)) }
fn object_is_frozen(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { Ok(b(integrity_check(vm, host, arg(args, 0), true)?)) }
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
    let mut current = arg(args, 0);
    if !current.is_object() { return Ok(FALSE); }
    let wanted = nn(this)?;
    with_roots(vm, |vm| loop {
        current = object_proto_value(vm, host, current)?;
        if current.is_null() { return Ok(FALSE); }
        if current.as_object() == wanted.as_object() { return Ok(TRUE); }
        vm.root_temp(current);
    })
}
fn legacy_define(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], getter: bool) -> R<Value> {
    let id = require_object(nn(this)?, "this is not an object")?; let func = arg(args, 1);
    if !is_callable(vm, func) { return Err(err(ErrorKind::TypeError, "accessor is not callable")); }
    let key = key_kind(vm, host, arg(args, 0))?;
    let desc = Desc { get: getter.then_some(func), set: (!getter).then_some(func), enumerable: Some(true), configurable: Some(true), ..Desc::default() };
    if !define_own(vm, host, id, key, &desc)? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
    Ok(Value::UNDEFINED)
}
fn proto_define_getter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { legacy_define(vm, host, this, args, true) }
fn proto_define_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { legacy_define(vm, host, this, args, false) }
fn legacy_lookup(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], getter: bool) -> R<Value> {
    let this = nn(this)?; let key = key_kind(vm, host, arg(args, 0))?;
    let Some(id) = this.as_object() else { return Ok(Value::UNDEFINED) };
    with_roots(vm, |vm| {
        let mut current = Value::from_object(id); vm.root_temp(current);
        loop {
            if let Some(entry) = own_lookup(vm, host, current, key)? { return Ok(if !entry.flags.is_accessor() { Value::UNDEFINED } else if getter { entry.value } else { entry.setter }); }
            let cid = require_object(current, "invalid object")?; let h = vm.heap.header(cid);
            let next = if is_proxy_header(h) { proxy::proxy_get_prototype_of(vm, host, cid)? } else if h.kind == ObjectKind::Host { host.host_get_proto(vm, h.host_handle())? } else { h.proto };
            let Some(next) = next else { return Ok(Value::UNDEFINED) };
            current = Value::from_object(next); vm.root_temp(current);
        }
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
fn proto_proto_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { object_proto_value(vm, host, this) }
fn proto_proto_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this = nn(this)?;
    let proto = match arg(args, 0) {
        value if value.is_null() => None,
        value => match value.as_object() { Some(id) => Some(id), None => return Ok(Value::UNDEFINED) },
    };
    if let Some(id) = this.as_object() && !set_proto(vm, host, id, proto)? { return Err(refused_proto(vm, id)); }
    Ok(Value::UNDEFINED)
}
/// Installs the full `Object` constructor, static methods, and prototype API.
pub fn install_object_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let intrinsics = if intrinsics.object_proto.is_some() { *intrinsics } else { vm.intrinsics };
    let Some(object_proto) = intrinsics.object_proto.or(vm.intrinsics.object_proto) else { return };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let proto_value = Value::from_object(object_proto);
        let object_value = ctor(vm, &mut host, "Object", object_ctor, Some(object_proto));
        let Some(object_id) = object_value.as_object() else { return Ok(()) };
        let prototype_atom = Atom::PROTOTYPE;
        let _ = define_data(vm, object_id, prototype_atom, proto_value, PropertyFlags::NONE);
        set_function_meta(vm, object_value, "Object", 1);
        let ctor_atom = Atom::CONSTRUCTOR;
        let _ = define_data(vm, object_proto, ctor_atom, object_value, METHOD_FLAGS); crate::builtins::number::install_boolean_builtins(vm, &mut host)?;
        let statics: &[(&str, NativeFnPtr, u32)] = &[
            ("assign", object_assign, 2), ("create", object_create, 2), ("defineProperty", object_define_property, 3),
            ("defineProperties", object_define_properties, 2), ("entries", object_entries, 1), ("freeze", object_freeze, 1),
            ("fromEntries", object_from_entries, 1), ("getOwnPropertyDescriptor", object_get_own_property_descriptor, 2),
            ("getOwnPropertyDescriptors", object_get_own_property_descriptors, 1), ("getOwnPropertyNames", object_get_own_property_names, 1), ("getOwnPropertySymbols", object_get_own_property_symbols, 1), ("getPrototypeOf", object_get_prototype_of, 1),
            ("groupBy", object_group_by, 2), ("hasOwn", object_has_own, 2), ("is", object_is, 2), ("isExtensible", object_is_extensible, 1), ("isFrozen", object_is_frozen, 1), ("isSealed", object_is_sealed, 1),
            ("keys", object_keys, 1), ("preventExtensions", object_prevent_extensions, 1), ("seal", object_seal, 1),
            ("setPrototypeOf", object_set_prototype_of, 2), ("values", object_values, 1),
        ];
        for &(name, func, len) in statics { add_method(vm, object_value, name, func, len); }
        let protos: &[(&str, NativeFnPtr, u32)] = &[
            ("__defineGetter__", proto_define_getter, 2), ("__defineSetter__", proto_define_setter, 2), ("__lookupGetter__", proto_lookup_getter, 1), ("__lookupSetter__", proto_lookup_setter, 1),
            ("hasOwnProperty", proto_has_own_property, 1), ("isPrototypeOf", proto_is_prototype_of, 1), ("propertyIsEnumerable", proto_property_is_enumerable, 1), ("toLocaleString", proto_to_locale_string, 0), ("toString", proto_to_string, 0), ("valueOf", proto_value_of, 0),
        ];
        for &(name, func, len) in protos { add_method(vm, proto_value, name, func, len); }
        add_accessor(vm, proto_value, "__proto__", Some(proto_proto_getter), Some(proto_proto_setter));
        Ok(())
    });
}}
pub(crate) mod copy;
mod descriptor;
use copy::{assign, collect_kinds, keys_fast};
use descriptor::{define_fast, entry_object, to_desc};
pub use imp::install_object_builtins;
pub(crate) use imp::{
    element_value, Desc, KeyKind, add_accessor, add_method, builtin_tag, define_accessor,
    define_data, define_index, define_own, get_global, install_stdlib_tags, is_callable, key_kind,
    key_value, own_entry, own_keys, parse_index_string, property_key_atom, set_function_meta,
    str_idx, typed_array_prevent_extensions_blocked,
};
#[path = "array_length.rs"]
pub(crate) mod array_length;
#[cfg(test)]
#[path = "object_host_tests.rs"]
mod object_host_tests;
#[cfg(test)]
#[path = "object_tests.rs"]
mod tests;
