// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `JSON` parse/stringify, reviver/replacer, and raw JSON support.

use super::json_codec::{json_parse_into_heap, json_stringify_value};
use super::{R, arg, err, fresh_object, method, sval, to_text, with_roots};
use crate::atom::AtomTable;
use crate::error::{ErrorKind, JsError};
use crate::heap::{
    FLAG_CALLABLE, FLAG_EXOTIC, FLAG_EXTENSIBLE, FLAG_FROZEN, Heap, ObjectKind, SlabClass,
};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{
    Vm, delete_property, get_element, get_own_property_desc, get_property, has_property, ops,
    own_enumerable_keys, set_element, set_property,
};

fn is_callable(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    matches!(
        header.kind,
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn
    ) || (header.kind == ObjectKind::Host && header.flags & FLAG_CALLABLE != 0)
}

fn is_array(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Array || header.shape == ShapeId::DENSE_ARRAY
}

fn is_raw_json(vm: &Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    header.kind == ObjectKind::Ordinary && header.flags & FLAG_EXOTIC != 0
}

fn key_string(vm: &mut Vm, key: Value) -> R<Value> {
    if key.is_string() {
        Ok(key)
    } else {
        Ok(Value::from_string(super::to_str(vm, key)?))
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
    if let Some(id) = holder.as_object()
        && is_array(vm, id)
        && let Some(index) = array_index(vm, key)
    {
        return get_element(vm, host, holder, Value::from_number(f64::from(index)));
    }
    get_element(vm, host, holder, key)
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
    let text_value = arg(args, 0);
    if !text_value.is_string() {
        return Err(err(
            ErrorKind::TypeError,
            "JSON.rawJSON requires a string argument",
        ));
    }
    let text = to_text(vm, text_value)?;
    validate_raw_json(&text)?;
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
        set_property(vm, host, object, atom, text_value, false)?;
        let mut header = vm.heap.header(id);
        header.flags = (header.flags | FLAG_FROZEN | FLAG_EXOTIC) & !FLAG_EXTENSIBLE;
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

fn internalize(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    holder: Value,
    name: Value,
    reviver: Value,
) -> R<Value> {
    let value = holder_get(vm, host, holder, name)?;
    vm.root_temp(value);
    if let Some(id) = value.as_object() {
        if is_array(vm, id) {
            let length = crate::builtins::array_len(vm, id);
            for index in 0..length {
                let key = sval(vm, &index.to_string());
                vm.root_temp(key);
                let updated = internalize(vm, host, value, key, reviver)?;
                vm.root_temp(updated);
                let numeric = Value::from_number(f64::from(index));
                if updated.is_undefined() {
                    set_element(vm, host, value, numeric, Value::EMPTY, false)?;
                } else {
                    set_element(vm, host, value, numeric, updated, false)?;
                }
            }
        } else {
            let keys = own_enumerable_keys(vm, host, value)?;
            for key in keys {
                let key = key_string(vm, key)?;
                vm.root_temp(key);
                let updated = internalize(vm, host, value, key, reviver)?;
                vm.root_temp(updated);
                if updated.is_undefined() {
                    let atom = ops::value_to_atom(vm, key)?;
                    delete_property(vm, host, value, atom)?;
                } else {
                    set_element(vm, host, value, key, updated, false)?;
                }
            }
        }
    }
    let call_args = [name, value];
    vm.call_value(reviver, holder, &call_args, host)
}

fn parse_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text = to_text(vm, arg(args, 0))?;
    let reviver = arg(args, 1);
    with_roots(vm, |vm| {
        vm.root_temp(reviver);
        let object_proto = vm.intrinsics.object_proto;
        let array_proto = vm.intrinsics.array_proto;
        let parsed = json_parse_into_heap(
            &text,
            &mut vm.heap,
            &mut vm.atoms,
            object_proto,
            array_proto,
        )?;
        vm.root_temp(parsed);
        if !is_callable(vm, reviver) {
            return Ok(parsed);
        }
        let root = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class1,
            ShapeId::EMPTY,
            object_proto,
        );
        let holder = Value::from_object(root);
        vm.root_temp(holder);
        let empty = sval(vm, "");
        vm.root_temp(empty);
        let atom = vm.atoms.intern("");
        set_property(vm, host, holder, atom, parsed, false)?;
        internalize(vm, host, holder, empty, reviver)
    })
}

fn quote_value_string(vm: &Vm, id: crate::value::StringId) -> R<String> {
    let value = Value::from_string(id);
    json_stringify_value(value, &vm.heap, &vm.atoms, None)?
        .ok_or_else(|| err(ErrorKind::TypeError, "cannot serialize string"))
}

fn quote_key(vm: &mut Vm, key: Value) -> R<String> {
    let value = key_string(vm, key)?;
    let Some(id) = value.as_string() else {
        return Err(err(ErrorKind::TypeError, "invalid JSON key"));
    };
    quote_value_string(vm, id)
}

