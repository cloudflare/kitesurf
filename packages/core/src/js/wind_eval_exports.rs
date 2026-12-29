// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm evaluation, CDP call, module import, and allocator exports backed by Wind.

use std::panic::AssertUnwindSafe;
use std::rc::Rc;

use wasm_bindgen::prelude::*;
use wind::DefaultHost;
use wind::builtins::json_codec::json_stringify_value;
use wind::builtins::promise::drain_microtasks;
use wind::value::Value;
use wind::vm::Vm;

use crate::DomHandle;
use crate::js::wind_v8_host;
use crate::js::wind_v8_host::error_to_js;
use crate::js::wind_wasm_exports::{by_value_envelope, push_json_string};

#[wasm_bindgen]
pub fn ks_code_stats() -> String {
    wind_v8_host::code_stats()
}

#[wasm_bindgen]
pub fn ks_swap_alloc_stats() -> String {
    crate::swap_alloc::stats_json()
}

#[wasm_bindgen]
pub fn ks_swap_alloc_reset_peak_window() {
    crate::swap_alloc::reset_peak_window();
}

#[wasm_bindgen]
pub fn ks_set_swap_budget(bytes: f64) {
    let budget = if bytes.is_finite() && bytes > 0.0 {
        bytes as usize
    } else {
        usize::MAX
    };
    crate::swap_alloc::set_budget(budget);
}

/// Builds a realm ahead of time and returns whether it worked. Only the build tools call this,
/// before `start`, on an instance whose imports all throw.
#[wasm_bindgen]
pub fn ks_prepare_realm() -> bool {
    wind_v8_host::prepare_realm().is_ok()
}

#[wasm_bindgen]
pub fn ks_eval_sync(src: &str) -> String {
    wind_v8_host::catch_ffi_value(None, throw_envelope("internal engine panic"), || {
        wind_v8_host::eval_sync(src)
    })
}

#[wasm_bindgen]
pub fn ks_import_scripts_literals(src: &str) -> Vec<String> {
    wind_v8_host::catch_ffi_value(None, Vec::new(), || {
        crate::js::import_scripts::import_scripts_literals(src)
    })
}

#[wasm_bindgen]
pub fn ks_eval_page(src: String) -> Result<JsValue, JsValue> {
    wind_v8_host::catch_ffi_result(None, || {
        wind_v8_host::eval_page(src, None).map_err(|error| error_to_js(&error))
    })
}

#[wasm_bindgen]
pub fn ks_eval_page_at(src: String, url: &str) -> Result<JsValue, JsValue> {
    wind_v8_host::catch_ffi_result(None, || {
        wind_v8_host::eval_page(src, Some(url)).map_err(|error| error_to_js(&error))
    })
}

#[wasm_bindgen]
pub fn ks_run_page_jobs() {
    wind_v8_host::catch_ffi_value(None, (), || {
        let _ = wind_v8_host::run_page_jobs();
    });
}

fn throw_envelope(message: &str) -> String {
    let mut out = String::from("{\"k\":\"throw\",\"message\":\"");
    push_json_string(&mut out, message);
    out.push_str("\",\"name\":\"Error\"}");
    out
}

fn value_kind_tag(vm: &Vm, value: Value) -> Option<&'static str> {
    let id = value.as_object()?;
    match vm.heap.kind_of(id) {
        wind::heap::ObjectKind::Closure
        | wind::heap::ObjectKind::NativeFn
        | wind::heap::ObjectKind::BoundFn => Some("fn"),
        _ => None,
    }
}

fn fresh_envelope(src: &str, await_promise: bool) -> Result<String, String> {
    let mut engine = wind::Engine::new().map_err(|error| format!("{error}"))?;
    let value = engine.eval_value(src).map_err(|error| format!("{error}"))?;
    let vm = &mut engine.realm_mut().vm;
    let _ = drain_microtasks(vm, &mut DefaultHost, 4096);
    let _ = await_promise;
    if value.is_undefined() {
        return Ok("{\"k\":\"undef\"}".to_owned());
    }
    if value.is_symbol() {
        return Ok("{\"k\":\"sym\",\"d\":\"symbol\"}".to_owned());
    }
    if value.as_bigint().is_some() {
        let text = value.as_bigint().and_then(|id| {
            vm.heap
                .bigint(id)
                .map(|big| wind::builtins::bigint_ops::to_string_radix(big, 10))
        });
        let digits = match text {
            Some(Ok(text)) => text,
            _ => "0".to_owned(),
        };
        return Ok(format!("{{\"k\":\"big\",\"v\":\"{digits}\"}}"));
    }
    if value_kind_tag(vm, value).is_some() {
        return Ok("{\"k\":\"fn\",\"d\":\"function\"}".to_owned());
    }
    let json = json_stringify_value(value, &vm.heap, &vm.atoms, None)
        .map_err(|error| format!("{error}"))?;
    Ok(by_value_envelope(json.as_deref()))
}

