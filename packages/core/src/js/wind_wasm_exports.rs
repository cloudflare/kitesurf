// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm exports and host-testable dispatch for the pure-Wind runtime facade.
#![allow(dead_code)]

use std::cell::{Cell, RefCell};

use wind::error::ErrorKind;
use wind::value::Value;

#[cfg(test)]
#[path = "wind_runtime.rs"]
mod wind_runtime;
#[cfg(test)]
#[path = "wind_import_scripts.rs"]
mod wind_import_scripts;
#[cfg(test)]
use self::wind_import_scripts::import_scripts_literals as find_import_scripts_literals;
#[cfg(test)]
use self::wind_runtime::{
    CdpValue, CodeStoreCallbacks, PromiseRejectionEvent, RuntimeError, WindRuntime,
};
#[cfg(not(test))]
use crate::js::wind_import_scripts::import_scripts_literals as find_import_scripts_literals;
#[cfg(not(test))]
use crate::js::wind_runtime::{
    CdpValue, CodeStoreCallbacks, PromiseRejectionEvent, RuntimeError, WindRuntime,
};

/// One CDP result as it crosses the JS boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ExportValue {
    Direct(Value),
    Envelope(String),
}

thread_local! {
    static WIND_RUNTIME: RefCell<Option<WindRuntime>> = const { RefCell::new(None) };
    static REJECTION_HOOK: RefCell<Option<Box<dyn FnMut(PromiseRejectionEvent)>>> =
        const { RefCell::new(None) };
    static BOA_STRICT: Cell<bool> = const { Cell::new(true) };
}

fn runtime_busy() -> RuntimeError {
    RuntimeError {
        kind: ErrorKind::InternalError,
        stack: "InternalError: wind runtime re-entered".to_owned(),
    }
}

fn forward_rejection(event: PromiseRejectionEvent) {
    REJECTION_HOOK.with(|cell| {
        if let Some(hook) = cell.borrow_mut().as_mut() {
            hook(event);
        }
    });
}

fn with_runtime<T>(run: impl FnOnce(&mut WindRuntime) -> T) -> Result<T, RuntimeError> {
    WIND_RUNTIME.with(|cell| {
        let mut slot = cell.try_borrow_mut().map_err(|_| runtime_busy())?;
        if slot.is_none() {
            let mut runtime = WindRuntime::new()?;
            runtime.set_promise_rejection_hook(forward_rejection);
            *slot = Some(runtime);
        }
        let runtime = slot.as_mut().expect("wind runtime initialized");
        Ok(run(runtime))
    })
}

fn eval_page(src: &str) -> Result<Value, RuntimeError> {
    with_runtime(|runtime| runtime.eval_page(src))?
}

fn eval_page_at(src: &str, url: &str) -> Result<Value, RuntimeError> {
    with_runtime(|runtime| runtime.eval_page_at(src, url))?
}

fn run_page_jobs() -> Result<usize, RuntimeError> {
    with_runtime(|runtime| runtime.run_page_jobs())?
}

fn export_value(value: CdpValue) -> ExportValue {
    match value {
        CdpValue::Direct(value) => ExportValue::Direct(value),
        CdpValue::ByValue(json) => ExportValue::Envelope(by_value_envelope(json.as_deref())),
    }
}

fn eval_cdp(src: &str, by_value: bool) -> Result<ExportValue, RuntimeError> {
    let result = with_runtime(|runtime| runtime.eval_cdp(src, by_value))?;
    result.map(export_value)
}

fn eval_cdp_in_frame(
    frame_id: &str,
    src: &str,
    by_value: bool,
) -> Result<ExportValue, RuntimeError> {
    let result = with_runtime(|runtime| runtime.eval_in_frame(frame_id, src, by_value))?;
    result.map(export_value)
}

fn call_cdp(fn_src: &str, args: &[Value], by_value: bool) -> Result<ExportValue, RuntimeError> {
    let result = with_runtime(|runtime| runtime.call_cdp(fn_src, args, by_value))?;
    result.map(export_value)
}

