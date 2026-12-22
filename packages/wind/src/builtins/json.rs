// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `JSON` parse/stringify, reviver/replacer, and raw JSON support.

use super::json_codec::{
    JsonSources, json_parse_into_heap, json_parse_into_heap_with_sources, json_stringify_value,
};
use super::object::{define_data, is_callable};
use super::{R, arg, err, fresh_object, method, sval, to_num, to_str, to_text, with_roots};
use crate::atom::{Atom, AtomTable};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, Heap, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{
    Vm, delete_property, get_element, get_own_property_desc, get_property, ops, own_enumerable_keys,
};

#[path = "json_scan.rs"]
mod scan;

const RAW_JSON_TAG: u32 = 0x4b53_6a01;
const BOX_TAG_BIGINT: u32 = 0x4b53_6205;
const REVOKED_PROXY: &str = "Cannot perform 'isArray' on a proxy that has been revoked";

fn is_array_value(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<bool> {
    let Some(mut id) = value.as_object() else {
        return Ok(false);
    };
    loop {
        let header = vm.heap.header(id);
        if header.kind == ObjectKind::Host {
            return host.host_is_array(vm, header.host_handle());
        }
        if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
            let Some(data) = vm.heap.proxies.get_raw(header.payload as u32) else {
                return Err(err(ErrorKind::TypeError, "invalid proxy object"));
            };
            if data.revoked {
                return Err(err(ErrorKind::TypeError, REVOKED_PROXY));
            }
            let Some(target) = data.target.as_object() else {
                return Err(err(ErrorKind::TypeError, "invalid proxy target"));
            };
            id = target;
            continue;
        }
        return Ok(header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY);
    }
}

fn is_raw_json(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Ordinary && header.aux_u32 == RAW_JSON_TAG
}

fn is_boxed_wrapper(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    super::number::may_be_boxed(header) && (0x4b53_6201..=0x4b53_6205).contains(&header.aux_u32)
}

fn boxed_bigint(vm: &Vm, id: ObjectId) -> Option<Value> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.shape != ShapeId::DICT
        || header.aux_u32 != BOX_TAG_BIGINT
    {
        return None;
    }
    vm.heap.get_inline(id, 0).filter(|value| value.is_bigint())
}

fn key_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<Value> {
    if key.is_string() {
        Ok(key)
    } else {
        Ok(Value::from_string(super::to_str(vm, host, key)?))
    }
}

fn array_index(vm: &Vm, key: Value) -> Option<u32> {
    let id = key.as_string()?;
    let units = vm.heap.strings.code_units(id);
    if units.is_empty() || units.len() > 10 {
        return None;
    }
    let mut value = 0u32;
    for (index, &unit) in units.iter().enumerate() {
        if !(0x30..=0x39).contains(&unit) {
            return None;
        }
        if index == 0 && units.len() > 1 && unit == 0x30 {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u32::from(unit - 0x30))?;
    }
    Some(value)
}

fn holder_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, holder: Value, key: Value) -> R<Value> {
    if let Some(index) = array_index(vm, key) {
        return get_element(vm, host, holder, Value::from_number(f64::from(index)));
    }
    get_element(vm, host, holder, key)
}

fn to_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u64> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let number = to_num(vm, host, value)?;
    if number.is_nan() || number <= 0.0 {
        return Ok(0);
    }
    if number.is_infinite() {
        return Ok(MAX_SAFE as u64);
    }
    Ok(number.trunc().min(MAX_SAFE) as u64)
}

fn length_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u64> {
    let length_atom = Atom::LENGTH;
    let length = get_property(vm, host, value, length_atom)?;
    vm.root_temp(length);
    to_length(vm, host, length)
}

fn create_json_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
) -> R<()> {
    let atom = ops::value_to_atom(vm, host, key)?;
    let prop = PropDesc::data(value, true, true, true);
    let _ = crate::builtins::reflect::object_define_own(vm, host, target, atom, &prop)?;
    Ok(())
}

fn delete_json_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> R<()> {
    let Some(id) = target.as_object() else {
        return Ok(());
    };
    let atom = ops::value_to_atom(vm, host, key)?;
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
        let _ = crate::builtins::proxy::proxy_delete_property(vm, host, id, atom)?;
        return Ok(());
    }
    let Some(desc) = get_own_property_desc(vm, host, target, key)? else {
        return Ok(());
    };
    if !desc.configurable.unwrap_or(false) {
        return Ok(());
    }
    let _ = delete_property(vm, host, target, atom)?;
    Ok(())
}

fn validate_raw_json(text: &str) -> R<()> {
    let trimmed = text.trim_matches(|character| matches!(character, ' ' | '\t' | '\n' | '\r'));
    if text.is_empty() || trimmed != text {
        return Err(err(ErrorKind::SyntaxError, "invalid JSON.rawJSON text"));
    }
    let mut heap = Heap::new();
    let mut atoms = AtomTable::new();
    let value = json_parse_into_heap(text, &mut heap, &mut atoms, None, None)
        .map_err(|error| JsError::new(ErrorKind::SyntaxError, error.message))?;
    if value.is_object() {
        return Err(err(
            ErrorKind::SyntaxError,
            "JSON.rawJSON requires a primitive value",
        ));
    }
    Ok(())
}

