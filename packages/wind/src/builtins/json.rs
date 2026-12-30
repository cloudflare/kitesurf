// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `JSON` parse/stringify, reviver/replacer, and raw JSON support.

use alloc::string::String;
use alloc::vec::Vec;

use super::array::{is_array_value, sparse};
use crate::collections::SeededHashSet;

use super::json_codec::{
    Indent, JsonBuf, json_parse_string_with_sources, push_f64_buf, push_i32_buf, type_error,
    validate_json_primitive, write_string,
};
use super::object::{define_data, is_callable, is_proxy_header};
use super::{R, arg, err, fresh_object, method, sval, to_num, to_str, to_text, with_roots};
use crate::atom::{Atom, format_u64};
use crate::cold_sort::cold_sort_indices;
use crate::compiler::bytecode::Entry;
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_FROZEN, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::platform::math;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::string::ChunkCursor;
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{
    ELEMENT_ACCESS_WORK, Vm, delete_property, get_element, get_own_property_desc, get_property,
    ops, own_enumerable_keys,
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
    Ok(math::trunc(number).min(MAX_SAFE) as u64)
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

#[inline(always)]
fn empty_atom(atoms: &mut crate::atom::AtomTable) -> Atom {
    match Atom::of_static(StringId::EMPTY) {
        Some(known) => atoms.known_or_intern(known, ""),
        None => atoms.intern(""),
    }
}

#[optimize(size)]
pub(crate) fn root_holder(vm: &mut Vm, value: Value) -> R<(ObjectId, Value, Value)> {
    let atom = empty_atom(&mut vm.atoms);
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
    let empty = Value::from_string(StringId::EMPTY);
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
        if reviver_needs_no_context(vm, reviver) {
            let parsed = super::json_codec::json_parse_string_vm(vm, text)?;
            vm.root_temp(parsed);
            let (_, holder, empty) = root_holder(vm, parsed)?;
            return revive::revive_root(vm, host, holder, empty, parsed, reviver, None);
        }
        if !is_callable(vm, reviver) {
            return super::json_codec::json_parse_string_vm(vm, text);
        }
        parse_with_sources(vm, host, text, reviver)
    })
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn parse_with_sources(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    text: StringId,
    reviver: Value,
) -> R<Value> {
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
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
    sources.attach_root(root, empty_atom(&mut vm.atoms));
    revive::revive_root(vm, host, holder, empty, parsed, reviver, Some(&sources))
}

fn enter_stringify_guard(vm: &mut Vm) -> R<crate::vm::NativeCallGuard<'_>> {
    crate::vm::NativeCallGuard::enter_weighted(vm, 0)
        .ok_or_else(|| err(ErrorKind::RangeError, "Maximum call stack size exceeded"))
}
const COMPACT_NULL_CHUNK: &[u8] =
    b",null,null,null,null,null,null,null,null,null,null,null,null,null,null,null,null";
