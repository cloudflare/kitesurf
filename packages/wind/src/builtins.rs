// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtin registration hub, shared native helpers, and core Wave-1 globals.

pub mod annex_b_string;
pub mod array;
pub mod array_ops;
pub mod atomics;
pub mod bigint;
pub(crate) mod bigint_div;
pub(crate) mod bigint_mod;
pub mod bigint_ops;
pub mod bootstrap;
pub(crate) mod boxed_string;
pub mod collections;
pub mod collections_ops;
pub mod console;
pub(crate) mod convert;
pub mod date;
pub mod date_math;
pub(crate) mod describe;
pub mod disposable;
pub mod error;
pub mod function;
pub(crate) mod function_legacy;
pub mod generator;
pub mod install;
pub mod intl;
pub mod json;
pub mod json_codec;
mod json_errors;
pub mod math;
pub mod math_ops;
mod meta;
pub mod number;
pub mod number_ops;
pub mod object;
pub mod promise;
pub mod proxy;
pub mod reflect;
pub mod regexp;
pub mod regexp_cache;
pub(crate) mod shared;
pub mod sort;
pub mod string;
pub mod string_ops;
pub mod symbol;
#[cfg(feature = "temporal")]
pub mod temporal;
pub mod typed_array;
pub mod typed_array_ops;
pub mod uri;

use num_bigint::BigInt;

use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass, SparseElements};
use crate::host::HostHooks;
use crate::realm::{Intrinsics, TYPED_DATA_VIEW};
use crate::string::{StringArena, StringKind};
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, ops, set_property};

pub(crate) use meta::FLAG_NON_CONSTRUCTIBLE;

pub(crate) type R<T> = Result<T, JsError>;
pub(crate) type Host<'a> = &'a mut dyn HostHooks<Vm>;
pub(crate) const TRUE: Value = Value::TRUE;
pub(crate) const FALSE: Value = Value::FALSE;
pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = 1_048_576;
pub(crate) const MAX_ARRAY_MATERIALIZE_LEN: u64 = 1_048_576;
const DATAVIEW_RECEIVER_ERROR: &str = "DataView method called on non-DataView";
const JSON_DEPTH_ERROR: &str = "Maximum call stack size exceeded";

pub(crate) fn err(kind: ErrorKind, message: &str) -> JsError {
    JsError::new(kind, message)
}

pub(crate) fn check_json_depth(depth: usize) -> R<()> {
    if depth > crate::builtins::json_codec::MAX_JSON_DEPTH {
        return Err(err(ErrorKind::RangeError, JSON_DEPTH_ERROR));
    }
    Ok(())
}

pub(crate) fn arg(args: &[Value], index: usize) -> Value {
    args.get(index).copied().unwrap_or(Value::UNDEFINED)
}

pub(crate) fn to_bool(vm: &Vm, value: Value) -> bool {
    ops::to_boolean(vm, value)
}

pub(crate) fn to_num(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    convert::to_number(vm, host, value)
}

pub(crate) fn to_i32(vm: &mut Vm, host: Host<'_>, value: Value) -> R<i32> {
    if let Some(int) = value.as_i32() {
        return Ok(int);
    }
    let number = convert::to_number(vm, host, value)?;
    Ok(number_ops::to_int32(number))
}

fn arg_i32(vm: &mut Vm, host: Host<'_>, value: Value) -> R<i32> {
    match value.as_i32() {
        Some(int) => Ok(int),
        None => to_i32(vm, host, value),
    }
}

pub(crate) fn to_str(vm: &mut Vm, host: Host<'_>, value: Value) -> R<StringId> {
    let text = convert::to_string_value(vm, host, value)?;
    text.as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "string conversion failed"))
}

pub(crate) fn to_text(vm: &mut Vm, host: Host<'_>, value: Value) -> R<String> {
    let id = to_str(vm, host, value)?;
    Ok(vm.heap.strings.to_rust_string_lossy(id))
}

pub(crate) fn sval(vm: &mut Vm, text: &str) -> Value {
    let id = if text.is_ascii() {
        vm.heap.strings.intern_latin1(text.as_bytes())
    } else {
        vm.heap.strings.intern_str(text)
    };
    Value::from_string(id)
}

pub(crate) fn with_roots<T, F: FnOnce(&mut Vm) -> R<T>>(vm: &mut Vm, f: F) -> R<T> {
    let base = vm.enter_roots();
    let result = f(vm);
    vm.exit_roots(base);
    result
}