fn raw_json_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text_id = to_str(vm, host, arg(args, 0))?;
    create_raw_json(vm, text_id)
}

/// Kept apart because of the parser that checks the text. Its frame is by far too large to be on
/// the stack while the argument is made a string, which can run code of the page.
#[inline(never)]
fn create_raw_json(vm: &mut Vm, text_id: StringId) -> R<Value> {
    let text = vm.heap.strings.to_rust_string_lossy(text_id);
    validate_raw_json(&text)?;
    let text_value = Value::from_string(text_id);
    vm.root_temp(text_value);
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class1,
            ShapeId::EMPTY,
            None,
        );
        let object = Value::from_object(id);
        vm.root_temp(object);
        let atom = vm.atoms.intern("rawJSON");
        let _ = define_data(vm, id, atom, text_value, PropertyFlags::ENUMERABLE)?;
        let mut header = vm.heap.header(id);
        header.flags = (header.flags | FLAG_FROZEN) & !FLAG_EXTENSIBLE;
        header.aux_u32 = RAW_JSON_TAG;
        vm.heap.set_header(id, &header);
        Ok(object)
    })
}

fn is_raw_json_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let raw = arg(args, 0)
        .as_object()
        .is_some_and(|id| is_raw_json(vm, id));
    Ok(if raw { Value::TRUE } else { Value::FALSE })
}

fn source_for<'a>(
    vm: &Vm,
    holder: Value,
    name: Value,
    value: Value,
    sources: &'a JsonSources,
) -> Option<&'a str> {
    let holder_id = holder.as_object()?;
    let name_id = name.as_string()?;
    let key = vm.heap.strings.to_rust_string_lossy(name_id);
    let entry = sources.find(holder_id, &key)?;
    if crate::builtins::proxy::same_value(vm, entry.value, value) {
        Some(entry.source.as_str())
    } else {
        None
    }
}

/// Revives `holder[name]`, after everything in it. The reviver can parse something else, so the
/// parts that run before and after it are in functions of their own.
fn internalize(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    reviver: Value,
    sources: &JsonSources,
) -> R<Value> {
    let value = holder_get(vm, host, holder, name)?;
    vm.root_temp(value);
    if value.is_object() {
        if is_array_value(vm, host, value)? {
            let length = length_of(vm, host, value)?;
            for index in 0..length {
                let key = index_text(vm, index);
                let updated = internalize(vm, host, value, key, reviver, sources)?;
                store_revived(vm, host, value, key, updated)?;
            }
        } else {
            for key in keys_to_revive(vm, host, value)? {
                let updated = internalize(vm, host, value, key, reviver, sources)?;
                store_revived(vm, host, value, key, updated)?;
            }
        }
    }
    let context = reviver_context(vm, holder, name, value, sources)?;
    vm.call_value(reviver, holder, &[name, value, context], host)
}

/// The key of an array element, rooted for the caller.
#[inline(never)]
fn index_text(vm: &mut Vm, index: u64) -> Value {
    let key = sval(vm, &index.to_string());
    vm.root_temp(key);
    key
}

#[inline(never)]
fn store_revived(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    updated: Value,
) -> R<()> {
    vm.root_temp(updated);
    if updated.is_undefined() {
        return delete_json_property(vm, host, target, key);
    }
    create_json_property(vm, host, target, key, updated)
}

/// Lists the keys of an object and roots them, integers first.
/// The traps of a proxy already decide about the order of its keys.
#[inline(never)]
fn keys_to_revive(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Vec<Value>> {
    let raw_keys = own_enumerable_keys(vm, host, value)?;
    let proxy = value.as_object().is_some_and(|id| {
        let header = vm.heap.header(id);
        header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY
    });
    let mut indexed: Vec<(u32, Value)> = Vec::new();
    let mut named: Vec<Value> = Vec::new();
    for raw in raw_keys {
        let key = key_string(vm, host, raw)?;
        vm.root_temp(key);
        match array_index(vm, key) {
            Some(index) if !proxy => indexed.push((index, key)),
            _ => named.push(key),
        }
    }
    indexed.sort_by_key(|(index, _)| *index);
    let first = indexed.into_iter().map(|(_, key)| key);
    Ok(first.chain(named).collect())
}

/// The third argument of a reviver, which has the source text of a primitive.
#[inline(never)]
fn reviver_context(
    vm: &mut Vm,
    holder: Value,
    name: Value,
    value: Value,
    sources: &JsonSources,
) -> R<Value> {
    let context_id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class1,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let context = Value::from_object(context_id);
    vm.root_temp(context);
    if let Some(source) = source_for(vm, holder, name, value, sources) {
        let source_value = sval(vm, source);
        vm.root_temp(source_value);
        let atom = vm.atoms.intern("source");
        let _ = define_data(vm, context_id, atom, source_value, PropertyFlags::DEFAULT)?;
    }
    Ok(context)
}

fn parse_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text = to_text(vm, host, arg(args, 0))?;
    let reviver = arg(args, 1);
    if !is_callable(vm, reviver) {
        return parse_plain(vm, &text);
    }
    with_roots(vm, |vm| {
        vm.root_temp(reviver);
        let (holder, empty, sources) = parse_with_sources(vm, &text)?;
        internalize(vm, host, holder, empty, reviver, &sources)
    })
}