/// Bounds `count` JSON `"null"` hole slots against the string unit ceiling and VM fuel,
/// returning `FuelExhausted` or `RangeError` before allocating unbounded output.
pub(crate) fn check_json_sparse_holes_budget(
    vm: &mut Vm,
    count: u64,
    first_is_zero: bool,
    indented: bool,
) -> R<()> {
    if count == 0 {
        return Ok(());
    }
    let min_units = u128::from(count)
        .saturating_mul(if indented { 7 } else { 5 })
        .saturating_sub(u128::from(first_is_zero));
    let max_units = u64::from(vm.heap.strings.max_string_units());
    if min_units > u128::from(max_units) {
        vm.charge_work(max_units)?;
        return Err(crate::string::invalid_string_length());
    }
    vm.charge_work(min_units as u64)
}
/// Validates and emits `count` JSON `"null"` array hole slots starting at `start_index`,
/// charging fuel upfront and writing compact holes in chunks without per-hole lookups.
#[cold]
#[inline(never)]
pub(crate) fn write_json_sparse_holes(
    vm: &mut Vm,
    out: &mut JsonBuf,
    indent: &Indent<'_>,
    depth: usize,
    start_index: u64,
    count: u64,
) -> R<()> {
    if count == 0 {
        return Ok(());
    }
    let indented = !indent.is_empty();
    let first_is_zero = start_index == 0;
    check_json_sparse_holes_budget(vm, count, first_is_zero, indented)?;
    out.check_js()?;
    if !indented {
        return write_compact_null_holes(out, first_is_zero, count);
    }
    for offset in 0..count {
        indent.member_separator(out, first_is_zero && offset == 0, depth);
        out.push_ascii(b"null");
        out.check_js()?;
        if offset & 63 == 63 {
            vm.charge_work(64)?;
        }
    }
    Ok(())
}
fn write_compact_null_holes(out: &mut JsonBuf, first_is_zero: bool, mut remaining: u64) -> R<()> {
    if first_is_zero {
        out.push_ascii(b"null");
        remaining -= 1;
    }
    while remaining >= 16 {
        out.push_ascii(COMPACT_NULL_CHUNK);
        out.check_js()?;
        remaining -= 16;
    }
    while remaining > 0 {
        out.push_ascii(b",null");
        remaining -= 1;
    }
    out.check_js()
}
fn push_replacer_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    iter_mark: usize,
    seen: &mut SeededHashSet<Atom>,
    list: &mut Vec<Value>,
) -> R<()> {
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
        return Ok(());
    };
    let sid = key.as_string().expect("replacer key is a string");
    let atom = crate::vm::ops::string_to_atom(vm, sid);
    if !seen.insert(atom) {
        vm.heap.roots.truncate(iter_mark);
        return Ok(());
    }
    vm.heap.roots.truncate(iter_mark);
    vm.root_temp(key);
    list.push(key);
    Ok(())
}
#[cold]
#[inline(never)]
fn build_sparse_property_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Value,
    start: u64,
    length: u64,
    seen: &mut SeededHashSet<Atom>,
    list: &mut Vec<Value>,
) -> R<u64> {
    let Some((_, elements)) = sparse::plain_sparse_elements(vm, replacer) else {
        return Ok(start);
    };
    let work = ELEMENT_ACCESS_WORK;
    let Some(keys) = sparse::collect_sparse_keys(vm, elements, start, length, work)? else {
        return Ok(start);
    };
    for key in keys {
        let Some(item) = vm.heap.elements.get_elem(elements, key) else {
            continue;
        };
        if item.is_empty() {
            continue;
        }
        let iter_mark = vm.heap.roots.len();
        push_replacer_item(vm, host, item, iter_mark, seen, list)?;
        if item.is_object() {
            return Ok(u64::from(key) + 1);
        }
    }
    Ok(length)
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
    let mut seen: SeededHashSet<Atom> = SeededHashSet::default();
    let mut index = 0u64;
    let mut try_sparse = sparse::is_sparse_array(&vm.heap, replacer);
    while index < length {
        if try_sparse {
            let next = build_sparse_property_list(
                vm, host, replacer, index, length, &mut seen, &mut list,
            )?;
            if next != index {
                index = next;
                continue;
            }
            try_sparse = false;
        }
        let iter_mark = vm.heap.roots.len();
        vm.charge_work(ELEMENT_ACCESS_WORK)?;
        let item = get_element(vm, host, replacer, Value::from_number(index as f64))?;
        push_replacer_item(vm, host, item, iter_mark, &mut seen, &mut list)?;
        index += 1;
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
    #[cold]
    #[inline(never)]
    fn write_sparse_array_run(
        &mut self,
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        value: Value,
        start: u64,
        length: u64,
        depth: usize,
    ) -> R<u64> {
        let Some((_, elements)) = sparse::plain_sparse_elements(vm, value) else {
            return Ok(start);
        };
        let work = ELEMENT_ACCESS_WORK;
        let Some(keys) = sparse::collect_sparse_keys(vm, elements, start, length, work)? else {
            return Ok(start);
        };
        let roots = vm.heap.roots.len();
        let mut cursor = start;
        for key in keys {
            let k = u64::from(key);
            write_json_sparse_holes(vm, &mut self.out, &self.indent, depth, cursor, k - cursor)?;
            vm.heap.roots.truncate(roots);
            vm.charge_work(ELEMENT_ACCESS_WORK)?;
            self.out.check_js()?;
            self.indent.member_separator(&mut self.out, k == 0, depth);
            let elem = vm.heap.elements.get_elem(elements, key);
            let may_mutate = elem.is_some_and(|elem| elem.is_object() || elem.is_bigint());
            let mut buf = [0u8; 20];
            let key = sval(vm, format_u64(k, &mut buf));
            vm.root_temp(key);
            match resolve_property(vm, host, self, key, value, depth + 1)? {
                Some(property) => self.write_resolved(property, vm, host, depth + 1)?,
                None => self.out.push_ascii(b"null"),
            }
            self.out.check_js()?;
            cursor = k + 1;
            if may_mutate {
                vm.heap.roots.truncate(roots);
                return Ok(cursor);
            }
        }
        let out = &mut self.out;
        let indent = &self.indent;
        write_json_sparse_holes(vm, out, indent, depth, cursor, length - cursor)?;
        vm.heap.roots.truncate(roots);
        Ok(length)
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
        let mut index = 0u64;
        let mut try_sparse = self.replacer.is_none() && sparse::is_sparse_array(&vm.heap, value);
        while index < length {
            if try_sparse {
                let next = self.write_sparse_array_run(vm, host, value, index, length, depth)?;
                if next != index {
                    index = next;
                    continue;
                }
                try_sparse = false;
            }
            vm.heap.roots.truncate(loop_roots);
            vm.charge_work(ELEMENT_ACCESS_WORK)?;
            self.out.check_js()?;
            self.indent
                .member_separator(&mut self.out, index == 0, depth);
            let mut buf = [0u8; 20];
            let key = sval(vm, format_u64(index, &mut buf));
            vm.root_temp(key);
            match resolve_property(vm, host, self, key, value, depth + 1)? {
                Some(property) => self.write_resolved(property, vm, host, depth + 1)?,
                None => self.out.push_ascii(b"null"),
            }
            self.out.check_js()?;
            index += 1;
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
