// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `JSON` parse/stringify, reviver/replacer, and raw JSON support.

use super::array::is_array_value;
use super::json_codec::{
    JsonSources, json_parse_string_with_sources, json_stringify_value, member_separator,
    newline_indent, push_json_string, type_error, validate_json_primitive, write_number_json,
};
use super::object::{define_data, is_callable, is_proxy_header};
use super::{R, arg, err, fresh_object, method, sval, to_num, to_str, to_text, with_roots};
use crate::atom::{Atom, format_u64};
use crate::cold_sort::cold_sort_indices;
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{
    Vm, delete_property, get_element, get_own_property_desc, get_property, ops, own_enumerable_keys,
};

pub(super) const RAW_JSON_TAG: u32 = 0x4b53_6a01;
const BOX_TAG_BIGINT: u32 = 0x4b53_6205;

fn is_raw_json(header: &ObjHeader) -> bool {
    header.kind == ObjectKind::Ordinary && header.aux_u32 == RAW_JSON_TAG
}

fn plain_object(vm: &mut Vm, class: SlabClass, proto: Option<ObjectId>) -> ObjectId {
    fresh_object(vm, ObjectKind::Ordinary, class, ShapeId::EMPTY, proto)
}
#[optimize(size)]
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

#[optimize(size)]
fn key_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<Value> {
    if key.is_string() {
        return Ok(key);
    }
    Ok(Value::from_string(to_str(vm, host, key)?))
}

#[optimize(size)]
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

#[optimize(size)]
fn holder_get(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, holder: Value, key: Value) -> R<Value> {
    if let Some(index) = array_index(vm, key) {
        return get_element(vm, host, holder, Value::from_number(f64::from(index)));
    }
    get_element(vm, host, holder, key)
}

#[optimize(size)]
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

#[optimize(size)]
fn length_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u64> {
    let length = get_property(vm, host, value, Atom::LENGTH)?;
    vm.root_temp(length);
    to_length(vm, host, length)
}

#[optimize(size)]
fn create_json_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
    value: Value,
) -> R<()> {
    let atom = ops::value_to_atom(vm, host, key)?;
    if let Some(id) = target.as_object()
        && crate::builtins::object::own_entry(vm, id, atom).is_some_and(|entry| {
            entry.flags.contains(PropertyFlags::DEFAULT) && !entry.flags.is_accessor()
        })
        && crate::vm::plain_object::assign(vm, id, atom, value)
    {
        return Ok(());
    }
    let prop = PropDesc::data(value, true, true, true);
    let _ = crate::builtins::reflect::object_define_own(vm, host, target, atom, &prop)?;
    Ok(())
}

#[optimize(size)]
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
    if is_proxy_header(header) {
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

#[optimize(size)]
fn validate_raw_json(text: &str) -> R<()> {
    validate_json_primitive(text)
}

#[optimize(size)]
fn raw_json_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text_id = to_str(vm, host, arg(args, 0))?;
    validate_raw_json(&vm.heap.strings.to_rust_string_lossy(text_id))?;
    let text_value = Value::from_string(text_id);
    with_roots(vm, |vm| {
        vm.root_temp(text_value);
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

#[optimize(size)]
fn is_raw_json_native(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let raw = arg(args, 0)
        .as_object()
        .is_some_and(|id| is_raw_json(&vm.heap.header(id)));
    Ok(if raw { Value::TRUE } else { Value::FALSE })
}

#[optimize(size)]
fn source_for<'a>(
    vm: &Vm,
    holder: Value,
    name: Value,
    value: Value,
    sources: &'a JsonSources,
) -> Option<&'a str> {
    let holder_id = holder.as_object()?;
    let key = vm.heap.strings.name_text(name.as_string()?);
    let entry = sources.find(holder_id, &key)?;
    crate::builtins::proxy::same_value(vm, entry.value, value).then_some(entry.source.as_str())
}

/// Runs one level of a reviver. A reviver can make a cycle, so the depth has no other limit.
#[optimize(size)]
fn internalize(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    reviver: Value,
    sources: &JsonSources,
) -> R<Value> {
    let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 0) else {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    };
    let vm = &mut *guard.vm;
    internalize_value(vm, host, holder, name, reviver, sources)
}