pub(crate) fn alloc_proto(vm: &mut Vm, proto: Option<ObjectId>) -> ObjectId {
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = proto;
    header.flags |= FLAG_IS_PROTO;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    vm.root_temp(Value::from_object(id));
    id
}

pub(crate) fn fresh_object(
    vm: &mut Vm,
    kind: ObjectKind,
    class: SlabClass,
    shape: ShapeId,
    proto: Option<ObjectId>,
) -> ObjectId {
    let mut header = ObjHeader::new(kind);
    header.shape = shape;
    header.proto = proto;
    vm.rooted_alloc_object(class, header)
}

pub(crate) fn set_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    value: Value,
) {
    meta::set_builtin_prop(vm, host, target, name, value);
}

pub(crate) fn method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
    func: NativeFnPtr,
) {
    meta::install_method(vm, host, target, name, func);
}

pub(crate) fn ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    func: NativeFnPtr,
    proto: Option<ObjectId>,
) -> Value {
    meta::install_ctor(vm, host, name, func, proto)
}

pub(crate) fn global_fn(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    meta::install_global_fn(vm, name, func)
}

pub(crate) fn array_id(vm: &Vm, value: Value) -> R<ObjectId> {
    let id = value
        .as_object()
        .ok_or_else(|| err(ErrorKind::TypeError, "array method called on non-object"))?;
    if vm.heap.kind_of(id) != ObjectKind::Array {
        return Err(err(
            ErrorKind::TypeError,
            "array method called on non-array",
        ));
    }
    Ok(id)
}

pub(crate) fn array_len(vm: &Vm, id: ObjectId) -> u32 {
    vm.heap
        .elements_of(id)
        .map_or(0, |elements| vm.heap.elements.len(elements))
}

pub(crate) fn array_get(vm: &Vm, id: ObjectId, index: u32) -> Value {
    let Some(elements) = vm.heap.elements_of(id) else {
        return Value::UNDEFINED;
    };
    match vm.heap.elements.get_elem(elements, index) {
        Some(value) if !value.is_empty() => value,
        _ => Value::UNDEFINED,
    }
}

pub(crate) fn ensure_elements(vm: &mut Vm, id: ObjectId) -> Option<ElementsId> {
    if let Some(elements) = vm.heap.own_elements(id) {
        return Some(elements);
    }
    let elements = vm.heap.alloc_elements(ElementsKind::Empty);
    let mut header = vm.heap.header(id);
    header.elements = Some(elements);
    vm.heap.set_header(id, &header);
    Some(elements)
}

fn elements_from_values(values: &[Value]) -> ElementsKind {
    if values.is_empty() {
        return ElementsKind::Empty;
    }
    if values.iter().all(|value| value.is_i32()) {
        let data = values
            .iter()
            .map(|value| value.as_i32_unchecked())
            .collect();
        return ElementsKind::PackedI32(data);
    }
    if values.iter().all(|value| value.is_number()) {
        let data = values
            .iter()
            .map(|value| value.as_f64().unwrap_or(f64::NAN))
            .collect();
        return ElementsKind::PackedF64(data);
    }
    ElementsKind::PackedValues(values.to_vec())
}

pub(crate) fn elements_from_owned(values: Vec<Value>) -> ElementsKind {
    if values.is_empty() {
        return ElementsKind::Empty;
    }
    if values.iter().all(|value| value.is_i32()) {
        let data = values
            .iter()
            .map(|value| value.as_i32_unchecked())
            .collect();
        return ElementsKind::PackedI32(data);
    }
    if values.iter().all(|value| value.is_number()) {
        let data = values
            .iter()
            .map(|value| value.as_f64().unwrap_or(f64::NAN))
            .collect();
        return ElementsKind::PackedF64(data);
    }
    ElementsKind::PackedValues(values)
}

pub(crate) fn set_array_values(vm: &mut Vm, id: ObjectId, values: &[Value]) {
    let new_id = vm.heap.alloc_elements(elements_from_values(values));
    let mut header = vm.heap.header(id);
    if header.flags & crate::heap::FLAG_SHARED_ELEMENTS == 0
        && let Some(old) = header.elements
    {
        vm.heap.elements.free_owner(old);
    }
    header.elements = Some(new_id);
    header.flags &= !crate::heap::FLAG_SHARED_ELEMENTS;
    header.payload = 0;
    vm.heap.set_header(id, &header);
}

