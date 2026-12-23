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
#[cfg(feature = "intl")]
pub mod intl;
pub mod json;
pub mod json_codec;
mod json_errors;
pub(crate) mod locale_number;
pub mod math;
pub mod math_ops;
mod meta;
pub mod number;
pub mod number_ops;
pub mod object;
pub(crate) mod prelude;
pub mod promise;
pub mod proxy;
pub mod reflect;
pub mod regexp;
pub mod regexp_cache;
pub mod sort;
pub mod string;
pub mod string_ops;
pub mod symbol;
#[cfg(feature = "temporal")]
pub mod temporal;
pub mod typed_array;
pub mod typed_array_ops;
pub mod uri;

use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass, SparseElements};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, ops};

pub(crate) use meta::FLAG_NON_CONSTRUCTIBLE;

pub(crate) type R<T> = Result<T, JsError>;
pub(crate) type Host<'a> = &'a mut dyn HostHooks<Vm>;
pub(crate) const TRUE: Value = Value::TRUE;
pub(crate) const FALSE: Value = Value::FALSE;
pub(crate) const MAX_DENSE_ARRAY_LEN: u32 = 1_048_576;
pub(crate) const MAX_ARRAY_MATERIALIZE_LEN: u64 = 1_048_576;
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

#[inline(always)]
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
    if let Some(elements) = vm.heap.elements_of(id) {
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
    if let Some(old) = header.elements {
        vm.heap.elements.free(old);
    }
    header.elements = Some(new_id);
    vm.heap.set_header(id, &header);
}

pub(crate) fn make_array_owned(vm: &mut Vm, values: Vec<Value>) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in &values {
            vm.root_temp(value);
        }
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        let elements = vm.heap.alloc_elements(elements_from_owned(values));
        let mut header = vm.heap.header(id);
        header.elements = Some(elements);
        vm.heap.set_header(id, &header);
        Ok(value)
    })
}

pub(crate) fn make_array(vm: &mut Vm, values: &[Value]) -> R<Value> {
    make_array_owned(vm, values.to_vec())
}

pub(crate) fn array_with_len(vm: &mut Vm, len: u32) -> R<Value> {
    with_roots(vm, |vm| {
        let id = fresh_object(
            vm,
            ObjectKind::Array,
            SlabClass::Class0,
            ShapeId::DENSE_ARRAY,
            vm.intrinsics.array_proto,
        );
        let value = Value::from_object(id);
        vm.root_temp(value);
        let kind = if len == 0 {
            ElementsKind::Empty
        } else if len > MAX_DENSE_ARRAY_LEN {
            ElementsKind::Sparse(SparseElements::with_len(len))
        } else {
            ElementsKind::PackedValues(vec![Value::EMPTY; len as usize])
        };
        let elements = vm.heap.alloc_elements(kind);
        let mut header = vm.heap.header(id);
        header.elements = Some(elements);
        vm.heap.set_header(id, &header);
        Ok(value)
    })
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
