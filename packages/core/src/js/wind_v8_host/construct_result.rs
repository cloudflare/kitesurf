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
use super::roots::VmRootScope;
use super::runtime::RuntimeError;

/// Takes the thrown value behind a Wind error before a recorded V8 error, and drops recorded
/// V8 errors that Wind code caught. A V8 error that propagates uncaught crosses as itself.
pub(super) fn wind_error_to_runtime(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    error: &JsError,
    source: Option<(&str, &str)>,
) -> RuntimeError {
    let thrown = wind::module::runtime::take_thrown_value(vm, error);
    let Some(value) = thrown else {
        // No thrown value crossed, so an exact recorded V8 error is still the original object.
        return RuntimeError::from_js(error, source, Some(shared));
    };
    // Recorded V8 errors are only a fallback for a missing thrown value, so any left are stale.
    shared.borrow_mut().clear_v8_errors();
    let mut rt = RuntimeError::from_js(error, source, None);
    let mut scope = VmRootScope::enter(vm);
    scope.root(value);
    let converted = wind_to_v8_in(scope.vm(), host, shared, value, 0);
    rt.v8_error = Some(converted);
    rt
}

pub(super) fn result_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    outcome: Result<Value, JsError>,
) -> Result<JsValue, JsValue> {
    match outcome {
        Ok(value) => {
            let mut scope = VmRootScope::enter(vm);
            scope.root(value);
            shared.borrow_mut().clear_v8_errors();
            Ok(wind_to_v8_in(scope.vm(), host, shared, value, 0))
        }
        Err(error) => {
            let rt = wind_error_to_runtime(vm, host, shared, &error, None);
            Err(super::runtime::error_to_js(&rt))
        }
    }
}