/// Appends a heap string's UTF-16 code units as UTF-8 without intermediate allocations.
pub(crate) fn append_string_utf8(strings: &StringArena, id: StringId, out: &mut String) {
    if id.0 == 0 {
        return;
    }
    if !id.is_gc_managed() {
        if id.0 <= 128 {
            out.push((id.0 - 1) as u8 as char);
        }
        return;
    }
    match strings.get(id).map(|data| &data.kind) {
        Some(StringKind::Latin1(bytes)) => out.extend(bytes.iter().map(|&byte| char::from(byte))),
        Some(StringKind::Utf16(units)) => {
            let decoded = char::decode_utf16(units.iter().copied());
            out.extend(decoded.map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)));
        }
        _ => {
            let decoded = char::decode_utf16(strings.code_units(id));
            out.extend(decoded.map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER)));
        }
    }
}

fn string_code_unit_at(strings: &StringArena, mut id: StringId, mut idx: u32) -> Option<u16> {
    loop {
        if id.0 == 0 {
            return None;
        }
        if !id.is_gc_managed() {
            return (idx == 0 && id.0 <= 128).then_some((id.0 - 1) as u16);
        }
        match &strings.get(id)?.kind {
            StringKind::Ascii(text) => return text.as_bytes().get(idx as usize).map(|&b| b as u16),
            StringKind::Latin1(bytes) => return bytes.get(idx as usize).map(|&b| u16::from(b)),
            StringKind::Utf16(units) => return units.get(idx as usize).copied(),
            StringKind::Slice { parent, start, len } => {
                if idx >= *len {
                    return None;
                }
                idx += *start;
                id = *parent;
            }
            StringKind::Rope { left, right, .. } => {
                let left_len = strings.len(*left);
                if idx < left_len {
                    id = *left;
                } else {
                    idx -= left_len;
                    id = *right;
                }
            }
        }
    }
}

/// Resolves a DataView receiver to its backing ArrayBuffer object id.
pub(crate) fn dataview_buffer(vm: &Vm, this: Value) -> R<ObjectId> {
    let non_view = || err(ErrorKind::TypeError, DATAVIEW_RECEIVER_ERROR);
    let id = this
        .as_object()
        .filter(|&id| vm.heap.kind_of(id) == ObjectKind::TypedArray)
        .ok_or_else(non_view)?;
    let header = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32).copied() else {
        return Err(err(ErrorKind::TypeError, "invalid DataView"));
    };
    if view.kind != TYPED_DATA_VIEW {
        return Err(non_view());
    }
    view.buffer
        .ok_or_else(|| err(ErrorKind::TypeError, "DataView has no buffer"))
}

/// Converts a DataView byte offset argument to an index.
pub(crate) fn dataview_offset(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<usize> {
    if let Some(int) = arg(args, 0).as_i32() {
        if int < 0 {
            return Err(err(ErrorKind::RangeError, "invalid DataView offset"));
        }
        return Ok(int as usize);
    }
    let offset = to_num(vm, host, arg(args, 0))?;
    if !offset.is_finite() || offset < 0.0 || offset.fract() != 0.0 {
        return Err(err(ErrorKind::RangeError, "invalid DataView offset"));
    }
    Ok(offset as usize)
}

pub(crate) fn make_array_owned_proto(
    vm: &mut Vm,
    values: Vec<Value>,
    proto: Option<ObjectId>,
) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in &values {
            vm.root_temp(value);
        }
        let elements = vm.heap.alloc_elements(elements_from_owned(values));
        Ok(new_dense_array(vm, proto, elements))
    })
}

pub(crate) fn make_array_owned(vm: &mut Vm, values: Vec<Value>) -> R<Value> {
    make_array_owned_proto(vm, values, vm.intrinsics.array_proto)
}

pub(crate) fn make_array(vm: &mut Vm, values: &[Value]) -> R<Value> {
    make_array_owned(vm, values.to_vec())
}

pub(crate) fn array_with_len_proto(vm: &mut Vm, len: u32, proto: Option<ObjectId>) -> Value {
    let kind = if len == 0 {
        ElementsKind::Empty
    } else if len > MAX_DENSE_ARRAY_LEN {
        ElementsKind::Sparse(SparseElements::with_len(len))
    } else {
        ElementsKind::PackedValues(vec![Value::EMPTY; len as usize])
    };
    let elements = vm.heap.alloc_elements(kind);
    new_dense_array(vm, proto, elements)
}

