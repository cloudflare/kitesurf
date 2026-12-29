// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `JSON` parse/stringify, reviver/replacer, and raw JSON support.

use super::array::is_array_value;
use std::collections::HashSet;

use super::json_codec::{
    Indent, JsonBuf, JsonSources, json_parse_string_with_sources, push_f64_buf, push_i32_buf,
    type_error, validate_json_primitive, write_string,
};
use super::object::{define_data, is_callable, is_proxy_header};
use super::{R, arg, err, fresh_object, method, sval, to_num, to_str, to_text, with_roots};
use crate::atom::{Atom, format_u64};
use crate::cold_sort::cold_sort_indices;
use crate::compiler::bytecode::Entry;
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::string::ChunkCursor;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{
    Vm, delete_property, get_element, get_own_property_desc, get_property, ops, own_enumerable_keys,
};

#[path = "json_revive.rs"]
mod revive;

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
pub(crate) fn key_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<Value> {
    if key.is_string() {
        return Ok(key);
    }
    Ok(Value::from_string(to_str(vm, host, key)?))
}

#[optimize(size)]
pub(crate) fn array_index(vm: &Vm, key: Value) -> Option<u32> {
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
pub(crate) fn holder_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    key: Value,
) -> R<Value> {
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
pub(crate) fn length_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u64> {
    let length = get_property(vm, host, value, Atom::LENGTH)?;
    vm.root_temp(length);
    to_length(vm, host, length)
}

#[optimize(size)]
pub(crate) fn create_json_property(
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
pub(crate) fn delete_json_property(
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
fn raw_json_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text_id = to_str(vm, host, arg(args, 0))?;
    let text = vm.heap.strings.try_to_rust_string_lossy(text_id)?;
    validate_json_primitive(&text)?;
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
    let atom = vm.atoms.lookup(&key)?;
    let entry = sources.find(holder_id, atom)?;
    crate::builtins::proxy::same_value(vm, entry.value, value).then(|| sources.source_text(entry))
}

#[optimize(size)]
pub(crate) fn ordered_object_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<Vec<Value>> {
    let roots = vm.heap.roots.len();
    let raw_keys = match own_enumerable_keys(vm, host, value) {
        Ok(keys) => keys,
        Err(error) => {
            vm.heap.roots.truncate(roots);
            return Err(error);
        }
    };
    for &key in &raw_keys {
        vm.root_temp(key);
    }
    let proxy = value
        .as_object()
        .is_some_and(|id| is_proxy_header(vm.heap.header(id)));
    let mut indexed: Vec<(u32, Value)> = Vec::new();
    let mut named: Vec<Value> = Vec::new();
    for raw in raw_keys {
        let key = match key_string(vm, host, raw) {
            Ok(key) => key,
            Err(error) => {
                vm.heap.roots.truncate(roots);
                return Err(error);
            }
        };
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
    let mut keys: Vec<Value> = order.iter().map(|&index| indexed[index].1).collect();
    keys.extend(named);
    vm.heap.roots.truncate(roots);
    Ok(keys)
}

fn reviver_needs_no_context(vm: &mut Vm, reviver: Value) -> bool {
    let Some(id) = reviver.as_object() else {
        return false;
    };
    let Some(target) = crate::vm::find_plain(vm, id) else {
        return false;
    };
    !target.entry.has(Entry::READS_EXTRA_ARGS) && target.entry.parameters() <= 2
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
    needs_context: bool,
) -> R<Value> {
    let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 0) else {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    };
    let vm = &mut *guard.vm;
    internalize_value(vm, host, holder, name, reviver, sources, needs_context)
}

/// Same as `internalize`, for a value the caller already read and rooted; primitives
/// cannot recurse here and enter `NativeCallGuard(1)` inside `call_reviver`.
#[allow(clippy::too_many_arguments)]
pub(super) fn internalize_known(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<Value> {
    if !value.is_object() {
        return call_reviver(
            vm,
            host,
            holder,
            name,
            value,
            reviver,
            sources,
            needs_context,
        );
    }
    let Some(guard) = crate::vm::NativeCallGuard::enter_weighted(vm, 0) else {
        return Err(err(
            ErrorKind::RangeError,
            "Maximum call stack size exceeded",
        ));
    };
    let vm = &mut *guard.vm;
    internalize_read(
        vm,
        host,
        holder,
        name,
        value,
        reviver,
        sources,
        needs_context,
    )
}

fn internalize_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<Value> {
    let value = holder_get(vm, host, holder, name)?;
    internalize_read(
        vm,
        host,
        holder,
        name,
        value,
        reviver,
        sources,
        needs_context,
    )
}

/// Walks `value`'s children through the reviver, then calls the reviver on `value`.
#[allow(clippy::too_many_arguments)]
fn internalize_read(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<Value> {
    vm.root_temp(value);
    if value.is_object()
        && !revive::walk_children(vm, host, value, reviver, sources, needs_context)?
    {
        walk_children_generic(vm, host, value, reviver, sources, needs_context)?;
    }
    call_reviver(
        vm,
        host,
        holder,
        name,
        value,
        reviver,
        sources,
        needs_context,
    )
}

/// Walks `value`'s children with the generic property path.
#[optimize(size)]
fn walk_children_generic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<()> {
    if is_array_value(vm, host, value)? {
        let length = length_of(vm, host, value)?;
        let mut index = 0u64;
        while index < length {
            let roots = vm.heap.roots.len();
            let mut buf = [0u8; 20];
            let key = sval(vm, format_u64(index, &mut buf));
            vm.root_temp(key);
            let updated = internalize(vm, host, value, key, reviver, sources, needs_context)?;
            vm.root_temp(updated);
            if updated.is_undefined() {
                delete_json_property(vm, host, value, key)?;
            } else {
                create_json_property(vm, host, value, key, updated)?;
            }
            vm.heap.roots.truncate(roots);
            index += 1;
        }
        return Ok(());
    }
    let keys = ordered_object_keys(vm, host, value)?;
    for &key in &keys {
        vm.root_temp(key);
    }
    for key in keys {
        let roots = vm.heap.roots.len();
        let updated = internalize(vm, host, value, key, reviver, sources, needs_context)?;
        vm.root_temp(updated);
        if updated.is_undefined() {
            delete_json_property(vm, host, value, key)?;
        } else {
            create_json_property(vm, host, value, key, updated)?;
        }
        vm.heap.roots.truncate(roots);
    }
    Ok(())
}

/// Calls the reviver on `value` with the `this` and arguments JSON.parse specifies.
#[optimize(size)]
#[allow(clippy::too_many_arguments)]
fn call_reviver(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    value: Value,
    reviver: Value,
    sources: &JsonSources,
    needs_context: bool,
) -> R<Value> {
    if !needs_context {
        return vm.call_value(reviver, holder, &[name, value], host);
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
pub(crate) fn root_holder(vm: &mut Vm, value: Value) -> R<(ObjectId, Value, Value)> {
    let atom = vm.atoms.intern("");
    let shape = vm
        .heap
        .shapes
        .transition_engine(ShapeId::EMPTY, atom, PropertyFlags::DEFAULT);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = shape;
    header.proto = vm.intrinsics.object_proto;
    let root = vm.rooted_alloc_object(SlabClass::Class1, header);
    vm.heap.set_inline_fresh(root, 0, value);
    let holder = Value::from_object(root);
    vm.root_temp(holder);
    let empty = Value::from_string(crate::value::StringId::EMPTY);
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
        if reviver_needs_no_context(vm, reviver) {
            let parsed = super::json_codec::json_parse_string_vm(vm, text)?;
            vm.root_temp(parsed);
            let (_, holder, empty) = root_holder(vm, parsed)?;
            let sources = JsonSources::default();
            return internalize(vm, host, holder, empty, reviver, &sources, false);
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
        sources.attach_root(root, vm.atoms.intern(""));
        internalize(vm, host, holder, empty, reviver, &sources, true)
    })
}

fn enter_stringify_guard(vm: &mut Vm) -> R<crate::vm::NativeCallGuard<'_>> {
    crate::vm::NativeCallGuard::enter_weighted(vm, 0)
        .ok_or_else(|| err(ErrorKind::RangeError, "Maximum call stack size exceeded"))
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
    let mut seen: HashSet<Atom> = HashSet::new();
    for index in 0..length {
        let iter_mark = vm.heap.roots.len();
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
            vm.heap.roots.truncate(iter_mark);
            continue;
        };
        let Some(sid) = key.as_string() else {
            vm.heap.roots.truncate(iter_mark);
            continue;
        };
        let atom = crate::vm::ops::string_to_atom(vm, sid);
        if seen.contains(&atom) {
            vm.heap.roots.truncate(iter_mark);
            continue;
        }
        seen.insert(atom);
        vm.heap.roots.truncate(iter_mark);
        vm.root_temp(key);
        list.push(key);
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
        let mut buffer = [0u16; 10];
        let mut length = 0usize;
        let mut cursor = ChunkCursor::new(&vm.heap.strings, id, 0, 10);
        while length < 10
            && let Some(unit) = cursor.next_unit()
        {
            buffer[length] = unit;
            length += 1;
        }
        return Ok(String::from_utf16_lossy(&buffer[..length]));
    }
    Ok(String::new())
}

/// A property value after `toJSON`, the replacer, and boxed unboxing have run.
enum Property {
    Raw(String),
    Value(Value),
}

struct StringifyState<'a> {
    out: JsonBuf,
    indent: Indent<'a>,
    replacer: Option<Value>,
    property_list: Option<Vec<Value>>,
    stack: Vec<ObjectId>,
}

impl StringifyState<'_> {
    #[optimize(size)]
    fn write_value(
        &mut self,
        value: Value,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        depth: usize,
    ) -> R<()> {
        if value.is_null() {
            self.out.push_ascii(b"null");
            return Ok(());
        }
        if value.is_bool() {
            let text: &[u8] = if value == Value::TRUE {
                b"true"
            } else {
                b"false"
            };
            self.out.push_ascii(text);
            return Ok(());
        }
        if let Some(id) = value.as_string() {
            write_string(&mut self.out, id, &vm.heap);
            return Ok(());
        }
        if value.is_i32() {
            push_i32_buf(&mut self.out, value.as_i32_unchecked());
            return Ok(());
        }
        if value.is_f64() {
            push_f64_buf(&mut self.out, value.as_f64_unchecked());
            return Ok(());
        }
        let Some(id) = value.as_object() else {
            return Ok(());
        };
        let guard = enter_stringify_guard(vm)?;
        let vm = &mut *guard.vm;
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
            Property::Raw(text) => self.out.push_utf8(&text),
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
        self.out.push_ascii_byte(b'[');
        let loop_roots = vm.heap.roots.len();
        for index in 0..length {
            vm.heap.roots.truncate(loop_roots);
            vm.charge_work(1)?;
            self.indent
                .member_separator(&mut self.out, index == 0, depth);
            let mut buf = [0u8; 20];
            let key = sval(vm, format_u64(index, &mut buf));
            vm.root_temp(key);
            match resolve_property(vm, host, self, key, value, depth + 1)? {
                Some(property) => self.write_resolved(property, vm, host, depth + 1)?,
                None => self.out.push_ascii(b"null"),
            }
        }
        vm.heap.roots.truncate(loop_roots);
        if length > 0 {
            self.indent.newline(&mut self.out, depth);
        }
        self.out.push_ascii_byte(b']');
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
        let obj_roots = vm.heap.roots.len();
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
        self.out.push_ascii_byte(b'{');
        let mut first = true;
        let loop_roots = vm.heap.roots.len();
        for key in keys {
            vm.heap.roots.truncate(loop_roots);
            let Some(property) = resolve_property(vm, host, self, key, value, depth + 1)? else {
                continue;
            };
            self.indent.member_separator(&mut self.out, first, depth);
            first = false;
            write_key(&mut self.out, vm, host, key)?;
            self.indent.colon(&mut self.out);
            self.write_resolved(property, vm, host, depth + 1)?;
        }
        vm.heap.roots.truncate(obj_roots);
        if !first {
            self.indent.newline(&mut self.out, depth);
        }
        self.out.push_ascii_byte(b'}');
        Ok(())
    }
}

#[optimize(size)]
fn resolve_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &mut StringifyState<'_>,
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
fn write_key(out: &mut JsonBuf, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> R<()> {
    let value = key_string(vm, host, key)?;
    let Some(id) = value.as_string() else {
        return Err(type_error("invalid JSON key"));
    };
    write_string(out, id, &vm.heap);
    out.check_js()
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
        if replacer_callable || replacer.is_object() {
            vm.root_temp(replacer);
        }
        if !replacer_callable && replacer.is_object() {
            match super::json_codec::json_stringify_picked_direct(vm, value, replacer, &gap)? {
                super::json_codec::DirectResult::Value(id) => {
                    return Ok(Value::from_string(id));
                }
                super::json_codec::DirectResult::Omitted => return Ok(Value::UNDEFINED),
                super::json_codec::DirectResult::Fallback => {}
            }
        }
        let guard = enter_stringify_guard(vm)?;
        let vm = &mut *guard.vm;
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
            out: JsonBuf::default().with_limit(vm.heap.strings.max_string_units() as usize),
            indent: Indent::new(&gap),
            replacer: replacer_fn,
            property_list,
            stack: Vec::new(),
        };
        match resolve_property(vm, host, &mut state, empty, holder, 0)? {
            Some(property) => state.write_resolved(property, vm, host, 0)?,
            None => return Ok(Value::UNDEFINED),
        }
        state.out.check_js()?;
        let (id, scratch) = state.out.finish(&mut vm.heap.strings);
        if !scratch.is_empty() {
            vm.return_json_buf(scratch);
        }
        Ok(Value::from_string(id))
    })
}