#[inline(never)]
fn parse_plain(vm: &mut Vm, text: &str) -> R<Value> {
    let (object_proto, array_proto) = (vm.intrinsics.object_proto, vm.intrinsics.array_proto);
    with_roots(vm, |vm| {
        let (heap, atoms) = (&mut vm.heap, &mut vm.atoms);
        json_parse_into_heap(text, heap, atoms, object_proto, array_proto)
    })
}

/// Parses `text` for a reviver. The result is an object with the parsed value, the name of that
/// property, and where in the text each primitive came from. All of it stays rooted.
#[inline(never)]
fn parse_with_sources(vm: &mut Vm, text: &str) -> R<(Value, Value, JsonSources)> {
    let (object_proto, array_proto) = (vm.intrinsics.object_proto, vm.intrinsics.array_proto);
    let (heap, atoms) = (&mut vm.heap, &mut vm.atoms);
    let (parsed, mut sources) =
        json_parse_into_heap_with_sources(text, heap, atoms, object_proto, array_proto)?;
    vm.root_temp(parsed);
    for entry in &sources.entries {
        vm.root_temp(entry.value);
    }
    let (root, empty) = wrap(vm, parsed)?;
    sources.attach_root(root, String::new());
    Ok((Value::from_object(root), empty, sources))
}

/// Creates the object whose only property has the empty name and holds the whole value. Both the
/// object and the name are rooted for the caller.
#[inline(never)]
fn wrap(vm: &mut Vm, value: Value) -> R<(ObjectId, Value)> {
    let root = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class1,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    vm.root_temp(Value::from_object(root));
    let empty = sval(vm, "");
    vm.root_temp(empty);
    let atom = vm.atoms.intern("");
    let _ = define_data(vm, root, atom, value, PropertyFlags::DEFAULT)?;
    Ok((root, empty))
}

fn quote_value_string(vm: &Vm, id: StringId) -> R<String> {
    let value = Value::from_string(id);
    json_stringify_value(value, &vm.heap, &vm.atoms, None)?
        .ok_or_else(|| err(ErrorKind::TypeError, "cannot serialize string"))
}

fn quote_key(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<String> {
    let value = key_string(vm, host, key)?;
    let Some(id) = value.as_string() else {
        return Err(err(ErrorKind::TypeError, "invalid JSON key"));
    };
    quote_value_string(vm, id)
}

fn build_property_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Value,
) -> R<Option<Vec<Value>>> {
    if !is_array_value(vm, host, replacer)? {
        return Ok(None);
    }
    let length = length_of(vm, host, replacer)?;
    let mut list: Vec<Value> = Vec::new();
    let mut index = 0u64;
    while index < length {
        let item = get_element(vm, host, replacer, Value::from_number(index as f64))?;
        vm.root_temp(item);
        let key = if item.is_string() {
            item
        } else if item.is_number()
            || (item.is_object()
                && (super::number::boxed_string_id(vm, item).is_some()
                    || super::number::boxed_number_value(vm, item).is_some()))
        {
            Value::from_string(to_str(vm, host, item)?)
        } else {
            index += 1;
            continue;
        };
        vm.root_temp(key);
        let duplicate = list
            .iter()
            .any(|existing| match (existing.as_string(), key.as_string()) {
                (Some(left), Some(right)) => {
                    vm.heap.strings.code_units(left) == vm.heap.strings.code_units(right)
                }
                _ => false,
            });
        if !duplicate {
            list.push(key);
        }
        index += 1;
    }
    Ok(Some(list))
}

fn compute_gap(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, space: Value) -> R<String> {
    let space = if space.is_object() {
        if super::number::boxed_number_value(vm, space).is_some() {
            Value::from_number(to_num(vm, host, space)?)
        } else if super::number::boxed_string_id(vm, space).is_some() {
            Value::from_string(to_str(vm, host, space)?)
        } else {
            space
        }
    } else {
        space
    };
    if space.is_number() {
        let number = if let Some(int) = space.as_i32() {
            f64::from(int)
        } else {
            space.as_f64_unchecked()
        };
        if number.is_nan() || number <= 0.0 {
            return Ok(String::new());
        }
        let count = if number.is_infinite() {
            10
        } else {
            number.trunc().min(10.0) as usize
        };
        return Ok(" ".repeat(count));
    }
    if let Some(id) = space.as_string() {
        let units = vm.heap.strings.code_units(id);
        let length = units.len().min(10);
        return Ok(String::from_utf16_lossy(&units[..length]));
    }
    Ok(String::new())
}

struct StringifyState {
    gap: String,
    replacer: Option<Value>,
    property_list: Option<Vec<Value>>,
    stack: Vec<ObjectId>,
}

