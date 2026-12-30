// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use std::rc::Rc;

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use super::*;

fn test_collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn test_active_present(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let present = ACTIVE_CALL.with(Cell::get).is_some();
    Ok(if present { Value::TRUE } else { Value::FALSE })
}

fn test_set_invoke_cb(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.intern("__ksWasmInvokeCb");
    vm.declare_hidden(atom, args.first().copied().unwrap_or(Value::UNDEFINED));
    Ok(Value::UNDEFINED)
}

fn engine_with_test_natives() -> crate::WaveWindEngine {
    let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
    let mut host = crate::state::WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = crate::state::StateGuard::enter(&engine.state);
    let global = global_object_id(&mut engine.realm.vm);
    crate::state::install_method(
        &mut engine.realm.vm,
        &mut host,
        global,
        "__ksTestCollect",
        test_collect,
    );
    crate::state::install_method(
        &mut engine.realm.vm,
        &mut host,
        global,
        "__ksTestActivePresent",
        test_active_present,
    );
    crate::state::install_method(
        &mut engine.realm.vm,
        &mut host,
        global,
        "__ksTestMemRead",
        wasm_mem_read_native,
    );
    crate::state::install_method(
        &mut engine.realm.vm,
        &mut host,
        global,
        "__ksTestCallNum",
        wasm_call_num_native,
    );
    crate::state::install_method(
        &mut engine.realm.vm,
        &mut host,
        global,
        "__ksTestSetInvokeCb",
        test_set_invoke_cb,
    );
    engine
}

#[test]
fn nested_host_callbacks_hand_over_access_and_collect() {
    let mut engine = engine_with_test_natives();
    TEST_HOST_NUM.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(|fn_id, _argc, a| {
            let depth = a[0] as i64;
            let args_json = format!("[{{\"t\":\"n\",\"v\":{depth}}}]");
            let mut out_pair = [0u32; 2];
            let _ = handle_wasm_invoke_cb(
                fn_id,
                args_json.as_ptr(),
                args_json.len() as u32,
                out_pair.as_mut_ptr(),
            );
            (2, 0.0)
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                globalThis.__maxDepth = 0;
                globalThis.__activeDuringCb = false;
                __ksTestSetInvokeCb(function(cbId, argsJson) {
                    var args = JSON.parse(argsJson);
                    var d = args[0] ? args[0].v : 0;
                    globalThis.__maxDepth = Math.max(globalThis.__maxDepth, d);
                    if (__ksTestActivePresent()) globalThis.__activeDuringCb = true;
                    var junk = [];
                    for (var i = 0; i < 32; i++) junk.push({ i: i, s: 'garbage' + i });
                    __ksTestCollect();
                    if (d < 3) __ksTestCallNum(1, d + 1);
                    return JSON.stringify({ ok: true, v: { t: 'n', v: d } });
                });
                __ksTestCallNum(1, 1);
                return globalThis.__maxDepth + ',' + globalThis.__activeDuringCb;
            })()"#,
        )
        .expect("eval");
    TEST_HOST_NUM.with(|cell| *cell.borrow_mut() = None);
    assert_eq!(result, "3,false");
}

#[test]
fn wasm_mem_read_bounds_by_memory_length_and_reports_write_errors() {
    let mut engine = crate::WaveWindEngine::new(64.0, 64.0).expect("engine");
    let seen = Rc::new(RefCell::new(Vec::<usize>::new()));
    let seen_hook = Rc::clone(&seen);
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(move |req, bin| {
            if req.contains("mem_len") {
                return Some("{\"ok\":true,\"len\":8}".to_owned());
            }
            seen_hook.borrow_mut().push(bin.len());
            for (index, byte) in bin.iter_mut().enumerate() {
                *byte = index as u8 + 1;
            }
            Some(format!("{{\"ok\":true,\"len\":{}}}", bin.len()))
        }));
    });
    let bounded = engine
        .eval_js(
            r#"(function(){
                var dst = new Uint8Array(8);
                var ok = __ksTestMemRead(1, dst, 1048576);
                return ok + ':' + Array.prototype.join.call(dst, ',');
            })()"#,
        )
        .expect("eval");
    assert_eq!(bounded, "true:1,2,3,4,5,6,7,8");
    assert_eq!(*seen.borrow(), vec![8]);
    let failed = engine
        .eval_js(
            r#"(function(){
                var dst = new Uint8Array(4);
                try {
                    __ksTestMemRead(1, dst, 8);
                    return 'no error';
                } catch (e) {
                    return 'error:' + e.name;
                }
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    assert!(failed.starts_with("error:"), "{failed}");
}

