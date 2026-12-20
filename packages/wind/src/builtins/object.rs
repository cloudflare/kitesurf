// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Object` builtins and shared property-descriptor helpers.
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{
    ElementsKind, FLAG_CALLABLE, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_SEALED, ObjHeader, ObjectKind,
    SlabClass,
};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Realm;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property, ops, set_element, set_property};
use super::{
    FALSE, R, TRUE, arg, array_len, ctor, err, fresh_object, make_array, make_array_owned, proxy,
    set_prop, sval, to_bool, to_num, with_roots,
};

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
    fn accessor(&self) -> bool { self.get.is_some() || self.set.is_some() }
    /// Builds a full data descriptor from attribute flags.
    pub(crate) fn data(value: Value, flags: PropertyFlags) -> Self {
        Self { value: Some(value), writable: Some(flags.is_writable()), enumerable: Some(flags.contains(ENUM)), configurable: Some(flags.contains(CONF)), ..Self::default() }
    }
}
/// One own property entry read from a shape, dictionary, or elements store.
#[derive(Clone, Copy)]
pub(crate) struct OwnEntry { pub flags: PropertyFlags, pub value: Value, pub setter: Value }
impl OwnEntry {
    fn to_desc(self) -> Desc {
        if !self.flags.is_accessor() { return Desc::data(self.value, self.flags); }
        Desc { get: Some(self.value), set: Some(self.setter), enumerable: Some(self.flags.contains(ENUM)), configurable: Some(self.flags.contains(CONF)), ..Desc::default() }
    }
}
/// Canonical property key after ToPropertyKey, split by storage kind.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyKind { Index(u32), Atom(Atom) }

