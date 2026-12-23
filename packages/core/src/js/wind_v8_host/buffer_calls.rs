// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Delegates external TypedArray, ArrayBuffer, SharedArrayBuffer, and DataView methods to V8.

use wasm_bindgen::JsValue;
use wind::error::{ErrorKind, JsError};
use wind::host::{BufferViewSpec, HostHandle};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::backend::{ArmV8Ran, enter_crossing, js_error_from_v8, v8_error_to_wind};
use super::buffers::BinaryIntrinsics;
use super::convert::{v8_to_wind, wind_to_v8};
use super::handles::SharedRef;

fn type_error(message: &str) -> JsError {
    JsError::new(ErrorKind::TypeError, message)
}

fn resolve_view(
    vm: &mut Vm,
    shared: &SharedRef,
    intrinsics: &BinaryIntrinsics,
    spec: &BufferViewSpec,
    buffer: &JsValue,
) -> Result<JsValue, JsError> {
    let Some(oid) = ObjectId::from_raw(spec.wind_id) else {
        return Err(type_error("invalid view identity"));
    };
    if let Some(handle) = wind::builtins::typed_array::view::external_view_handle(vm, oid) {
        let existing = shared.borrow().lookup(handle.raw());
        if let Some(value) = existing {
            let raw = shared.borrow_mut().intern(&value);
            shared.borrow_mut().binary.binary_by_v8.insert(raw, oid);
            return Ok(value);
        }
    }
    let ctor = if spec.kind == u8::MAX {
        intrinsics.dv_ctor.clone()
    } else {
        intrinsics
            .typed_ctors
            .get(spec.kind as usize)
            .and_then(|ctor| ctor.clone())
            .ok_or_else(|| type_error("invalid TypedArray kind"))?
    };
    let args = if spec.tracking {
        intrinsics
            .args(&[
                buffer.clone(),
                JsValue::from_f64(f64::from(spec.byte_offset)),
            ])
            .ok_or_else(|| type_error("could not build view arguments"))?
    } else {
        intrinsics
            .args(&[
                buffer.clone(),
                JsValue::from_f64(f64::from(spec.byte_offset)),
                JsValue::from_f64(f64::from(spec.length)),
            ])
            .ok_or_else(|| type_error("could not build view arguments"))?
    };
    let value = intrinsics
        .construct(&ctor, &args)
        .map_err(|error| js_error_from_v8(&error))?;
    let raw = shared.borrow_mut().intern(&value);
    shared.borrow_mut().binary.binary_by_v8.insert(raw, oid);
    wind::builtins::typed_array::view::record_external_view(vm, oid, HostHandle::new(raw));
    Ok(value)
}

/// Runs a captured V8 buffer/view method for an external buffer.
pub(crate) fn host_buffer_op(
    vm: &mut Vm,
    shared: &SharedRef,
    handle: HostHandle,
    view: Option<BufferViewSpec>,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, JsError>> {
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let _arm = ArmV8Ran;
    let buffer = match shared.borrow().lookup(handle.raw()) {
        Some(value) => value,
        None => return Some(Err(type_error("missing host buffer"))),
    };
    let mut converted_args = Vec::with_capacity(args.len());
    for &arg in args {
        converted_args.push(wind_to_v8(vm, shared, arg));
    }
    let Some(args_js) = intrinsics.args(&converted_args) else {
        return Some(Err(type_error("could not build buffer call arguments")));
    };
    let (this, method_fn) = match view {
        Some(spec) => {
            let Some(method_fn) = intrinsics.typed_methods.get(method).cloned() else {
                return Some(Err(type_error("buffer method is not callable")));
            };
            let this = match resolve_view(vm, shared, &intrinsics, &spec, &buffer) {
                Ok(this) => this,
                Err(error) => return Some(Err(error)),
            };
            (this, method_fn)
        }
        None => {
            let table = if intrinsics.is_shared_buffer(&buffer).unwrap_or(false) {
                &intrinsics.sab_methods
            } else {
                &intrinsics.ab_methods
            };
            let Some(method_fn) = table.get(method).cloned() else {
                return Some(Err(type_error("buffer method is not callable")));
            };
            (buffer, method_fn)
        }
    };
    let outcome = {
        let _swap = match enter_crossing(vm, shared) {
            Ok(swap) => swap,
            Err(error) => return Some(Err(error)),
        };
        intrinsics.apply(&method_fn, &this, &args_js)
    };
    match outcome {
        Ok(value) => Some(Ok(v8_to_wind(vm, shared, &value))),
        Err(error) => Some(Err(v8_error_to_wind(vm, shared, &error))),
    }
}