#[optimize(size)]
fn internalize_value(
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
            let mut index = 0u64;
            while index < length {
                let roots = vm.heap.roots.len();
                let mut buf = [0u8; 20];
                let key = sval(vm, format_u64(index, &mut buf));
                vm.root_temp(key);
                let updated = internalize(vm, host, value, key, reviver, sources)?;
                vm.root_temp(updated);
                if updated.is_undefined() {
                    delete_json_property(vm, host, value, key)?;
                } else {
                    create_json_property(vm, host, value, key, updated)?;
                }
                vm.heap.roots.truncate(roots);
                index += 1;
            }
        } else {
            let raw_keys = own_enumerable_keys(vm, host, value)?;
            // key_string and the reviver can collect, so root the keys first.
            for &key in &raw_keys {
                vm.root_temp(key);
            }
            let proxy = value
                .as_object()
                .is_some_and(|id| is_proxy_header(vm.heap.header(id)));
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
            let mut order: Vec<usize> = (0..indexed.len()).collect();
            cold_sort_indices(&mut order, &mut |left, right| {
                indexed[left].0.cmp(&indexed[right].0)
            });
            let indexed: Vec<(u32, Value)> = order.iter().map(|&index| indexed[index]).collect();
            let ordered = indexed.into_iter().map(|(_, key)| key).chain(named);
            for key in ordered {
                let roots = vm.heap.roots.len();
                let updated = internalize(vm, host, value, key, reviver, sources)?;
                vm.root_temp(updated);
                if updated.is_undefined() {
                    delete_json_property(vm, host, value, key)?;
                } else {
                    create_json_property(vm, host, value, key, updated)?;
                }
                vm.heap.roots.truncate(roots);
            }
        }
    }
    let context_id = plain_object(vm, SlabClass::Class1, vm.intrinsics.object_proto);
    let context = Value::from_object(context_id);
    vm.root_temp(context);
    if let Some(source) = source_for(vm, holder, name, value, sources) {
        let source_value = Value::from_string(vm.heap.strings.intern_name(source));
        vm.root_temp(source_value);
        let atom = vm.atoms.intern("source");
        let _ = define_data(vm, context_id, atom, source_value, PropertyFlags::DEFAULT)?;
    }
    let call_args = [name, value, context];
    vm.call_value(reviver, holder, &call_args, host)
}

#[optimize(size)]
fn root_holder(vm: &mut Vm, value: Value) -> R<(ObjectId, Value, Value)> {
    let root = plain_object(vm, SlabClass::Class1, vm.intrinsics.object_proto);
    let holder = Value::from_object(root);
    vm.root_temp(holder);
    let empty = sval(vm, "");
    vm.root_temp(empty);
    let atom = vm.atoms.intern("");
    let _ = define_data(vm, root, atom, value, PropertyFlags::DEFAULT)?;
    Ok((root, holder, empty))
}

fn parse_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.len() <= 1
        && let Some(text) = arg(args, 0).as_string()
    {
        return super::json_codec::json_parse_string_vm(vm, text);
    }
    let text = to_str(vm, host, arg(args, 0))?;
    let reviver = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_string(text));
        vm.root_temp(reviver);
        let object_proto = vm.intrinsics.object_proto;
        let array_proto = vm.intrinsics.array_proto;
        if !is_callable(vm, reviver) {
            return super::json_codec::json_parse_string_vm(vm, text);
        }
        let (parsed, mut sources) = json_parse_string_with_sources(
            text,
            &mut vm.heap,
            &mut vm.atoms,
            object_proto,
            array_proto,
        )?;
        vm.root_temp(parsed);
        for entry in &sources.entries {
            vm.root_temp(entry.value);
        }
        let (root, holder, empty) = root_holder(vm, parsed)?;
        sources.attach_root(root, String::new());
        internalize(vm, host, holder, empty, reviver, &sources)
    })
}

#[optimize(size)]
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
    for index in 0..length {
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
            continue;
        };
        vm.root_temp(key);
        let duplicate = list
            .iter()
            .any(|&existing| crate::builtins::proxy::same_value(vm, existing, key));
        if !duplicate {
            list.push(key);
        }
    }
    Ok(Some(list))
}

#[optimize(size)]
fn compute_gap(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, space: Value) -> R<String> {
    let space = if super::number::boxed_number_value(vm, space).is_some() {
        Value::from_number(to_num(vm, host, space)?)
    } else if super::number::boxed_string_id(vm, space).is_some() {
        Value::from_string(to_str(vm, host, space)?)
    } else {
        space
    };
    if space.is_number() {
        let count = to_length(vm, host, space)?.min(10) as usize;
        return Ok(" ".repeat(count));
    }
    if let Some(id) = space.as_string() {
        let units = vm.heap.strings.code_units(id);
        let length = units.len().min(10);
        return Ok(String::from_utf16_lossy(&units[..length]));
    }
    Ok(String::new())
}

