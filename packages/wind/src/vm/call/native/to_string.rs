// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_TO_STRING_TAG;
use crate::heap::{FLAG_ERROR, FLAG_TRACE, ObjHeader, ObjectKind};
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::parse::flat_latin1;

/// Reads a symbol property from `id` or its prototype chain using the prototype cache.
/// Returns `None` for proxies, host objects, accessors, or uncached exotic chains.
#[inline(always)]
fn read_symbol_tag(vm: &mut Vm, id: ObjectId, header: ObjHeader, atom: Atom) -> Option<Value> {
    if matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host) || header.shape == ShapeId::PROXY
    {
        return None;
    }
    if !matches!(header.shape, ShapeId::EMPTY | ShapeId::DENSE_ARRAY)
        && let Some(entry) = crate::builtins::object::own_entry(vm, id, atom)
    {
        let plain = !entry.flags.is_accessor() && !entry.value.is_empty();
        return plain.then_some(entry.value);
    }
    let Some(proto) = header.proto else {
        return Some(Value::UNDEFINED);
    };
    let found = crate::vm::ic::inherited(vm, proto, atom);
    (!found.is_empty()).then_some(found)
}

/// Builds `[object <tag>]` via the literal cache without heap `String` formatting.
/// Longer or non-ASCII `Symbol.toStringTag` strings return `Value::EMPTY`.
#[inline(always)]
fn format_to_string_tag(vm: &mut Vm, raw: Value, default_bytes: &[u8]) -> Value {
    let Some(tag_id) = raw.as_string() else {
        return Value::from_string(vm.heap.strings.literal_ascii(default_bytes));
    };
    let mut buf = [0u8; 40];
    let len = {
        let Some(bytes) = flat_latin1(&vm.heap.strings, tag_id) else {
            return Value::EMPTY;
        };
        if bytes.len() > 30 || !bytes.is_ascii() {
            return Value::EMPTY;
        }
        buf[..8].copy_from_slice(b"[object ");
        buf[8..8 + bytes.len()].copy_from_slice(bytes);
        buf[8 + bytes.len()] = b']';
        9 + bytes.len()
    };
    Value::from_string(vm.heap.strings.literal_ascii(&buf[..len]))
}

const TAG_UNDEFINED: usize = 0;
const TAG_NULL: usize = 1;
const TAG_OBJECT: usize = 2;
const TAG_ARRAY: usize = 3;
const TAG_REGEXP: usize = 4;
const TAG_FUNCTION: usize = 5;
const TAG_STRING: usize = 6;
const TAG_NUMBER: usize = 7;
const TAG_BOOLEAN: usize = 8;
const TAG_DATE: usize = 9;
const TAG_ARGUMENTS: usize = 10;
const TAG_ERROR: usize = 11;

const TO_STRING_TAGS: [&[u8]; 12] = [
    b"[object Undefined]",
    b"[object Null]",
    b"[object Object]",
    b"[object Array]",
    b"[object RegExp]",
    b"[object Function]",
    b"[object String]",
    b"[object Number]",
    b"[object Boolean]",
    b"[object Date]",
    b"[object Arguments]",
    b"[object Error]",
];

#[inline(always)]
fn cached_to_string_tag(vm: &mut Vm, index: usize) -> Value {
    if let Some(value) = vm.to_string_tags[index] {
        return value;
    }
    fill_to_string_tag(vm, index)
}

#[cold]
#[inline(never)]
fn fill_to_string_tag(vm: &mut Vm, index: usize) -> Value {
    let id = vm.heap.strings.literal_ascii(TO_STRING_TAGS[index]);
    let value = Value::from_string(id);
    vm.to_string_tags[index] = Some(value);
    value
}

/// Returns the built-in `Object.prototype.toString` label for an `Ordinary` object when it
/// is neither a boxed wrapper, a stack-traced error subclass, nor an `arguments` object.
#[inline(always)]
fn ordinary_to_string_bytes(vm: &Vm, id: ObjectId, header: ObjHeader) -> Option<&'static [u8]> {
    if header.flags & FLAG_ERROR != 0 {
        return Some(b"[object Error]");
    }
    if header.shape == ShapeId::DICT || header.flags & FLAG_TRACE != 0 {
        return None;
    }
    let Some(proto) = header.proto else {
        return Some(b"[object Object]");
    };
    let object_proto = vm.intrinsics.object_proto?;
    if proto == object_proto {
        return (header.shape == ShapeId::EMPTY
            || crate::builtins::object::own_entry(vm, id, Atom::CALLEE).is_none())
        .then_some(b"[object Object]");
    }
    let plain_sub = Some(proto) != vm.intrinsics.error_proto
        && vm.heap.header(proto).proto == Some(object_proto);
    plain_sub.then_some(b"[object Object]")
}