fn call_cdp_in_frame(
    frame_id: &str,
    fn_src: &str,
    args: &[Value],
    by_value: bool,
) -> Result<ExportValue, RuntimeError> {
    let result = with_runtime(|runtime| runtime.call_in_frame(frame_id, fn_src, args, by_value))?;
    result.map(export_value)
}

fn release_frame_realm(frame_id: &str) -> Result<bool, RuntimeError> {
    with_runtime(|runtime| runtime.release_frame_realm(frame_id))
}

fn set_rejection_hook(hook: impl FnMut(PromiseRejectionEvent) + 'static) {
    REJECTION_HOOK.with(|cell| *cell.borrow_mut() = Some(Box::new(hook)));
}

fn set_boa_strict(v: bool) {
    BOA_STRICT.with(|cell| cell.set(v));
}

fn boa_strict_enabled() -> bool {
    BOA_STRICT.with(Cell::get)
}

fn disabled_code_store() -> CodeStoreCallbacks {
    CodeStoreCallbacks {
        put: Box::new(|_bytes: &[u8]| None),
        read: Box::new(|_key: u32, _offset: usize, _len: usize, _out: &mut Vec<u8>| false),
        release: Box::new(|_key: u32, _len: usize| {}),
        flush: Box::new(|| {}),
    }
}

fn install_code_store(
    min_bytes: usize,
    callbacks: Option<CodeStoreCallbacks>,
) -> Result<(), RuntimeError> {
    let callbacks = callbacks.unwrap_or_else(disabled_code_store);
    with_runtime(|runtime| runtime.set_code_store_callbacks(min_bytes, callbacks))
}

fn code_stats() -> Result<String, RuntimeError> {
    with_runtime(|runtime| runtime.code_stats())
}

fn cycle_collect(idle_skip: bool) -> Result<f64, RuntimeError> {
    with_runtime(|runtime| runtime.cycle_collect(idle_skip))
}

fn cycle_stats() -> Result<String, RuntimeError> {
    with_runtime(|runtime| runtime.cycle_stats())
}

fn force_collect() -> Result<String, RuntimeError> {
    with_runtime(|runtime| runtime.force_collect())
}

fn import_scripts_literals(src: &str) -> Vec<String> {
    find_import_scripts_literals(src)
}

fn error_name(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::Error => "Error",
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::ReferenceError => "ReferenceError",
        ErrorKind::RangeError => "RangeError",
        ErrorKind::UriError => "URIError",
        ErrorKind::EvalError => "EvalError",
        ErrorKind::AggregateError => "AggregateError",
        ErrorKind::InternalError => "InternalError",
    }
}

fn push_json_string(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            ch if u32::from(ch) < 0x20 => out.push_str(&format!("\\u{:04x}", u32::from(ch))),
            ch => out.push(ch),
        }
    }
}

fn by_value_envelope(json: Option<&str>) -> String {
    let Some(json) = json else {
        return "{\"k\":\"undef\"}".to_owned();
    };
    let mut out = String::with_capacity(json.len() + 32);
    out.push_str("{\"k\":\"val\",\"j\":\"");
    push_json_string(&mut out, json);
    out.push_str("\"}");
    out
}