pub(crate) fn array_with_len(vm: &mut Vm, len: u32) -> R<Value> {
    Ok(array_with_len_proto(vm, len, vm.intrinsics.array_proto))
}

/// Builds a dense array with its final prototype and elements in one header write.
/// Callers must already keep `proto` and any GC values inside `elements` rooted.
#[inline(always)]
fn new_dense_array(vm: &mut Vm, proto: Option<ObjectId>, elements: ElementsId) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Array);
    header.shape = ShapeId::DENSE_ARRAY;
    header.proto = proto;
    header.elements = Some(elements);
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

pub(crate) fn normalize_index(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    len: u32,
    default: u32,
) -> R<u32> {
    if value.is_undefined() {
        return Ok(default);
    }
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
    };
    if number.is_nan() {
        return Ok(0);
    }
    let mut index = number.trunc() as i64;
    if index < 0 {
        index += i64::from(len);
    }
    Ok(index.clamp(0, i64::from(len)) as u32)
}

fn bigint_to_f64(vm: &Vm, value: Value) -> Option<f64> {
    value
        .as_bigint()
        .and_then(|id| vm.heap.bigint(id))
        .map(bigint_ops::to_f64)
}

fn object_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    if source.is_object() {
        return Ok(source);
    }
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        Ok(Value::from_object(id))
    })
}

fn object_create(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let proto_value = arg(args, 0);
    let proto = if proto_value.is_null() {
        None
    } else {
        Some(
            proto_value
                .as_object()
                .ok_or_else(|| err(ErrorKind::TypeError, "prototype must be an object or null"))?,
        )
    };
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            proto,
        );
        Ok(Value::from_object(id))
    })
}

fn object_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let keys = crate::vm::own_enumerable_keys(vm, host, arg(args, 0))?;
    make_array_owned(vm, keys)
}

fn object_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = arg(args, 0);
    if !target.is_object() {
        return Err(err(
            ErrorKind::TypeError,
            "Object.assign target must be an object",
        ));
    }
    with_roots(vm, |vm| {
        for &source in args.iter().skip(1) {
            if source.is_nullish() {
                continue;
            }
            let keys = crate::vm::own_enumerable_keys(vm, host, source)?;
            for key in keys {
                vm.root_temp(key);
                let value = crate::vm::get_element(vm, host, source, key)?;
                vm.root_temp(value);
                let atom = ops::value_to_atom(vm, host, key)?;
                set_property(vm, host, target, atom, value, false)?;
            }
        }
        Ok(target)
    })
}

fn has_own_property(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let key = arg(args, 0);
    let atom = ops::value_to_atom(vm, host, key)?;
    let Some(id) = this.as_object() else {
        return Ok(FALSE);
    };
    let header = vm.heap.header(id);
    if let Some(index) = key.as_i32()
        && header.kind != ObjectKind::TypedArray
        && let Ok(index) = u32::try_from(index)
        && let Some(elements) = header.elements
        && let Some(value) = vm.heap.elements.get_elem(elements, index)
    {
        return Ok(if value.is_empty() { FALSE } else { TRUE });
    }
    let own = if header.shape == ShapeId::DICT {
        vm.heap
            .dicts
            .get_raw(header.aux)
            .is_some_and(|dict| dict.contains_key(atom))
    } else {
        vm.heap.shapes.lookup(header.shape, atom).is_some()
    };
    Ok(if own { TRUE } else { FALSE })
}

fn object_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let text = if let Some(id) = this.as_object() {
        match vm.heap.header(id).kind {
            ObjectKind::Array => "[object Array]",
            ObjectKind::Closure | ObjectKind::NativeFn | ObjectKind::BoundFn => "[object Function]",
            _ => "[object Object]",
        }
    } else if this.is_string() {
        "[object String]"
    } else if this.is_number() {
        "[object Number]"
    } else if this.is_bool() {
        "[object Boolean]"
    } else {
        "[object Object]"
    };
    Ok(sval(vm, text))
}

fn function_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(
        ErrorKind::TypeError,
        "Function constructor is not supported",
    ))
}

fn function_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this_arg = arg(args, 0);
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    vm.call_value(this, this_arg, rest, host)
}

fn function_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let this_arg = arg(args, 0);
    let array = arg(args, 1);
    let mut collected = Vec::new();
    if let Some(id) = array.as_object() {
        let length = array_len(vm, id);
        for index in 0..length {
            collected.push(array_get(vm, id, index));
        }
    }
    vm.call_value(this, this_arg, &collected, host)
}