/// Fast-paths tags for primitives and plain built-in objects when prototypes are clean.
/// Returns `Value::EMPTY` to fall through to the general `Symbol.toStringTag` lookup.
fn fast_object_to_string(vm: &mut Vm, this: Value) -> Value {
    if this.is_string() {
        return cached_to_string_tag(vm, TAG_STRING);
    }
    if this.is_number() {
        return cached_to_string_tag(vm, TAG_NUMBER);
    }
    if this.is_bool() {
        return cached_to_string_tag(vm, TAG_BOOLEAN);
    }
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let tag = match header.kind {
        ObjectKind::Ordinary | ObjectKind::DomNode => {
            let clean_proto = header.proto == vm.intrinsics.object_proto || header.proto.is_none();
            if header.flags & (FLAG_ERROR | FLAG_TRACE) != 0 || !clean_proto {
                return Value::EMPTY;
            }
            let shape = header.shape;
            if shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag_or_callee(shape))
            {
                TAG_OBJECT
            } else if shape == ShapeId::DICT && header.aux_u32 == 0 {
                let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
                let clean =
                    vm.heap.dicts.get_raw(header.aux).is_some_and(|d| {
                        d.get(tag_atom).is_none() && d.get(Atom::CALLEE).is_none()
                    });
                if !clean {
                    return Value::EMPTY;
                }
                TAG_OBJECT
            } else {
                return Value::EMPTY;
            }
        }
        ObjectKind::RegExp => {
            let shape = header.shape;
            let clean_shape = shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag(shape));
            let clean = header.proto == vm.intrinsics.regexp_proto && clean_shape;
            if !clean {
                return Value::EMPTY;
            }
            TAG_REGEXP
        }
        ObjectKind::Array => {
            let shape = header.shape;
            let clean_shape = shape == ShapeId::DENSE_ARRAY
                || shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag(shape));
            let clean = header.proto == vm.intrinsics.array_proto && clean_shape;
            if !clean {
                return Value::EMPTY;
            }
            TAG_ARRAY
        }
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => {
            let shape = header.shape;
            let clean_shape = shape == ShapeId::EMPTY
                || (shape.is_dynamic() && !vm.heap.shapes.has_to_string_tag(shape));
            let clean = header.proto == vm.intrinsics.function_proto && clean_shape;
            if !clean {
                return Value::EMPTY;
            }
            TAG_FUNCTION
        }
        _ => return Value::EMPTY,
    };
    cached_to_string_tag(vm, tag)
}

/// Fast path for `Object.prototype.toString` on primitives, common built-in kinds, plain
/// objects, and cached ASCII `Symbol.toStringTag` values; other cases return `Value::EMPTY`.
#[inline(never)]
pub(crate) fn object_to_string(vm: &mut Vm, this: Value) -> Value {
    if this.is_undefined() {
        return cached_to_string_tag(vm, TAG_UNDEFINED);
    }
    if this.is_null() {
        return cached_to_string_tag(vm, TAG_NULL);
    }
    let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
    if crate::vm::name_lists::clean_to_string_protos(vm) {
        let fast = fast_object_to_string(vm, this);
        if !fast.is_empty() {
            return fast;
        }
    }
    let Some(id) = this.as_object() else {
        let (proto, default_bytes): (Option<ObjectId>, &[u8]) = if this.is_string() {
            (vm.intrinsics.string_proto, b"[object String]")
        } else if this.is_number() {
            (vm.intrinsics.number_proto, b"[object Number]")
        } else if this.is_bool() {
            (vm.intrinsics.boolean_proto, b"[object Boolean]")
        } else {
            return Value::EMPTY;
        };
        let Some(raw) = proto.and_then(|p| read_symbol_tag(vm, p, vm.heap.header(p), tag_atom))
        else {
            return Value::EMPTY;
        };
        return format_to_string_tag(vm, raw, default_bytes);
    };
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let header = vm.heap.header(id);
    let Some(raw) = read_symbol_tag(vm, id, header, tag_atom) else {
        return Value::EMPTY;
    };
    if raw.is_string() {
        return format_to_string_tag(vm, raw, b"");
    }
    let tag = match header.kind {
        ObjectKind::Array => TAG_ARRAY,
        ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => TAG_FUNCTION,
        ObjectKind::RegExp => TAG_REGEXP,
        ObjectKind::Date => TAG_DATE,
        ObjectKind::Arguments => TAG_ARGUMENTS,
        ObjectKind::BoxedString => TAG_STRING,
        ObjectKind::Ordinary | ObjectKind::DomNode => {
            if let Some(bytes) = ordinary_to_string_bytes(vm, id, header) {
                if bytes == b"[object Error]" {
                    TAG_ERROR
                } else {
                    TAG_OBJECT
                }
            } else {
                match crate::builtins::number::boxed_tag_name(vm, id) {
                    Some("String") => TAG_STRING,
                    Some("Number") => TAG_NUMBER,
                    Some("Boolean") => TAG_BOOLEAN,
                    _ => return Value::EMPTY,
                }
            }
        }
        _ => return Value::EMPTY,
    };
    cached_to_string_tag(vm, tag)
}