/// A property value after `toJSON`, the replacer, and boxed unboxing have run.
enum Property {
    Raw(String),
    Value(Value),
}

struct StringifyState {
    out: String,
    gap: String,
    replacer: Option<Value>,
    property_list: Option<Vec<Value>>,
    stack: Vec<ObjectId>,
}

impl StringifyState {
    #[optimize(size)]
    fn write_value(
        &mut self,
        value: Value,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        depth: usize,
    ) -> R<()> {
        if value.is_null() {
            self.out.push_str("null");
            return Ok(());
        }
        if value.is_bool() {
            let text = ["false", "true"][usize::from(value == Value::TRUE)];
            self.out.push_str(text);
            return Ok(());
        }
        if value.is_string() {
            if !push_json_string(&mut self.out, value, &vm.heap)
                && let Some(text) = json_stringify_value(value, &vm.heap, &vm.atoms, None)?
            {
                self.out.push_str(&text);
            }
            return Ok(());
        }
        if write_number_json(&mut self.out, value) {
            return Ok(());
        }
        let Some(id) = value.as_object() else {
            return Ok(());
        };
        self.stack.push(id);
        let result = if is_array_value(vm, host, value)? {
            self.write_array(vm, host, value, depth)
        } else {
            self.write_object(vm, host, value, depth)
        };
        self.stack.pop();
        result
    }
    #[optimize(size)]
    fn write_resolved(
        &mut self,
        property: Property,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        depth: usize,
    ) -> R<()> {
        match property {
            Property::Raw(text) => self.out.push_str(&text),
            Property::Value(value) => self.write_value(value, vm, host, depth)?,
        }
        Ok(())
    }
    #[optimize(size)]
    fn write_array(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        depth: usize,
    ) -> R<()> {
        let length = length_of(vm, host, value)?;
        self.out.push('[');
        for index in 0..length {
            member_separator(&mut self.out, &self.gap, index == 0, depth);
            let mut buf = [0u8; 20];
            let key = sval(vm, format_u64(index, &mut buf));
            vm.root_temp(key);
            match resolve_property(vm, host, self, key, value, depth + 1)? {
                Some(property) => self.write_resolved(property, vm, host, depth + 1)?,
                None => self.out.push_str("null"),
            }
        }
        if length > 0 {
            newline_indent(&mut self.out, &self.gap, depth);
        }
        self.out.push(']');
        Ok(())
    }
    #[optimize(size)]
    fn write_object(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        depth: usize,
    ) -> R<()> {
        let keys = match self.property_list.clone() {
            Some(list) => list,
            None => {
                let raw = own_enumerable_keys(vm, host, value)?;
                // Getters, toJSON and the replacer can collect, so root every key first.
                for &key in &raw {
                    vm.root_temp(key);
                }
                let mut keys = Vec::with_capacity(raw.len());
                for key in raw {
                    let key = key_string(vm, host, key)?;
                    vm.root_temp(key);
                    keys.push(key);
                }
                keys
            }
        };
        self.out.push('{');
        let mut first = true;
        for key in keys {
            let Some(property) = resolve_property(vm, host, self, key, value, depth + 1)? else {
                continue;
            };
            member_separator(&mut self.out, &self.gap, first, depth);
            first = false;
            write_key(&mut self.out, vm, host, key)?;
            self.out
                .push_str(if self.gap.is_empty() { ":" } else { ": " });
            self.write_resolved(property, vm, host, depth + 1)?;
        }
        if !first {
            newline_indent(&mut self.out, &self.gap, depth);
        }
        self.out.push('}');
        Ok(())
    }
}

