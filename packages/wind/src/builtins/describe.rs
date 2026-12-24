// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Side-effect-free text for values in error messages, matching V8's wording.

use crate::atom::Atom;
use crate::builtins::number_ops::number_to_string;
use crate::builtins::object::{CLOSURE_META_FLAG, own_entry};
use crate::builtins::proxy::is_callable_value;
use crate::builtins::symbol::descriptive_text;
use crate::heap::{ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::Vm;

const MAX_VALUE_TEXT: usize = 100;

/// Joins string parts into one text without `core::fmt`.
#[optimize(size)]
pub(crate) fn joined(parts: &[&str]) -> String {
    let mut text = String::with_capacity(parts.iter().map(|part| part.len()).sum());
    for part in parts {
        text.push_str(part);
    }
    text
}

/// Formats a value the way V8 prints it inside a builtin's error message.
#[optimize(size)]
pub(crate) fn value_text(vm: &Vm, value: Value) -> String {
    let text = if value.is_undefined() {
        "undefined".to_owned()
    } else if value.is_null() {
        "null".to_owned()
    } else if let Some(flag) = value.as_bool() {
        flag.to_string()
    } else if value.is_number() {
        number_text(value)
    } else if value.is_bigint() {
        bigint_text(vm, value)
    } else if value.is_string() {
        string_text(vm, value)
    } else if value.is_symbol() {
        symbol_text(vm, value)
    } else {
        object_text(vm, value)
    };
    cut_text(text)
}

/// Formats a value as V8's call-site text when it has no source position.
#[optimize(size)]
pub(crate) fn call_site_text(vm: &Vm, value: Value) -> String {
    if value.is_undefined() {
        return "undefined".to_owned();
    }
    if value.is_null() {
        return "object null".to_owned();
    }
    if let Some(flag) = value.as_bool() {
        return joined(&["boolean ", if flag { "true" } else { "false" }]);
    }
    if value.is_number() {
        return joined(&["number ", number_text(value).as_str()]);
    }
    if value.is_bigint() {
        return joined(&["bigint ", bigint_text(vm, value).as_str()]);
    }
    if value.is_string() {
        return joined(&["string \"", call_site_string_text(vm, value).as_str(), "\""]);
    }
    if value.is_symbol() {
        return joined(&["symbol ", symbol_text(vm, value).as_str()]);
    }
    if is_callable_value(vm, value) {
        return "function".to_owned();
    }
    "object".to_owned()
}

/// The source of a function, which V8 prints where it names the owner of a property.
#[optimize(size)]
pub(crate) fn source_text(vm: &Vm, value: Value) -> Option<String> {
    let header = vm.heap.header(value.as_object()?);
    if header.kind == ObjectKind::NativeFn {
        let name = native_name(vm, header)?;
        return Some(joined(&[
            "function ",
            name.as_str(),
            "() { [native code] }",
        ]));
    }
    if header.kind != ObjectKind::Closure {
        return None;
    }
    let chunk = vm.heap.closures.get_raw(header.payload as u32)?.chunk?;
    Some(vm.chunks.get(chunk)?.source_text()?.to_owned())
}

#[optimize(size)]
fn number_text(value: Value) -> String {
    if let Some(int) = value.as_i32() {
        return int.to_string();
    }
    number_to_string(value.as_f64_unchecked(), 10)
}

/// V8 prints this placeholder once a BigInt needs more than 6400 bits.
#[optimize(size)]
fn bigint_text(vm: &Vm, value: Value) -> String {
    let Some(big) = value.as_bigint().and_then(|id| vm.heap.bigint(id)) else {
        return String::new();
    };
    if big.bits() > 6400 {
        return "<a very large BigInt>".to_owned();
    }
    big.to_string()
}

fn string_prefix(vm: &Vm, id: StringId, max_units: usize) -> (String, bool) {
    let len = vm.heap.strings.len(id) as usize;
    if len <= max_units {
        return (vm.heap.strings.to_rust_string_lossy(id), false);
    }
    let mut units = Vec::with_capacity(max_units);
    for index in 0..max_units as u32 {
        match vm.heap.strings.code_unit_at(id, index) {
            Some(unit) => units.push(unit),
            None => break,
        }
    }
    (String::from_utf16_lossy(&units), true)
}

#[optimize(size)]
fn string_text(vm: &Vm, value: Value) -> String {
    let Some(id) = value.as_string() else {
        return String::new();
    };
    let (prefix, _) = string_prefix(vm, id, MAX_VALUE_TEXT * 2);
    if prefix.chars().count() <= MAX_VALUE_TEXT {
        return prefix;
    }
    prefix.chars().take(MAX_VALUE_TEXT).collect()
}

fn call_site_string_text(vm: &Vm, value: Value) -> String {
    let Some(id) = value.as_string() else {
        return String::new();
    };
    let (prefix, longer) = string_prefix(vm, id, MAX_VALUE_TEXT);
    if longer {
        format!("{prefix}<...>")
    } else {
        prefix
    }
}

#[optimize(size)]
fn symbol_text(vm: &Vm, value: Value) -> String {
    value
        .as_symbol()
        .map_or_else(String::new, |id| descriptive_text(vm, id))
}

#[optimize(size)]
fn object_text(vm: &Vm, value: Value) -> String {
    if is_callable_value(vm, value) {
        return "function".to_owned();
    }
    let Some(id) = value.as_object() else {
        return String::new();
    };
    if vm.heap.kind_of(id) == ObjectKind::Array {
        return "[object Array]".to_owned();
    }
    joined(&["#<", constructor_name(vm, id).as_str(), ">"])
}

#[optimize(size)]
fn is_opaque_proto(header: ObjHeader) -> bool {
    header.kind == ObjectKind::Proxy
        || header.kind == ObjectKind::Host
        || header.shape == ShapeId::PROXY
}

#[optimize(size)]
fn constructor_name(vm: &Vm, id: ObjectId) -> String {
    let mut proto = vm.heap.header(id).proto;
    while let Some(current) = proto {
        let header = vm.heap.header(current);
        if is_opaque_proto(header) {
            break;
        }
        if let Some(entry) = own_entry(vm, current, Atom::CONSTRUCTOR) {
            if entry.flags.is_accessor() {
                proto = header.proto;
                continue;
            }
            if !is_callable_value(vm, entry.value) {
                return "Object".to_owned();
            }
            return function_name(vm, entry.value).unwrap_or_else(|| "Object".to_owned());
        }
        proto = header.proto;
    }
    "Object".to_owned()
}

#[optimize(size)]
pub(crate) fn function_name(vm: &Vm, value: Value) -> Option<String> {
    let id = value.as_object()?;
    if let Some(entry) = own_entry(vm, id, Atom::NAME) {
        if entry.flags.is_accessor() {
            return None;
        }
        return entry
            .value
            .as_string()
            .map(|text| vm.heap.strings.to_rust_string_lossy(text));
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Closure && header.flags & CLOSURE_META_FLAG == 0 {
        return chunk_name(vm, header);
    }
    if header.kind == ObjectKind::NativeFn {
        return native_name(vm, header);
    }
    None
}

#[optimize(size)]
fn chunk_name(vm: &Vm, header: ObjHeader) -> Option<String> {
    let name = vm
        .heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
        .and_then(|chunk| vm.chunks.get(chunk))
        .map(|chunk| chunk.name())?;
    vm.atoms.resolve(name).map(str::to_owned)
}

#[optimize(size)]
fn native_name(vm: &Vm, header: ObjHeader) -> Option<String> {
    vm.natives
        .get(header.aux_u32 as usize)
        .and_then(|native| vm.atoms.resolve(native.name))
        .map(str::to_owned)
}

#[optimize(size)]
fn cut_text(text: String) -> String {
    if text.chars().count() <= MAX_VALUE_TEXT {
        return text;
    }
    text.chars().take(MAX_VALUE_TEXT).collect()
}

#[cfg(test)]
#[path = "describe_tests.rs"]
mod tests;