fn contains_special(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    visited: &mut Vec<ObjectId>,
) -> R<bool> {
    let Some(id) = value.as_object() else {
        return Ok(false);
    };
    if visited.contains(&id) {
        return Ok(false);
    }
    visited.push(id);
    if vm.heap.header(id).flags & FLAG_EXOTIC != 0
        || super::number::boxed_tag_name(vm, id).is_some()
    {
        return Ok(true);
    }
    let to_json = vm.atoms.intern("toJSON");
    if has_property(vm, host, value, to_json)? {
        return Ok(true);
    }
    if is_array(vm, id) {
        let length = crate::builtins::array_len(vm, id);
        for index in 0..length {
            let item = get_element(vm, host, value, Value::from_number(f64::from(index)))?;
            if contains_special(vm, host, item, visited)? {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let keys = own_enumerable_keys(vm, host, value)?;
    for key in keys {
        if let Some(desc) = get_own_property_desc(vm, host, value, key)?
            && desc.is_accessor()
        {
            return Ok(true);
        }
        let item = get_element(vm, host, value, key)?;
        if contains_special(vm, host, item, visited)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn build_property_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    replacer: Value,
) -> R<Option<Vec<Value>>> {
    let Some(id) = replacer.as_object() else {
        return Ok(None);
    };
    if !is_array(vm, id) {
        return Ok(None);
    }
    let length = crate::builtins::array_len(vm, id);
    let mut list: Vec<Value> = Vec::new();
    for index in 0..length {
        let item = get_element(vm, host, replacer, Value::from_number(f64::from(index)))?;
        let key = if item.is_string() {
            item
        } else if item.is_number() {
            Value::from_string(super::to_str(vm, item)?)
        } else {
            continue;
        };
        let duplicate = list
            .iter()
            .any(|existing| match (existing.as_string(), key.as_string()) {
                (Some(left), Some(right)) => {
                    vm.heap.strings.code_units(left) == vm.heap.strings.code_units(right)
                }
                _ => false,
            });
        if duplicate {
            continue;
        }
        vm.root_temp(key);
        list.push(key);
    }
    Ok(Some(list))
}

fn compute_gap(vm: &Vm, space: Value) -> String {
    if space.is_number() {
        let number = if let Some(int) = space.as_i32() {
            f64::from(int)
        } else {
            space.as_f64_unchecked()
        };
        if number.is_nan() || number <= 0.0 {
            return String::new();
        }
        let count = if number.is_infinite() {
            10
        } else {
            number.trunc().min(10.0) as usize
        };
        return " ".repeat(count);
    }
    if let Some(id) = space.as_string() {
        let units = vm.heap.strings.code_units(id);
        let length = units.len().min(10);
        return String::from_utf16_lossy(&units[..length]);
    }
    String::new()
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

fn serialize_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    state: &mut StringifyState,
    key: Value,
    holder: Value,
    depth: usize,
) -> R<Option<String>> {
    let mut value = holder_get(vm, host, holder, key)?;
    vm.root_temp(value);
    if value.is_object() {
        let to_json_atom = vm.atoms.intern("toJSON");
        let to_json = get_property(vm, host, value, to_json_atom)?;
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
    if value.is_object()
        && let Some(id) = value.as_object()
        && is_raw_json(vm, id)
    {
        let atom = vm.atoms.intern("rawJSON");
        let raw = get_property(vm, host, value, atom)?;
        return to_text(vm, raw).map(Some);
    }
    if value.is_object() {
        if super::number::boxed_number_value(vm, value).is_some() {
            value = Value::from_f64(super::to_num(vm, value)?);
            vm.root_temp(value);
        } else if super::number::boxed_string_id(vm, value).is_some() {
            value = Value::from_string(super::to_str(vm, value)?);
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
    let result = if is_array(vm, id) {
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
    let length = value
        .as_object()
        .map_or(0, |id| crate::builtins::array_len(vm, id));
    if length == 0 {
        return Ok("[]".to_owned());
    }
    let mut out = String::from("[");
    for index in 0..length {
        if index > 0 {
            out.push(',');
        }
        state.newline(&mut out, depth + 1);
        let key = sval(vm, &index.to_string());
        vm.root_temp(key);
        let item = serialize_property(vm, host, state, key, value, depth + 1)?;
        match item {
            Some(text) => out.push_str(&text),
            None => out.push_str("null"),
        }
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
    let keys = if let Some(list) = state.property_list.clone() {
        list
    } else {
        let raw = own_enumerable_keys(vm, host, value)?;
        let mut keys = Vec::with_capacity(raw.len());
        for key in raw {
            keys.push(key_string(vm, key)?);
        }
        keys
    };
    let mut members: Vec<String> = Vec::new();
    for key in keys {
        vm.root_temp(key);
        let Some(serialized) = serialize_property(vm, host, state, key, value, depth + 1)? else {
            continue;
        };
        let mut member = quote_key(vm, key)?;
        member.push_str(if state.gap.is_empty() { ":" } else { ": " });
        member.push_str(&serialized);
        members.push(member);
    }
    if members.is_empty() {
        return Ok("{}".to_owned());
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
    Ok(out)
}

fn stringify_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = arg(args, 0);
    let replacer = arg(args, 1);
    let space = arg(args, 2);
    let gap = compute_gap(vm, space);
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
        let fast = replacer_fn.is_none()
            && property_list.is_none()
            && !contains_special(vm, host, value, &mut Vec::new())?;
        if fast {
            let space = if gap.is_empty() {
                None
            } else {
                Some(gap.as_str())
            };
            let text = json_stringify_value(value, &vm.heap, &vm.atoms, space)?;
            return Ok(match text {
                Some(text) => sval(vm, &text),
                None => Value::UNDEFINED,
            });
        }
        let object_proto = vm.intrinsics.object_proto;
        let root = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class1,
            ShapeId::EMPTY,
            object_proto,
        );
        let holder = Value::from_object(root);
        vm.root_temp(holder);
        let empty = sval(vm, "");
        vm.root_temp(empty);
        let atom = vm.atoms.intern("");
        set_property(vm, host, holder, atom, value, false)?;
        let mut state = StringifyState {
            gap,
            replacer: replacer_fn,
            property_list,
            stack: Vec::new(),
        };
        match serialize_property(vm, host, &mut state, empty, holder, 0)? {
            Some(text) => Ok(sval(vm, &text)),
            None => Ok(Value::UNDEFINED),
        }
    })
}

/// Installs the `JSON` namespace and its methods into the realm.
pub fn install_json_builtins(vm: &mut Vm, realm: &mut Realm) {
    let base = vm.enter_roots();
    let mut host = crate::DefaultHost;
    let object_proto = realm.intrinsics.object_proto.or(vm.intrinsics.object_proto);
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
        assert_eq!(eval("JSON.parse('\"\\\\ud83d\\\\ude00\"')"), "\u{1f600}");
        assert_eq!(
            eval("JSON.stringify(JSON.parse('\"\\\\u0001\\\\\"\\\\\\\\\\\\/\"'))"),
            "\"\\u0001\\\"\\\\/\""
        );
        assert_eq!(eval("JSON.stringify({a:undefined,b:function(){},c:1})"), r#"{"c":1}"#);
        assert_eq!(eval("JSON.stringify([undefined,function(){},1])"), "[null,null,1]");
        assert_eq!(eval("JSON.stringify(undefined)"), "undefined");
        assert_eq!(eval("JSON.stringify(function(){})"), "undefined");
        assert_eq!(eval("JSON.stringify({a:1,b:2})"), r#"{"a":1,"b":2}"#);
    }

    #[test]
    fn reviver_walks_objects_arrays_and_deletes() {
        assert_eq!(
            eval("JSON.parse('{\"a\":1,\"b\":2}', function(k, v){ return k === 'a' ? v + 10 : v; }).a"),
            "11"
        );
        assert_eq!(
            eval("var o = JSON.parse('{\"a\":1,\"b\":2}', function(k, v){ return k === 'b' ? undefined : v; }); JSON.stringify(o)"),
            r#"{"a":1}"#
        );
        assert_eq!(
            eval("JSON.stringify(JSON.parse('[1,2,3]', function(k, v){ return k === '1' ? undefined : v; }))"),
            "[1,null,3]"
        );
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
        assert_eq!(
            eval("JSON.stringify({a:1,b:2}, function(k, v){ return typeof v === 'number' ? v * 2 : v; })"),
            r#"{"a":2,"b":4}"#
        );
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
        assert_eq!(
            eval("JSON.stringify({a:1,b:2}, {})"),
            r#"{"a":1,"b":2}"#
        );
        assert_eq!(eval("JSON.stringify({a:1}, null, 2)"), "{\n  \"a\": 1\n}");
        assert_eq!(eval("JSON.stringify([1,2], null, 4)"), "[\n    1,\n    2\n]");
        assert_eq!(eval("JSON.stringify({a:1}, null, '--')"), "{\n--\"a\": 1\n}");
        assert_eq!(
            eval("JSON.stringify({a:1}, null, 12)"),
            "{\n          \"a\": 1\n}"
        );
        assert_eq!(eval("JSON.stringify({a:1}, null, 0)"), r#"{"a":1}"#);
        assert_eq!(
            eval("JSON.stringify({a:1}, null, '123456789012345')"),
            "{\n1234567890\"a\": 1\n}"
        );
    }

    #[test]
    fn to_json_raw_json_and_errors() {
        assert_eq!(
            eval("JSON.stringify({a:{toJSON:function(k){ return k; }}})"),
            r#"{"a":"a"}"#
        );
        assert_eq!(
            eval("JSON.stringify(new Date(0))"),
            "\"1970-01-01T00:00:00.000Z\""
        );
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
        assert_eq!(eval_err("JSON.rawJSON(1)"), ErrorKind::TypeError);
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
}
