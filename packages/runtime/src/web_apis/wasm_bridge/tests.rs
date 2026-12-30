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
                globalThis.__ksWasmInvokeCb = function(cbId, argsJson) {
                    var args = JSON.parse(argsJson);
                    var d = args[0] ? args[0].v : 0;
                    globalThis.__maxDepth = Math.max(globalThis.__maxDepth, d);
                    if (__ksTestActivePresent()) globalThis.__activeDuringCb = true;
                    var junk = [];
                    for (var i = 0; i < 32; i++) junk.push({ i: i, s: 'garbage' + i });
                    __ksTestCollect();
                    if (d < 3) __ksWasmCallNum(1, d + 1);
                    return JSON.stringify({ ok: true, v: { t: 'n', v: d } });
                };
                __ksWasmCallNum(1, 1);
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
                var ok = __ksWasmMemRead(1, dst, 1048576);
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
                    __ksWasmMemRead(1, dst, 8);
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