#[wasm_bindgen]
pub fn ks_eval(src: String, await_promise: bool) -> js_sys::Promise {
    wasm_bindgen_futures::future_to_promise(AssertUnwindSafe(async move {
        match fresh_envelope(&src, await_promise) {
            Ok(envelope) => Ok(JsValue::from_str(&envelope)),
            Err(message) => Ok(JsValue::from_str(&throw_envelope(&message))),
        }
    }))
}

#[wasm_bindgen]
pub fn ks_import(
    specifier: String,
    referrer_url: String,
    module_type: Option<String>,
) -> js_sys::Promise {
    wind_v8_host::import_module(specifier, referrer_url, module_type)
}

#[wasm_bindgen]
pub fn ks_set_boa_strict(v: bool) {
    crate::js::wind_wasm_exports::set_boa_strict(v);
}

#[wasm_bindgen]
pub fn ks_set_promise_rejection_hook(hook: js_sys::Function) {
    wind_v8_host::set_promise_rejection_hook(Some(hook.into()));
}

#[wasm_bindgen]
pub fn ks_set_code_store(
    min_bytes: u32,
    put: Option<js_sys::Function>,
    read: Option<js_sys::Function>,
    release: Option<js_sys::Function>,
    flush: Option<js_sys::Function>,
) {
    wind_v8_host::set_code_store(min_bytes as usize, put, read, release, flush);
}

#[wasm_bindgen]
pub fn ks_eval_cdp(src: String, await_promise: bool, return_by_value: bool) -> js_sys::Promise {
    wind_v8_host::spawn_eval_cdp(src, None, await_promise, return_by_value)
}

#[wasm_bindgen]
pub fn ks_eval_cdp_in_frame(
    src: String,
    frame_id: String,
    frame_window: JsValue,
    await_promise: bool,
    return_by_value: bool,
) -> js_sys::Promise {
    wind_v8_host::spawn_eval_cdp(
        src,
        Some((frame_id, frame_window)),
        await_promise,
        return_by_value,
    )
}

#[wasm_bindgen]
pub fn ks_call_cdp(
    fn_src: String,
    this_v8: JsValue,
    args_v8: js_sys::Array,
    await_promise: bool,
    return_by_value: bool,
) -> js_sys::Promise {
    wind_v8_host::spawn_call_cdp(
        fn_src,
        this_v8,
        args_v8,
        None,
        await_promise,
        return_by_value,
    )
}

#[wasm_bindgen]
pub fn ks_call_cdp_in_frame(
    fn_src: String,
    this_v8: JsValue,
    args_v8: js_sys::Array,
    frame_id: String,
    frame_window: JsValue,
    await_promise: bool,
    return_by_value: bool,
) -> js_sys::Promise {
    wind_v8_host::spawn_call_cdp(
        fn_src,
        this_v8,
        args_v8,
        Some((frame_id, frame_window)),
        await_promise,
        return_by_value,
    )
}

#[wasm_bindgen]
pub fn ks_release_frame_realm(frame_id: String) {
    wind_v8_host::catch_ffi_value(None, (), || {
        let _ = wind_v8_host::release_frame_realm(&frame_id);
    });
}

#[wasm_bindgen]
pub fn ks_cycle_collect(idle_skip: bool) -> f64 {
    wind_v8_host::catch_ffi_value(None, 0.0, || wind_v8_host::cycle_collect(idle_skip))
}

#[wasm_bindgen]
pub fn ks_cycle_stats() -> String {
    wind_v8_host::catch_ffi_value(None, "{}".to_owned(), wind_v8_host::cycle_stats)
}

#[wasm_bindgen]
pub fn ks_boa_force_collect() -> String {
    wind_v8_host::catch_ffi_value(None, throw_envelope("internal engine panic"), || {
        wind_v8_host::force_collect()
    })
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "fastpathBind")]
    #[allow(clippy::too_many_arguments)] // the DOM shim's call, one argument per hook
    pub fn fastpath_bind(
        &self,
        brand: js_sys::Function,
        revalidate: js_sys::Function,
        wrapper: js_sys::Function,
        peek: Option<js_sys::Function>,
        node_list: Option<js_sys::Function>,
        element_proto: JsValue,
        document: JsValue,
    ) {
        let _ = node_list;
        wind_v8_host::fastpath_bind(
            Rc::downgrade(&self.doc),
            Rc::downgrade(&self.node_handles),
            brand,
            revalidate,
            wrapper,
            peek,
            element_proto,
            document,
        );
    }

    #[wasm_bindgen(js_name = "fastpathMarkSpecial")]
    pub fn fastpath_mark_special(&self, node_id: u32) {
        wind_v8_host::fastpath_mark_special(node_id);
    }

    #[wasm_bindgen(js_name = "fastpathEvictNode")]
    pub fn fastpath_evict_node(&self, node_id: u32) {
        wind_v8_host::fastpath_evict_node(node_id);
    }

    #[wasm_bindgen(js_name = "fastpathStats")]
    pub fn fastpath_stats(&self) -> String {
        wind_v8_host::fastpath_stats()
    }
}