/// Direct `run_map` entry for 1-argument `JSON.parse` on a string input.
/// Returns `Value::EMPTY` on syntax error so `json_parse` handles throwing.
#[inline(never)]
pub(crate) fn json_parse_shortcut(vm: &mut Vm, id: crate::value::StringId) -> Value {
    match super::json_codec::json_parse_string_vm(vm, id) {
        Ok(value) => value,
        Err(_) => Value::EMPTY,
    }
}

/// Fast path for 1- and 2-argument `JSON.stringify` native shortcuts.
/// Returns `Value::EMPTY` on fallback or error so `stringify_native` handles throws.
#[inline(never)]
pub(crate) fn json_stringify_shortcut(vm: &mut Vm, argc: u8, first: Value, second: Value) -> u64 {
    let plain_call = argc == 1 || (argc == 2 && !second.is_object());
    if !plain_call {
        return Value::EMPTY.to_bits();
    }
    match super::json_codec::json_stringify_direct(vm, first, "") {
        Ok(super::json_codec::DirectResult::Value(id)) => Value::from_string(id).to_bits(),
        Ok(super::json_codec::DirectResult::Omitted) => Value::UNDEFINED.to_bits(),
        Ok(super::json_codec::DirectResult::Fallback) | Err(_) => Value::EMPTY.to_bits(),
    }
}

