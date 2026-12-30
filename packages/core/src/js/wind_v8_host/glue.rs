// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Imports of the JavaScript in scripts/bridge-glue.mjs, which does in one call what would need
//! several through wasm-bindgen's own imports.

use js_sys::{Array, Function, Object, Reflect};
use wasm_bindgen::prelude::wasm_bindgen;
use wasm_bindgen::{JsCast, JsValue};

use crate::js::wind_bridge::HostPropInfo;

/// Primordial-captured WeakMap wrapper preventing uncaptured `WeakMap.prototype` calls.
pub(super) struct ObjectIds(JsValue);

impl ObjectIds {
    pub(super) fn new() -> Self {
        Self(__ks_bridge_wm_new())
    }

    pub(super) fn from_raw(value: JsValue) -> Self {
        Self(value)
    }

    pub(super) fn as_js(&self) -> &JsValue {
        &self.0
    }

    pub(super) fn get_value(&self, key: &JsValue) -> JsValue {
        __ks_bridge_wm_get(&self.0, key)
    }

    pub(super) fn set_id(&self, key: &JsValue, id: u32) {
        let _ = __ks_bridge_wm_set(&self.0, key, &JsValue::from_f64(f64::from(id)));
    }

    pub(super) fn set_value(&self, key: &JsValue, value: &JsValue) -> bool {
        __ks_bridge_wm_set(&self.0, key, value).is_ok()
    }

    pub(super) fn delete(&self, key: &JsValue) -> bool {
        __ks_bridge_wm_delete(&self.0, key).unwrap_or(false)
    }
}

/// Primordial-captured Map wrapper preventing uncaptured `Map.prototype` calls.
pub(super) struct PrimordialMap(JsValue);

impl PrimordialMap {
    pub(super) fn new() -> Self {
        Self(__ks_bridge_map_new())
    }

    pub(super) fn get(&self, key: &JsValue) -> JsValue {
        __ks_bridge_map_get(&self.0, key)
    }

    pub(super) fn set(&self, key: &JsValue, value: &JsValue) {
        __ks_bridge_map_set(&self.0, key, value);
    }
}

#[wasm_bindgen]
extern "C" {
    // FFI: these functions are in the private scope of the glue module and use methods that it
    // captures before page code runs.
    fn __ks_bridge_wm_new() -> JsValue;
    fn __ks_bridge_wm_get(map: &JsValue, key: &JsValue) -> JsValue;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_wm_set(map: &JsValue, key: &JsValue, value: &JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_wm_delete(map: &JsValue, key: &JsValue) -> Result<bool, JsValue>;
    fn __ks_bridge_map_new() -> JsValue;
    fn __ks_bridge_map_get(map: &JsValue, key: &JsValue) -> JsValue;
    fn __ks_bridge_map_set(map: &JsValue, key: &JsValue, value: &JsValue);
    #[wasm_bindgen(catch)]
    fn __ks_bridge_join_strings(parts: &JsValue) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_is_array(value: &JsValue) -> Result<bool, JsValue>;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_new_proxy(target: &JsValue, handler: &JsValue) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_own_descriptor(obj: &JsValue, key: &JsValue) -> Result<JsValue, JsValue>;
    fn __ks_bridge_language_changed(name: &JsValue) -> bool;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_new_finalizer(cb: &JsValue) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch)]
    fn __ks_bridge_finalizer_register(
        reg: &JsValue,
        target: &JsValue,
        held: &JsValue,
    ) -> Result<(), JsValue>;
    fn __ks_bridge_primordial_intrinsics() -> Array;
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
    fn __ks_bridge_args(
        count: u32,
        a: &JsValue,
        b: &JsValue,
        c: &JsValue,
        d: &JsValue,
        e: &JsValue,
        f: &JsValue,
        g: &JsValue,
        h: &JsValue,
    ) -> JsValue;
    fn __ks_bridge_null_object() -> Object;
    fn __ks_bridge_descriptor(
        mask: u32,
        value: &JsValue,
        get: &JsValue,
        set: &JsValue,
        writable: &JsValue,
        enumerable: &JsValue,
        configurable: &JsValue,
    ) -> Object;
    fn __ks_bridge_set_own_data(object: &JsValue, key: &JsValue, value: &JsValue) -> bool;
    fn __ks_bridge_buffer_options(max_byte_length: f64) -> JsValue;
    fn __ks_bridge_mark_proxy(proxy: &JsValue);
    fn __ks_bridge_fn_target() -> JsValue;
    fn __ks_bridge_seal_boot();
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
    let packed =
        __ks_bridge_classify(proxies.as_js(), intrinsics.as_js(), handles.as_js(), value) as u64;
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