impl StringifyState {
    fn newline(&self, out: &mut String, depth: usize) {
        if self.gap.is_empty() {
            return;
        }
        out.push('\n');
        for _ in 0..depth {
            out.push_str(&self.gap);
        }
    }
}

fn serialize_primitive(vm: &mut Vm, value: Value) -> R<Option<String>> {
    if value.is_undefined() || value.is_symbol() {
        return Ok(None);
    }
    if value.is_null() {
        return Ok(Some("null".to_owned()));
    }
    if value.is_bool() {
        let text = if value == Value::TRUE {
            "true"
        } else {
            "false"
        };
        return Ok(Some(text.to_owned()));
    }
    if let Some(id) = value.as_string() {
        return quote_value_string(vm, id).map(Some);
    }
    if value.is_number() {
        return json_stringify_value(value, &vm.heap, &vm.atoms, None);
    }
    Ok(None)
}

/// The value to write for `key`, after `toJSON` and the replacer had their say. Both can call
/// `JSON.stringify` again, which repeats this frame and those of all that led here.
#[inline(never)]
fn transformed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Option<Value>,
    key: Value,
    holder: Value,
) -> R<Value> {
    let mut value = holder_get(vm, host, holder, key)?;
    vm.root_temp(value);
    if value.is_object() || value.is_bigint() {
        let to_json = get_property(vm, host, value, Atom::TO_JSON)?;
        if is_callable(vm, to_json) {
            value = vm.call_value(to_json, value, &[key], host)?;
            vm.root_temp(value);
        }
    }
    if let Some(replacer) = replacer {
        value = vm.call_value(replacer, holder, &[key, value], host)?;
        vm.root_temp(value);
    }
    Ok(value)
}

/// Takes a primitive out of its wrapper object. A BigInt cannot be written either way.
#[inline(never)]
fn unwrapped(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Value> {
    let mut value = value;
    if let Some(id) = value.as_object() {
        if let Some(big) = boxed_bigint(vm, id) {
            value = big;
        } else if super::number::boxed_number_value(vm, value).is_some() {
            value = Value::from_f64(super::to_num(vm, host, value)?);
            vm.root_temp(value);
        } else if super::number::boxed_string_id(vm, value).is_some() {
            value = Value::from_string(super::to_str(vm, host, value)?);
            vm.root_temp(value);
        } else if let Some(b) = super::number::boxed_boolean_value(vm, value) {
            value = if b { Value::TRUE } else { Value::FALSE };
        }
    }
    if value.is_bigint() {
        return Err(err(
            ErrorKind::TypeError,
            "Do not know how to serialize a BigInt",
        ));
    }
    Ok(value)
}

#[inline(never)]
fn raw_text(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Option<String>> {
    let atom = vm.atoms.intern("rawJSON");
    let raw = get_property(vm, host, value, atom)?;
    to_text(vm, host, raw).map(Some)
}

fn serialize_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &mut StringifyState,
    key: Value,
    holder: Value,
    depth: usize,
) -> R<Option<String>> {
    super::check_json_depth(depth)?;
    let value = transformed(vm, host, state.replacer, key, holder)?;
    if value.as_object().is_some_and(|id| is_raw_json(vm, id)) {
        return raw_text(vm, host, value);
    }
    let value = unwrapped(vm, host, value)?;
    let Some(id) = value.as_object() else {
        return serialize_primitive(vm, value);
    };
    if is_callable(vm, value) {
        return Ok(None);
    }
    if state.stack.contains(&id) {
        return Err(err(
            ErrorKind::TypeError,
            "Converting circular structure to JSON",
        ));
    }
    state.stack.push(id);
    let result = if is_array_value(vm, host, value)? {
        serialize_array(vm, host, state, value, depth)
    } else {
        serialize_object(vm, host, state, value, depth)
    };
    state.stack.pop();
    result.map(Some)
}

fn serialize_array(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &mut StringifyState,
    value: Value,
    depth: usize,
) -> R<String> {
    super::check_json_depth(depth)?;
    let length = length_of(vm, host, value)?;
    if length == 0 {
        return Ok("[]".to_owned());
    }
    let mut out = String::from("[");
    let mut index = 0u64;
    while index < length {
        if index > 0 {
            out.push(',');
        }
        state.newline(&mut out, depth + 1);
        let key = index_text(vm, index);
        let item = serialize_property(vm, host, state, key, value, depth + 1)?;
        match item {
            Some(text) => out.push_str(&text),
            None => out.push_str("null"),
        }
        index += 1;
    }
    state.newline(&mut out, depth);
    out.push(']');
    Ok(out)
}

fn serialize_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &mut StringifyState,
    value: Value,
    depth: usize,
) -> R<String> {
    super::check_json_depth(depth)?;
    let mut members: Vec<String> = Vec::new();
    for key in keys_to_write(vm, host, state, value)? {
        vm.root_temp(key);
        if let Some(text) = serialize_property(vm, host, state, key, value, depth + 1)? {
            members.push(member(vm, host, state, key, &text)?);
        }
    }
    Ok(join_members(state, &members, depth))
}