#[optimize(size)]
fn resolve_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &mut StringifyState,
    key: Value,
    holder: Value,
    depth: usize,
) -> R<Option<Property>> {
    super::check_json_depth(depth)?;
    let mut value = holder_get(vm, host, holder, key)?;
    vm.root_temp(value);
    if value.is_object() || value.is_bigint() {
        let to_json = get_property(vm, host, value, Atom::TO_JSON)?;
        if is_callable(vm, to_json) {
            let call_args = [key];
            value = vm.call_value(to_json, value, &call_args, host)?;
            vm.root_temp(value);
        }
    }
    if let Some(replacer) = state.replacer {
        let call_args = [key, value];
        value = vm.call_value(replacer, holder, &call_args, host)?;
        vm.root_temp(value);
    }
    if let Some(id) = value.as_object() {
        if is_raw_json(&vm.heap.header(id)) {
            let atom = vm.atoms.intern("rawJSON");
            let raw = get_property(vm, host, value, atom)?;
            return Ok(Some(Property::Raw(to_text(vm, host, raw)?)));
        }
        if let Some(big) = boxed_bigint(vm, id) {
            value = big;
        } else if super::number::boxed_number_value(vm, value).is_some() {
            value = Value::from_f64(to_num(vm, host, value)?);
            vm.root_temp(value);
        } else if super::number::boxed_string_id(vm, value).is_some() {
            value = Value::from_string(to_str(vm, host, value)?);
            vm.root_temp(value);
        } else if let Some(b) = super::number::boxed_boolean_value(vm, value) {
            value = if b { Value::TRUE } else { Value::FALSE };
        }
    }
    if value.is_bigint() {
        return Err(type_error("Do not know how to serialize a BigInt"));
    }
    let Some(id) = value.as_object() else {
        let writable = value.is_null() || value.is_bool() || value.is_string() || value.is_number();
        return Ok(writable.then_some(Property::Value(value)));
    };
    if is_callable(vm, value) {
        return Ok(None);
    }
    if state.stack.contains(&id) {
        return Err(type_error("Converting circular structure to JSON"));
    }
    Ok(Some(Property::Value(value)))
}

#[optimize(size)]
fn write_key(out: &mut String, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<()> {
    let value = key_string(vm, host, key)?;
    if push_json_string(out, value, &vm.heap) {
        return Ok(());
    }
    let Some(text) = json_stringify_value(value, &vm.heap, &vm.atoms, None)? else {
        return Err(type_error("invalid JSON key"));
    };
    out.push_str(&text);
    Ok(())
}

fn stringify_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = arg(args, 0);
    if args.len() <= 1 {
        match super::json_codec::json_stringify_direct(vm, value, "")? {
            super::json_codec::DirectResult::Value(id) => return Ok(Value::from_string(id)),
            super::json_codec::DirectResult::Omitted => return Ok(Value::UNDEFINED),
            super::json_codec::DirectResult::Fallback => {}
        }
    }
    let replacer = arg(args, 1);
    let space = arg(args, 2);
    let gap = compute_gap(vm, host, space)?;
    let replacer_callable = is_callable(vm, replacer);
    with_roots(vm, |vm| {
        vm.root_temp(value);
        if replacer_callable {
            vm.root_temp(replacer);
        }
        let (replacer_fn, property_list) = if replacer_callable {
            (Some(replacer), None)
        } else {
            (None, build_property_list(vm, host, replacer)?)
        };
        if replacer_fn.is_none() && property_list.is_none() {
            match super::json_codec::json_stringify_direct(vm, value, &gap)? {
                super::json_codec::DirectResult::Value(id) => {
                    return Ok(Value::from_string(id));
                }
                super::json_codec::DirectResult::Omitted => return Ok(Value::UNDEFINED),
                super::json_codec::DirectResult::Fallback => {}
            }
        }
        let (_, holder, empty) = root_holder(vm, value)?;
        let mut state = StringifyState {
            out: String::new(),
            gap,
            replacer: replacer_fn,
            property_list,
            stack: Vec::new(),
        };
        match resolve_property(vm, host, &mut state, empty, holder, 0)? {
            Some(property) => state.write_resolved(property, vm, host, 0)?,
            None => return Ok(Value::UNDEFINED),
        }
        Ok(sval(vm, &state.out))
    })
}

/// Fast path for 1-argument `JSON.parse` and `JSON.stringify` native shortcuts.
/// Returns `Value::EMPTY` on fallback or error so native entrypoints handle coercion and throws.
#[inline(never)]
pub(crate) fn json_shortcut(vm: &mut Vm, is_parse: bool, argc: u8, first: Value) -> u64 {
    if argc != 1 {
        return Value::EMPTY.to_bits();
    }
    if is_parse {
        let Some(id) = first.as_string() else {
            return Value::EMPTY.to_bits();
        };
        return match super::json_codec::json_parse_string_vm(vm, id) {
            Ok(value) => value.to_bits(),
            Err(_) => Value::EMPTY.to_bits(),
        };
    }
    match super::json_codec::json_stringify_direct(vm, first, "") {
        Ok(super::json_codec::DirectResult::Value(id)) => Value::from_string(id).to_bits(),
        Ok(super::json_codec::DirectResult::Omitted) => Value::UNDEFINED.to_bits(),
        Ok(super::json_codec::DirectResult::Fallback) | Err(_) => Value::EMPTY.to_bits(),
    }
}