/// Creates an object with no prototype, safe from page getters and setters on Object.prototype.
pub(super) fn null_object() -> Object {
    __ks_bridge_null_object()
}

/// Builds a whole null-prototype descriptor object in one crossing; absent fields stay absent.
pub(super) fn descriptor(
    mask: u32,
    value: &JsValue,
    get: &JsValue,
    set: &JsValue,
    writable: &JsValue,
    enumerable: &JsValue,
    configurable: &JsValue,
) -> Object {
    __ks_bridge_descriptor(mask, value, get, set, writable, enumerable, configurable)
}

/// Defines an own data property on `object` without reading or writing its prototype.
pub(super) fn set_own_data(object: &JsValue, key: &JsValue, value: &JsValue) -> bool {
    __ks_bridge_set_own_data(object, key, value)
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
        let array = arg_array(args);
        return Reflect::apply(method, receiver, array.unchecked_ref::<Array>());
    }
    let none = JsValue::UNDEFINED;
    let arg = |index: usize| args.get(index).unwrap_or(&none);
    let count = u32::try_from(args.len())
        .map_err(|_| JsValue::from(js_sys::RangeError::new("Maximum call stack size exceeded")))?;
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

/// Builds an argument array whose elements are own data properties, so a page setter on a
/// prototype never runs for a value that is already there. Array literals cover up to eight
/// values; the rest are defined explicitly.
pub(super) fn arg_array(values: &[JsValue]) -> JsValue {
    let none = JsValue::UNDEFINED;
    let arg = |index: usize| values.get(index).unwrap_or(&none);
    let count = values.len().min(u32::MAX as usize) as u32;
    let array = __ks_bridge_args(
        count.min(8),
        arg(0),
        arg(1),
        arg(2),
        arg(3),
        arg(4),
        arg(5),
        arg(6),
        arg(7),
    );
    for (index, value) in (8u32..).zip(values.iter().skip(8)) {
        args_define(&array, index, value);
    }
    array
}

/// Creates a fresh constructible empty V8 function for a Wind callable proxy shell.
pub(super) fn fn_target() -> JsValue {
    __ks_bridge_fn_target()
}

/// Removes boot-only handoff keys from `globalThis` once host capabilities are sealed.
pub(crate) fn seal_boot() {
    __ks_bridge_seal_boot();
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
    let id = __ks_bridge_id(map.as_js(), value);
    (id >= 0.0).then_some(id as u32)
}

/// Joins a primordial array of JS strings with captured `Array.prototype.join`.
pub(super) fn join_strings(parts: &JsValue) -> Result<JsValue, JsValue> {
    __ks_bridge_join_strings(parts)
}

/// Checks `Array.isArray(value)` through the primordial `catch`-wrapped helper.
pub(super) fn is_array(value: &JsValue) -> Result<bool, JsValue> {
    __ks_bridge_is_array(value)
}

/// Constructs `new Proxy(target, handler)` through the primordial `catch`-wrapped helper.
pub(super) fn new_proxy(target: &JsValue, handler: &JsValue) -> Result<JsValue, JsValue> {
    __ks_bridge_new_proxy(target, handler)
}

/// Reads an own property descriptor via primordial `Object.getOwnPropertyDescriptor`.
pub(super) fn own_descriptor(obj: &JsValue, key: &JsValue) -> Result<JsValue, JsValue> {
    __ks_bridge_own_descriptor(obj, key)
}

/// Tells if V8's globalThis no longer holds the boot own data value for `name`.
pub(super) fn language_changed(name: &JsValue) -> bool {
    __ks_bridge_language_changed(name)
}

/// Creates a `FinalizationRegistry` with the primordial constructor.
pub(super) fn new_finalizer(callback: &JsValue) -> Option<JsValue> {
    __ks_bridge_new_finalizer(callback)
        .ok()
        .filter(|value| !value.is_undefined())
}

/// Registers a target in a primordial `FinalizationRegistry`.
pub(super) fn finalizer_register(registry: &JsValue, target: &JsValue, held: u32) {
    let _ = __ks_bridge_finalizer_register(registry, target, &JsValue::from_f64(f64::from(held)));
}

/// Returns boot-captured primordial intrinsics (`Reflect`, `Proxy`, code-gen ctors, URI fns).
pub(super) fn primordial_intrinsics() -> Array {
    __ks_bridge_primordial_intrinsics()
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