#[inline(never)]
fn keys_to_write(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &StringifyState,
    value: Value,
) -> R<Vec<Value>> {
    if let Some(list) = &state.property_list {
        return Ok(list.clone());
    }
    let raw = own_enumerable_keys(vm, host, value)?;
    let mut keys = Vec::with_capacity(raw.len());
    for key in raw {
        keys.push(key_string(vm, host, key)?);
    }
    Ok(keys)
}

#[inline(never)]
fn member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &StringifyState,
    key: Value,
    text: &str,
) -> R<String> {
    let mut member = quote_key(vm, host, key)?;
    member.push_str(if state.gap.is_empty() { ":" } else { ": " });
    member.push_str(text);
    Ok(member)
}

#[inline(never)]
fn join_members(state: &StringifyState, members: &[String], depth: usize) -> String {
    if members.is_empty() {
        return "{}".to_owned();
    }
    let mut out = String::from("{");
    for (index, member) in members.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        state.newline(&mut out, depth + 1);
        out.push_str(member);
    }
    state.newline(&mut out, depth);
    out.push('}');
    out
}

fn stringify_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let (value, replacer) = (arg(args, 0), arg(args, 1));
    with_roots(vm, |vm| {
        vm.root_temp(value);
        vm.root_temp(replacer);
        let mut state = read_options(vm, host, replacer, arg(args, 2))?;
        if state.replacer.is_none()
            && state.property_list.is_none()
            && let Some(text) = stringify_plain(vm, value, &state.gap)?
        {
            return Ok(text);
        }
        let (holder, empty) = wrap(vm, value)?;
        let holder = Value::from_object(holder);
        match serialize_property(vm, host, &mut state, empty, holder, 0)? {
            Some(text) => Ok(sval(vm, &text)),
            None => Ok(Value::UNDEFINED),
        }
    })
}

#[inline(never)]
fn read_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Value,
    space: Value,
) -> R<StringifyState> {
    let gap = compute_gap(vm, host, space)?;
    let function = is_callable(vm, replacer).then_some(replacer);
    let property_list = match function {
        Some(_) => None,
        None => build_property_list(vm, host, replacer)?,
    };
    Ok(StringifyState {
        gap,
        replacer: function,
        property_list,
        stack: Vec::new(),
    })
}

/// Writes a value that runs no code of the page, or returns `None` if it might. What finds that
/// out keeps several tables, and what follows after `None` can nest.
#[inline(never)]
fn stringify_plain(vm: &mut Vm, value: Value, gap: &str) -> R<Option<Value>> {
    if scan::needs_full_serializer(vm, value)? {
        return Ok(None);
    }
    let space = Some(gap).filter(|gap| !gap.is_empty());
    let text = json_stringify_value(value, &vm.heap, &vm.atoms, space)?;
    let text = text.map_or(Value::UNDEFINED, |text| sval(vm, &text));
    Ok(Some(text))
}

