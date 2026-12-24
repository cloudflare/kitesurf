// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gives a page V8's `Intl`, locale methods, and disposable stacks that Wind delegates.

use js_sys::Reflect;
use wasm_bindgen::JsValue;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_property};

use super::convert::v8_to_wind;
use super::handles::SharedRef;

const LOCALE_METHODS: [(&str, &[&str]); 2] = [
    (
        "Date",
        &["toLocaleString", "toLocaleDateString", "toLocaleTimeString"],
    ),
    (
        "String",
        &["localeCompare", "toLocaleLowerCase", "toLocaleUpperCase"],
    ),
];

fn v8_get(object: &JsValue, name: &str) -> Option<JsValue> {
    let value = Reflect::get(object, &JsValue::from_str(name)).ok()?;
    (value.is_object() || value.is_function()).then_some(value)
}

fn wind_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    object: Value,
    name: &str,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(name);
    get_property(vm, host, object, atom)
}

fn copy_from_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    (from, to): (&JsValue, Value),
    name: &str,
) -> Result<(), JsError> {
    let Some(value) = v8_get(from, name) else {
        return Ok(());
    };
    let desc = PropDesc {
        value: Some(v8_to_wind(vm, shared, &value)),
        writable: Some(true),
        enumerable: Some(false),
        configurable: Some(true),
        ..PropDesc::default()
    };
    let key = v8_to_wind(vm, shared, &JsValue::from_str(name));
    define_own_property(vm, host, to, key, &desc).map(drop)
}

/// Replaces Wind's `Intl`, locale methods, and disposable stacks on a new realm's `global`.
pub(super) fn install(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    global: ObjectId,
) -> Result<(), JsError> {
    let v8_global: JsValue = super::global_this();
    let global = Value::from_object(global);
    copy_from_v8(vm, host, shared, (&v8_global, global), "Intl")?;
    copy_from_v8(vm, host, shared, (&v8_global, global), "DisposableStack")?;
    copy_from_v8(
        vm,
        host,
        shared,
        (&v8_global, global),
        "AsyncDisposableStack",
    )?;
    // Wind's own methods of Number and BigInt format with it, because V8's refuse a boxed number
    // of another engine.
    if let Some(format) = v8_get(&v8_global, "Intl").and_then(|intl| v8_get(&intl, "NumberFormat"))
    {
        let atom = vm.atoms.intern("__ks_intl_number_format");
        let format = v8_to_wind(vm, shared, &format);
        vm.declare_global(atom, format, true);
    }
    for (class, methods) in LOCALE_METHODS {
        let from = v8_get(&v8_global, class).and_then(|ctor| v8_get(&ctor, "prototype"));
        let Some(from) = from else {
            continue;
        };
        let ctor = wind_get(vm, host, global, class)?;
        let to = wind_get(vm, host, ctor, "prototype")?;
        for name in methods {
            copy_from_v8(vm, host, shared, (&from, to), name)?;
        }
    }
    Ok(())
}