fn boolean_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    Ok(if to_bool(vm, arg(args, 0)) {
        TRUE
    } else {
        FALSE
    })
}

fn number_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.is_empty() {
        return Ok(Value::from_i32(0));
    }
    let source = args[0];
    if source.is_number() {
        return Ok(source);
    }
    if source.is_bigint() {
        let number = bigint_to_f64(vm, source).unwrap_or(f64::NAN);
        return Ok(Value::from_number(number));
    }
    Ok(Value::from_number(to_num(vm, host, source)?))
}

fn is_nan(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    Ok(if to_num(vm, host, arg(args, 0))?.is_nan() {
        TRUE
    } else {
        FALSE
    })
}

fn is_finite(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    Ok(if to_num(vm, host, arg(args, 0))?.is_finite() {
        TRUE
    } else {
        FALSE
    })
}

fn parse_int(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let text = to_text(vm, host, arg(args, 0))?;
    let radix = if args.len() > 1 {
        let n = to_num(vm, host, args[1])?;
        if n.is_nan() { 0 } else { n.trunc() as i32 }
    } else {
        0
    };
    Ok(Value::from_number(number_ops::parse_int(&text, radix)))
}

fn parse_float(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text = to_text(vm, host, arg(args, 0))?;
    Ok(Value::from_number(number_ops::parse_float(&text)))
}

fn bigint_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    if source.is_bigint() {
        return Ok(source);
    }
    let big = if source.is_number() {
        let number = to_num(vm, host, source)?;
        if !number.is_finite() || number.fract() != 0.0 {
            return Err(err(
                ErrorKind::RangeError,
                &format!(
                    "The number {} cannot be converted to a BigInt because it is not an integer",
                    number_ops::number_to_string(number, 10)
                ),
            ));
        }
        if (-9_007_199_254_740_992.0..=9_007_199_254_740_992.0).contains(&number) {
            BigInt::from(number as i64)
        } else {
            BigInt::parse_bytes(format!("{:.0}", number).as_bytes(), 10).unwrap_or_default()
        }
    } else if source.is_string() {
        let text = to_text(vm, host, source)?;
        bigint_ops::from_str_ecma(&text).ok_or_else(|| {
            err(
                ErrorKind::SyntaxError,
                &format!("Cannot convert {text} to a BigInt"),
            )
        })?
    } else if source.is_bool() {
        BigInt::from(if to_bool(vm, source) { 1 } else { 0 })
    } else {
        return Err(err(ErrorKind::TypeError, "cannot convert value to BigInt"));
    };
    let id = vm.heap.alloc_bigint(big);
    Ok(Value::from_bigint(id))
}

fn string_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.is_empty() {
        return Ok(Value::from_string(StringId::EMPTY));
    }
    if let Some(symbol) = args[0].as_symbol() {
        return symbol::descriptive_string(vm, symbol);
    }
    Ok(Value::from_string(to_str(vm, host, args[0])?))
}

fn char_code_unit(vm: &mut Vm, host: Host<'_>, value: Value) -> R<u16> {
    if let Some(int) = value.as_i32() {
        return Ok((int as u32 & 0xFFFF) as u16);
    }
    let number = to_num(vm, host, value)?;
    Ok(if number.is_finite() {
        (number.trunc() as i64).rem_euclid(65_536) as u16
    } else {
        0
    })
}

fn string_from_char_code(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let mut units = smallvec::SmallVec::<[u16; 8]>::with_capacity(args.len());
    for &value in args {
        units.push(char_code_unit(vm, host, value)?);
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}

fn string_char_code_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Ok(Value::from_f64(f64::NAN));
    };
    let index = if let Some(int) = arg(args, 0).as_i32() {
        if int < 0 {
            return Ok(Value::from_f64(f64::NAN));
        }
        int as u32
    } else {
        let number = to_num(vm, host, arg(args, 0))?;
        if !number.is_finite() || number < 0.0 {
            return Ok(Value::from_f64(f64::NAN));
        }
        number.trunc() as u32
    };
    match string_code_unit_at(&vm.heap.strings, id, index) {
        Some(unit) => Ok(Value::from_i32(i32::from(unit))),
        None => Ok(Value::from_f64(f64::NAN)),
    }
}