/// Installs the `JSON` namespace and its methods into the realm.
pub fn install_json_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let json = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        object_proto,
    );
    let json_value = Value::from_object(json);
    vm.root_temp(json_value);
    method(vm, &mut host, json_value, "parse", parse_native);
    method(vm, &mut host, json_value, "stringify", stringify_native);
    method(vm, &mut host, json_value, "rawJSON", raw_json_native);
    method(vm, &mut host, json_value, "isRawJSON", is_raw_json_native);
    let tag_atom = crate::atom::Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "JSON");
    vm.root_temp(tag);
    let _ = define_data(vm, json, tag_atom, tag, PropertyFlags::CONFIGURABLE);
    let atom = vm.atoms.intern("JSON");
    vm.declare_global(atom, json_value, true);
    vm.exit_roots(base);
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn eval_err(source: &str) -> ErrorKind {
        crate::eval_fresh(source).expect_err(source).kind
    }

    #[test]
    fn parses_and_serializes_boa_json_payloads() {
        let payload = r#"{"a":[1,2.5,null,true,false,"x"],"b":{"c":"\u0041"}}"#;
        let source = format!("JSON.stringify(JSON.parse('{payload}'))");
        assert_eq!(eval(&source), r#"{"a":[1,2.5,null,true,false,"x"],"b":{"c":"A"}}"#);
        assert_eq!(eval("JSON.parse(' -0 ')"), "0");
        assert_eq!(eval("1 / JSON.parse('-0')"), "-Infinity");
        assert_eq!(eval("JSON.stringify(JSON.parse('{\"x\":1e400}'))"), r#"{"x":null}"#);
        assert_eq!(eval("JSON.parse('9007199254740993')"), "9007199254740992");
        assert_eq!(eval("JSON.stringify(JSON.parse('\"\\\\u0001\\\\\"\\\\\\\\\\\\/\"'))"), "\"\\u0001\\\"\\\\/\"");
        assert_eq!(eval("JSON.parse('\"\\\\ud83d\\\\ude00\"')"), "\u{1f600}");
        assert_eq!(eval("JSON.stringify({a:undefined,b:function(){},c:1})"), r#"{"c":1}"#);
        assert_eq!(eval("JSON.stringify([undefined,function(){},1])"), "[null,null,1]");
        assert_eq!(eval("JSON.stringify(undefined)"), "undefined");
        assert_eq!(eval("JSON.stringify(function(){})"), "undefined");
        assert_eq!(eval("JSON.stringify({a:1,b:2})"), r#"{"a":1,"b":2}"#);
    }
    #[test]
    fn reviver_walks_objects_arrays_and_deletes() {
        assert_eq!(eval("JSON.parse('{\"a\":1,\"b\":2}', function(k, v){ return k === 'a' ? v + 10 : v; }).a"), "11");
        assert_eq!(
            eval("var o = JSON.parse('{\"a\":1,\"b\":2}', function(k, v){ return k === 'b' ? undefined : v; }); JSON.stringify(o)"),
            r#"{"a":1}"#
        );
        assert_eq!(eval("JSON.stringify(JSON.parse('[1,2,3]', function(k, v){ return k === '1' ? undefined : v; }))"), "[1,null,3]");
        assert_eq!(
            eval("JSON.parse('{\"a\":{\"b\":1}}', function(k, v){ return typeof v === 'number' ? v * 2 : v; }).a.b"),
            "2"
        );
        assert_eq!(
            eval("JSON.parse('1', function(k, v){ return k === '' && typeof v === 'number' ? v + 1 : v; })"),
            "2"
        );
    }

    #[test]
    fn replacer_and_space_apply_spec_rules() {
        assert_eq!(eval("JSON.stringify({a:1,b:2}, function(k, v){ return typeof v === 'number' ? v * 2 : v; })"), r#"{"a":2,"b":4}"#);
        assert_eq!(
            eval("JSON.stringify({a:1,b:2}, function(k, v){ return k === 'b' ? undefined : v; })"),
            r#"{"a":1}"#
        );
        assert_eq!(
            eval("JSON.stringify({a:1,b:2,c:3}, ['c', 'a', 1, 'c'])"),
            r#"{"c":3,"a":1}"#
        );
        assert_eq!(
            eval("JSON.stringify({1:9, a:1}, ['a', 1, '1', 'a'])"),
            r#"{"a":1,"1":9}"#
        );
        assert_eq!(eval("JSON.stringify({a:1,b:2}, {})"), r#"{"a":1,"b":2}"#);
        assert_eq!(eval("JSON.stringify({a:1}, null, 2)"), "{\n  \"a\": 1\n}");
        assert_eq!(eval("JSON.stringify([1,2], null, 4)"), "[\n    1,\n    2\n]");
        assert_eq!(eval("JSON.stringify({a:1}, null, '--')"), "{\n--\"a\": 1\n}");
        assert_eq!(eval("JSON.stringify({a:1}, null, 12)"), "{\n          \"a\": 1\n}");
        assert_eq!(eval("JSON.stringify({a:1}, null, 0)"), r#"{"a":1}"#);
        assert_eq!(
            eval("JSON.stringify({a:1}, null, '123456789012345')"),
            "{\n1234567890\"a\": 1\n}"
        );
    }
    #[test]
    fn to_json_raw_json_and_errors() {
        assert_eq!(eval("JSON.stringify({a:{toJSON:function(k){ return k; }}})"), r#"{"a":"a"}"#);
        assert_eq!(
            eval("BigInt.prototype.toJSON=function(){return this===1n?'prim':'boxed'}; JSON.stringify(Object(1n))"),
            "\"boxed\""
        );
        assert_eq!(eval("JSON.stringify(new Date(0))"), "\"1970-01-01T00:00:00.000Z\"");
        assert_eq!(
            eval("JSON.stringify({d:new Date(0)})"),
            r#"{"d":"1970-01-01T00:00:00.000Z"}"#
        );
        assert_eq!(eval("JSON.stringify({a:JSON.rawJSON('123')})"), r#"{"a":123}"#);
        assert_eq!(eval("JSON.stringify(JSON.rawJSON('\"hi\"'))"), "\"hi\"");
        assert_eq!(eval("JSON.isRawJSON(JSON.rawJSON('1'))"), "true");
        assert_eq!(eval("JSON.isRawJSON({})"), "false");
        assert_eq!(eval("JSON.isRawJSON(1)"), "false");
        assert_eq!(eval_err("JSON.rawJSON('[1]')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("JSON.rawJSON(' 1')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("JSON.rawJSON('')"), ErrorKind::SyntaxError);
        assert_eq!(eval("JSON.stringify(JSON.rawJSON(1))"), "1");
        assert_eq!(eval_err("JSON.rawJSON(Symbol())"), ErrorKind::TypeError);
        assert_eq!(eval_err("JSON.parse('{')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("JSON.parse('[1,]')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("JSON.parse('01')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("var o = {}; o.self = o; JSON.stringify(o)"), ErrorKind::TypeError);
        assert_eq!(eval_err("JSON.stringify(BigInt(5))"), ErrorKind::TypeError);
        assert_eq!(
            eval_err("JSON.stringify({a:BigInt(5)})"),
            ErrorKind::TypeError
        );
        assert_eq!(
            eval_err("var a = []; a.push(a); JSON.stringify(a)"),
            ErrorKind::TypeError
        );
    }

    use crate::builtins::json_codec::MAX_JSON_DEPTH;
    use crate::heap::{ElementsKind, ObjHeader};
    struct Fixture { heap: Heap, atoms: AtomTable }
    fn fixture() -> Fixture { Fixture { heap: Heap::new(), atoms: AtomTable::new() } }
    fn parse(f: &mut Fixture, input: &str) -> Value { let value = json_parse_into_heap(input, &mut f.heap, &mut f.atoms, None, None).expect("json"); f.heap.roots.push(value); value }
    fn stringify(f: &Fixture, value: Value, space: Option<&str>) -> Option<String> { json_stringify_value(value, &f.heap, &f.atoms, space).expect("stringify") }

    #[test]
    fn parses_primitives_numbers_and_strings() {
        let mut f = fixture();
        assert_eq!(parse(&mut f, "null"), Value::NULL); assert_eq!(parse(&mut f, "true"), Value::TRUE); assert_eq!(parse(&mut f, "false"), Value::FALSE);
        assert_eq!(parse(&mut f, "18"), Value::from_i32(18)); assert_eq!(parse(&mut f, "-2147483648"), Value::from_i32(i32::MIN));
        let zero = parse(&mut f, "-0"); assert!(zero.is_f64() && zero.as_f64_unchecked().to_bits() == (-0.0f64).to_bits());
        assert!(parse(&mut f, "1e400").as_f64_unchecked().is_infinite()); assert_eq!(parse(&mut f, "1.5"), Value::from_f64(1.5));
        assert_eq!(parse(&mut f, "9007199254740993").as_f64_unchecked(), 9007199254740992.0);
        let hello = parse(&mut f, "\"hello\""); assert_eq!(stringify(&f, hello, None).as_deref(), Some("\"hello\""));
        let latin1 = parse(&mut f, "\"caf\u{00e9}\""); let id = latin1.as_string().expect("string");
        assert!(!f.heap.strings.is_utf16(id) && f.heap.strings.as_latin1(id) == Some(&[0x63, 0x61, 0x66, 0xE9][..]));
        let escaped = parse(&mut f, r#""a\"b\\c\/d\b\f\n\r\t\u0041""#);
        assert_eq!(stringify(&f, escaped, None).as_deref(), Some(r#""a\"b\\c/d\b\f\n\r\tA""#));
        let lone = parse(&mut f, r#""\ud800""#); assert_eq!(stringify(&f, lone, None).as_deref(), Some(r#""\ud800""#));
        let pair = parse(&mut f, r#""\ud83d\ude00""#); assert_eq!(stringify(&f, pair, None).as_deref(), Some("\"\u{1f600}\""));
    }
    #[test]
    fn objects_and_arrays_use_heap_layouts() {
        let mut f = fixture();
        let proto_obj = f.heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::Ordinary)); f.heap.roots.push(Value::from_object(proto_obj));
        let value = json_parse_into_heap("{\"a\":1,\"b\":[2,3]}", &mut f.heap, &mut f.atoms, Some(proto_obj), None).expect("object");
        let id = value.as_object().expect("object"); assert_eq!(f.heap.proto_of(id), Some(proto_obj)); assert_eq!(f.heap.inline_cap(id), 2);
        let atom = f.atoms.intern("a"); let slot = f.heap.shapes.lookup(f.heap.shape_of(id), atom).expect("a");
        assert_eq!(f.heap.get_inline(id, slot.offset as u8), Some(Value::from_i32(1)));
        assert_eq!(stringify(&f, value, None).as_deref(), Some("{\"a\":1,\"b\":[2,3]}"));
        let duplicate = parse(&mut f, "{\"a\":1,\"a\":2}"); assert_eq!(stringify(&f, duplicate, None).as_deref(), Some("{\"a\":2}"));
        let mut wide = String::from("{"); for index in 0..12 { if index > 0 { wide.push(','); } wide.push_str(&format!("\"k{index}\":{index}")); } wide.push('}');
        let object = parse(&mut f, &wide); assert_eq!(f.heap.inline_cap(object.as_object().expect("object")), 8); assert_eq!(stringify(&f, object, None).as_deref(), Some(wide.as_str()));
        let mut huge = String::from("{"); for index in 0..70 { if index > 0 { huge.push(','); } huge.push_str(&format!("\"p{index}\":{index}")); } huge.push('}');
        let dict = parse(&mut f, &huge); assert_eq!(f.heap.shape_of(dict.as_object().expect("object")), ShapeId::DICT); assert_eq!(stringify(&f, dict, None).as_deref(), Some(huge.as_str()));
        let ints = parse(&mut f, "[1,2,3]"); let floats = parse(&mut f, "[1,2.5,-0]"); let mixed = parse(&mut f, "[1,\"x\",null]"); let empty = parse(&mut f, "[]");
        let elements_of = |v: Value| f.heap.header(v.as_object().expect("array")).elements.expect("elements");
        let (e, e2, e3) = (elements_of(ints), elements_of(floats), elements_of(mixed));
        assert!(matches!(f.heap.elements.get(e), Some(ElementsKind::PackedI32(_)))); assert!(matches!(f.heap.elements.get(e2), Some(ElementsKind::PackedF64(_))));
        assert!(matches!(f.heap.elements.get(e3), Some(ElementsKind::PackedValues(_))));
        assert_eq!(stringify(&f, ints, None).as_deref(), Some("[1,2,3]")); assert_eq!(stringify(&f, floats, None).as_deref(), Some("[1,2.5,0]"));
        assert_eq!(stringify(&f, mixed, None).as_deref(), Some("[1,\"x\",null]")); assert_eq!(stringify(&f, empty, None).as_deref(), Some("[]"));
    }
    #[test]
    fn enforces_depth_limit_and_rejects_bad_json() {
        let mut f = fixture();
        let ok = format!("{}1{}", "[".repeat(MAX_JSON_DEPTH), "]".repeat(MAX_JSON_DEPTH));
        assert!(json_parse_into_heap(&ok, &mut f.heap, &mut f.atoms, None, None).is_ok());
        let bad = format!("{}1{}", "[".repeat(MAX_JSON_DEPTH + 1), "]".repeat(MAX_JSON_DEPTH + 1));
        let error = json_parse_into_heap(&bad, &mut f.heap, &mut f.atoms, None, None).expect_err("depth"); assert_eq!(error.kind, ErrorKind::SyntaxError);
        for input in ["", "01", "-01", "1.", "1e", "[1,]", "{\"a\":1,}", "{\"a\" 1}", "tru", "\"unterminated", "\"\u{0001}\"", "\"\\x41\"", "\"\\u12\"", "1,2"] {
            let error = json_parse_into_heap(input, &mut f.heap, &mut f.atoms, None, None).expect_err(input); assert_eq!(error.kind, ErrorKind::SyntaxError, "{input}");
        }
    }
    #[test]
    fn stringify_rejects_deep_acyclic_nesting_with_range_error() {
        let source = "var a = 1; for (var i = 0; i < 2000; i++) a = [a]; JSON.stringify(a)";
        assert_eq!(eval_err(source), ErrorKind::RangeError);
    }
    #[test]
    fn stringify_formats_and_rejects_cycles_and_bigint() {
        let mut f = fixture();
        let value = parse(&mut f, "{\"a\":[1,2],\"b\":{\"c\":1}}");
        assert_eq!(stringify(&f, value, Some("  ")).as_deref(), Some("{\n  \"a\": [\n    1,\n    2\n  ],\n  \"b\": {\n    \"c\": 1\n  }\n}"));
        assert_eq!(stringify(&f, Value::from_f64(1e21), None).as_deref(), Some("1e+21")); assert_eq!(stringify(&f, Value::from_f64(1e-7), None).as_deref(), Some("1e-7"));
        assert_eq!(stringify(&f, Value::from_f64(1e-6), None).as_deref(), Some("0.000001")); assert_eq!(stringify(&f, Value::from_f64(f64::INFINITY), None).as_deref(), Some("null"));
        assert_eq!(stringify(&f, Value::UNDEFINED, None), None);
        let escaped_special = parse(&mut f, r#""<&>\u0000\u001f""#); assert_eq!(stringify(&f, escaped_special, None).as_deref(), Some(r#""<&>\u0000\u001f""#));
        let function = f.heap.alloc_object(SlabClass::Class0, ObjHeader::new(ObjectKind::NativeFn)); f.heap.roots.push(Value::from_object(function));
        let array = parse(&mut f, "[0]"); let id = array.as_object().expect("array"); let elements = f.heap.header(id).elements.expect("elements");
        f.heap.elements.set_elem(elements, 0, Value::from_object(function)); assert_eq!(stringify(&f, array, None).as_deref(), Some("[null]"));
        let lone = f.heap.strings.intern_utf16(&[0xD800, 0x0041]); assert_eq!(stringify(&f, Value::from_string(lone), None).as_deref(), Some("\"\\ud800A\""));
        let bigint = f.heap.alloc_bigint(num_bigint::BigInt::from(1));
        let error = json_stringify_value(Value::from_bigint(bigint), &f.heap, &f.atoms, None).expect_err("bigint"); assert_eq!(error.kind, ErrorKind::TypeError);
        let self_ref = f.heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary)); f.heap.set_inline(self_ref, 0, Value::from_object(self_ref));
        let atom = f.atoms.intern("self"); let mut header = f.heap.header(self_ref);
        header.shape = f.heap.shapes.transition(ShapeId::EMPTY, atom, PropertyFlags::DEFAULT); f.heap.set_header(self_ref, &header);
        let error = json_stringify_value(Value::from_object(self_ref), &f.heap, &f.atoms, None).expect_err("cycle"); assert_eq!(error.kind, ErrorKind::TypeError);
    }
}