/// Returns true when `value` is a callable object.
pub(crate) fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else { return false };
    let h = vm.heap.header(id);
    matches!(h.kind, ObjectKind::Closure | ObjectKind::NativeFn) || (h.kind == ObjectKind::Host && h.flags & FLAG_CALLABLE != 0)
}
fn shape_props(vm: &Vm, shape: ShapeId) -> Vec<(Atom, u16, PropertyFlags)> {
    let mut out = Vec::new();
    let mut cursor = shape;
    while cursor.is_dynamic() {
        let Some(data) = vm.heap.shapes.shape(cursor) else { break };
        let slot = data.last_slot();
        out.push((data.last_atom(), slot.offset, slot.flags));
        cursor = data.parent().unwrap_or(ShapeId::EMPTY);
    }
    out.reverse();
    out
}
fn read_slot(vm: &Vm, id: ObjectId, h: ObjHeader, offset: u16) -> Value {
    if offset < u16::from(h.inline_cap) { return vm.heap.inline_value(id, offset as u8); }
    let index = usize::from(offset - u16::from(h.inline_cap));
    vm.heap.overflows.get_raw(h.aux).and_then(|v| v.get(index).copied()).unwrap_or(Value::UNDEFINED)
}
fn convert_dict(vm: &mut Vm, id: ObjectId) -> R<()> {
    let h = vm.heap.header(id);
    if h.shape == ShapeId::DICT { return Ok(()); }
    let mut dict = DictObject::new();
    for (atom, offset, flags) in shape_props(vm, h.shape) {
        dict.insert(atom, flags, read_slot(vm, id, h, offset), Value::UNDEFINED);
    }
    if h.aux != 0 && h.shape.is_dynamic() { vm.heap.overflows.free_raw(h.aux); }
    let dict_id = vm.heap.alloc_dict(dict);
    let mut next = h;
    next.shape = ShapeId::DICT;
    next.aux = dict_id.raw();
    vm.heap.set_header(id, &next);
    Ok(())
}
fn bump_proto(vm: &mut Vm, id: ObjectId) {
    if vm.heap.header(id).flags & crate::heap::FLAG_IS_PROTO != 0 { vm.heap.shapes.bump_proto_for_object(id); }
}
/// Reads one own property entry without consulting the prototype chain.
pub(crate) fn own_entry(vm: &Vm, id: ObjectId, atom: Atom) -> Option<OwnEntry> {
    let h = vm.heap.header(id);
    if h.shape == ShapeId::DICT {
        let e = vm.heap.dicts.get_raw(h.aux)?.get(atom)?;
        return Some(OwnEntry { flags: e.flags, value: e.value, setter: e.setter });
    }
    let slot = vm.heap.shapes.lookup(h.shape, atom)?;
    Some(OwnEntry { flags: slot.flags, value: read_slot(vm, id, h, slot.offset), setter: Value::UNDEFINED })
}
fn index_flags(h: ObjHeader) -> PropertyFlags {
    let mut flags = ENUM;
    if h.flags & FLAG_FROZEN == 0 { flags = flags.union(WRITE); }
    if h.flags & (FLAG_FROZEN | FLAG_SEALED) == 0 { flags = flags.union(CONF); }
    flags
}
fn element_value(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    let value = vm.heap.elements.get_elem(vm.heap.elements_of(id)?, index)?;
    (!value.is_empty()).then_some(value)
}
fn index_atom(vm: &mut Vm, index: u32) -> Atom { vm.atoms.intern(&index.to_string()) }
fn remove_element(vm: &mut Vm, id: ObjectId, index: u32) -> R<()> {
    let Some(kind) = vm.heap.elements_of(id).and_then(|e| vm.heap.elements.get_mut(e)) else { return Ok(()) };
    if matches!(kind, ElementsKind::PackedI32(_) | ElementsKind::PackedF64(_)) { kind.promote_to_values(); }
    match kind {
        ElementsKind::PackedValues(values) => { if let Some(slot) = values.get_mut(index as usize) { *slot = Value::EMPTY; } }
        ElementsKind::Sparse(map) => { map.remove(&index); }
        _ => {}
    }
    bump_proto(vm, id);
    Ok(())
}
fn parse_index_string(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 10 || (text != "0" && text.starts_with('0')) { return None; }
    if !text.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let index = text.parse::<u32>().ok()?;
    (index != u32::MAX).then_some(index)
}
/// Converts a runtime property key into an indexed or atom key.
pub(crate) fn key_kind(vm: &mut Vm, key: Value) -> R<KeyKind> {
    if let Some(symbol) = key.as_symbol() { return Ok(KeyKind::Atom(Atom::from_symbol(symbol))); }
    if let Some(id) = key.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(match parse_index_string(&text) { Some(index) => KeyKind::Index(index), None => KeyKind::Atom(vm.atoms.intern(&text)) });
    }
    if let Some(index) = key.as_i32() && let Ok(index) = u32::try_from(index) && index != u32::MAX {
        return Ok(KeyKind::Index(index));
    }
    if key.is_f64() {
        let n = key.as_f64_unchecked();
        if n.is_finite() && n >= 0.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX - 1) { return Ok(KeyKind::Index(n as u32)); }
    }
    Ok(KeyKind::Atom(ops::value_to_atom(vm, key)?))
}
/// Converts a canonical key back to its JavaScript value form.
pub(crate) fn key_value(vm: &mut Vm, key: KeyKind) -> Value {
    match key {
        KeyKind::Index(index) => sval(vm, &index.to_string()),
        KeyKind::Atom(atom) => {
            if let Some(symbol) = atom.symbol_id() { return Value::from_symbol(symbol); }
            let text = vm.atoms.resolve(atom).unwrap_or("").to_owned();
            let id = if text.is_ascii() { vm.heap.strings.intern_latin1(text.as_bytes()) } else { vm.heap.strings.intern_str(&text) };
            Value::from_string(id)
        }
    }
}
/// Returns all own keys in spec order: indices, string names, then symbols.
pub(crate) fn own_keys(vm: &Vm, id: ObjectId) -> Vec<KeyKind> {
    let h = vm.heap.header(id);
    if h.kind == ObjectKind::Host { return Vec::new(); }
    let mut indices: Vec<u32> = Vec::new();
    if let Some(kind) = h.elements.and_then(|e| vm.heap.elements.get(e)) {
        match kind {
            ElementsKind::PackedI32(data) => indices.extend(0..data.len() as u32),
            ElementsKind::PackedF64(data) => indices.extend(0..data.len() as u32),
            ElementsKind::PackedValues(values) => { for (i, v) in values.iter().enumerate() { if !v.is_empty() { indices.push(i as u32); } } }
            ElementsKind::Sparse(map) => indices.extend(map.keys().copied()),
            ElementsKind::Empty => {}
        }
    }
    let atoms: Vec<Atom> = if h.shape == ShapeId::DICT {
        vm.heap.dicts.get_raw(h.aux).map(|d| d.iter().map(|e| e.atom).collect()).unwrap_or_default()
    } else {
        shape_props(vm, h.shape).into_iter().map(|(a, _, _)| a).collect()
    };
    let mut strings: Vec<KeyKind> = Vec::new();
    let mut symbols: Vec<KeyKind> = Vec::new();
    for atom in atoms {
        if atom.is_symbol() {
            symbols.push(KeyKind::Atom(atom));
            continue;
        }
        let index = vm.atoms.resolve(atom).and_then(parse_index_string);
        match index {
            Some(index) => indices.push(index),
            None => strings.push(KeyKind::Atom(atom)),
        }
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
            if let Some(value) = element_value(vm, id, index) { return Some(OwnEntry { flags: index_flags(h), value, setter: Value::UNDEFINED }); }
            let atom = index_atom(vm, index);
            own_entry(vm, id, atom)
        }
        KeyKind::Atom(atom) => own_entry(vm, id, atom),
    }
}
fn merge_desc(cur: OwnEntry, desc: &Desc) -> Option<OwnEntry> {
    let cur_acc = cur.flags.is_accessor();
    let desc_acc = desc.accessor();
    let configurable = cur.flags.contains(CONF);
    if !configurable {
        if desc.configurable == Some(true) || desc.enumerable.is_some_and(|v| v != cur.flags.contains(ENUM)) || cur_acc != desc_acc { return None; }
        if cur_acc {
            if desc.get.is_some_and(|v| !Value::same_value(v, cur.value)) || desc.set.is_some_and(|v| !Value::same_value(v, cur.setter)) { return None; }
        } else if (desc.writable == Some(true) && !cur.flags.is_writable()) || desc.value.is_some_and(|v| !Value::same_value(v, cur.value)) { return None; }
    }
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable.unwrap_or(cur.flags.contains(ENUM)) { flags = flags.union(ENUM); }
    if desc.configurable.unwrap_or(configurable) { flags = flags.union(CONF); }
    if desc_acc {
        let (get, set) = if cur_acc { (desc.get.unwrap_or(cur.value), desc.set.unwrap_or(cur.setter)) } else { (desc.get.unwrap_or(Value::UNDEFINED), desc.set.unwrap_or(Value::UNDEFINED)) };
        return Some(OwnEntry { flags: flags.union(ACC), value: get, setter: set });
    }
    if desc.writable == Some(true) || (!cur_acc && desc.writable.is_none()) { flags = flags.union(WRITE); }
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
fn store_entry(vm: &mut Vm, id: ObjectId, atom: Atom, entry: OwnEntry) -> R<()> {
    convert_dict(vm, id)?;
    let raw = vm.heap.header(id).aux;
    let Some(dict) = vm.heap.dicts.get_raw_mut(raw) else { return Err(err(ErrorKind::InternalError, "invalid dictionary object")); };
    dict.insert(atom, entry.flags, entry.value, entry.setter);
    bump_proto(vm, id);
    Ok(())
}
fn define_atom(vm: &mut Vm, id: ObjectId, atom: Atom, desc: &Desc) -> R<bool> {
    let entry = match own_entry(vm, id, atom) {
        Some(cur) => match merge_desc(cur, desc) { Some(v) => v, None => return Ok(false) },
        None if vm.heap.header(id).flags & FLAG_EXTENSIBLE == 0 => return Ok(false),
        None => fresh_entry(desc),
    };
    store_entry(vm, id, atom, entry)?;
    Ok(true)
}
fn define_index(vm: &mut Vm, id: ObjectId, index: u32, desc: &Desc) -> R<bool> {
    let h = vm.heap.header(id);
    let atom = index_atom(vm, index);
    if let Some(value) = element_value(vm, id, index) {
        let Some(merged) = merge_desc(OwnEntry { flags: index_flags(h), value, setter: Value::UNDEFINED }, desc) else { return Ok(false) };
        if merged.flags == DATA_DEFAULT && let Some(elements) = vm.heap.elements_of(id) {
            vm.heap.elements.set_elem(elements, index, merged.value);
            bump_proto(vm, id);
            return Ok(true);
        }
        remove_element(vm, id, index)?;
        return define_atom(vm, id, atom, &merged.to_desc());
    }
    let plain = !desc.accessor() && desc.writable == Some(true) && desc.enumerable == Some(true) && desc.configurable == Some(true);
    if !plain { return define_atom(vm, id, atom, desc); }
    if vm.heap.header(id).flags & FLAG_EXTENSIBLE == 0 { return Ok(false); }
    let mut kind = ElementsKind::Empty;
    kind.set(index, desc.value.unwrap_or(Value::UNDEFINED));
    let elements = vm.heap.alloc_elements(kind);
    let mut next = vm.heap.header(id);
    next.elements = Some(elements);
    vm.heap.set_header(id, &next);
    bump_proto(vm, id);
    Ok(true)
}
/// Defines or updates one own property using ordinary property semantics.
pub(crate) fn define_own(vm: &mut Vm, id: ObjectId, key: KeyKind, desc: &Desc) -> R<bool> {
    match key { KeyKind::Index(index) => define_index(vm, id, index, desc), KeyKind::Atom(atom) => define_atom(vm, id, atom, desc) }
}
/// Defines a data property on `id` with explicit attributes.
pub(crate) fn define_data(vm: &mut Vm, id: ObjectId, atom: Atom, value: Value, flags: PropertyFlags) -> R<bool> {
    define_atom(vm, id, atom, &Desc::data(value, flags))
}
/// Defines an accessor property with explicit enumerable/configurable flags.
pub(crate) fn define_accessor(vm: &mut Vm, id: ObjectId, atom: Atom, get: Value, set: Value, enumerable: bool, configurable: bool) -> R<bool> {
    let desc = Desc { get: Some(get), set: Some(set), enumerable: Some(enumerable), configurable: Some(configurable), ..Desc::default() };
    define_atom(vm, id, atom, &desc)
}
/// Looks up a global binding value by name.
pub(crate) fn get_global(vm: &mut Vm, name: &str) -> Option<Value> {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).map(|b| b.value).filter(|v| !v.is_undefined())
}
/// Sets own `name` and `length` properties on a function object.
pub(crate) fn set_function_meta(vm: &mut Vm, func: Value, name: &str, length: u32) {
    let Some(id) = func.as_object() else { return };
    let (name_atom, length_atom, value) = (vm.atoms.intern("name"), vm.atoms.intern("length"), sval(vm, name));
    let _ = define_data(vm, id, name_atom, value, META_FLAGS);
    let _ = define_data(vm, id, length_atom, Value::from_i32(length as i32), META_FLAGS);
}
/// Registers a native method and defines it with method attributes.
pub(crate) fn add_method(vm: &mut Vm, target: Value, name: &str, func: NativeFnPtr, length: u32) {
    let Some(id) = target.as_object() else { return };
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    set_function_meta(vm, native, name, length);
    let _ = define_data(vm, id, atom, native, METHOD_FLAGS);
}
pub(crate) fn add_accessor(vm: &mut Vm, target: Value, name: &str, getter: Option<NativeFnPtr>, setter: Option<NativeFnPtr>) {
    let Some(id) = target.as_object() else { return };
    let atom = vm.atoms.intern(name);
    let mut make = |func: NativeFnPtr, prefix: &str, len: u32| { let native = vm.register_native(atom, func); set_function_meta(vm, native, &format!("{prefix} {name}"), len); native };
    let get = getter.map_or(Value::UNDEFINED, |f| make(f, "get", 0));
    let set = setter.map_or(Value::UNDEFINED, |f| make(f, "set", 1));
    let _ = define_accessor(vm, id, atom, get, set, false, true);
}
fn dfield(vm: &mut Vm, host: Host<'_>, value: Value, name: &str) -> R<Option<Value>> {
    let atom = vm.atoms.intern(name);
    if crate::vm::has_property(vm, host, value, atom)? { return Ok(Some(get_property(vm, host, value, atom)?)); }
    Ok(None)
}
fn to_desc(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Desc> {
    if !value.is_object() { return Err(err(ErrorKind::TypeError, "Property description must be an object")); }
    let mut d = Desc { value: dfield(vm, host, value, "value")?, ..Desc::default() };
    if let Some(v) = dfield(vm, host, value, "writable")? { d.writable = Some(super::to_bool(vm, v)); }
    for name in ["get", "set"] { let Some(v) = dfield(vm, host, value, name)? else { continue }; if !v.is_undefined() && !is_callable(vm, v) { return Err(err(ErrorKind::TypeError, "Accessor must be a function")); }
        if name == "get" { d.get = Some(v); } else { d.set = Some(v); } }
    if let Some(v) = dfield(vm, host, value, "enumerable")? { d.enumerable = Some(super::to_bool(vm, v)); }
    if let Some(v) = dfield(vm, host, value, "configurable")? { d.configurable = Some(super::to_bool(vm, v)); }
    if d.accessor() && (d.value.is_some() || d.writable.is_some()) { return Err(err(ErrorKind::TypeError, "Invalid property descriptor")); }
    Ok(d)
}
fn b(value: bool) -> Value { if value { TRUE } else { FALSE } }
fn desc_obj(vm: &mut Vm, host: Host<'_>, entry: OwnEntry) -> R<Value> {
    with_roots(vm, |vm| {
        let value = Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto));
        vm.root_temp(value);
        if entry.flags.is_accessor() { super::set_prop(vm, host, value, "get", entry.value); super::set_prop(vm, host, value, "set", entry.setter); }
        else { super::set_prop(vm, host, value, "value", entry.value); super::set_prop(vm, host, value, "writable", b(entry.flags.is_writable())); }
        super::set_prop(vm, host, value, "enumerable", b(entry.flags.contains(ENUM)));
        super::set_prop(vm, host, value, "configurable", b(entry.flags.contains(CONF)));
        Ok(value)
    })
}
/// Requires `value` to be an object, throwing a TypeError otherwise.
pub(crate) fn require_object(value: Value, message: &str) -> R<ObjectId> { value.as_object().ok_or_else(|| err(ErrorKind::TypeError, message)) }
fn nn(value: Value) -> R<Value> { if value.is_nullish() { return Err(err(ErrorKind::TypeError, "Cannot convert undefined or null to object")); } Ok(value) }
fn own_get(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<Value> {
    match key { KeyKind::Index(i) => crate::vm::get_element(vm, host, target, Value::from_number(f64::from(i))), KeyKind::Atom(atom) => get_property(vm, host, target, atom) }
}
fn own_set(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind, value: Value) -> R<bool> {
    match key { KeyKind::Index(i) => set_element(vm, host, target, Value::from_number(f64::from(i)), value, true), KeyKind::Atom(atom) => set_property(vm, host, target, atom, value, true) }
}
fn str_idx(vm: &mut Vm, id: StringId, index: u32) -> Value {
    let unit = vm.heap.strings.code_units(id).get(index as usize).copied().unwrap_or(0);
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
        for value in &values { vm.root_temp(*value); keys.push(key_kind(vm, *value)?); }
        Ok(keys)
    })
}
fn proxy_keys(vm: &mut Vm, host: Host<'_>, id: ObjectId) -> R<Vec<KeyKind>> {
    let values = proxy::proxy_own_keys(vm, host, id)?;
    with_roots(vm, |vm| {
        let mut keys = Vec::with_capacity(values.len());
        for value in &values { vm.root_temp(*value); keys.push(key_kind(vm, *value)?); }
        Ok(keys)
    })
}
fn own_lookup(vm: &mut Vm, host: Host<'_>, target: Value, key: KeyKind) -> R<Option<OwnEntry>> {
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
            let value = Value::from_i32(super::array_len(vm, id) as i32);
            return Ok(Some(OwnEntry { flags: WRITE, value, setter: Value::UNDEFINED }));
        }
        return Ok(own_key_entry(vm, id, key));
    }
    let Some(string_id) = target.as_string() else { return Ok(None) };
    let len = vm.heap.strings.len(string_id);
    let entry = match key {
        KeyKind::Index(index) if index < len => Some(OwnEntry { flags: ENUM, value: str_idx(vm, string_id, index), setter: Value::UNDEFINED }),
        KeyKind::Atom(atom) if vm.atoms.resolve(atom).is_some_and(|t| t == "length") => Some(OwnEntry { flags: PropertyFlags::NONE, value: Value::from_i32(len as i32), setter: Value::UNDEFINED }),
        _ => None };
    Ok(entry)
}
fn own_key_list(vm: &mut Vm, host: Host<'_>, target: Value) -> R<Vec<KeyKind>> {
    let target = nn(target)?;
    let Some(id) = target.as_object() else {
        let Some(string_id) = target.as_string() else { return Ok(Vec::new()) };
        return Ok((0..vm.heap.strings.len(string_id)).map(KeyKind::Index).collect());
    };
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Host { return host_keys(vm, host, id); }
    if is_proxy_header(header) { return proxy_keys(vm, host, id); }
    Ok(own_keys(vm, id))
}
fn filter_symbol_keys(keys: Vec<KeyKind>, symbols: bool) -> Vec<KeyKind> {
    keys.into_iter().filter(|key| match key { KeyKind::Index(_) => !symbols, KeyKind::Atom(atom) => atom.is_symbol() == symbols }).collect()
}
fn filter_enumerable_keys(vm: &mut Vm, host: Host<'_>, target: Value, keys: Vec<KeyKind>) -> R<Vec<KeyKind>> {
    if let Some(id) = target.as_object() && vm.heap.kind_of(id) == ObjectKind::Host { return Ok(keys); }
    let mut out = Vec::new();
    for key in keys { if own_lookup(vm, host, target, key)?.is_some_and(|e| e.flags.contains(ENUM)) { out.push(key); } }
    Ok(out)
}
fn keys_of(vm: &mut Vm, host: Host<'_>, target: Value, symbols: bool) -> R<Vec<KeyKind>> {
    Ok(filter_symbol_keys(own_key_list(vm, host, target)?, symbols))
}
fn enum_keys(vm: &mut Vm, host: Host<'_>, target: Value, symbols: bool) -> R<Vec<KeyKind>> {
    let keys = keys_of(vm, host, target, symbols)?;
    filter_enumerable_keys(vm, host, target, keys)
}
fn assign_keys(vm: &mut Vm, host: Host<'_>, source: Value) -> R<Vec<KeyKind>> {
    let keys = own_key_list(vm, host, source)?;
    filter_enumerable_keys(vm, host, source, keys)
}
fn object_ctor(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let source = arg(args, 0); if source.is_object() { return Ok(source); }
    with_roots(vm, |vm| Ok(Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto))))
}
fn collect_kinds(vm: &mut Vm, host: Host<'_>, args: &[Value], mode: u8) -> R<Value> {
    let target = nn(arg(args, 0))?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let keys = enum_keys(vm, host, target, false)?;
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            let value = if mode == 0 { key_value(vm, key) } else { own_get(vm, host, target, key)? };
            vm.root_temp(value);
            if mode == 2 {
                let key_str = key_value(vm, key);
                vm.root_temp(key_str);
                let pair = super::make_array(vm, &[key_str, value])?;
                vm.root_temp(pair);
                out.push(pair);
            } else { out.push(value); }
        }
        make_array_owned(vm, out)
    })
}
fn object_keys(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { collect_kinds(vm, host, args, 0) }
fn object_values(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { collect_kinds(vm, host, args, 1) }
fn object_entries(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { collect_kinds(vm, host, args, 2) }
fn assign(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    require_object(target, "Object.assign target must be an object")?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        for &source in args.iter().skip(1) {
            if source.is_nullish() { continue; }
            vm.root_temp(source);
            let keys = assign_keys(vm, host, source)?;
            for key in keys {
                let value = own_get(vm, host, source, key)?;
                vm.root_temp(value);
                own_set(vm, host, target, key, value)?;
            }
        }
        Ok(target)
    })
}
fn object_assign(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { assign(vm, host, args) }
fn define_props(vm: &mut Vm, host: Host<'_>, target: ObjectId, props: Value) -> R<()> {
    let props_id = require_object(props, "Properties argument must be an object")?;
    let mut pending = Vec::new();
    with_roots(vm, |vm| {
        vm.root_temp(props);
        for key in own_keys(vm, props_id) {
            let Some(entry) = own_key_entry(vm, props_id, key) else { continue };
            if !entry.flags.contains(ENUM) { continue; }
            let atom = match key { KeyKind::Index(index) => index_atom(vm, index), KeyKind::Atom(atom) => atom };
            let desc_value = get_property(vm, host, props, atom)?;
            pending.push((key, to_desc(vm, host, desc_value)?));
        }
        Ok(())
    })?;
    for (key, desc) in pending {
        if !define_own(vm, target, key, &desc)? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
    }
    Ok(())
}
fn create(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<Value> {
    let proto_value = arg(args, 0);
    let proto = if proto_value.is_null() { None } else { Some(require_object(proto_value, "Object prototype may only be an Object or null")?) };
    with_roots(vm, |vm| {
        let value = Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, proto));
        vm.root_temp(value);
        if !arg(args, 1).is_undefined() { define_props(vm, host, require_object(value, "object")?, arg(args, 1))?; }
        Ok(value)
    })
}
fn object_create(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { create(vm, host, args) }
fn object_define_property(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    let id = require_object(target, "Object.defineProperty called on non-object")?;
    let (key, desc) = (key_kind(vm, arg(args, 1))?, to_desc(vm, host, arg(args, 2))?);
    if !define_own(vm, id, key, &desc)? { return Err(err(ErrorKind::TypeError, "Cannot define property on object")); }
    Ok(target)
}
fn object_define_properties(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    let id = require_object(target, "Object.defineProperties called on non-object")?;
    define_props(vm, host, id, arg(args, 1))?;
    Ok(target)
}
fn object_from_entries(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let iterable = arg(args, 0);
    let _ = require_object(iterable, "fromEntries requires an iterable")?;
    with_roots(vm, |vm| {
        vm.root_temp(iterable);
        let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let result = Value::from_object(id);
        vm.root_temp(result);
        crate::builtins::collections::for_each_iterable(vm, &mut *host, iterable, |vm, host, entry| {
            vm.root_temp(entry);
            if !entry.is_object() { return Err(err(ErrorKind::TypeError, "Iterator value is not an entry object")); }
            let key_value = crate::vm::get_element(vm, host, entry, Value::from_i32(0))?;
            vm.root_temp(key_value);
            let item = crate::vm::get_element(vm, host, entry, Value::from_i32(1))?;
            vm.root_temp(item);
            let key = key_kind(vm, key_value)?;
            if !define_own(vm, id, key, &Desc::data(item, DATA_DEFAULT))? { return Err(err(ErrorKind::TypeError, "Cannot define property")); }
            Ok(())
        })?;
        Ok(result)
    })
}
fn object_get_own_property_descriptor(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    if let Some(id) = target.as_object() && vm.heap.kind_of(id) == ObjectKind::Host {
        let handle = vm.heap.header(id).host_handle();
        let key = arg(args, 1);
        return with_roots(vm, |vm| {
            vm.root_temp(target);
            vm.root_temp(key);
            let desc = host.host_get_own_prop_desc(vm, handle, key)?;
            let Some(desc) = desc else { return Ok(Value::UNDEFINED) };
            desc_obj(vm, host, own_entry_from_desc(desc))
        });
    }
    let key = key_kind(vm, arg(args, 1))?;
    match own_lookup(vm, host, target, key)? { Some(entry) => desc_obj(vm, host, entry), None => Ok(Value::UNDEFINED) }
}
fn object_get_own_property_descriptors(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = arg(args, 0);
    let _ = require_object(target, "Object.getOwnPropertyDescriptors called on non-object")?;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        let result_id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, vm.intrinsics.object_proto);
        let result = Value::from_object(result_id);
        vm.root_temp(result);
        for key in own_key_list(vm, host, target)? {
            let Some(entry) = own_lookup(vm, host, target, key)? else { continue };
            let desc_obj = desc_obj(vm, host, entry)?;
            vm.root_temp(desc_obj);
            define_own(vm, result_id, key, &Desc::data(desc_obj, DATA_DEFAULT))?;
        }
        Ok(result)
    })
}
fn get_names(vm: &mut Vm, host: Host<'_>, args: &[Value], symbols: bool) -> R<Value> {
    let target = arg(args, 0);
    let mut keys = keys_of(vm, host, target, symbols)?;
    if !symbols {
        let add_len = match target.as_object() { Some(id) => vm.heap.kind_of(id) == ObjectKind::Array, None => target.as_string().is_some() };
        if add_len { keys.push(KeyKind::Atom(vm.atoms.intern("length"))); }
    }
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(keys.len());
        for key in keys { let value = key_value(vm, key); vm.root_temp(value); values.push(value); }
        make_array_owned(vm, values)
    })
}
fn object_get_own_property_names(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { get_names(vm, host, args, false) }
fn object_get_own_property_symbols(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { get_names(vm, host, args, true) }
fn object_proto_value(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    if let Some(id) = value.as_object() { return Ok(vm.heap.header(id).proto.map_or(Value::NULL, Value::from_object)); }
    nn(value)?;
    let proto = if value.is_string() { vm.intrinsics.string_proto } else if value.is_number() { vm.intrinsics.number_proto } else if value.is_bool() { vm.intrinsics.boolean_proto } else if value.is_bigint() { vm.intrinsics.bigint_proto } else {
        if let Some(ctor_value) = get_global(vm, "Symbol") { let atom = vm.atoms.intern("prototype"); return get_property(vm, host, ctor_value, atom); }
        None
    };
    Ok(proto.map_or(Value::NULL, Value::from_object))
}
fn object_get_prototype_of(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { object_proto_value(vm, host, arg(args, 0)) }
fn parse_proto(value: Value) -> R<Option<ObjectId>> {
    if value.is_null() { return Ok(None); }
    value.as_object().map(Some).ok_or_else(|| err(ErrorKind::TypeError, "Prototype must be an object or null"))
}
fn ordinary_set_proto(vm: &mut Vm, id: ObjectId, proto: Option<ObjectId>) -> bool {
    let h = vm.heap.header(id);
    if h.proto == proto { return true; }
    if h.flags & FLAG_EXTENSIBLE == 0 { return false; }
    let mut cursor = proto;
    while let Some(next) = cursor { if next == id { return false; } cursor = vm.heap.header(next).proto; }
    let mut next = h;
    next.proto = proto;
    vm.heap.set_header(id, &next);
    vm.heap.shapes.bump_all_proto_epochs();
    true
}
fn object_set_prototype_of(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let proto = parse_proto(arg(args, 1))?;
    let Some(id) = target.as_object() else { return Ok(target) };
    if !ordinary_set_proto(vm, id, proto) { return Err(err(ErrorKind::TypeError, "Cannot set prototype of object")); }
    Ok(target)
}
fn list_length(vm: &mut Vm, host: Host<'_>, value: Value) -> R<u32> {
    let Some(id) = value.as_object() else { return Err(err(ErrorKind::TypeError, "value is not iterable")); };
    if vm.heap.kind_of(id) == ObjectKind::Array { return Ok(super::array_len(vm, id)); }
    let len_atom = vm.atoms.intern("length");
    let len_value = get_property(vm, host, value, len_atom)?;
    if len_value.is_undefined() { return Err(err(ErrorKind::TypeError, "value is not iterable")); }
    let n = to_num(vm, len_value)?;
    Ok(if n.is_nan() || n <= 0.0 { 0 } else { n.trunc().min(f64::from(u32::MAX)) as u32 })
}
fn object_group_by(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let (items, callback) = (arg(args, 0), arg(args, 1));
    if !is_callable(vm, callback) { return Err(err(ErrorKind::TypeError, "callback is not a function")); }
    with_roots(vm, |vm| {
        vm.root_temp(items);
        vm.root_temp(callback);
        let len = list_length(vm, host, items)?;
        let group = Value::from_object(fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class3, ShapeId::EMPTY, None));
        let group_id = require_object(group, "invalid group")?;
        vm.root_temp(group);
        for index in 0..len {
            let item = crate::vm::get_element(vm, host, items, Value::from_i32(index as i32))?;
            vm.root_temp(item);
            let key_value = vm.call_value(callback, Value::UNDEFINED, &[item, Value::from_i32(index as i32)], host)?;
            let key = key_kind(vm, key_value)?;
            let list = match own_lookup(vm, host, group, key)? {
                Some(entry) => entry.value,
                None => { let list = super::make_array_owned(vm, Vec::new())?; vm.root_temp(list); if !define_own(vm, group_id, key, &Desc::data(list, DATA_DEFAULT))? { return Err(err(ErrorKind::TypeError, "Cannot define group")); } list }
            };
            vm.root_temp(list);
            let list_id = require_object(list, "invalid group array")?;
            set_element(vm, host, list, Value::from_i32(super::array_len(vm, list_id) as i32), item, true)?;
        }
        Ok(group)
    })
}
fn object_has_own(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let target = nn(arg(args, 0))?;
    let key = key_kind(vm, arg(args, 1))?;
    Ok(b(own_lookup(vm, host, target, key)?.is_some()))
}
fn object_is(_vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { Ok(b(Value::same_value(arg(args, 0), arg(args, 1)))) }
fn object_is_extensible(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let yes = arg(args, 0).as_object().is_some_and(|id| vm.heap.header(id).flags & FLAG_EXTENSIBLE != 0);
    Ok(b(yes))
}
fn set_integrity(vm: &mut Vm, target: Value, freeze: bool, seal: bool) -> R<Value> {
    let Some(id) = target.as_object() else { return Ok(target) };
    if freeze || seal {
        convert_dict(vm, id)?;
        let raw = vm.heap.header(id).aux;
        if let Some(dict) = vm.heap.dicts.get_raw_mut(raw) {
            for entry in dict.iter_mut() {
                let mut flags = entry.flags.0 & !CONF.0;
                if freeze && !entry.flags.is_accessor() { flags &= !WRITE.0; }
                entry.flags = PropertyFlags(flags);
            }
        }
    }
    let mut h = vm.heap.header(id);
    h.flags &= !FLAG_EXTENSIBLE;
    if seal || freeze { h.flags |= FLAG_SEALED; }
    if freeze { h.flags |= FLAG_FROZEN; }
    vm.heap.set_header(id, &h);
    Ok(target)
}
fn object_prevent_extensions(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { set_integrity(vm, arg(args, 0), false, false) }
fn object_seal(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { set_integrity(vm, arg(args, 0), false, true) }
fn object_freeze(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { set_integrity(vm, arg(args, 0), true, true) }
fn integrity_check(vm: &Vm, target: Value, frozen: bool) -> bool {
    let Some(id) = target.as_object() else { return true };
    let h = vm.heap.header(id);
    if h.flags & FLAG_EXTENSIBLE != 0 { return false; }
    if h.flags & FLAG_FROZEN != 0 { return true; }
    if h.flags & FLAG_SEALED != 0 && !frozen { return true; }
    if h.elements.is_some() && (frozen || h.flags & FLAG_SEALED == 0) { return false; }
    for key in own_keys(vm, id) {
        let KeyKind::Atom(atom) = key else { continue };
        let Some(entry) = own_entry(vm, id, atom) else { continue };
        if entry.flags.contains(CONF) { return false; }
        if frozen && !entry.flags.is_accessor() && entry.flags.is_writable() { return false; }
    }
    true
}
fn object_is_sealed(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { Ok(b(integrity_check(vm, arg(args, 0), false))) }
fn object_is_frozen(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> { Ok(b(integrity_check(vm, arg(args, 0), true))) }
fn proto_own_value(vm: &mut Vm, host: Host<'_>, this: Value, key: Value) -> R<Option<OwnEntry>> {
    let this = nn(this)?;
    let key = key_kind(vm, key)?;
    own_lookup(vm, host, this, key)
}
fn proto_has_own_property(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> { Ok(b(proto_own_value(vm, host, this, arg(args, 0))?.is_some())) }
fn proto_property_is_enumerable(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    Ok(b(proto_own_value(vm, host, this, arg(args, 0))?.is_some_and(|e| e.flags.contains(ENUM))))
}
fn proto_is_prototype_of(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(proto_id) = nn(this)?.as_object() else { return Ok(FALSE) };
    let Some(mut current) = arg(args, 0).as_object() else { return Ok(FALSE) };
    while let Some(next) = vm.heap.header(current).proto { if next == proto_id { return Ok(TRUE); } current = next; }
    Ok(FALSE)
}
fn proto_to_locale_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let this = nn(this)?;
    let atom = vm.atoms.intern("toString");
    let method = get_property(vm, host, this, atom)?;
    if !is_callable(vm, method) { return Err(err(ErrorKind::TypeError, "toString is not a function")); }
    vm.call_value(method, this, &[], host)
}
fn proto_value_of(_vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { nn(this) }
fn proto_to_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    if this.is_undefined() { return Ok(sval(vm, "[object Undefined]")); }
    if this.is_null() { return Ok(sval(vm, "[object Null]")); }
    let tag = if let Some(id) = this.as_object() {
        let atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
        let tag = get_property(vm, host, this, atom)?;
        match tag.as_string() {
            Some(string_id) => vm.heap.strings.to_rust_string_lossy(string_id),
            None => match vm.heap.kind_of(id) {
                ObjectKind::Array => "Array", ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => "Function",
                ObjectKind::RegExp => "RegExp", ObjectKind::Date => "Date", ObjectKind::Map => "Map", ObjectKind::Set => "Set",
                ObjectKind::WeakMap => "WeakMap", ObjectKind::WeakSet => "WeakSet", ObjectKind::Promise => "Promise",
                ObjectKind::Generator => "Generator", ObjectKind::ArrayBuffer => "ArrayBuffer", ObjectKind::TypedArray => "TypedArray",
                _ => "Object",
            }.to_owned(),
        }
    } else if this.is_string() { "String".to_owned() } else if this.is_number() { "Number".to_owned() } else if this.is_bool() { "Boolean".to_owned() } else if this.is_symbol() { "Symbol".to_owned() } else if this.is_bigint() { "BigInt".to_owned() } else { "Object".to_owned() };
    Ok(sval(vm, &format!("[object {tag}]")))
}
fn proto_proto_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> { object_proto_value(vm, host, this) }
fn proto_proto_setter(vm: &mut Vm, _host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let this = nn(this)?;
    let proto = match arg(args, 0) {
        value if value.is_null() => None,
        value => match value.as_object() { Some(id) => Some(id), None => return Ok(Value::UNDEFINED) },
    };
    if let Some(id) = this.as_object() { ordinary_set_proto(vm, id, proto); }
    Ok(Value::UNDEFINED)
}
/// Installs the full `Object` constructor, static methods, and prototype API.
pub fn install_object_builtins(vm: &mut Vm, realm: &mut Realm) {
    let intrinsics = if realm.intrinsics.object_proto.is_some() { realm.intrinsics } else { vm.intrinsics };
    let Some(object_proto) = intrinsics.object_proto.or(vm.intrinsics.object_proto) else { return };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let proto_value = Value::from_object(object_proto);
        let object_value = ctor(vm, &mut host, "Object", object_ctor, Some(object_proto));
        let Some(object_id) = object_value.as_object() else { return Ok(()) };
        let prototype_atom = vm.atoms.intern("prototype");
        let _ = define_data(vm, object_id, prototype_atom, proto_value, PropertyFlags::NONE);
        set_function_meta(vm, object_value, "Object", 1);
        let ctor_atom = vm.atoms.intern("constructor");
        let _ = define_data(vm, object_proto, ctor_atom, object_value, METHOD_FLAGS);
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
            ("hasOwnProperty", proto_has_own_property, 1), ("isPrototypeOf", proto_is_prototype_of, 1), ("propertyIsEnumerable", proto_property_is_enumerable, 1),
            ("toLocaleString", proto_to_locale_string, 0), ("toString", proto_to_string, 0), ("valueOf", proto_value_of, 0),
        ];
        for &(name, func, len) in protos { add_method(vm, proto_value, name, func, len); }
        add_accessor(vm, proto_value, "__proto__", Some(proto_proto_getter), Some(proto_proto_setter));
        Ok(())
    });
}
}

pub use imp::install_object_builtins;
pub(crate) use imp::{
    KeyKind, add_accessor, add_method, define_data, get_global, is_callable, key_value, own_entry,
    own_keys, set_function_meta,
};

#[cfg(test)]
mod tests {
    use crate::atom::Atom;
    use crate::error::JsError;
    use crate::host::{HostHandle, HostHooks, PropDesc};
    use crate::realm::Realm;
    use crate::value::Value;
    use crate::vm::{Vm, ops};

    #[derive(Default)]
    struct ObjectHost {
        own_keys_calls: u32,
        desc_calls: u32,
        get_calls: u32,
        last_handle: Option<HostHandle>,
    }

    impl HostHooks<Vm> for ObjectHost {
        fn host_own_keys(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Vec<Value>, JsError> {
            self.own_keys_calls += 1;
            self.last_handle = Some(h);
            let mut keys = Vec::new();
            for key in ["a", "b"] {
                keys.push(Value::from_string(vm.heap.strings.intern_str(key)));
            }
            Ok(keys)
        }

        fn host_get_own_prop_desc(
            &mut self,
            vm: &mut Vm,
            _h: HostHandle,
            key: Value,
        ) -> Result<Option<PropDesc>, JsError> {
            self.desc_calls += 1;
            let Some(id) = key.as_string() else {
                return Ok(None);
            };
            let text = vm.heap.strings.to_rust_string_lossy(id);
            let value = match text.as_str() {
                "a" => 1,
                "b" => 2,
                _ => return Ok(None),
            };
            Ok(Some(PropDesc::data(
                Value::from_i32(value),
                true,
                true,
                true,
            )))
        }

        fn host_get_prop(
            &mut self,
            vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            key: Atom,
        ) -> Result<Value, JsError> {
            self.get_calls += 1;
            let text = vm.atoms.resolve(key).unwrap_or("").to_owned();
            let value = match text.as_str() {
                "a" => 1,
                "b" => 2,
                _ => 0,
            };
            Ok(Value::from_i32(value))
        }
    }

    fn eval(realm: &mut Realm, host: &mut ObjectHost, source: &str) -> String {
        let value = realm.vm.eval_source(source, host).expect("eval");
        let text = ops::to_string_value(&mut realm.vm, value).expect("string");
        let id = text.as_string().expect("string value");
        realm.vm.heap.strings.to_rust_string_lossy(id)
    }

    #[test]
    fn object_builtins_route_host_keys_and_descriptors() {
        let mut realm = Realm::new().expect("realm");
        let mut host = ObjectHost::default();
        let object = realm.vm.alloc_host_object(HostHandle::new(21), false);
        let atom = realm.vm.intern("hostObj");
        realm.vm.declare_global(atom, object, true);
        let result = eval(
            &mut realm,
            &mut host,
            r#"(function () {
              const keys = Object.keys(hostObj);
              const names = Object.getOwnPropertyNames(hostObj);
              const values = Object.values(hostObj);
              const entries = Object.entries(hostObj);
              const desc = Object.getOwnPropertyDescriptor(hostObj, "a");
              const target = {};
              Object.assign(target, hostObj);
              return [
                keys.join(","),
                names.join(","),
                values.join(","),
                entries.map(function (entry) { return entry.join(":"); }).join(";"),
                desc.value, desc.writable, desc.enumerable, desc.configurable,
                target.a + ":" + target.b,
              ].join("|");
            })()"#,
        );
        assert_eq!(result, "a,b|a,b|1,2|a:1;b:2|1|true|true|true|1:2");
        assert_eq!(
            (host.own_keys_calls, host.desc_calls, host.get_calls),
            (5, 1, 6)
        );
        assert_eq!(host.last_handle, Some(HostHandle::new(21)));
        let before = (host.own_keys_calls, host.desc_calls, host.get_calls);
        let plain = eval(
            &mut realm,
            &mut host,
            r#"Object.keys({ x: 1, y: 2 }).join(",") + "|" +
               Object.getOwnPropertyDescriptor({ z: 9 }, "z").value + "|" +
               Object.assign({}, { m: 4 }).m"#,
        );
        assert_eq!(plain, "x,y|9|4");
        assert_eq!(
            (host.own_keys_calls, host.desc_calls, host.get_calls),
            before
        );
    }

    #[test]
    fn object_builtins_route_proxy_traps() {
        let mut realm = Realm::new().expect("realm");
        let mut host = ObjectHost::default();
        let result = eval(
            &mut realm,
            &mut host,
            r#"(function () {
              let ownKeysCalls = 0;
              let gopdCalls = 0;
              const target = { a: 1, b: 2 };
              const proxy = new Proxy(target, {
                ownKeys: function (t) {
                  ownKeysCalls += 1;
                  return ["a", "b", "hidden"];
                },
                getOwnPropertyDescriptor: function (t, k) {
                  gopdCalls += 1;
                  if (k === "hidden") {
                    return { value: 0, enumerable: false, configurable: true };
                  }
                  return Reflect.getOwnPropertyDescriptor(t, k);
                },
              });
              const keys = Object.keys(proxy).join(",");
              const names = Object.getOwnPropertyNames(proxy).join(",");
              const hidden = Object.getOwnPropertyDescriptor(proxy, "hidden");
              const assigned = Object.assign({}, proxy);
              return [
                keys, names, hidden.value, hidden.enumerable,
                assigned.a, assigned.b, assigned.hidden === undefined,
                ownKeysCalls, gopdCalls,
              ].join("|");
            })()"#,
        );
        assert_eq!(result, "a,b|a,b,hidden|0|false|1|2|true|3|7");
        assert_eq!(
            (host.own_keys_calls, host.desc_calls, host.get_calls),
            (0, 0, 0)
        );
    }
}
