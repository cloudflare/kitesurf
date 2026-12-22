// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Imports of the JavaScript in scripts/bridge-glue.mjs, which does in one call what would need
//! several through wasm-bindgen's own imports.

use js_sys::WeakMap;
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

/// Maps an object to the number that the bridge keeps for it.
pub(super) type ObjectIds = WeakMap<JsValue, JsValue>;

#[wasm_bindgen]
extern "C" {
    // FFI: these functions are in the private scope of the glue module and use methods that it
    // captures before page code runs.
    fn __ks_bridge_id(map: &JsValue, value: &JsValue) -> f64;
    fn __ks_bridge_classify(
        proxies: &JsValue,
        intrinsics: &JsValue,
        handles: &JsValue,
        value: &JsValue,
    ) -> f64;
}

#[derive(Clone, Copy)]
pub(super) enum V8Kind {
    Undefined,
    Null,
    Bool(bool),
    Number,
    Text,
    Symbol,
    BigInt,
    Object,
    Function,
    /// A Proxy that stands for a Wind object.
    Proxy(u32),
    /// A position in `V8Classes`.
    Intrinsic(u32),
    /// A page object with a handle.
    Handle(u32),
}

pub(super) fn classify(
    proxies: &ObjectIds,
    intrinsics: &ObjectIds,
    handles: &ObjectIds,
    value: &JsValue,
) -> V8Kind {
    // The kind is in the upper half and the number of the object in the lower half.
    let packed = __ks_bridge_classify(proxies, intrinsics, handles, value) as u64;
    let id = packed as u32;
    match packed >> 32 {
        10 => V8Kind::Proxy(id),
        11 => V8Kind::Intrinsic(id),
        12 => V8Kind::Handle(id),
        _ => match id {
            0 => V8Kind::Undefined,
            1 => V8Kind::Null,
            2 => V8Kind::Bool(false),
            3 => V8Kind::Bool(true),
            4 => V8Kind::Number,
            5 => V8Kind::Text,
            6 => V8Kind::Symbol,
            7 => V8Kind::BigInt,
            9 => V8Kind::Function,
            _ => V8Kind::Object,
        },
    }
}

/// Returns the number of `value`, or `None` for an unknown object and for a primitive.
pub(super) fn object_id(map: &ObjectIds, value: &JsValue) -> Option<u32> {
    let id = __ks_bridge_id(map, value);
    (id >= 0.0).then_some(id as u32)
}