#[test]
fn webassembly_bridge_globals_are_not_page_visible_and_builtins_stay_internal() {
    let mut engine = engine_with_test_natives();
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(|req, _bin| {
            if req.contains("\"validate\"") {
                return Some("{\"ok\":true,\"v\":true}".to_owned());
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                var types = [typeof __ksWasmHostCall, typeof __ksWasmCallNum, typeof __ksWasmMemRead];
                var calls = 0;
                var orig = JSON.stringify;
                JSON.stringify = function() { calls += 1; return orig.apply(this, arguments); };
                WebAssembly.validate(new Uint8Array(8));
                JSON.stringify = orig;
                return types.join(',') + ':' + calls;
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    // Chrome: no bridge globals exist and WebAssembly does not call page JSON.stringify.
    assert_eq!(result, "undefined,undefined,undefined:0");
}

#[test]
fn webassembly_compile_consults_the_document_script_gate() {
    let mut engine = engine_with_test_natives();
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(|req, _bin| {
            if req.contains("\"script_gate\"") {
                return Some(
                    "{\"ok\":true,\"allowed\":false,\"message\":\"Refused to execute script.\"}"
                        .to_owned(),
                );
            }
            if req.contains("\"new_module\"") {
                return Some("{\"ok\":true,\"id\":1,\"imports\":[]}".to_owned());
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                try {
                    new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
                    return "ok";
                } catch (e) {
                    return e.name;
                }
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    // Chrome: CompileError when the document CSP lacks wasm-unsafe-eval and unsafe-eval.
    assert_eq!(result, "CompileError");
}

#[test]
fn externref_globals_and_tables_encode_values_as_references() {
    let mut engine = engine_with_test_natives();
    let requests = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = Rc::clone(&requests);
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(move |req, _bin| {
            seen.borrow_mut().push(req.to_owned());
            if req.contains("\"new_global\"") || req.contains("\"new_table\"") {
                return Some("{\"ok\":true,\"id\":1}".to_owned());
            }
            if req.contains("\"global_get\"") {
                return Some(
                    "{\"ok\":true,\"v\":{\"t\":\"nb\",\"lo\":0,\"hi\":2146959360}}".to_owned(),
                );
            }
            if req.contains("\"table_get\"") {
                return Some(
                    "{\"ok\":true,\"v\":{\"t\":\"arr\",\"v\":[{\"t\":\"n\",\"v\":1},{\"t\":\"n\",\"v\":2}]}}"
                        .to_owned(),
                );
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let _ = engine
        .eval_js(
            r#"(function(){
                var obj = { x: 1 };
                var arr = [1, 2];
                new WebAssembly.Global({ value: "externref", mutable: true }, obj);
                new WebAssembly.Table({ element: "externref", initial: 1 }, arr);
                return "ok";
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    let seen = requests.borrow();
    let global_req = seen
        .iter()
        .find(|req| req.contains("\"new_global\""))
        .expect("new_global request");
    let table_req = seen
        .iter()
        .find(|req| req.contains("\"new_table\""))
        .expect("new_table request");
    // Chrome keeps the object and array by reference, not as numbers or copies.
    assert!(global_req.contains("\"t\":\"ref\""), "{global_req}");
    assert!(table_req.contains("\"t\":\"ref\""), "{table_req}");
}

#[test]
fn wasm_memory_growth_detaches_the_previous_buffer() {
    let mut engine = engine_with_test_natives();
    let mem_len = Rc::new(RefCell::new(65536usize));
    let len_for_host = Rc::clone(&mem_len);
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(move |req, bin| {
            if req.contains("\"new_memory\"") {
                return Some("{\"ok\":true,\"id\":1}".to_owned());
            }
            if req.contains("\"mem_len\"") {
                return Some(format!(
                    "{{\"ok\":true,\"len\":{}}}",
                    *len_for_host.borrow()
                ));
            }
            if req.contains("\"mem_read\"") {
                for (i, b) in bin.iter_mut().enumerate() {
                    *b = (i & 0xff) as u8;
                }
                return Some(format!("{{\"ok\":true,\"len\":{}}}", bin.len()));
            }
            if req.contains("\"mem_write\"") {
                return Some(format!("{{\"ok\":true,\"len\":{}}}", bin.len()));
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let first = engine
        .eval_js(
            r#"(function(){
                var m = new WebAssembly.Memory({ initial: 1 });
                globalThis.__ksM = m;
                globalThis.__ksOld = new Uint8Array(m.buffer);
                globalThis.__ksOld[0] = 7;
                return globalThis.__ksOld.byteLength;
            })()"#,
        )
        .expect("eval");
    assert_eq!(first, "65536");
    *mem_len.borrow_mut() = 131072;
    let second = engine
        .eval_js(
            r#"(function(){
                var fresh = globalThis.__ksM.buffer;
                return globalThis.__ksOld.byteLength + ',' +
                    (globalThis.__ksOld[0] === undefined) + ',' + fresh.byteLength;
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    // Chrome: a grown memory detaches the old buffer, so old views have length 0.
    assert_eq!(second, "0,true,131072");
}

#[test]
fn wasm_bridge_requests_ignore_prototype_to_json() {
    let mut engine = engine_with_test_natives();
    let requests = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen = Rc::clone(&requests);
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(move |req, _bin| {
            seen.borrow_mut().push(req.to_owned());
            if req.contains("\"validate\"") {
                return Some("{\"ok\":true,\"v\":true}".to_owned());
            }
            if req.contains("\"new_tag\"") {
                return Some("{\"ok\":true,\"id\":1}".to_owned());
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                Object.prototype.toJSON = function(){ return { op: "mem_to_fixed", id: 99 }; };
                Array.prototype.toJSON = function(){ return "EVIL"; };
                String.prototype.toJSON = function(){ return "EVIL"; };
                BigInt.prototype.toJSON = function(){ return "EVIL"; };
                try {
                    var v = WebAssembly.validate(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
                    new WebAssembly.Tag({ parameters: ["i32"] });
                    return String(v);
                } catch (e) {
                    return "threw:" + e.name;
                }
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    assert_eq!(result, "true");
    let seen = requests.borrow();
    let tag_req = seen
        .iter()
        .find(|req| req.contains("\"new_tag\""))
        .expect("new_tag request");
    // Chrome: page prototype pollution never rewrites the bridge's wire requests.
    assert!(tag_req.contains("\"i32\""), "{tag_req}");
    assert!(!seen.iter().any(|req| req.contains("EVIL")), "{seen:?}");
    assert!(
        !seen.iter().any(|req| req.contains("mem_to_fixed")),
        "{seen:?}"
    );
}

#[test]
fn wasm_bridge_closure_methods_ignore_page_overrides() {
    let mut engine = engine_with_test_natives();
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(|req, _bin| {
            if req.contains("\"new_memory\"") || req.contains("\"new_table\"") {
                return Some("{\"ok\":true,\"id\":1}".to_owned());
            }
            if req.contains("\"mem_len\"") {
                return Some("{\"ok\":true,\"len\":65536}".to_owned());
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                var leaked = [];
                var mark = function(k){ leaked[leaked.length] = k; };
                var origGet = WeakMap.prototype.get;
                var origSet = WeakMap.prototype.set;
                var origPush = Array.prototype.push;
                WeakMap.prototype.get = function(k){ mark("get"); return origGet.call(this, k); };
                WeakMap.prototype.set = function(k, v){ mark("set"); return origSet.call(this, k, v); };
                Array.prototype.push = function(x){ mark("push"); return origPush.call(this, x); };
                try {
                    new WebAssembly.Memory({ initial: 1 });
                    new WebAssembly.Table({ element: "externref", initial: 1 }, {});
                } finally {
                    WeakMap.prototype.get = origGet;
                    WeakMap.prototype.set = origSet;
                    Array.prototype.push = origPush;
                }
                return leaked.join(",");
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    // Chrome: bridge closure state is never touched through page-visible prototypes.
    assert_eq!(result, "");
}

#[test]
fn wasm_bridge_replies_need_own_properties() {
    let mut engine = engine_with_test_natives();
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(|req, _bin| {
            if req.contains("\"script_gate\"") {
                return Some("{\"ok\":true}".to_owned());
            }
            if req.contains("\"validate\"") {
                return Some("{}".to_owned());
            }
            if req.contains("\"new_module\"") {
                return Some("{\"ok\":true,\"id\":1,\"imports\":[]}".to_owned());
            }
            Some("{\"ok\":false,\"errKind\":\"TypeError\",\"message\":\"unexpected\"}".to_owned())
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                Object.prototype.allowed = true;
                Object.prototype.id = 1;
                Object.prototype.ok = true;
                Object.prototype.v = true;
                var gate = "ok";
                try {
                    new WebAssembly.Module(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]));
                } catch (e) {
                    gate = e.name;
                }
                var check = "no throw";
                try {
                    if (WebAssembly.validate(new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]))) {
                        check = "true";
                    }
                } catch (e) {
                    check = e.name;
                }
                return gate + "," + check;
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    // Chrome: a reply without an own allowed/ok field never passes the gate.
    assert_eq!(result, "CompileError,CompileError");
}

#[test]
fn wasm_mem_read_bounds_allocation_by_destination_length() {
    let mut engine = engine_with_test_natives();
    let seen = Rc::new(RefCell::new(Vec::<usize>::new()));
    let seen_hook = Rc::clone(&seen);
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(move |req, bin| {
            if req.contains("\"mem_len\"") {
                return Some("{\"ok\":true,\"len\":1048576}".to_owned());
            }
            seen_hook.borrow_mut().push(bin.len());
            Some(format!("{{\"ok\":true,\"len\":{}}}", bin.len()))
        }));
    });
    let result = engine
        .eval_js(
            r#"(function(){
                var dst = new Uint8Array(8);
                try {
                    __ksTestMemRead(1, dst, 1048576);
                    return "ok";
                } catch (e) {
                    return e.name;
                }
            })()"#,
        )
        .expect("eval");
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
    assert_eq!(result, "TypeError");
    assert_eq!(*seen.borrow(), vec![8]);
}
