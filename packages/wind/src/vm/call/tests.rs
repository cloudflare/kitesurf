// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for `vm::call` host method dispatch, async calls, and sloppy `this` coercion.
//! Kept out of `call.rs` so the dispatch module stays below the file line limit.

use super::*;
use alloc::format;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::compiler::bytecode::{Opcode, VerifiedChunkBody, encode_abc, encode_abx};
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
        code: Box::from([
            encode_abx(Opcode::LoadConst, 1, 0),
            encode_abx(Opcode::LoadSmi, 2, arg as u16),
            encode_abc(Opcode::CallMethodIc, 0, 1, 0),
            encode_abx(Opcode::Return, 0, 0),
        ]),
        ..ChunkBody::default()
    };
    chunk.consts.push(receiver);
    chunk.ic_atoms = Box::from([atom]);
    vm.register_chunk(VerifiedChunkBody::verified_for_test(chunk))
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
#[test]
fn reflect_construct_shortcut_and_bailouts() {
    let source = r#"(() => {
        class Base {
            constructor(a = 10, b = 20) {
                this.sum = a + b;
                this.nt = new.target === Base;
                this.argc = arguments.length;
            }
            tag() { return this.sum; }
        }
        class WithFields {
            x = 7;
            #p = 5;
            constructor(a) { this.a = a; }
            val() { return this.x + this.#p + this.a; }
        }
        function Fn(a, b) {
            this.v = (a || 0) + (b || 0);
            this.nt = new.target === Fn;
        }
        function RetObj(x) { return { custom: x }; }
        function RetPrim(x) { this.x = x; return 42; }
        function SumAll() {
            let t = 0;
            for (let i = 0; i < arguments.length; i++) t += arguments[i];
            this.t = t;
            this.n = arguments.length;
        }
        let cap = 3;
        function CapFn(x) { this.v = x + cap; }
        class Sub extends Base { constructor(a, b) { super(a, b); this.sub = 1; } }
        class ArrSub extends Array {}
        const BoundFn = Fn.bind(null, 5);
        const ProxyBase = new Proxy(Base, {});
        const arrow = () => {};
        const method = { m() {} }.m;
        function* gen() {}
        async function asyncFn() {}
        function Other() {}

        const i0 = [];
        const i1 = [3];
        const i2 = [3, 4];
        const f2 = [1.5, 2.5];
        const v2 = ["a", "b"];
        const i8 = [1, 2, 3, 4, 5, 6, 7, 8];
        const i9 = [1, 2, 3, 4, 5, 6, 7, 8, 9];
        const hole = [1, , 3];
        const getterArr = [1];
        Object.defineProperty(getterArr, "0", { get() { return 9; } });
        const arrayLike = { length: 2, 0: 4, 1: 5 };
        const typed = new Int32Array([6, 7]);
        const proxyArr = new Proxy([8, 9], {});

        let out;
        for (let i = 0; i < 12; i++) {
            const b0 = Reflect.construct(Base, i0);
            const b1 = Reflect.construct(Base, i1);
            const b2 = Reflect.construct(Base, i2);
            const bSame = Reflect.construct(Base, i2, Base);
            const bOther = Reflect.construct(Base, i2, Other);
            const wf = Reflect.construct(WithFields, [4]);
            const fn = Reflect.construct(Fn, i2);
            const fnF = Reflect.construct(Fn, f2);
            const fnV = Reflect.construct(Fn, v2);
            const ro = Reflect.construct(RetObj, [11]);
            const rp = Reflect.construct(RetPrim, [12]);
            const s8 = Reflect.construct(SumAll, i8);
            const s9 = Reflect.construct(SumAll, i9);
            const cf = Reflect.construct(CapFn, [6]);
            const sub = Reflect.construct(Sub, [2, 3]);
            const asub = Reflect.construct(ArrSub, [3]);
            const bf = Reflect.construct(BoundFn, [6]);
            const pb = Reflect.construct(ProxyBase, [1, 2]);
            const gArr = Reflect.construct(Fn, getterArr);
            const al = Reflect.construct(Fn, arrayLike);
            const ta = Reflect.construct(Fn, typed);
            const pa = Reflect.construct(Fn, proxyArr);
            const callFwd = Reflect.construct.call(null, Base, [4, 5]);
            out = [
                b0 instanceof Base, b0.sum, b0.nt, b0.argc,
                b1.sum, b1.argc,
                b2.sum, b2.argc,
                bSame instanceof Base, bSame.nt,
                bOther instanceof Other, bOther instanceof Base, bOther.sum, bOther.nt,
                wf.val(),
                fn instanceof Fn, fn.v, fn.nt,
                fnF.v, fnV.v,
                ro.custom, rp.x,
                s8.t, s8.n, s9.t, s9.n,
                cf.v,
                sub instanceof Sub, sub.sum, sub.sub,
                asub instanceof ArrSub, asub.length,
                bf instanceof Fn, bf.v,
                pb instanceof Base, pb.sum,
                gArr.v, al.v, ta.v, pa.v,
                callFwd instanceof Base, callFwd.sum,
            ].join(",");
        }
        Array.prototype[1] = 20;
        let holeRes;
        try {
            const h = Reflect.construct(SumAll, hole);
            holeRes = h.t + ":" + h.n;
        } finally {
            delete Array.prototype[1];
        }
        function Mut() {}
        for (let i = 0; i < 12; i++) Reflect.construct(Mut, []);
        const p1 = { kind: 1 };
        Mut.prototype = p1;
        const m1 = Reflect.construct(Mut, []);
        Mut.prototype = 5;
        const m2 = Reflect.construct(Mut, []);
        const errs = [];
        for (const run of [
            () => Reflect.construct(Base),
            () => Reflect.construct(Base, null),
            () => Reflect.construct(Base, 5),
            () => Reflect.construct(Base, [], undefined),
            () => Reflect.construct(Base, [], arrow),
            () => Reflect.construct(arrow, []),
            () => Reflect.construct(method, []),
            () => Reflect.construct(gen, []),
            () => Reflect.construct(asyncFn, []),
            () => Reflect.construct(123, []),
        ]) {
            try { run(); errs.push("none"); } catch (e) { errs.push(e.name); }
        }
        function Rec() { return Reflect.construct(Rec, []); }
        let recErr = "none";
        try { Reflect.construct(Rec, []); } catch (e) { recErr = e.name; }
        return [
            out,
            holeRes,
            m1.kind,
            Object.getPrototypeOf(m2) === Object.prototype,
            errs.join("+"),
            recErr,
        ].join("|");
    })()"#;
    let actual = crate::eval_fresh(source).expect("reflect construct");
    assert_eq!(
        actual,
        "true,30,true,0,23,1,7,2,true,true,true,false,7,false,16,true,7,true,4,ab,\
         11,12,36,8,45,9,9,true,5,1,true,3,true,11,true,3,9,9,13,17,true,9|24:3|1|true|\
         TypeError+TypeError+TypeError+TypeError+TypeError+TypeError+TypeError+TypeError+\
         TypeError+TypeError|RangeError"
    );
}