fn string_slice(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Ok(Value::from_string(StringId::EMPTY));
    };
    let length = vm.heap.strings.len(id);
    let start = normalize_index(vm, host, arg(args, 0), length, 0)? as i64;
    let end = normalize_index(vm, host, arg(args, 1), length, length)? as i64;
    let id = string_ops::slice(&mut vm.heap, id, start, Some(end));
    Ok(Value::from_string(id))
}

fn string_index_of(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Ok(Value::from_i32(-1));
    };
    let search = to_str(vm, host, arg(args, 0))?;
    let pos = if args.len() > 1 {
        let n = to_num(vm, host, args[1])?;
        if n.is_nan() { 0 } else { n.trunc() as i64 }
    } else {
        0
    };
    let found = string_ops::index_of(&mut vm.heap, id, search, pos);
    Ok(Value::from_i32(found.map_or(-1, |index| index as i32)))
}

fn string_split(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_string() else {
        return Err(err(
            ErrorKind::TypeError,
            "String.prototype.split called on non-string",
        ));
    };
    let separator = arg(args, 0);
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(separator);
        if separator.is_undefined() {
            return make_array(vm, &[this]);
        }
        let separator_id = to_str(vm, host, separator)?;
        let units = vm.heap.strings.code_units(id);
        let sep = vm.heap.strings.code_units(separator_id);
        let mut parts: Vec<Value> = Vec::new();
        if sep.is_empty() {
            for &unit in &units {
                let piece = vm.heap.strings.intern_utf16(&[unit]);
                let value = Value::from_string(piece);
                vm.root_temp(value);
                parts.push(value);
            }
            return make_array_owned(vm, parts);
        }
        let mut start = 0usize;
        let mut index = 0usize;
        while index + sep.len() <= units.len() {
            if units[index..index + sep.len()] == sep[..] {
                let piece = vm.heap.strings.intern_utf16(&units[start..index]);
                let value = Value::from_string(piece);
                vm.root_temp(value);
                parts.push(value);
                index += sep.len();
                start = index;
            } else {
                index += 1;
            }
        }
        let piece = vm.heap.strings.intern_utf16(&units[start..]);
        let value = Value::from_string(piece);
        vm.root_temp(value);
        parts.push(value);
        make_array_owned(vm, parts)
    })
}

macro_rules! math_unary_fn {
    ($name:ident, $method:ident) => {
        fn $name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> R<Value> {
            let value = to_num(vm, host, arg(args, 0))?;
            Ok(Value::from_number(f64::$method(value)))
        }
    };
}

math_unary_fn!(math_floor, floor);
math_unary_fn!(math_ceil, ceil);
math_unary_fn!(math_abs, abs);
math_unary_fn!(math_sqrt, sqrt);
math_unary_fn!(math_sin, sin);
math_unary_fn!(math_cos, cos);
math_unary_fn!(math_round, round);

fn math_pow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let base = to_num(vm, host, arg(args, 0))?;
    let exponent = to_num(vm, host, arg(args, 1))?;
    Ok(Value::from_number(math_ops::pow(base, exponent)))
}

fn math_minmax(vm: &mut Vm, host: Host<'_>, args: &[Value], min: bool) -> R<Value> {
    let mut result = if min {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };
    for &value in args {
        let number = to_num(vm, host, value)?;
        if number.is_nan() {
            return Ok(Value::from_f64(f64::NAN));
        }
        result = if min {
            result.min(number)
        } else {
            result.max(number)
        };
    }
    Ok(Value::from_number(result))
}

fn math_min(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    math_minmax(vm, host, args, true)
}

fn math_max(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    math_minmax(vm, host, args, false)
}

fn math_imul(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let a = arg_i32(vm, host, arg(args, 0))?;
    let b = arg_i32(vm, host, arg(args, 1))?;
    Ok(Value::from_i32(a.wrapping_mul(b)))
}

fn math_clz32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg_i32(vm, host, arg(args, 0))? as u32;
    Ok(Value::from_i32(value.leading_zeros() as i32))
}

/// Installs builtins and normalizes own `name`/`length` metadata on natives.
pub fn install_bootstrap_realm(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<Intrinsics, JsError> {
    let _scope = meta::InstallScope::enter();
    let intrinsics = install::install_bootstrap_realm(vm, host)?;
    meta::normalize_native_metadata(vm, host);
    Ok(intrinsics)
}

use install::{
    error_ctor, eval_error_ctor, range_error_ctor, reference_error_ctor, syntax_error_ctor,
    type_error_ctor, uri_error_ctor,
};
