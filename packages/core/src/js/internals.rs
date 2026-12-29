// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sealed host capabilities passed once from page-script at boot via `ks_init_host_hooks`.
//! Wasm never discovers privileged callbacks by reflecting on page-facing `globalThis`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use js_sys::Function;
use wasm_bindgen::{JsCast, JsValue};

struct HostCapabilities {
    internals_record: Option<JsValue>,
    report_exception: Option<Function>,
    native_import: Option<Function>,
    fetch_module_source: Option<Function>,
    resolve_import_map: Option<Function>,
    dynamic_import: Option<Function>,
}

thread_local! {
    static SEALED: Cell<bool> = const { Cell::new(false) };
    static CAPABILITIES: RefCell<Option<HostCapabilities>> = const { RefCell::new(None) };
    static KEYS: RefCell<HashMap<&'static str, JsValue>> = RefCell::new(HashMap::new());
}

fn own_fn(hooks: &JsValue, name: &str) -> Option<Function> {
    js_sys::Reflect::get(hooks, &JsValue::from_str(name))
        .ok()
        .and_then(|value| value.dyn_into::<Function>().ok())
}

/// Registers host capabilities once at isolate boot and seals the channel against re-init.
pub(crate) fn init_host_capabilities(hooks: JsValue) -> bool {
    if SEALED.with(Cell::get) {
        return false;
    }
    if !hooks.is_object() {
        return false;
    }
    let internals_record = js_sys::Reflect::get(&hooks, &JsValue::from_str("internals"))
        .ok()
        .filter(JsValue::is_object);
    if internals_record.is_none() {
        return false;
    }
    let caps = HostCapabilities {
        internals_record,
        report_exception: own_fn(&hooks, "reportException"),
        native_import: own_fn(&hooks, "nativeImport"),
        fetch_module_source: own_fn(&hooks, "fetchModuleSource"),
        resolve_import_map: own_fn(&hooks, "resolveImportMap"),
        dynamic_import: own_fn(&hooks, "dynamicImport"),
    };
    CAPABILITIES.with(|cell| *cell.borrow_mut() = Some(caps));
    SEALED.with(|cell| cell.set(true));
    crate::js::wind_v8_host::capture_intl();
    crate::js::wind_v8_host::seal_boot();
    true
}

fn record() -> Option<JsValue> {
    CAPABILITIES.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|caps| caps.internals_record.clone())
    })
}

/// Reads a dynamic telemetry field (such as `clockFloorMs`) from the sealed internals record.
pub(crate) fn get(name: &'static str) -> Option<JsValue> {
    let record = record()?;
    let key = KEYS.with(|keys| {
        keys.borrow_mut()
            .entry(name)
            .or_insert_with(|| JsValue::from_str(name))
            .clone()
    });
    js_sys::Reflect::get(&record, &key)
        .ok()
        .filter(|value| !value.is_undefined())
}

fn cap_fn(pick: impl FnOnce(&HostCapabilities) -> &Option<Function>) -> Option<Function> {
    CAPABILITIES.with(|cell| cell.borrow().as_ref().and_then(|caps| pick(caps).clone()))
}

pub(crate) fn report_exception_hook() -> Option<Function> {
    cap_fn(|caps| &caps.report_exception)
}

pub(crate) fn native_import_hook() -> Option<Function> {
    cap_fn(|caps| &caps.native_import)
}

pub(crate) fn fetch_module_source_hook() -> Option<Function> {
    cap_fn(|caps| &caps.fetch_module_source)
}

pub(crate) fn resolve_import_map_hook() -> Option<Function> {
    cap_fn(|caps| &caps.resolve_import_map)
}

pub(crate) fn dynamic_import_hook() -> Option<Function> {
    cap_fn(|caps| &caps.dynamic_import)
}
