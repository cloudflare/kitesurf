// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for `vm::call` host method dispatch, async calls, and sloppy `this` coercion.
//! Kept out of `call.rs` so the dispatch module stays below the file line limit.

use super::*;
use crate::atom::Atom;
use crate::compiler::bytecode::{InlineCache, Opcode, encode_abc, encode_abx};
use crate::host::HostHandle;
#[derive(Default)]
struct MethodHost {
    disabled: bool,
    get_value: Value,
    method_calls: u32,
    get_calls: u32,
    call_calls: u32,
    last: Option<(Atom, HostHandle, Value, Option<i32>)>,
}
impl HostHooks<Vm> for MethodHost {
    fn host_call_method(
        &mut self,
        _vm: &mut Vm,
        h: HostHandle,
        recv: Value,
        key: Atom,
        args: &[Value],
    ) -> Option<Result<MethodCall, JsError>> {
        self.method_calls += 1;
        self.last = Some((key, h, recv, args.first().and_then(|value| value.as_i32())));
        if self.disabled {
            return None;
        }
        let value = args.first().and_then(|value| value.as_i32()).unwrap_or(0);
        Some(Ok(MethodCall::Returned(Value::from_i32(value + 100))))
    }
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        self.get_calls += 1;
        Ok(self.get_value)
    }
    fn host_call(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        self.call_calls += 1;
        Ok(Value::from_i32(55))
    }
}
fn method_chunk(vm: &mut Vm, receiver: Value, atom: Atom, arg: i32) -> ChunkId {
    let mut chunk = ChunkBody {
        max_regs: 4,
        code: vec![
            encode_abx(Opcode::LoadConst, 1, 0),
            encode_abx(Opcode::LoadSmi, 2, arg as u16),
            encode_abc(Opcode::CallMethodIc, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ],
        ..ChunkBody::default()
    };
    chunk.consts.push(receiver);
    chunk.ics.push(InlineCache::new(atom));
    vm.register_chunk(chunk)
}
#[test]
fn call_method_ic_prefers_host_call_method() {
    let mut vm = Vm::new();
    let atom = vm.intern("step");
    let receiver = vm.alloc_host_object(HostHandle::new(5), false);
    vm.root_temp(receiver);
    let mut host = MethodHost::default();
    let chunk = method_chunk(&mut vm, receiver, atom, 7);
    let result = vm
        .execute_chunk(chunk, Value::UNDEFINED, &[], &mut host)
        .expect("host method call");
    assert_eq!(result, Value::from_i32(107));
    assert_eq!(
        (host.method_calls, host.get_calls, host.call_calls),
        (1, 0, 0)
    );
    assert_eq!(
        host.last,
        Some((atom, HostHandle::new(5), receiver, Some(7)))
    );
}
#[test]
fn a_host_property_that_is_no_function_is_named_in_the_error() {
    struct MissingMethod;
    impl HostHooks<Vm> for MissingMethod {
        fn host_call_method(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            _key: Atom,
            _args: &[Value],
        ) -> Option<Result<MethodCall, JsError>> {
            Some(Ok(MethodCall::NotCallable(Value::UNDEFINED)))
        }
    }
    let mut realm = crate::realm::Realm::new().expect("realm");
    let list = realm.vm.alloc_host_object(HostHandle::new(5), false);
    realm.vm.root_temp(list);
    let atom = realm.vm.intern("list");
    realm.vm.declare_global(atom, list, true);
    let error = realm
        .eval_value("list.add(1)", &mut MissingMethod)
        .expect_err("not a function");
    assert_eq!(error.message, "list.add is not a function");
}
#[test]
fn call_method_ic_falls_back_when_host_returns_none() {
    let mut vm = Vm::new();
    let atom = vm.intern("step");
    let receiver = vm.alloc_host_object(HostHandle::new(5), false);
    let callable = vm.alloc_host_object(HostHandle::new(7), true);
    vm.root_temp(receiver);
    vm.root_temp(callable);
    let mut host = MethodHost {
        disabled: true,
        get_value: callable,
        ..MethodHost::default()
    };
    let chunk = method_chunk(&mut vm, receiver, atom, 3);
    let result = vm
        .execute_chunk(chunk, Value::UNDEFINED, &[], &mut host)
        .expect("host fallback call");
    assert_eq!(result, Value::from_i32(55));
    assert_eq!(
        (host.method_calls, host.get_calls, host.call_calls),
        (1, 1, 1)
    );
}
#[test]
fn async_calls_return_promises() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        var rejected = 0, awaited = 0, flat = 0, err = "", arrowErr = "";
        (async () => { throw 1; })().catch(e => { rejected = e; });
        (async () => { awaited = await 41 + 1; })();
        async function g() { return Promise.resolve(7); }
        g().then(v => { flat = v; });
        try { new (async function () {})(); } catch (e) { err = e.name; }
        try { new (async () => {})(); } catch (e) { arrowErr = e.name; }
        var isPromise = (async () => 42)() instanceof Promise;
    "#;
    engine.eval_script(setup).expect("setup");
    let mut eval = |src: &str| engine.eval_script(src).expect("eval");
    let checks = "[isPromise, rejected, awaited, flat, err, arrowErr].join('|')";
    assert_eq!(eval(checks), "true|1|42|7|TypeError|TypeError");
    assert_eq!(eval("(function () { return 5; })()"), "5");
}
#[test]
fn sloppy_this_coercion_binds_global_and_boxes_primitives() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        var obj = {};
        var bare = (function () { return this; })();
        function setGlobal() { this.p2 = 1; }
        setGlobal();
        var boxed = (function () { return this; }).call("s");
        var nullish = (function () { return this; }).apply(null, []);
        var nested = (function () { return (function () { return this; })(); })();
        var arrow = (function () { return () => this; }).call(obj);
        var strictUndef = (function () { "use strict"; return this; })();
        var strictPrim = (function () { "use strict"; return this; }).call(1);
    "#;
    engine.eval_script(setup).expect("setup");
    let mut eval = |src: &str| engine.eval_script(src).expect("eval");
    let checks = "[bare === globalThis, globalThis.p2, typeof boxed, boxed.valueOf(), \
        nullish === globalThis, nested === globalThis, arrow() === obj, \
        strictUndef === undefined, strictPrim === 1].join('|')";
    assert_eq!(eval(checks), "true|1|object|s|true|true|true|true|true");
}
