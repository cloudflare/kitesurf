// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Imports of the JavaScript in scripts/bridge-glue.mjs, which does in one call what would need
//! several through wasm-bindgen's own imports.

use js_sys::{Array, Function, Reflect, WeakMap};
use wasm_bindgen::JsValue;
use wasm_bindgen::prelude::wasm_bindgen;

use crate::js::wind_bridge::HostPropInfo;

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
    #[wasm_bindgen(catch)]
    fn __ks_bridge_gopd(target: &JsValue, key: &JsValue) -> Result<JsValue, JsValue>;
    fn __ks_bridge_has_own(target: &JsValue, key: &JsValue) -> bool;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_get(
        target: &JsValue,
        key: &JsValue,
        receiver: &JsValue,
        has_receiver: bool,
        wants_flags: bool,
    ) -> Result<JsValue, JsValue>;
    fn __ks_bridge_read_flags() -> u32;
    fn __ks_bridge_runs_traps(target: &JsValue, inherited: bool) -> bool;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_call(
        method: &JsValue,
        receiver: &JsValue,
        count: u32,
        a: &JsValue,
        b: &JsValue,
        c: &JsValue,
    ) -> Result<JsValue, JsValue>;
    fn __ks_bridge_read_traps(
        targets: &JsValue,
        proxies: &JsValue,
        read_fast: &JsValue,
        read_slow: &JsValue,
        describe: &JsValue,
        remember: &JsValue,
    ) -> Array;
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

/// Tells if a look-up of a key can run a trap of the page, in the object or in what it
/// inherits.
pub(super) fn runs_traps(target: &JsValue, inherited: bool) -> bool {
    __ks_bridge_runs_traps(target, inherited)
}

/// Reads the own descriptor of `target`, propagating a Proxy trap exception.
pub(super) fn gopd(target: &JsValue, key: &JsValue) -> Result<JsValue, JsValue> {
    __ks_bridge_gopd(target, key)
}

/// Tells if `target` has an own property at `key`, conservatively for proxies.
pub(super) fn has_own(target: &JsValue, key: &JsValue) -> bool {
    __ks_bridge_has_own(target, key)
}

/// Reads a property. `receiver` is what a getter gets as `this`, if it is not `target`.
pub(super) fn get(
    target: &JsValue,
    key: &JsValue,
    receiver: Option<&JsValue>,
) -> Result<JsValue, JsValue> {
    let none = JsValue::UNDEFINED;
    let this = receiver.unwrap_or(&none);
    __ks_bridge_get(target, key, this, receiver.is_some(), false)
}

/// Reads a property and tells how `target` itself defines it.
pub(super) fn get_with_info(
    target: &JsValue,
    key: &JsValue,
    receiver: Option<&JsValue>,
) -> (Result<JsValue, JsValue>, HostPropInfo) {
    let none = JsValue::UNDEFINED;
    let this = receiver.unwrap_or(&none);
    let value = __ks_bridge_get(target, key, this, receiver.is_some(), true);
    let flags = __ks_bridge_read_flags();
    let has = |flag: u32| flags & flag != 0;
    let is_own_value = has(1) && !has(2);
    let info = HostPropInfo {
        ran_js: !is_own_value,
        leaseable: is_own_value,
        writable: has(4),
        enumerable: has(8),
        configurable: has(16),
        ..HostPropInfo::default()
    };
    (value, info)
}

pub(super) fn call(
    method: &Function,
    receiver: &JsValue,
    args: &[JsValue],
) -> Result<JsValue, JsValue> {
    if args.len() > 3 {
        return Reflect::apply(method, receiver, &args.iter().collect::<Array>());
    }
    let none = JsValue::UNDEFINED;
    let arg = |index: usize| args.get(index).unwrap_or(&none);
    let count = args.len() as u32;
    __ks_bridge_call(method, receiver, count, arg(0), arg(1), arg(2))
}

/// Returns the number of `value`, or `None` for an unknown object and for a primitive.
pub(super) fn object_id(map: &ObjectIds, value: &JsValue) -> Option<u32> {
    let id = __ks_bridge_id(map, value);
    (id >= 0.0).then_some(id as u32)
}

/// Builds the `get` and `getOwnPropertyDescriptor` traps that read by name number.
pub(super) fn read_traps(
    targets: &JsValue,
    proxies: &JsValue,
    read_fast: &JsValue,
    read_slow: &JsValue,
    describe: &JsValue,
    remember: &JsValue,
) -> Array {
    __ks_bridge_read_traps(targets, proxies, read_fast, read_slow, describe, remember)
}
