// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Imports of the JavaScript in scripts/bridge-glue.mjs, which does in one call what would need
//! several through wasm-bindgen's own imports.

use js_sys::{Array, Function, Reflect, WeakMap};
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};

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
    fn __ks_set_fastpath_roots(element_proto: &JsValue, document: &JsValue);
    fn __ks_bridge_is_shadowed(target: &JsValue, key: &JsValue) -> bool;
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
    fn __ks_bridge_args0() -> JsValue;
    fn __ks_bridge_args1(a: &JsValue) -> JsValue;
    fn __ks_bridge_args2(a: &JsValue, b: &JsValue) -> JsValue;
    fn __ks_bridge_args3(a: &JsValue, b: &JsValue, c: &JsValue) -> JsValue;
    fn __ks_bridge_args_define(array: &JsValue, index: u32, value: &JsValue) -> bool;
    fn __ks_bridge_buffer_options(max_byte_length: f64) -> JsValue;
    fn __ks_bridge_mark_proxy(proxy: &JsValue);
    fn __ks_bridge_new_symbol(description: &JsValue) -> JsValue;
    fn __ks_bridge_symbol_description(symbol: &JsValue) -> JsValue;
    fn __ks_bridge_new_weak_ref(value: &JsValue) -> JsValue;
    fn __ks_bridge_deref(weak: &JsValue) -> JsValue;
    fn __ks_bridge_match_all_symbol() -> JsValue;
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

/// Stores the baseline prototype root and document object for the shadow walk.
pub(super) fn set_fastpath_roots(element_proto: &JsValue, document: &JsValue) {
    __ks_set_fastpath_roots(element_proto, document)
}

/// Tells if `target` shadows `key` below the baseline root, conservatively.
pub(super) fn is_shadowed(target: &JsValue, key: &JsValue) -> bool {
    __ks_bridge_is_shadowed(target, key)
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

/// Returns an empty argument array built as an array literal.
pub(super) fn args0() -> JsValue {
    __ks_bridge_args0()
}

/// Returns a one-element argument array built as an array literal.
pub(super) fn args1(a: &JsValue) -> JsValue {
    __ks_bridge_args1(a)
}

/// Returns a two-element argument array built as an array literal.
pub(super) fn args2(a: &JsValue, b: &JsValue) -> JsValue {
    __ks_bridge_args2(a, b)
}

/// Returns a three-element argument array built as an array literal.
pub(super) fn args3(a: &JsValue, b: &JsValue, c: &JsValue) -> JsValue {
    __ks_bridge_args3(a, b, c)
}

/// Defines an own indexed data property on an argument array without running setters.
pub(super) fn args_define(array: &JsValue, index: u32, value: &JsValue) -> bool {
    __ks_bridge_args_define(array, index, value)
}

/// Returns the options object for a resizable buffer as an object literal.
pub(super) fn buffer_options(max_byte_length: u32) -> JsValue {
    __ks_bridge_buffer_options(f64::from(max_byte_length))
}

/// Marks a bridge proxy so trap look-ups do not cache `in` through it.
pub(super) fn mark_proxy(proxy: &JsValue) {
    __ks_bridge_mark_proxy(proxy);
}

/// Creates a V8 symbol with the captured constructor.
pub(super) fn new_symbol(description: &JsValue) -> JsValue {
    __ks_bridge_new_symbol(description)
}

/// Reads the description of a V8 symbol with the captured getter.
pub(super) fn symbol_description(symbol: &JsValue) -> JsValue {
    __ks_bridge_symbol_description(symbol)
}

/// Returns the captured `Symbol.matchAll` symbol.
pub(super) fn match_all_symbol() -> JsValue {
    __ks_bridge_match_all_symbol()
}

/// Creates a V8 WeakRef with the captured constructor.
pub(super) fn new_weak_ref(value: &JsValue) -> js_sys::WeakRef<JsValue> {
    __ks_bridge_new_weak_ref(value).unchecked_into()
}

/// Derefs a V8 WeakRef with the captured method, never the page's prototype.
pub(super) fn deref(weak: &js_sys::WeakRef<JsValue>) -> Option<JsValue> {
    let value = __ks_bridge_deref(weak.unchecked_ref());
    (!value.is_undefined()).then_some(value)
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
