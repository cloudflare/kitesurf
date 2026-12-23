// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Converts a Wind call or constructor result or error into V8's own result or thrown value.

use wasm_bindgen::JsValue;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use super::convert::wind_to_v8_in;
use super::handles::SharedRef;

fn is_wind_error(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    if !vm.heap.is_live(id) || vm.heap.kind_of(id) == wind::heap::ObjectKind::Host {
        return false;
    }
    let protos = [
        vm.intrinsics.error_proto,
        vm.intrinsics.type_error_proto,
        vm.intrinsics.range_error_proto,
        vm.intrinsics.reference_error_proto,
        vm.intrinsics.syntax_error_proto,
        vm.intrinsics.eval_error_proto,
        vm.intrinsics.uri_error_proto,
    ];
    let mut current = Some(id);
    for _ in 0..64 {
        let Some(proto) = current else {
            return false;
        };
        if protos.contains(&Some(proto)) {
            return true;
        }
        current = vm.heap.proto_of(proto);
    }
    false
}

pub(super) fn result_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    outcome: Result<Value, JsError>,
) -> Result<JsValue, JsValue> {
    match outcome {
        Ok(value) => {
            shared.borrow_mut().clear_v8_errors();
            Ok(wind_to_v8_in(vm, host, shared, value, 0))
        }
        Err(error) => {
            // A thrown V8 object crosses as itself; Wind throws become fresh V8 errors.
            let thrown = wind::module::runtime::take_thrown_value(vm, &error);
            let rt = super::runtime::RuntimeError::from_js(&error, None, Some(shared));
            if rt.v8_error.is_none() && thrown.is_some_and(|value| !is_wind_error(vm, value)) {
                let value = thrown.unwrap_or(Value::UNDEFINED);
                return Err(wind_to_v8_in(vm, host, shared, value, 0));
            }
            Err(super::runtime::error_to_js(&rt))
        }
    }
}