/// Installs the `JSON` namespace and its methods into the realm.
#[optimize(size)]
#[inline(never)]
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
#[path = "json_tests.rs"]
mod tests;

#[cfg(test)]
mod rope_tests {
    use crate::Engine;

    fn engine_with(setup: &str) -> Engine {
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        engine
    }

    #[test]
    fn json_stringify_streams_ropes_and_boxed_strings() {
        let mut engine = engine_with(
            r#"var rope = '"'; rope = rope + '\\' + '\n'; var boxed = new String(rope);"#,
        );
        let expected = engine
            .eval_script(r#"JSON.stringify('"\\\n')"#)
            .expect("flat");
        let expected_boxed = engine
            .eval_script(r#"JSON.stringify(new String('"\\\n'))"#)
            .expect("flat boxed");
        assert_eq!(
            engine.eval_script("JSON.stringify(rope)").expect("rope"),
            expected
        );
        assert_eq!(
            engine.eval_script("JSON.stringify(boxed)").expect("boxed"),
            expected_boxed
        );
        let mut pair = Engine::new().expect("engine");
        pair.eval_script(r#"var p = '\ud83d'; p = p + '\ude00';"#)
            .expect("pair");
        assert_eq!(
            pair.eval_script("JSON.stringify(p)").expect("pair rope"),
            pair.eval_script(r#"JSON.stringify('\ud83d\ude00')"#)
                .expect("flat")
        );
    }
}