fn error_report_json(error: &RuntimeError) -> String {
    let mut out = String::from("{\"error\":\"");
    push_json_string(&mut out, &error.stack);
    out.push_str("\"}");
    out
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use super::*;

    use wasm_bindgen::prelude::*;
    use wasm_bindgen::JsCast;

    fn wind_value_to_js(value: Value) -> Result<JsValue, JsValue> {
        if value.is_undefined() {
            return Ok(JsValue::UNDEFINED);
        }
        if value.is_null() {
            return Ok(JsValue::NULL);
        }
        if let Some(flag) = value.as_bool() {
            return Ok(JsValue::from_bool(flag));
        }
        if let Some(number) = value.as_f64() {
            return Ok(JsValue::from_f64(number));
        }
        Err(JsValue::from_str(
            "wind: non-primitive values need WindBridgeHost",
        ))
    }

    fn js_to_wind_value(value: &JsValue) -> Result<Value, JsValue> {
        if value.is_undefined() {
            return Ok(Value::UNDEFINED);
        }
        if value.is_null() {
            return Ok(Value::NULL);
        }
        if let Some(flag) = value.as_bool() {
            return Ok(if flag { Value::TRUE } else { Value::FALSE });
        }
        if let Some(number) = value.as_f64() {
            return Ok(Value::from_number(number));
        }
        Err(JsValue::from_str(
            "wind: non-number arguments need WindBridgeHost",
        ))
    }

    fn js_args_to_wind(args: &js_sys::Array) -> Result<Vec<Value>, JsValue> {
        let mut out = Vec::new();
        for index in 0..args.length() {
            out.push(js_to_wind_value(&args.get(index))?);
        }
        Ok(out)
    }

    fn export_value_to_js(value: ExportValue) -> Result<JsValue, JsValue> {
        match value {
            ExportValue::Direct(value) => wind_value_to_js(value),
            ExportValue::Envelope(envelope) => Ok(JsValue::from_str(&envelope)),
        }
    }

    fn error_to_js(error: RuntimeError) -> JsValue {
        let name = error_name(error.kind);
        let value: JsValue = js_sys::Error::new(&error.stack).into();
        let _ = js_sys::Reflect::set(&value, &JsValue::from_str("name"), &JsValue::from_str(name));
        value
    }

    fn cdp_promise(
        run: impl FnOnce() -> Result<ExportValue, JsValue> + 'static,
    ) -> js_sys::Promise {
        wasm_bindgen_futures::future_to_promise(async move {
            let value = run()?;
            export_value_to_js(value)
        })
    }

    fn js_code_store_callbacks(
        put: js_sys::Function,
        read: js_sys::Function,
        release: js_sys::Function,
        flush: js_sys::Function,
    ) -> CodeStoreCallbacks {
        CodeStoreCallbacks {
            put: Box::new(move |bytes: &[u8]| {
                let view = js_sys::Uint8Array::from(bytes);
                let key = put.call1(&JsValue::UNDEFINED, &view).ok()?.as_f64()?;
                if !key.is_finite() || key < 0.0 || key > f64::from(u32::MAX) {
                    return None;
                }
                Some(key as u32)
            }),
            read: Box::new(
                move |key: u32, offset: usize, len: usize, out: &mut Vec<u8>| {
                    let Ok(value) = read.call3(
                        &JsValue::UNDEFINED,
                        &JsValue::from_f64(f64::from(key)),
                        &JsValue::from_f64(offset as f64),
                        &JsValue::from_f64(len as f64),
                    ) else {
                        return false;
                    };
                    let Ok(bytes) = value.dyn_into::<js_sys::Uint8Array>() else {
                        return false;
                    };
                    out.extend_from_slice(&bytes.to_vec());
                    true
                },
            ),
            release: Box::new(move |key: u32, len: usize| {
                let _ = release.call2(
                    &JsValue::UNDEFINED,
                    &JsValue::from_f64(f64::from(key)),
                    &JsValue::from_f64(len as f64),
                );
            }),
            flush: Box::new(move || {
                let _ = flush.call0(&JsValue::UNDEFINED);
            }),
        }
    }

    #[wasm_bindgen]
    pub fn ks_eval_page(src: &str) -> Result<JsValue, JsValue> {
        let value = eval_page(src).map_err(error_to_js)?;
        wind_value_to_js(value)
    }

    #[wasm_bindgen]
    pub fn ks_eval_page_at(src: &str, url: &str) -> Result<JsValue, JsValue> {
        let value = eval_page_at(src, url).map_err(error_to_js)?;
        wind_value_to_js(value)
    }

    #[wasm_bindgen]
    pub fn ks_run_page_jobs() {
        // Microtask errors surface on the next eval, as in the Boa export.
        let _ = run_page_jobs();
    }

    #[wasm_bindgen]
    pub fn ks_eval_cdp(src: String, await_promise: bool, return_by_value: bool) -> js_sys::Promise {
        // Wind drains its own microtasks and has no await bridge yet.
        let _ = await_promise;
        cdp_promise(move || eval_cdp(&src, return_by_value).map_err(error_to_js))
    }

    #[wasm_bindgen]
    pub fn ks_eval_cdp_in_frame(
        src: String,
        frame_id: String,
        frame_window: JsValue,
        await_promise: bool,
        return_by_value: bool,
    ) -> js_sys::Promise {
        let _ = (frame_window, await_promise);
        cdp_promise(move || {
            eval_cdp_in_frame(&frame_id, &src, return_by_value).map_err(error_to_js)
        })
    }

    #[wasm_bindgen]
    pub fn ks_call_cdp(
        fn_src: String,
        this_v8: JsValue,
        args_v8: js_sys::Array,
        await_promise: bool,
        return_by_value: bool,
    ) -> js_sys::Promise {
        let _ = (this_v8, await_promise);
        cdp_promise(move || {
            let args = js_args_to_wind(&args_v8)?;
            call_cdp(&fn_src, &args, return_by_value).map_err(error_to_js)
        })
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
        let _ = (this_v8, frame_window, await_promise);
        cdp_promise(move || {
            let args = js_args_to_wind(&args_v8)?;
            call_cdp_in_frame(&frame_id, &fn_src, &args, return_by_value).map_err(error_to_js)
        })
    }

    #[wasm_bindgen]
    pub fn ks_release_frame_realm(frame_id: String) {
        // With no realm or a busy runtime there is nothing to release.
        let _ = release_frame_realm(&frame_id);
    }

    #[wasm_bindgen]
    pub fn ks_set_boa_strict(v: bool) {
        set_boa_strict(v);
    }

    #[wasm_bindgen]
    pub fn ks_set_promise_rejection_hook(hook: js_sys::Function) {
        set_rejection_hook(move |event| {
            let kind = JsValue::from_str(event.kind);
            // Promise identity crosses once WindBridgeHost owns the V8 mirror slots.
            let promise = JsValue::UNDEFINED;
            let reason = wind_value_to_js(event.reason).unwrap_or(JsValue::UNDEFINED);
            let _ = hook.call3(&JsValue::UNDEFINED, &kind, &promise, &reason);
        });
    }

    #[wasm_bindgen]
    pub fn ks_set_code_store(
        min_bytes: u32,
        put: Option<js_sys::Function>,
        read: Option<js_sys::Function>,
        release: Option<js_sys::Function>,
        flush: Option<js_sys::Function>,
    ) {
        let callbacks = match (put, read, release, flush) {
            (Some(put), Some(read), Some(release), Some(flush)) => {
                Some(js_code_store_callbacks(put, read, release, flush))
            }
            _ => None,
        };
        // A failed install surfaces on the next eval, which recreates the runtime.
        let _ = install_code_store(min_bytes as usize, callbacks);
    }

    #[wasm_bindgen]
    pub fn ks_code_stats() -> String {
        code_stats().unwrap_or_else(|error| error_report_json(&error))
    }

    #[wasm_bindgen]
    pub fn ks_cycle_collect(idle_skip: bool) -> f64 {
        cycle_collect(idle_skip).unwrap_or(0.0)
    }

    #[wasm_bindgen]
    pub fn ks_cycle_stats() -> String {
        cycle_stats().unwrap_or_else(|error| error_report_json(&error))
    }

    #[wasm_bindgen]
    pub fn ks_boa_force_collect() -> String {
        force_collect().unwrap_or_else(|error| error_report_json(&error))
    }

    #[wasm_bindgen]
    pub fn ks_import_scripts_literals(src: &str) -> Vec<String> {
        import_scripts_literals(src)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::num::NonZeroU32;
    use std::rc::Rc;

    use wind::value::ChunkId;

    const CODE_KEYS: &str = "blocks blocksRun sourceTexts sourceBytes sourceSwappedTexts sourceSwappedBytes sourceReads storeFailures swappedBlocks swappedBytes bytecodeReads flushes flushableBlocks forcedRounds packedBytes expandedBytes icBytes sourceMapBytes otherBytes bodiesSwapped bodyFaults bodyRecords bodyRecordBytes bodySkips";
    const CYCLE_KEYS: &str = "ccRuns ccGrayPins ccWeakV8 ccDeadV8 ccWeakened ccRevoked ccDeadReads ccLastMs ccSkipped ccCarried";

    fn reset() {
        WIND_RUNTIME.with(|cell| *cell.borrow_mut() = None);
        REJECTION_HOOK.with(|cell| *cell.borrow_mut() = None);
        BOA_STRICT.with(|cell| cell.set(true));
    }

    fn assert_keys(json: &str, keys: &str) {
        for key in keys.split_whitespace() {
            let needle = format!("\"{key}\":");
            assert!(json.contains(&needle), "missing {key}");
        }
    }

    fn direct(value: ExportValue) -> Value {
        match value {
            ExportValue::Direct(value) => value,
            ExportValue::Envelope(other) => panic!("expected direct, got {other}"),
        }
    }

    fn envelope(value: ExportValue) -> String {
        match value {
            ExportValue::Envelope(envelope) => envelope,
            ExportValue::Direct(other) => panic!("expected envelope, got {other:?}"),
        }
    }

    #[test]
    fn eval_page_dispatches_and_formats_errors() {
        reset();
        let value = eval_page("var answer = 40; answer + 2").expect("eval");
        assert_eq!(value.as_i32(), Some(42));
        let missing = eval_page("missingGlobal").expect_err("reference");
        assert_eq!(missing.kind, ErrorKind::ReferenceError);
        assert!(missing.stack.starts_with("ReferenceError: missingGlobal"));
        let syntax = eval_page_at("let x = ;", "https://example.test/app.js").expect_err("syntax");
        assert_eq!(syntax.kind, ErrorKind::SyntaxError);
        assert!(syntax.stack.contains("https://example.test/app.js:1:"));
        assert_eq!(error_name(ErrorKind::TypeError), "TypeError");
        assert_eq!(error_name(ErrorKind::RangeError), "RangeError");
        let src = "var hits = 0; queueMicrotask(function() { hits++; }); \
                   Promise.resolve(1).then(function() { hits += 10; }); hits";
        assert_eq!(eval_page(src).expect("schedule").as_i32(), Some(0));
        assert_eq!(eval_page("hits").expect("hits").as_i32(), Some(11));
        assert_eq!(run_page_jobs().expect("drain"), 0);
    }

    #[test]
    fn cdp_eval_and_call_wrap_by_value_envelopes() {
        reset();
        assert_eq!(
            envelope(eval_cdp("({a: 1, b: [2, 3]})", true).expect("by value")),
            r#"{"k":"val","j":"{\"a\":1,\"b\":[2,3]}"}"#
        );
        assert_eq!(
            envelope(eval_cdp("undefined", true).expect("undefined")),
            r#"{"k":"undef"}"#
        );
        let args = [Value::from_i32(6), Value::from_i32(7)];
        let called = call_cdp("function(a,b){return a*b}", &args, false).expect("call");
        assert_eq!(direct(called).as_i32(), Some(42));
        let object = call_cdp("function(a){return {v:a}}", &args[..1], true).expect("object");
        assert_eq!(envelope(object), r#"{"k":"val","j":"{\"v\":6}"}"#);
        let cleaned = eval_page("typeof __ks_wind_call_arg_0 === 'undefined'").expect("clean");
        assert_eq!(cleaned.as_bool(), Some(true));
        let bad = call_cdp("42", &[], false).expect_err("callable");
        assert_eq!(bad.kind, ErrorKind::TypeError);
    }

    #[test]
    fn frame_realms_are_isolated_and_release_dispatches() {
        reset();
        eval_page("var pageOnly = 7;").expect("page");
        let first = eval_cdp_in_frame("f1", "var local = 5; local + 1", false).expect("frame");
        assert_eq!(direct(first).as_i32(), Some(6));
        let hidden = eval_cdp_in_frame("f1", "typeof pageOnly === 'undefined'", false);
        assert_eq!(direct(hidden.expect("hidden")).as_bool(), Some(true));
        let args = [Value::from_i32(2), Value::from_i32(3)];
        let call = "function(a,b){return a+b+local}";
        let called = call_cdp_in_frame("f1", call, &args, false).expect("call");
        assert_eq!(direct(called).as_i32(), Some(10));
        assert!(release_frame_realm("f1").expect("release"));
        assert!(!release_frame_realm("f1").expect("release again"));
        let fresh = eval_cdp_in_frame("f1", "typeof local === 'undefined'", false).expect("fresh");
        assert_eq!(direct(fresh).as_bool(), Some(true));
    }

    #[test]
    fn rejection_hook_forwards_unhandled_and_handled_events() {
        reset();
        let log = Rc::new(RefCell::new(Vec::<(&'static str, Option<i32>)>::new()));
        let sink = Rc::clone(&log);
        set_rejection_hook(move |event| {
            sink.borrow_mut().push((event.kind, event.reason.as_i32()));
        });
        eval_page("var first = Promise.reject(41); 0").expect("reject");
        assert_eq!(log.borrow().as_slice(), &[("unhandled", Some(41))]);
        eval_page("first.catch(function() {}); 0").expect("handle");
        assert_eq!(log.borrow()[1].0, "handled");
    }

    #[test]
    fn reentrant_eval_returns_busy_error_without_panicking() {
        reset();
        let busy: Rc<RefCell<Option<RuntimeError>>> = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&busy);
        set_rejection_hook(move |_event| {
            *sink.borrow_mut() = Some(eval_page("1 + 1").expect_err("busy"));
        });
        eval_page("var p = Promise.reject(1); 0").expect("outer eval");
        let error = busy.borrow().clone().expect("reentrant error");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert!(error.stack.contains("re-entered"));
    }

    #[test]
    fn strict_flag_roundtrips_through_facade() {
        reset();
        assert!(boa_strict_enabled());
        set_boa_strict(false);
        assert!(!boa_strict_enabled());
        set_boa_strict(true);
        assert!(boa_strict_enabled());
    }

    #[test]
    fn import_scripts_literals_delegates_to_wind_parser() {
        reset();
        assert_eq!(
            import_scripts_literals(r#"importScripts("a.js", 'b.js');"#),
            ["a.js", "b.js"]
        );
        assert!(import_scripts_literals("let let = 1;").is_empty());
    }

    #[test]
    fn by_value_envelope_and_error_report_escape_json() {
        assert_eq!(
            by_value_envelope(Some(r#"a"b\c"#)),
            r#"{"k":"val","j":"a\"b\\c"}"#
        );
        assert_eq!(
            by_value_envelope(Some("\"a\nb\"")),
            r#"{"k":"val","j":"\"a\nb\""}"#
        );
        assert_eq!(by_value_envelope(None), r#"{"k":"undef"}"#);
        let error = RuntimeError {
            kind: ErrorKind::TypeError,
            stack: "TypeError: bad \"quote\"\nline".to_owned(),
        };
        assert_eq!(
            error_report_json(&error),
            r#"{"error":"TypeError: bad \"quote\"\nline"}"#
        );
    }

    #[test]
    fn cycle_and_collect_stats_report_expected_shapes() {
        reset();
        let stats = cycle_stats().expect("stats");
        assert_keys(&stats, CYCLE_KEYS);
        assert!(stats.contains("\"ccRuns\":0,"));
        assert!(cycle_collect(true).expect("collect") >= 0.0);
        assert!(cycle_stats().expect("stats").contains("\"ccRuns\":1,"));
        assert_eq!(cycle_collect(true).expect("skip"), 0.0);
        assert!(cycle_stats().expect("stats").contains("\"ccSkipped\":1,"));
        let collect = force_collect().expect("force");
        assert_keys(&collect, "beforeBytes afterBytes threshold");
        assert_keys(&code_stats().expect("code"), CODE_KEYS);
    }

    #[derive(Default)]
    struct StoreLog {
        entries: HashMap<u32, Vec<u8>>,
        next: u32,
        fail_read: bool,
        flushes: u64,
    }

    fn store_callbacks(log: Rc<RefCell<StoreLog>>) -> Option<CodeStoreCallbacks> {
        let (put_log, read_log) = (Rc::clone(&log), Rc::clone(&log));
        let (release_log, flush_log) = (Rc::clone(&log), Rc::clone(&log));
        Some(CodeStoreCallbacks {
            put: Box::new(move |bytes: &[u8]| {
                let mut state = put_log.borrow_mut();
                state.next += 1;
                let key = state.next;
                state.entries.insert(key, bytes.to_vec());
                Some(key)
            }),
            read: Box::new(move |key, offset, len, out| {
                let state = read_log.borrow();
                if state.fail_read {
                    return false;
                }
                let Some(bytes) = state.entries.get(&key) else {
                    return false;
                };
                let Some(slice) = bytes.get(offset..offset + len) else {
                    return false;
                };
                out.extend_from_slice(slice);
                true
            }),
            release: Box::new(move |key, _len| {
                release_log.borrow_mut().entries.remove(&key);
            }),
            flush: Box::new(move || flush_log.borrow_mut().flushes += 1),
        })
    }

    #[test]
    fn code_store_swaps_reports_failures_and_disables() {
        reset();
        let log = Rc::new(RefCell::new(StoreLog::default()));
        install_code_store(1, store_callbacks(Rc::clone(&log))).expect("install");
        eval_page("var v = 42; v").expect("eval");
        let chunk = ChunkId::new(NonZeroU32::new(1).expect("chunk"));
        let evicted = with_runtime(|runtime| runtime.evict_page_chunk(chunk))
            .expect("runtime")
            .expect("evict");
        assert!(evicted);
        with_runtime(|runtime| runtime.flush_code_store()).expect("runtime");
        let stats = code_stats().expect("stats");
        assert_keys(&stats, CODE_KEYS);
        assert!(stats.contains("\"swappedBlocks\":1,"));
        assert!(stats.contains("\"flushes\":1,"));
        assert_eq!(log.borrow().flushes, 1);
        with_runtime(|runtime| runtime.restore_page_chunk(chunk))
            .expect("runtime")
            .expect("restore");
        assert!(log.borrow().entries.is_empty());
        let restored = code_stats().expect("stats");
        assert!(restored.contains("\"swappedBlocks\":0,"));
        assert!(restored.contains("\"bytecodeReads\":1,"));
        let again = with_runtime(|runtime| runtime.evict_page_chunk(chunk))
            .expect("runtime")
            .expect("evict again");
        assert!(again);
        log.borrow_mut().fail_read = true;
        let error = with_runtime(|runtime| runtime.restore_page_chunk(chunk))
            .expect("runtime")
            .expect_err("missing");
        assert_eq!(error.kind, ErrorKind::InternalError);
        let failed = code_stats().expect("stats");
        assert!(failed.contains("\"storeFailures\":1,"));
        assert!(failed.contains("\"swappedBlocks\":1,"));
        reset();
        install_code_store(1, None).expect("disable");
        eval_page("var v = 1; v").expect("eval");
        let chunk = ChunkId::new(NonZeroU32::new(1).expect("chunk"));
        let evicted = with_runtime(|runtime| runtime.evict_page_chunk(chunk))
            .expect("runtime")
            .expect("evict");
        assert!(!evicted);
        let stats = code_stats().expect("stats");
        assert!(stats.contains("\"swappedBlocks\":0,"));
        assert!(stats.contains("\"storeFailures\":0,"));
    }
}