/// Installs the `JSON` namespace and its methods into the realm.
#[optimize(size)]
pub fn install_json_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let json = plain_object(vm, SlabClass::Class3, object_proto);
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

    use crate::atom::AtomTable;
    use crate::builtins::json_codec::{MAX_JSON_DEPTH, json_parse_into_heap, json_stringify_value};
    use crate::heap::{ElementsKind, Heap, ObjHeader};
    use crate::shape::MAX_SHAPE_PROPS;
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
        assert!(matches!(f.heap.elements.get(e), Some(ElementsKind::InlineI32 { len: 3, data: [1, 2, 3] }))); assert!(matches!(f.heap.elements.get(e2), Some(ElementsKind::PackedF64(_))));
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
        let bigint = f.heap.alloc_bigint(crate::bigint::BigInt::from(1));
        let error = json_stringify_value(Value::from_bigint(bigint), &f.heap, &f.atoms, None).expect_err("bigint"); assert_eq!(error.kind, ErrorKind::TypeError);
        let self_ref = f.heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary)); f.heap.set_inline(self_ref, 0, Value::from_object(self_ref));
        let atom = f.atoms.intern("self"); let mut header = f.heap.header(self_ref);
        header.shape = f.heap.shapes.transition(ShapeId::EMPTY, atom, PropertyFlags::DEFAULT); f.heap.set_header(self_ref, &header);
        let error = json_stringify_value(Value::from_object(self_ref), &f.heap, &f.atoms, None).expect_err("cycle"); assert_eq!(error.kind, ErrorKind::TypeError);
    }
    #[test]
    fn nested_objects_roots_duplicates_proto_and_dict_layout() {
        let mut f = fixture();
        let mut nested = String::new();
        for _ in 0..100 { nested.push_str("{\"a\":"); } nested.push('1');
        for _ in 0..100 { nested.push('}'); }
        let value = parse(&mut f, &nested);
        assert_eq!(stringify(&f, value, None).as_deref(), Some(nested.as_str()));
        let duplicate = parse(&mut f, "{\"a\":1,\"a\":2,\"b\":3}");
        assert_eq!(stringify(&f, duplicate, None).as_deref(), Some("{\"a\":2,\"b\":3}"));
        let mut wide = String::from("{");
        for index in 0..=MAX_SHAPE_PROPS { if index > 0 { wide.push(','); } wide.push_str(&format!("\"w{index}\":{index}")); }
        wide.push('}');
        let dict = parse(&mut f, &wide);
        assert_eq!(f.heap.shape_of(dict.as_object().expect("object")), ShapeId::DICT);
        assert_eq!(stringify(&f, dict, None).as_deref(), Some(wide.as_str()));
        assert_eq!(eval("JSON.stringify(JSON.parse('{\"__proto__\":{\"x\":1}}'))"), "{\"__proto__\":{\"x\":1}}");
        assert_eq!(eval("var o = JSON.parse('{\"__proto__\":{\"x\":1}}'); Object.getPrototypeOf(o) === Object.prototype && ({}).x === undefined && o.__proto__.x === 1"), "true");
    }
    #[test]
    fn reviver_sources_follow_overwritten_and_nested_primitives() {
        assert_eq!(eval("var log=[]; JSON.parse('{\"a\":[1,2],\"a\":3}', function(k,v,c){ log.push(k+':'+String(c&&c.source)); return v }); log.join(',')"), "a:3,:undefined");
        assert_eq!(eval("var log=[]; JSON.parse('{\"x\":{\"y\":true}}', function(k,v,c){ log.push((k||'root')+':'+String(c&&c.source)); return v }); log.join(',')"), "y:true,x:undefined,root:undefined");
    }
    #[test]
    fn raw_json_primitives_and_rejections_match_parse_errors() {
        for source in ["true", "false", "null", "0", "-1.5e3"] {
            assert_eq!(eval(&format!("JSON.stringify(JSON.rawJSON('{source}'))")), source);
        }
        assert_eq!(eval("JSON.stringify(JSON.rawJSON('\"raw\"'))"), "\"raw\"");
        assert_eq!(eval("JSON.stringify(JSON.rawJSON(7))"), "7");
        for input in ["true", "false", "null", "0", "-1.5e3", "\"text\"", "\"a\\nb\""] {
            assert!(validate_json_primitive(input).is_ok(), "{input}");
        }
        let cases = [("", "invalid JSON.rawJSON text"), (" 1", "invalid JSON.rawJSON text"), ("1 ", "invalid JSON.rawJSON text"),
            ("{}", "JSON.rawJSON requires a primitive value"), ("[1]", "JSON.rawJSON requires a primitive value"), ("tru", "Unexpected end of JSON input"),
            ("01", "Unexpected number in JSON at position 1 (line 1 column 2)"),
            ("1 2", "Unexpected non-whitespace character after JSON at position 2 (line 1 column 3)"),
            ("\"\\x\"", "Bad escaped character in JSON at position 2 (line 1 column 3)"),
            ("\"\\u12\"", "Bad Unicode escape in JSON at position 5 (line 1 column 6)")];
        for (input, message) in cases {
            let error = validate_json_primitive(input).expect_err(input);
            assert_eq!((error.kind, error.message.as_str()), (ErrorKind::SyntaxError, message), "{input}");
        }
        assert_eq!(eval_err("JSON.rawJSON('[1]')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("JSON.rawJSON('')"), ErrorKind::SyntaxError);
        assert_eq!(eval_err("JSON.rawJSON(' 1')"), ErrorKind::SyntaxError);
    }
    #[test]
    fn stringify_ascii_string_and_key_fast_paths_keep_escaping() {
        assert_eq!(eval(r#"JSON.stringify({a: 1, b: "x\"\\\n"}, ["a", "b"])"#), r#"{"a":1,"b":"x\"\\\n"}"#);
        assert_eq!(eval(r#"JSON.stringify({at: new Date(0)})"#), r#"{"at":"1970-01-01T00:00:00.000Z"}"#);
        assert_eq!(eval(r#"JSON.stringify({k: "caf\u00e9"})"#), "{\"k\":\"caf\u{e9}\"}");
    }
    #[test]
    fn parse_escaped_ascii_and_unicode_paths() {
        assert_eq!(eval(r#"JSON.parse('{"a":"x\\\"y\\n\\u0041"}').a"#), "x\"y\nA");
        assert_eq!(eval(r#"JSON.parse('"\\u00e9\\ud83d\\ude00"')"#), "\u{e9}\u{1f600}");
        assert_eq!(eval(r#"JSON.parse('"\\ud800"').charCodeAt(0)"#), "55296");
    }
    #[test]
    fn reviver_rewrites_existing_properties_and_keeps_sources() {
        assert_eq!(eval("JSON.stringify(JSON.parse('{\"a\":1,\"b\":2}', function (k, v) { return typeof v === 'number' ? v * 2 : v; }))"), r#"{"a":2,"b":4}"#);
        assert_eq!(eval("var s = ''; JSON.parse('{\"a\":1}', function (k, v, c) { if (k === 'a') s = c.source; return v; }); s"), "1");
    }
    #[test]
    #[ignore]
    fn bench_double_parse_json() {
        use std::time::Instant;
        let mut nested = String::from("{\"k\":");
        for level in 0..30 {
            nested.push_str(&format!("{{\"level{level}\":["));
            for item in 0..40 { if item > 0 { nested.push(','); } nested.push_str(&format!("{{\"v\":{item},\"s\":\"abcdefghijklmnopqrstuvwxyz\"}}")); }
            nested.push_str("],\"next\":");
        }
        nested.push_str("null"); for _ in 0..31 { nested.push('}'); }
        let t0 = Instant::now();
        let mut heap = Heap::new(); let mut atoms = AtomTable::new();
        for _ in 0..50 { let _ = json_parse_into_heap(&nested, &mut heap, &mut atoms, None, None).expect("parse"); }
        let parse_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let t1 = Instant::now();
        eval("for (var i = 0; i < 5000; i++) JSON.rawJSON('\"raw\"'); 0");
        let raw_ms = t1.elapsed().as_secs_f64() * 1000.0;
        println!("bench_double_parse_json: parse={parse_ms:.2} ms rawJSON={raw_ms:.2} ms total={:.2} ms for {} bytes", parse_ms + raw_ms, nested.len());
    }
}
