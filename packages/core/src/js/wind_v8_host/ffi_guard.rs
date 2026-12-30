// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! FFI panic-unwind boundary and realm poisoning guards (SEC-9-05, SEC-10-02).

use std::panic::{AssertUnwindSafe, catch_unwind};

use wasm_bindgen::JsValue;

use super::error::RuntimeError;
use super::handles::{SharedRef, discard_parked_vm};
use crate::js::wind_bridge::security::RealmState;

/// Marks `shared` as poisoned and drops any parked VM without risking a double-panic.
pub(crate) fn poison_realm(shared: &SharedRef) {
    if let Ok(mut state) = shared.try_borrow_mut() {
        state.state = RealmState::Poisoned;
    }
    discard_parked_vm(shared);
}

/// Rejects entry into a disposed or poisoned realm before taking a VM lease.
pub(crate) fn ensure_realm_active(shared: &SharedRef) -> Result<(), RuntimeError> {
    let Ok(state) = shared.try_borrow() else {
        return Err(RuntimeError::busy());
    };
    match state.state {
        RealmState::Active => Ok(()),
        RealmState::Disposed => Err(RuntimeError::disposed()),
        RealmState::Poisoned => Err(RuntimeError::poisoned()),
    }
}

/// Builds a sanitized JS error value for a caught Rust panic at an FFI boundary.
pub(crate) fn panic_error_js() -> JsValue {
    js_sys::Error::new("InternalError: internal engine panic").into()
}

/// Runs a fallible FFI callback inside `catch_unwind`, poisoning `shared` on panic.
pub(crate) fn catch_ffi_result<F>(shared: Option<&SharedRef>, f: F) -> Result<JsValue, JsValue>
where
    F: FnOnce() -> Result<JsValue, JsValue>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(_) => {
            if let Some(shared) = shared {
                poison_realm(shared);
            }
            Err(panic_error_js())
        }
    }
}

/// Runs a non-Result FFI callback inside `catch_unwind`, returning `fallback` on panic.
pub(crate) fn catch_ffi_value<T, F>(shared: Option<&SharedRef>, fallback: T, f: F) -> T
where
    F: FnOnce() -> T,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(value) => value,
        Err(_) => {
            if let Some(shared) = shared {
                poison_realm(shared);
            }
            fallback
        }
    }
}