#[test]
fn reflect_construct_wide_parked_lazy_eviction_and_counters() {
    let list: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let wide = format!(
        "(() => {{
            class Pair {{ constructor(a, b, c) {{ this.sum = a + b + c; }} }}
            function wide() {{
                let {};
                const args = [1, 2, v299];
                let r = 0;
                for (let i = 0; i < 12; i++) r = Reflect.construct(Pair, args).sum;
                return [r, v298, v299].join();
            }}
            function* gen() {{ for (let k = 1; k <= 4; k++) yield k; }}
            let parked = 0;
            for (const x of gen()) {{
                const list = [x, 10, 20];
                parked += Reflect.construct(Pair, list).sum;
            }}
            return wide() + '|' + parked;
        }})()",
        list.join(", ")
    );
    assert_eq!(
        crate::eval_fresh(&wide).expect("wide/parked"),
        "302,298,299|130"
    );

    let mut lazy = crate::Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        lazy.eval_script(
            "class Box { constructor(a, b) { this.s = a + b; } }
             Reflect.construct(Box, [2, 3]).s + Reflect.construct(Box, [4, 5]).s",
        )
        .expect("lazy construct"),
        "14"
    );

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var Pair = class Pair { constructor(a, b) { this.s = a + b; } };")
        .expect("define");
    engine
        .eval_script("Reflect.construct(Pair, [0, 0]); Reflect.construct(Pair, [1, 1]);")
        .expect("warm");
    let before_runs = crate::counters::total(crate::counters::Event::NestedRun);
    let before_slow = crate::counters::total(crate::counters::Event::SlowCall);
    let sum = engine
        .eval_script(
            "let s = 0;
             for (let i = 0; i < 40; i++) s += Reflect.construct(Pair, [i, 1]).s;
             s",
        )
        .expect("counter loop");
    assert_eq!(sum, "820");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            crate::counters::total(crate::counters::Event::NestedRun) - before_runs,
            1
        );
        assert_eq!(
            crate::counters::total(crate::counters::Event::SlowCall) - before_slow,
            0
        );
    }
    let pair_atom = engine.realm_mut().vm.intern("Pair");
    let pair_id = engine
        .realm()
        .vm
        .global_binding(pair_atom)
        .and_then(|binding| binding.value.as_object())
        .expect("Pair global");
    assert_eq!(
        engine.realm().vm.heap.header(pair_id).flags & crate::heap::FLAG_IS_PROTO,
        0
    );
    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        engine
            .eval_script("Reflect.construct(Pair, [5, 6]).s")
            .expect("after eviction"),
        "11"
    );
}
