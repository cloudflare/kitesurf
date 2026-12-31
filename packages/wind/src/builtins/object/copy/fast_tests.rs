// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edge-case, prototype-mutation, host-object, and GC tests for the plain `Object` fast paths.
//! Each test warms a cache before mutating prototypes or collecting garbage to exercise guards.
use alloc::vec;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::JsError;
use crate::host::{HostHandle, HostHooks, PropDesc};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::name_lists::has_cached_shape_keys;
use crate::vm::{Vm, ops};
use crate::{DefaultHost, Engine};
fn run(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"))
}
fn live_after(engine: &mut Engine, source: &str) -> usize {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"));
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    vm.heap.live_bytes()
}
#[derive(Default)]
struct PageHost {
    define_calls: u32,
    own_keys_calls: u32,
    has_calls: u32,
}
impl HostHooks<Vm> for PageHost {
    fn host_own_keys(&mut self, vm: &mut Vm, _h: HostHandle) -> Result<Vec<Value>, JsError> {
        self.own_keys_calls += 1;
        Ok(vec![Value::from_string(vm.heap.strings.intern_str("k"))])
    }
    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        let Some(id) = key.as_string() else {
            return Ok(None);
        };
        let name = vm.heap.strings.to_rust_string_lossy(id);
        let desc = match name.as_str() {
            "k" => Some(PropDesc::data(Value::from_i32(7), true, true, true)),
            "value" => Some(PropDesc::data(Value::from_i32(9), true, true, true)),
            _ => None,
        };
        Ok(desc)
    }
    fn host_has_prop(&mut self, vm: &mut Vm, _h: HostHandle, key: Value) -> Result<bool, JsError> {
        self.has_calls += 1;
        let Some(id) = key.as_string() else {
            return Ok(false);
        };
        let name = vm.heap.strings.to_rust_string_lossy(id);
        Ok(matches!(name.as_str(), "k" | "value"))
    }

    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        let value = match vm.atoms.resolve(key) {
            Some("k") => 7,
            Some("value") => 9,
            _ => return Ok(Value::UNDEFINED),
        };
        Ok(Value::from_i32(value))
    }

    fn host_define_own_prop(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
        _key: Value,
        _desc: PropDesc,
    ) -> Result<bool, JsError> {
        self.define_calls += 1;
        Ok(true)
    }
}
#[test]
fn define_property_observes_mutated_object_prototype_and_error_order() {
    let source = "
        const a = Object.defineProperty({}, 'x', { value: 1 });
        const d0 = Object.getOwnPropertyDescriptor(a, 'x');
        const nullDesc = Object.create(null);
        nullDesc.value = 5;
        nullDesc.enumerable = true;
        const b = Object.defineProperty({}, 'y', nullDesc);
        const bads = [{ set: 1, get: 2 }, { get: 1, value: 2 }, { get: undefined, value: 1 }];
        const errs = [];
        for (const bad of bads) {
            try { Object.defineProperty({}, 'z', bad); errs.push('ok'); }
            catch (e) { errs.push(e.message.slice(0, 7)); }
        }
        Object.prototype.enumerable = true;
        const c = Object.defineProperty({}, 'p', { value: 3 });
        const d1 = Object.getOwnPropertyDescriptor(c, 'p');
        delete Object.prototype.enumerable;
        let seen = 0;
        Object.defineProperty(Object.prototype, 'writable', {
            configurable: true,
            get() { seen++; return true; },
        });
        const e = Object.defineProperty({}, 'q', { value: 4 });
        const d2 = Object.getOwnPropertyDescriptor(e, 'q');
        delete Object.prototype.writable;
        const frozen = Object.freeze({});
        let frozeErr = '';
        try { Object.defineProperty(frozen, 'f', { value: 1 }); }
        catch (err) { frozeErr = err.name; }
        const sym = Symbol('s');
        const withSym = Object.defineProperty({}, sym, { value: 8, enumerable: true });
        const withIdx = Object.defineProperty({}, '0', { value: 6, enumerable: true });
        [
            d0.value, d0.writable, d0.enumerable, d0.configurable,
            b.y, errs.join('|'), d1.enumerable, seen, d2.writable,
            frozeErr, withSym[sym], withIdx[0],
        ].join(',')
    ";
    assert_eq!(
        run(source),
        "1,false,false,false,5,Getter |Getter |Invalid,true,1,true,TypeError,8,6"
    );
}
#[test]
fn assign_guards_prototypes_flags_symbols_indices_overflow_and_old_target() {
    let source = "
        const src = { a: 1, b: 2, c: 3 };
        const warm = Object.assign({}, src);
        let setterVal = 0;
        Object.defineProperty(Object.prototype, 'b', {
            configurable: true,
            set(v) { setterVal = v; },
        });
        const withSetter = Object.assign({}, src);
        delete Object.prototype.b;
        Object.defineProperty(Object.prototype, 'a', {
            configurable: true,
            value: 99,
            writable: false,
        });
        let roErr = '';
        try { Object.assign({}, src); } catch (e) { roErr = e.name; }
        delete Object.prototype.a;
        const frozenSrc = Object.freeze({ a: 1, b: 2 });
        const fromFrozen = Object.assign({}, frozenSrc);
        fromFrozen.a = 10;
        const frozenDst = Object.freeze({});
        let dstErr = '';
        try { Object.assign(frozenDst, src); } catch (e) { dstErr = e.name; }
        const nonEnum = Object.defineProperty({ a: 1 }, 'h', { value: 2, enumerable: false });
        const copiedNonEnum = Object.assign({}, nonEnum);
        let getterHits = 0;
        const withGetter = { get a() { getterHits++; return 5; } };
        const copiedGetter = Object.assign({}, withGetter);
        const s = Symbol('k');
        const symFirst = {};
        symFirst[s] = 1;
        symFirst.a = 2;
        const symCopy = Object.assign({}, symFirst);
        const idxSrc = { b: 2, 0: 1 };
        const idxCopy = Object.assign({}, idxSrc);
        const big = {};
        for (let i = 0; i < 12; i++) big['p' + i] = i;
        const bigCopy = Object.assign({}, big);
        const protoPayload = JSON.parse('{\"__proto__\":{\"inherited\":42}}');
        const withProto = Object.assign({}, protoPayload);
        const multi = Object.assign({}, src, { b: 20, d: 4 });
        [
            warm.c, setterVal, 'b' in withSetter, roErr,
            fromFrozen.a, dstErr, 'h' in copiedNonEnum,
            getterHits, copiedGetter.a,
            Object.keys(symCopy).join() + ':' + symCopy[s],
            Object.keys(idxCopy).join(),
            bigCopy.p0 + bigCopy.p11,
            withProto.inherited,
            multi.a + multi.b + multi.d,
        ].join(',')
    ";
    assert_eq!(
        run(source),
        "3,2,false,TypeError,10,TypeError,false,1,5,a:1,0,b,11,42,25"
    );
}
#[test]
fn assign_into_old_empty_target_keeps_young_values_alive() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var oldTarget = {}; 0")
        .expect("setup oldTarget");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    let result = engine
        .eval_script(
            "var src = { a: { v: 11 }, b: { v: 22 }, c: { v: 33 } }; \
             Object.assign(oldTarget, src); src = null; 0",
        )
        .expect("assign");
    assert_eq!(result, "0");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    let sum = engine
        .eval_script("oldTarget.a.v + oldTarget.b.v + oldTarget.c.v")
        .expect("read");
    assert_eq!(sum, "66");
}
#[test]
fn keys_values_entries_handle_symbols_indices_non_enum_accessors_and_proxies() {
    let source = "
        const sym = Symbol('s');
        const plain = { [sym]: 9, a: 1, b: 2 };
        Object.defineProperty(plain, 'hidden', { value: 3, enumerable: false });
        const withIdx = { b: 2, 1: 10, a: 1, 0: 20 };
        const withDel = { a: 1 };
        withDel[0] = 5;
        delete withDel[0];
        const withAcc = { get a() { delete this.b; return 1; }, b: 2, c: 3 };
        const empty = {};
        let trapCalls = 0;
        const proxied = new Proxy({ a: 1, b: 2 }, {
            ownKeys(t) { trapCalls++; return Reflect.ownKeys(t); },
        });
        const descProxy = new Proxy({ value: 42 }, {
            get(t, k) { trapCalls++; return t[k]; },
        });
        const defViaProxy = Object.defineProperty({}, 'p', descProxy);
        const assignViaProxy = Object.assign({}, proxied);
        [
            Object.keys(plain).join(':'),
            Object.values(plain).join(':'),
            Object.entries(plain).map(p => p.join('=')).join(':'),
            Object.keys(withIdx).join(':'),
            Object.keys(withDel).join(':'),
            Object.values(withAcc).join(':'),
            Object.keys(empty).length,
            Object.keys(proxied).join(':'),
            defViaProxy.p,
            assignViaProxy.b,
            trapCalls >= 3,
        ].join(',')
    ";
    assert_eq!(run(source), "a:b,1:2,a=1:b=2,0:1:b:a,a,1:3,0,a:b,42,2,true");
}
#[test]
fn shape_keys_survive_young_gc_evict_past_limit_and_drop_dead_strings() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var o = { firstName: 1, secondName: 2, thirdName: 3 }; \
        Object.keys(o).join()";
    assert_eq!(
        engine.eval_script(setup).expect("warm"),
        "firstName,secondName,thirdName"
    );
    let shape = {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.atoms.intern("o");
        let id = vm
            .global_binding(atom)
            .and_then(|b| b.value.as_object())
            .expect("o");
        let shape = vm.heap.shape_of(id);
        assert!(has_cached_shape_keys(vm, shape));
        shape
    };
    let churn = "var n = 0; for (var i = 0; i < 600; i++) n += Object.keys(o).length; n";
    assert_eq!(engine.eval_script(churn).expect("churn"), "1800");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert!(has_cached_shape_keys(&engine.realm_mut().vm, shape));
    assert_eq!(
        engine
            .eval_script("Object.entries(o).map(e => e.join('=')).join(',')")
            .expect("entries after young gc"),
        "firstName=1,secondName=2,thirdName=3"
    );
    let many = "
        let ok = true;
        const objs = [];
        for (let i = 0; i < 90; i++) {
            const x = {};
            x['k' + i] = i;
            x.tail = i + 1;
            objs.push(x);
            if (Object.keys(x).join(',') !== 'k' + i + ',tail') ok = false;
        }
        if (Object.keys(objs[0]).join(',') !== 'k0,tail') ok = false;
        ok
    ";
    assert_eq!(engine.eval_script(many).expect("eviction"), "true");
    let before = live_after(&mut engine, "var tmp = { alphaKey: 1, betaKey: 2 }; 0");
    engine
        .eval_script("for (var j = 0; j < 200; j++) Object.keys(tmp); 0")
        .expect("loop");
    let after = live_after(&mut engine, "0");
    assert!(
        after <= before + 512,
        "dead key strings leaked: {before} -> {after}"
    );
}
#[test]
fn cached_own_keys_isolate_mutations_and_survive_gc() {
    let source = "
        const o = { a: 1, b: 2, c: 3 };
        const k1 = Object.keys(o);
        k1.push('evil');
        k1[0] = 'mutated';
        const k2 = Object.keys(o);
        const child = Object.create({ inherited: 99 });
        child.x = 1;
        child.y = 2;
        const ck1 = Object.keys(child);
        const ck2 = Object.keys(child);
        const mut = { a: 1, b: 2 };
        Object.keys(mut);
        Object.defineProperty(mut, 'a', { enumerable: false });
        const afterHide = Object.keys(mut);
        const idx = { b: 2, a: 1 };
        Object.keys(idx);
        idx[1] = 10;
        idx[0] = 20;
        const afterIdx = Object.keys(idx);
        const sym = Symbol('s');
        const withSym = { a: 1, [sym]: 2, b: 3 };
        Object.keys(withSym);
        const symKeys = Object.keys(withSym);
        [
          k2.join(), ck1.join(), ck2.join(),
          afterHide.join(), afterIdx.join(), symKeys.join(),
        ].join('|')
    ";
    assert_eq!(run(source), "a,b,c|x,y|x,y|b|0,1,b,a|a,b");
    let mut engine = Engine::new().expect("engine");
    let warm = "var o = { alpha: 1, beta: 2 };
        Object.keys(o); Object.keys(o).join()";
    assert_eq!(engine.eval_script(warm).expect("warm"), "alpha,beta");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine.eval_script("Object.keys(o).join()").expect("young"),
        "alpha,beta"
    );
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("Object.keys(o).join() + '|' + Object.keys(o).join()")
            .expect("full"),
        "alpha,beta|alpha,beta"
    );
}
#[test]
fn page_host_objects_bypass_plain_fast_paths() {
    let mut realm = Realm::new().expect("realm");
    let mut host = PageHost::default();
    let page = realm.vm.alloc_host_object(HostHandle::new(1), false);
    let atom = realm.vm.intern("page");
    realm.vm.declare_global(atom, page, true);
    let source = "
        const k = Object.keys(page).join();
        const a = Object.assign({}, page);
        const d = Object.defineProperty({}, 'x', page);
        Object.defineProperty(page, 'y', { value: 1 });
        [k, a.k, d.x].join(',')
    ";
    let value = realm.vm.eval_source(source, &mut host).expect("eval");
    let text = ops::to_string_value_with_host(&mut realm.vm, &mut host, value).expect("str");
    let id = text.as_string().expect("string");
    assert_eq!(realm.vm.heap.strings.to_rust_string_lossy(id), "k,7,9");
    assert!(host.own_keys_calls >= 2);
    assert!(host.has_calls >= 1);
    assert_eq!(host.define_calls, 1);
}
#[test]
fn entries_fast_handles_empty_single_inline_overflow_mutations_and_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var o1 = { a: 1 }, o3 = { a: 1, b: 2, c: 3 }; 0")
        .expect("setup");
    let result = engine
        .eval_script(
            r#"(() => {
                const fmt = (o) => Object.entries(o).map((p) => p[0] + ':' + p[1]).join(',');
                const o0 = {};
                const first1 = fmt(o1);
                const e1 = Object.entries(o1);
                e1[0][1] = 9;
                e1[0] = ['mut', 0];
                e1.push(['extra', 1]);
                const e1b = fmt(o1);
                const k1 = Object.keys(o1).join(',');
                const first3 = fmt(o3);
                const e3 = Object.entries(o3);
                e3[0][1] = 7;
                e3[1][0] = 'x';
                e3.push(['extra', 1]);
                const e3b = fmt(o3);
                const k3 = Object.keys(o3).join(',');
                const o5 = { a: 1, b: 2, c: 3, d: 4 };
                o5.e = 5;
                const o10 = {
                    a: 1, b: 2, c: 3, d: 4, e: 5,
                    f: 6, g: 7, h: 8, i: 9, j: 10,
                };
                const nonEnum = { a: 2 };
                Object.defineProperty(nonEnum, 'h', { value: 9, enumerable: false });
                const withSym = { a: 3, [Symbol('s')]: 4 };
                const withIdx = { a: 1, 0: 'z' };
                const deleting = { a: 1, get b() { delete this.c; return 2; }, c: 3 };
                const d = {};
                for (let i = 0; i < 80; i++) d['k' + i] = i;
                return [
                    fmt(o0), first1, e1b, k1,
                    first3, e3b, k3,
                    fmt(o5), Object.entries(o10).length,
                    fmt(nonEnum), fmt(withSym), fmt(withIdx), fmt(deleting),
                    Object.entries(d).length,
                ].join('|');
            })()"#,
        )
        .expect("entries");
    assert_eq!(
        result,
        "|a:1|a:1|a|a:1,b:2,c:3|a:1,b:2,c:3|a,b,c|a:1,b:2,c:3,d:4,e:5|10|a:2|a:3|0:z,a:1|a:1,b:2|80"
    );
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let after = engine
        .eval_script(
            "Object.entries(o1).map((p) => p.join(':')).join(',') + '|' \
             + Object.entries(o1).map((p) => p.join(':')).join(',') + '|' \
             + Object.entries(o3).map((p) => p.join(':')).join(',') + '|' \
             + Object.entries(o3).map((p) => p.join(':')).join(',')",
        )
        .expect("after gc");
    assert_eq!(after, "a:1|a:1|a:1,b:2,c:3|a:1,b:2,c:3");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
#[test]
fn object_spread_and_assign_shortcuts_cover_old_gen_primitives_and_fallbacks() {
    let mut engine = Engine::new().expect("engine");
    let spread = engine
        .eval_script(
            r#"(() => {
                const o1 = { a: 1 };
                const o3 = { a: 1, b: 2, c: 3 };
                const basic = Object.entries({ ...{}, x: 9 })
                    .map((p) => p.join(':')).join(',');
                const one = Object.values({ ...o1, b: 2 }).join(',');
                const three = Object.values({ ...o3, d: 4 }).join(',');
                const o6 = { a: 1, b: 2, c: 3, d: 4 };
                o6.e = 5;
                o6.f = 6;
                const overflow = { ...o6, g: 7 };
                const overflowOut = [overflow.a, overflow.f, overflow.g].join(',');
                const prim = [null, undefined, 42, true, Symbol('x')];
                const primOk = prim.every((v) => Object.keys({ ...v }).length === 0);
                const strSpread = { ...'ab' };
                const primOut = (primOk ? '' : 'bad')
                    + Object.keys(strSpread).join(',')
                    + ':' + Object.values(strSpread).join('');
                const { b, ...rest } = o3;
                const restOut = Object.keys(rest).length + ':' + Object.keys(rest).join(',');
                const sym = Symbol('s');
                const mixed = { a: 2, [sym]: 3 };
                Object.defineProperty(mixed, 'h', { value: 8, enumerable: false });
                const mixedCopy = { ...mixed };
                const mixedOut = ['h' in mixedCopy, mixedCopy.a, mixedCopy[sym]].join(',');
                const getterSrc = {
                    a: 1,
                    get b() { delete this.c; return 10; },
                    c: 3,
                };
                const getterCopy = { ...getterSrc };
                const getterOut = [getterCopy.a, getterCopy.b, 'c' in getterCopy].join(',');
                let setterSeen = 0;
                Object.defineProperty(Object.prototype, 'protoKey', {
                    set(v) { setterSeen = v; },
                    configurable: true,
                });
                const protoCopy = { ...{ protoKey: 5 } };
                delete Object.prototype.protoKey;
                const protoOut = [setterSeen, protoCopy.protoKey].join(',');
                return [
                    basic, one, three, overflowOut, primOut,
                    restOut, mixedOut, getterOut, protoOut,
                ].join('|');
            })()"#,
        )
        .expect("spread");
    assert_eq!(
        spread,
        "x:9|1,2|1,2,3,4|1,6,7|0,1:ab|2:a,c|false,2,3|1,10,false|0,5"
    );
    let assign = engine
        .eval_script(
            r#"(() => {
                const three = Object.assign({}, { a: 1 }, { b: 2 });
                const threeOut = Object.values(three).join(',');
                const nonEmpty = Object.assign({ a: 9 }, { b: 8 });
                const nonEmptyOut = Object.values(nonEmpty).join(',');
                let setterSeen = 0;
                Object.defineProperty(Object.prototype, 'setKey', {
                    set(v) { setterSeen = v; },
                    configurable: true,
                });
                const setterTarget = Object.assign({}, { setKey: 1 });
                delete Object.prototype.setKey;
                const setterOut = [setterSeen, 'setKey' in setterTarget].join(',');
                let nullErr = '';
                try {
                    Object.assign(null, { a: 1 });
                } catch (e) {
                    nullErr = e.name;
                }
                return [threeOut, nonEmptyOut, setterOut, nullErr].join('|');
            })()"#,
        )
        .expect("assign fallback");
    assert_eq!(assign, "1,2|9,8|1,false|TypeError");
    engine
        .eval_script("var oldSrc = { a: 1, b: 2, c: 3 }; var oldTarget = {}; 0")
        .expect("old setup");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine
        .eval_script(
            "var spOld = { ...oldSrc, d: 4 }; \
             Object.assign(oldTarget, { a: { v: 7 }, b: 2, c: 3 }); 0",
        )
        .expect("old copy");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    let old = engine
        .eval_script(
            "spOld.a + ',' + spOld.c + ',' + spOld.d + '|' + oldTarget.a.v + ',' + oldTarget.c",
        )
        .expect("old read");
    assert_eq!(old, "1,3,4|7,3");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
#[test]
fn entries_recycles_spare_buffers_across_sizes_and_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var o1 = { a: { tag: 1 } };
             var o2 = { a: 1, b: { tag: 2 } };
             var o3 = { a: 1, b: 2, c: { tag: 3 } };
             var o4 = { a: 1, b: 2, c: 3, d: { tag: 4 } };
             var o5 = { a: 1, b: 2, c: 3, d: 4, e: 5 };
             var ov = {};
             ov.p1 = 1; ov.p2 = 2; ov.p3 = 3; ov.p4 = 4; ov.p5 = 5; ov.p6 = 6; ov.p7 = 7;
             for (var i = 0; i < 32; i++) {
                 Object.entries(o3);
             }
             var popped = Object.entries(o2);
             popped[0].pop();
             popped = null;",
        )
        .expect("burst");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine
        .eval_script(
            "var e1 = Object.entries(o1);
             var e2 = Object.entries(o2);
             var e3 = Object.entries(o3);
             var e4 = Object.entries(o4);
             var e5 = Object.entries(o5);
             var eov = Object.entries(ov);",
        )
        .expect("entries");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let out = engine
        .eval_script(
            "[
                 e1.length + ':' + e1[0][0] + '=' + e1[0][1].tag,
                 e2.length + ':' + e2[0][1] + ',' + e2[1][1].tag,
                 e3.length + ':' + e3[0][0] + e3[1][0] + e3[2][0] + '=' + e3[2][1].tag,
                 e4.length + ':' + e4[3][0] + '=' + e4[3][1].tag,
                 e5.length + ':' + e5[4][0] + '=' + e5[4][1],
                 eov.length + ':' + eov[0][1] + ',' + eov[6][1],
             ].join('|')",
        )
        .expect("read");
    assert_eq!(out, "1:a=1|2:1,2|3:abc=3|4:d=4|5:e=5|7:1,7");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let cloned = engine.realm().vm.heap.clone();
    assert_eq!(cloned.elements.spares_capacity_bytes(), 0);
    engine.realm_mut().vm.heap.trim(true);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
#[test]
fn fused_object_spread_covers_fast_paths_edge_cases_and_gc() {
    let out = run(r#"(() => {
        const o1 = { a: 1 };
        const o2 = { a: 1, b: 2 };
        const o3 = { a: 1, b: 2, c: 3 };
        const oDel = { a: 1, b: 2, c: 3, d: 4 };
        delete oDel.d;
        const o6 = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6 };
        const o9 = { p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8 };
        let selfObj = { a: 1, b: 2, c: 3 };
        selfObj = { ...selfObj, d: 4 };
        const s1 = { ...o1, b: 2 };
        const s2 = { ...o2, c: 3 };
        const s3 = { ...o3, d: 4 };
        const sDel = { ...oDel, e: 5 };
        const s6 = { ...o6, g: 7 };
        const s9 = { ...o9, p9: 9 };
        const chain = { ...o1, ...o2, z: 9 };
        const prims = [
            Object.keys({ ...null, d: 4 }).join(","),
            Object.keys({ ...undefined, d: 4 }).join(","),
            Object.keys({ ...42, d: 4 }).join(","),
            Object.keys({ ...true, d: 4 }).join(","),
            Object.keys({ ...{}, d: 4 }).join(","),
            (() => { const x = { ..."ab", c: 3 }; return x[0] + x[1] + x.c; })(),
        ].join(";");
        const sym = Symbol("k");
        const symSrc = { a: 1, [sym]: 8 };
        const symDst = { ...symSrc, b: 2 };
        const numSrc = { 0: "z", 1: "o", a: 5 };
        const numDst = { ...numSrc, b: 6 };
        const protoKeySrc = JSON.parse("{\"__proto__\":7,\"a\":1}");
        const protoKeyDst = { ...protoKeySrc, b: 2 };
        const protoKeyOk = Object.getPrototypeOf(protoKeyDst) === Object.prototype
            && Object.prototype.hasOwnProperty.call(protoKeyDst, "__proto__")
            && protoKeyDst["__proto__"] === 7 && protoKeyDst.a === 1 && protoKeyDst.b === 2;
        const protoSrc = { a: 10, b: 20 };
        const child = Object.create(protoSrc);
        const protoDst = { ...protoSrc, c: 30 };
        const assignProto = Object.assign(Object.create(protoSrc), protoSrc);
        const getterSrc = { a: 1, get b() { delete this.c; return 11; }, c: 3 };
        const getterDst = { ...getterSrc, d: 4 };
        let tdzErr = "";
        try { (() => { const r = { ...x, a: 1 }; let x = { b: 2 }; return r; })(); }
        catch (e) { tdzErr = e.name; }
        let throwErr = "";
        try { const r = { ...(() => { throw new RangeError("bad"); })(), a: 1 }; }
        catch (e) { throwErr = e.name + ":" + e.message; }
        return [
            selfObj.a + "," + selfObj.d,
            s1.a + "," + s1.b + ":" + ("c" in s1),
            s2.a + "," + s2.b + "," + s2.c,
            s3.a + "," + s3.c + "," + s3.d,
            sDel.a + "," + sDel.c + "," + ("d" in sDel) + "," + sDel.e,
            s6.a + "," + s6.f + "," + s6.g,
            s9.p0 + "," + s9.p8 + "," + s9.p9,
            chain.a + "," + chain.b + "," + chain.z,
            prims,
            symDst.a + "," + symDst[sym] + "," + symDst.b,
            numDst[0] + numDst[1] + numDst.a + numDst.b,
            protoKeyOk,
            child.a + ":" + protoDst.a + "," + protoDst.c + ":" + assignProto.a + ","
                + (Object.getPrototypeOf(assignProto) === protoSrc),
            getterDst.a + "," + getterDst.b + "," + ("c" in getterDst) + "," + getterDst.d,
            tdzErr,
            throwErr,
        ].join("|");
    })()"#);
    assert_eq!(
        out,
        "1,4|1,2:false|1,2,3|1,3,4|1,3,false,5|1,6,7|0,8,9|1,2,9|d;d;d;d;d;ab3|\
         1,8,2|zo56|true|10:10,30:10,true|1,11,false,4|ReferenceError|RangeError:bad"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var oldSrc = { a: { tag: 11 }, b: { tag: 22 }, c: { tag: 33 } };
             var oldEmpty = {};
             var gcGetter = {
                 a: { tag: 44 },
                 get b() {
                     for (var i = 0; i < 4096; i++) { var t = { k: i }; }
                     return { tag: 55 };
                 },
                 c: { tag: 66 },
             };",
        )
        .expect("gc setup");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine
        .eval_script(
            "var spreadFast = { ...oldSrc, d: { tag: 77 } };
             var spreadGc = { ...gcGetter, d: { tag: 88 } };
             Object.assign(oldEmpty, { a: { tag: 99 }, b: 2, c: 3 });",
        )
        .expect("spread with gc");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    let gc_out = engine
        .eval_script(
            "[
                 spreadFast.a.tag + ',' + spreadFast.c.tag + ',' + spreadFast.d.tag,
                 spreadGc.a.tag + ',' + spreadGc.b.tag + ',' + spreadGc.c.tag + ','
                     + spreadGc.d.tag,
                 oldEmpty.a.tag + ',' + oldEmpty.c,
             ].join('|')",
        )
        .expect("gc read");
    assert_eq!(gc_out, "11,33,77|44,55,66,88|99,3");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
#[test]
fn spread_wide_plain_source_and_accessor_slow_path() {
    let out = run(r#"(() => {
        const src = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6 }, copy = { ...src }, over = { ...src, b: 20, g: 7 };
        let seen = 0; const acc = { a: 1, get b() { seen++; return 2; }, c: 3, d: 4, e: 5, f: 6 }, fallback = { ...acc };
        return [copy.a + copy.f, over.b + over.g + over.c, fallback.b, seen].join(',');
    })()"#);
    assert_eq!(out, "7,30,2,1");
}
#[test]
fn object_rest_plain_excluding_and_elements_slow_path() {
    let out = run(r#"(() => {
        const user = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1] };
        const { id, role = 'guest', ...rest } = user, src = { a: 1, get b() { return 2; }, c: 3 }, { a, ...acc } = src;
        const withSym = { a: 1, [Symbol.for('s')]: 5, b: 2 }, { a: a2, ...symRest } = withSym, idx = { b: 2, 0: 1 }, { ...all } = idx;
        return [Object.keys(rest).join(':'), rest.role, rest.tags[0], a + acc.b + acc.c, symRest[Symbol.for('s')] + symRest.b, Object.keys(all).join(':')].join(',');
    })()"#);
    assert_eq!(out, "name:email:age:admin:tags,,1,6,7,0:b");
}
#[test]
fn from_entries_dense_pairs_and_general_slow_paths() {
    let out = run(r#"(() => {
        const obj = Object.fromEntries([['a', 1], ['b', 2], ['a', 3]]), sym = Symbol('s');
        const mixed = Object.fromEntries([[sym, 4], ['0', 5]]), general = Object.fromEntries([{ 0: 'x', 1: 1, get 2() { return 2; } }, ['y', 2]]);
        let err = ''; try { Object.fromEntries([['k', 1], 'no']); } catch (e) { err = e.name; }
        return [Object.keys(obj).join(':'), obj.a, mixed[sym] + mixed[0], general.x + general.y, err, Object.keys(Object.fromEntries([])).length].join(',');
    })()"#);
    assert_eq!(out, "a:b,3,9,3,TypeError,0");
}
#[test]
fn from_entries_plain_map_fast_path_and_key_edge_cases() {
    let out = run(r#"(() => {
        const empty0 = Object.fromEntries(new Map());
        const cleared = new Map([["x", 1]]);
        cleared.clear();
        const empty1 = Object.fromEntries(cleared);

        const m12 = new Map(Array.from({ length: 12 }, (_, i) => ["v" + i, i * 10]));
        const cold12 = Object.fromEntries(m12);
        const warm12 = Object.fromEntries(m12);
        const d11 = Object.getOwnPropertyDescriptor(warm12, "v11");

        const gcMap = new Map(Array.from({ length: 10 }, (_, i) => ["k" + i, { n: i, s: "val" + i }]));
        const gcObj = Object.fromEntries(gcMap);

        const holed = new Map([["a", 1], ["b", 2], ["c", 3]]);
        holed.delete("a");
        holed.set("a", 4);
        const holedObj = Object.fromEntries(holed);

        const protoObj = Object.fromEntries(new Map([["__proto__", { x: 7 }], ["k", 9]]));
        let setterCalls = 0;
        Object.defineProperty(Object.prototype, "v0", {
            configurable: true,
            set() { setterCalls++; },
        });
        const noSetter = Object.fromEntries(new Map([["v0", 55]]));
        delete Object.prototype.v0;

        const sym = Symbol("s");
        const symObj = Object.fromEntries(new Map([[sym, 1], ["01", 2], ["4294967295", 3], ["z", 4]]));

        const idxObj = Object.fromEntries(new Map([
            ["b", 1], ["2", 2], [0, 3], ["0", 4], [1, 5], ["1", 6], [null, 7], ["null", 8], ["a", 9],
        ]));

        const bigMap = new Map(Array.from({ length: 70 }, (_, i) => ["k" + i, i]));
        const bigObj = Object.fromEntries(bigMap);

        return [
            Object.keys(empty0).length + ":" + Object.keys(empty1).length,
            Object.keys(cold12).join(",") === Object.keys(warm12).join(","),
            warm12.v0 + ":" + warm12.v7 + ":" + warm12.v8 + ":" + warm12.v11,
            d11.writable && d11.enumerable && d11.configurable,
            gcObj.k0.s + ":" + gcObj.k7.n + ":" + gcObj.k8.s + ":" + gcObj.k9.n,
            Object.keys(holedObj).join(":") + "=" + holedObj.a,
            (Object.getPrototypeOf(protoObj) === Object.prototype) + ":"
                + Object.prototype.hasOwnProperty.call(protoObj, "__proto__") + ":"
                + protoObj.__proto__.x + ":" + protoObj.k,
            setterCalls + ":" + noSetter.v0,
            Object.keys(symObj).join(":") + "|" + (Object.getOwnPropertySymbols(symObj)[0] === sym)
                + "|" + symObj[sym] + ":" + symObj["01"] + ":" + symObj["4294967295"],
            Object.keys(idxObj).join(",") + "=" + idxObj[0] + ":" + idxObj[1] + ":"
                + idxObj[2] + ":" + idxObj.null,
            Object.keys(bigObj).length + ":" + bigObj.k0 + ":" + bigObj.k69,
        ].join(" | ");
    })()"#);
    assert_eq!(
        out,
        concat!(
            "0:0 | true | 0:70:80:110 | true | val0:7:val8:9 | b:c:a=4 | ",
            "true:true:7:9 | 0:55 | 01:4294967295:z|true|1:2:3 | ",
            "0,1,2,b,null,a=4:6:2:8 | 70:0:69"
        )
    );
}
#[test]
fn from_entries_map_guards_mutations_and_side_effects() {
    let out = run(r#"(() => {
        const warm = new Map([["a", 1], ["b", 2]]);
        Object.fromEntries(warm);

        const mut = new Map();
        const keyObj = {
            toString() {
                mut.delete("drop");
                mut.set("added", 99);
                return "dyn";
            },
        };
        mut.set(keyObj, 1);
        mut.set("drop", 2);
        const mutObj = Object.fromEntries(mut);

        const mapIterProto = Object.getPrototypeOf(new Map().entries());
        let closed = 0;
        mapIterProto.return = function () { closed++; return { done: true }; };
        let throwName = "";
        try {
            Object.fromEntries(new Map([
                [{ toString() { throw new RangeError("boom"); } }, 1],
                ["never", 2],
            ]));
        } catch (e) {
            throwName = e.name;
        } finally {
            delete mapIterProto.return;
        }

        const origIter = Map.prototype[Symbol.iterator];
        let badEntryErr = "";
        Map.prototype[Symbol.iterator] = function* () { yield 42; };
        try {
            Object.fromEntries(warm);
        } catch (e) {
            badEntryErr = e.name;
        } finally {
            Map.prototype[Symbol.iterator] = origIter;
        }

        const origNext = mapIterProto.next;
        let nextCalls = 0;
        mapIterProto.next = function () {
            nextCalls++;
            return origNext.call(this);
        };
        let patchedObj;
        try {
            patchedObj = Object.fromEntries(warm);
        } finally {
            mapIterProto.next = origNext;
        }

        const ownMap = new Map([["a", 1]]);
        ownMap[Symbol.iterator] = function* () { yield ["own", 7]; };
        const ownObj = Object.fromEntries(ownMap);

        class SubMap extends Map {
            *[Symbol.iterator]() { yield ["sub", 8]; }
        }
        const subObj = Object.fromEntries(new SubMap([["a", 1]]));

        let branchSum = 0;
        for (let i = 0; i < 140; i++) {
            const k = "br_" + i;
            branchSum += Object.fromEntries(new Map([[k, i]]))[k];
        }

        return [
            Object.keys(mutObj).join(",") + "=" + mutObj.dyn + ":" + mutObj.added + ":" + ("drop" in mutObj),
            throwName + ":" + closed,
            badEntryErr,
            nextCalls + ":" + patchedObj.a + ":" + patchedObj.b,
            Object.keys(ownObj).join(",") + "=" + ownObj.own,
            Object.keys(subObj).join(",") + "=" + subObj.sub,
            branchSum,
        ].join(" | ");
    })()"#);
    assert_eq!(
        out,
        "dyn,added=1:99:false | RangeError:1 | TypeError | 3:1:2 | own=7 | sub=8 | 9730"
    );
}
#[test]
fn assign_plain_slots_and_proto_setter_slow_path() {
    let out = run(r#"(() => {
        const defaults = { color: 'red', size: 10, visible: true }, user = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1, 2] };
        const merged = Object.assign({}, defaults, user), overlap = Object.assign({}, { a: 1, b: 2 }, { b: 20, c: 3, d: 4, e: 5, f: 6 });
        let setter = 0, getter = 0; Object.defineProperty(Object.prototype, 'z', { configurable: true, set(v) { setter = v; } });
        const proto = Object.assign({}, { a: 1, z: 9 }); delete Object.prototype.z;
        const copied = Object.assign({}, { a: 1, get b() { getter++; return 2; } });
        return [merged.size, merged.tags[1], Object.keys(overlap).join(':'), overlap.b + overlap.f, setter, 'z' in proto, getter, copied.b].join(',');
    })()"#);
    assert_eq!(out, "10,2,a:b:c:d:e:f,26,9,false,1,2");
}
#[test]
fn dict_object_keys_fast_path_and_fallbacks() {
    let out = run(r#"(() => {
        const big = {}; for (let i = 0; i < 80; i++) big["row" + i] = i;
        const k1 = Object.keys(big); k1.push("mut");
        const k2 = Object.keys(big);
        const mix = {}; for (let i = 0; i < 70; i++) mix["p" + i] = i;
        for (let i = 0; i < 70; i++) delete mix["p" + i];
        let gets = 0;
        mix[""] = 1; mix.z = 2; mix["01"] = 3;
        mix["4294967295"] = 4; mix[Symbol("s")] = 5;
        Object.defineProperty(mix, "hid", { value: 6, enumerable: false });
        Object.defineProperty(mix, "acc", { enumerable: true, get() { gets++; return 7; } });
        const mixKeys = Object.keys(mix).join(",");
        const idx = {}; for (let i = 0; i < 70; i++) idx["x" + i] = i;
        for (let i = 0; i < 70; i++) delete idx["x" + i];
        idx.b = 1;
        idx["10"] = 2;
        idx["0"] = 3;
        Object.defineProperty(idx, "2", { value: 4, enumerable: false });
        const idxKeys = Object.keys(idx).join(",");
        const one = {}; for (let i = 0; i < 70; i++) one["q" + i] = i;
        for (let i = 0; i < 69; i++) delete one["q" + i];
        const oneKeys = Object.keys(one).join(",");
        delete one.q69;
        const zeroKeys = Object.keys(one).length;
        class WithPriv {
            #p = 1;
            constructor() { for (let i = 0; i < 70; i++) this["k" + i] = i; }
            read() { return this.#p; }
        }
        const priv = new WithPriv();
        const privLen = Object.keys(priv).length + ":" + priv.read();
        const lone = {};
        for (let i = 0; i < 70; i++) lone["s" + i] = i;
        for (let i = 0; i < 70; i++) delete lone["s" + i];
        lone["\uD800"] = 9;
        const loneCode = Object.keys(lone)[0].charCodeAt(0);
        return [
            k1.length, k2.length, k2[0], k2[79],
            mixKeys, gets, idxKeys, oneKeys, zeroKeys, privLen, loneCode,
        ].join("|");
    })()"#);
    assert_eq!(
        out,
        "81|80|row0|row79|,z,01,4294967295,acc|0|0,10,b|q69|0|70:1|55296"
    );
}
#[test]
fn dict_object_keys_repopulates_after_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var d = {}; for (var i = 0; i < 80; i++) d['k' + i] = i; 0")
        .expect("setup");
    let before = engine
        .eval_script("var a = Object.keys(d); a.length + ':' + a[79]")
        .expect("before gc");
    assert_eq!(before, "80:k79");
    engine.eval_script("a = null; 0").expect("drop");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let after = engine
        .eval_script("var b = Object.keys(d); b.length + ':' + b[0] + ':' + b[79]")
        .expect("after gc");
    assert_eq!(after, "80:k0:k79");
}
#[test]
fn dict_keys_shortcut_preserves_insertion_order_and_bails_on_index_and_private() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var d = {}; for (var i = 0; i < 120; i++) d['k' + i] = i; \
             delete d.k5; d[Symbol('s')] = 1; \
             var m = {}; for (var i = 0; i < 120; i++) m['x' + i] = i; \
             for (var i = 0; i < 120; i++) delete m['x' + i]; \
             m.b = 1; m['2'] = 2; m['0'] = 3; \
             Object.defineProperty(m, 'hid', { value: 4, enumerable: false }); 0",
        )
        .expect("setup");
    let before = crate::counters::total(crate::counters::Event::BuiltinCall);
    engine
        .eval_script("var keys = Object.keys(d); 0")
        .expect("dict keys");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
    let check = engine
        .eval_script(
            "(() => { const want = []; for (let i = 0; i < 120; i++) { \
             if (i !== 5) want.push('k' + i); } \
             return keys.join(',') === want.join(',') ? 'ok' : 'bad'; })()",
        )
        .expect("dict keys order");
    assert_eq!(check, "ok");
    let mixed = engine
        .eval_script("Object.keys(m).join(',')")
        .expect("mixed keys");
    assert_eq!(mixed, "0,2,b");
}
#[test]
fn assign_three_arg_and_merge_shortcuts_preserve_edge_cases_and_bailouts() {
    let out = run(r#"(() => {
        const defaults = { color: 'red', size: 10, visible: true };
        const user = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1, 2] };
        const disjoint = Object.assign({}, defaults, user);
        const overlap = Object.assign({}, { a: 1, b: 2 }, { b: 20, c: 3 });
        const target = { keep: 7 };
        const merged = Object.assign(target, { extra: 8 });
        const self = { a: 1, b: 2 };
        const selfSame = Object.assign(self, self);
        const a = { a: 1, b: 2 };
        const selfThree = Object.assign({}, a, a);
        const nullFirst = Object.assign({}, null, a);
        const undefSecond = Object.assign({}, a, undefined);
        const emptyFirst = Object.assign({}, {}, a);
        const big = {};
        for (let i = 0; i < 17; i++) big['p' + i] = i;
        const bigTarget = Object.assign({}, { z: 0 }, big);
        const bigMerge = Object.assign({ z: 0 }, big);
        const nw = {};
        Object.defineProperty(nw, 'a', { value: 1, writable: false });
        let nwErr = '';
        try { Object.assign(nw, { a: 2 }); } catch (e) { nwErr = e.name; }
        let frozenErr = '';
        try { Object.assign(Object.freeze({}), { a: 1 }); } catch (e) { frozenErr = e.name; }
        let sealedErr = '';
        try { Object.assign(Object.seal({}), { a: 1 }); } catch (e) { sealedErr = e.name; }
        const proto = { y: 1 };
        const child = Object.create(proto);
        const before = child.x;
        Object.assign(proto, { x: 42 });
        const after = child.x;
        let getterHits = 0;
        const withGetter = Object.assign(
            {},
            { a: 1, b: 2 },
            { c: 3, get b() { getterHits++; return 20; }, d: 4 },
        );
        let proxyOwnKeys = 0;
        const proxied = new Proxy({ b: 2, c: 3 }, {
            ownKeys(t) { proxyOwnKeys++; return Reflect.ownKeys(t); },
        });
        const withProxy = Object.assign({}, { a: 1 }, proxied);
        const sym = Symbol('s');
        const mixed = { b: 2, [sym]: 3, 0: 'zero' };
        Object.defineProperty(mixed, 'hidden', { value: 4, enumerable: false });
        const withMixed = Object.assign({}, { a: 1 }, mixed);
        let setterSeen = 0;
        Object.defineProperty(Object.prototype, 'z', {
            configurable: true,
            set(v) { setterSeen = v; },
        });
        const withSetter = Object.assign({}, { a: 1 }, { z: 9 });
        delete Object.prototype.z;
        const primitive = Object.assign(1, { a: 2 });
        return [
            disjoint.color + ':' + disjoint.size + ':' + disjoint.tags[1],
            overlap.a + ':' + overlap.b + ':' + overlap.c,
            merged.keep + ':' + merged.extra,
            selfSame.a + ':' + selfSame.b,
            selfThree.a + ':' + selfThree.b,
            nullFirst.a + ':' + nullFirst.b,
            undefSecond.a + ':' + undefSecond.b,
            emptyFirst.a + ':' + emptyFirst.b,
            Object.keys(bigTarget).length + ':' + bigTarget.z + ':' + bigTarget.p16,
            Object.keys(bigMerge).length + ':' + bigMerge.p16,
            nwErr + ':' + frozenErr + ':' + sealedErr,
            String(before) + ':' + after,
            getterHits + ':' + Object.keys(withGetter).join(',') + ':' + withGetter.b,
            proxyOwnKeys + ':' + withProxy.a + ':' + withProxy.b + ':' + withProxy.c,
            Object.keys(withMixed).join(',') + ':' + withMixed[0] + ':' + withMixed[sym]
                + ':' + ('hidden' in withMixed),
            setterSeen + ':' + ('z' in withSetter),
            primitive.a,
        ].join('|');
    })()"#);
    assert_eq!(
        out,
        "red:10:2|1:20:3|7:8|1:2|1:2|1:2|1:2|1:2|18:0:16|18:16|TypeError:TypeError:TypeError|undefined:42|1:a,b,c,d:20|1:1:2:3|0,a,b:zero:3:false|9:false|2"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var assignSrc = { a: 1, b: 2, c: 3 }; \
             var assignTarget = { keep: 4 }; \
             var assignExtra = { extra: 5 }; \
             var assignDefaults = { color: 'red', size: 10, visible: true }; \
             var assignUser = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1, 2] }; 0",
        )
        .expect("setup");
    let before = crate::counters::total(crate::counters::Event::BuiltinCall);
    let sum = engine
        .eval_script(
            "let s = 0; for (let i = 0; i < 200; i++) { \
                 s += Object.assign({}, assignSrc).c; \
                 s += Object.assign(assignTarget, assignExtra).extra; \
                 const m = Object.assign({}, assignDefaults, assignUser); \
                 s += m.size + m.tags[1]; \
             } s",
        )
        .expect("assign loop");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
    assert_eq!(sum, "4000");
}
#[test]
fn assign_merge_and_three_arg_into_old_target_keep_young_values_alive() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var oldA = { a: 1, b: 2, c: 3, d: 4 }; \
             delete oldA.d; delete oldA.c; delete oldA.b; delete oldA.a; \
             var oldB = { a: 1 }; 0",
        )
        .expect("setup old targets");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine
        .eval_script(
            "var s1 = { a: { tag: 1 }, b: { tag: 2 }, c: { tag: 3 }, d: { tag: 4 } }; \
             var s2 = { e: { tag: 5 }, f: { tag: 6 }, g: { tag: 7 }, h: { tag: 8 }, i: { tag: 9 } }; \
             Object.assign(oldA, s1, s2); \
             Object.assign(oldB, s2); \
             s1 = null; s2 = null; 0",
        )
        .expect("assign young");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    let out = engine
        .eval_script(
            "[oldA.a.tag, oldA.b.tag, oldA.c.tag, oldA.d.tag, oldA.e.tag, oldA.f.tag, \
              oldA.g.tag, oldA.h.tag, oldA.i.tag, oldB.a, oldB.e.tag, oldB.f.tag, \
              oldB.g.tag, oldB.h.tag, oldB.i.tag].join(',')",
        )
        .expect("read old");
    assert_eq!(out, "1,2,3,4,5,6,7,8,9,1,5,6,7,8,9");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
#[test]
fn values_shortcut_handles_plain_sizes_mutations_edge_cases_and_gc() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            r#"(() => {
                const o0 = {};
                const o1 = { a: 1 };
                const o2 = { a: 1, b: 2 };
                const o3 = { a: 1, b: 2, c: 3 };
                const o6 = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6 };
                const o10 = {
                    a: 1, b: 2, c: 3, d: 4, e: 5,
                    f: 6, g: 7, h: 8, i: 9, j: 10,
                };
                const v3 = Object.values(o3);
                v3[0] = 99;
                v3.push(4);
                const v3b = Object.values(o3);
                const sym = Symbol('s');
                const withSym = { [sym]: 9, a: 1 };
                const nonEnum = { a: 1 };
                Object.defineProperty(nonEnum, 'hidden', { value: 2, enumerable: false });
                const withIdx = { b: 2, 0: 'zero', a: 1, 2: 'two' };
                const deleting = { get a() { delete this.b; return 1; }, b: 2, c: 3 };
                let ownKeys = 0, gets = 0;
                const proxied = new Proxy({ a: 1, b: 2 }, {
                    ownKeys(t) { ownKeys++; return Reflect.ownKeys(t); },
                    get(t, k) { gets++; return t[k]; },
                });
                const dict = {};
                for (let i = 0; i < 80; i++) dict['k' + i] = i;
                let nullErr = '', undefErr = '';
                try { Object.values(null); } catch (e) { nullErr = e.name; }
                try { Object.values(undefined); } catch (e) { undefErr = e.name; }
                return [
                    Object.values(o0).length,
                    Object.values(o1).join(','),
                    Object.values(o2).join(','),
                    Object.values(o3).join(','),
                    Object.values(o6).join(','),
                    Object.values(o10).join(','),
                    v3b.join(','),
                    Object.values(withSym).join(','),
                    Object.values(nonEnum).join(','),
                    Object.values(withIdx).join(','),
                    Object.values(deleting).join(','),
                    Object.values(proxied).join(',') + ':' + ownKeys + ':' + gets,
                    Object.values(dict).length + ':' + Object.values(dict)[0]
                        + ':' + Object.values(dict)[79],
                    Array.isArray(Object.values(globalThis)),
                    Object.values('ab').join(','),
                    nullErr + ':' + undefErr,
                ].join('|');
            })()"#,
        )
        .expect("values edges");
    assert_eq!(
        out,
        "0|1|1,2|1,2,3|1,2,3,4,5,6|1,2,3,4,5,6,7,8,9,10|1,2,3|1|1|zero,two,2,1|1,3|1,2:1:2|80:0:79|true|a,b|TypeError:TypeError"
    );
    engine
        .eval_script(
            "var vUser = { id: 1, name: 'Ann', email: 'a@b', age: 41, admin: false, tags: [1] }; \
             var vOne = { only: 7 }; \
             Object.values(vUser); Object.values(vOne); 0",
        )
        .expect("warm values");
    let before = crate::counters::total(crate::counters::Event::BuiltinCall);
    let sum = engine
        .eval_script(
            "let s = 0; for (let i = 0; i < 200; i++) { \
                 s += Object.values(vUser).length; \
                 s += Object.values(vOne)[0]; \
             } s",
        )
        .expect("values loop");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
    assert_eq!(sum, "2600");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let after = engine
        .eval_script(
            "Object.values(vUser).join(',') + '|' + Object.values(vOne).join(',') + '|' \
             + Object.values({ a: 1, b: 2, c: 3 }).join(',')",
        )
        .expect("values after gc");
    assert_eq!(after, "1,Ann,a@b,41,false,1|7|1,2,3");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
#[test]
fn get_own_property_descriptor_shortcut_handles_shapes_dicts_accessors_and_bailouts() {
    let out = run(r#"(() => {
        const data = { a: 1, b: 2, c: 3 };
        const dInline = Object.getOwnPropertyDescriptor(data, 'a');
        const wide = {
            p0: 0, p1: 1, p2: 2, p3: 3, p4: 4,
            p5: 5, p6: 6, p7: 7, p8: 8, p9: 9,
        };
        const dOutside = Object.getOwnPropertyDescriptor(wide, 'p9');
        const custom = Object.defineProperty({}, 'x', {
            value: 5, writable: false, enumerable: false, configurable: false,
        });
        const dCustom = Object.getOwnPropertyDescriptor(custom, 'x');
        const getterOnly = { get a() { return 1; } };
        const dGetter = Object.getOwnPropertyDescriptor(getterOnly, 'a');
        const setterOnly = { set a(v) {} };
        const dSetter = Object.getOwnPropertyDescriptor(setterOnly, 'a');
        const bothAcc = { get a() { return 2; }, set a(v) {} };
        const dBoth = Object.getOwnPropertyDescriptor(bothAcc, 'a');
        const missingInterned = Object.getOwnPropertyDescriptor(data, 'missing');
        const dynamicKey = 'miss' + 'ing2';
        const missingDynamic = Object.getOwnPropertyDescriptor(data, dynamicKey);
        const dEmpty = Object.getOwnPropertyDescriptor({}, 'a');
        const dEmptyDynamic = Object.getOwnPropertyDescriptor({}, dynamicKey);
        const sym = Symbol('s');
        const symObj = { [sym]: 9 };
        const dSym = Object.getOwnPropertyDescriptor(symObj, sym);
        const dict = {};
        for (let i = 0; i < 80; i++) dict['k' + i] = i;
        Object.defineProperty(dict, 'acc', {
            enumerable: true, configurable: true, get() { return 77; },
        });
        const dDict = Object.getOwnPropertyDescriptor(dict, 'k5');
        const dDictAcc = Object.getOwnPropertyDescriptor(dict, 'acc');
        const dDictMissing = Object.getOwnPropertyDescriptor(dict, 'absent');
        let protoSetters = 0;
        for (const name of ['value', 'writable', 'enumerable', 'configurable', 'get', 'set']) {
            const setterDesc = Object.create(null);
            setterDesc.configurable = true;
            setterDesc.set = function () { protoSetters++; };
            Object.defineProperty(Object.prototype, name, setterDesc);
        }
        const dProtoData = Object.getOwnPropertyDescriptor(data, 'b');
        const dProtoAcc = Object.getOwnPropertyDescriptor(bothAcc, 'a');
        for (const name of ['value', 'writable', 'enumerable', 'configurable', 'get', 'set']) {
            delete Object.prototype[name];
        }
        let keyCalls = 0;
        const keyObj = { toString() { keyCalls++; return 'a'; } };
        const keyEmpty = Object.getOwnPropertyDescriptor({}, keyObj);
        const keyHit = Object.getOwnPropertyDescriptor(data, keyObj);
        const child = Object.create({ inherited: 42 });
        const dInherited = Object.getOwnPropertyDescriptor(child, 'inherited');
        const arr = [10, 20];
        const dArr0 = Object.getOwnPropertyDescriptor(arr, '0');
        const dArrLen = Object.getOwnPropertyDescriptor(arr, 'length');
        const dStr0 = Object.getOwnPropertyDescriptor('ab', '0');
        const dStrLen = Object.getOwnPropertyDescriptor('ab', 'length');
        let nullErr = '', undefErr = '';
        try { Object.getOwnPropertyDescriptor(null, 'a'); } catch (e) { nullErr = e.name; }
        try { Object.getOwnPropertyDescriptor(undefined, 'a'); } catch (e) { undefErr = e.name; }
        let proxyTrap = 0;
        const proxy = new Proxy({ a: 1 }, {
            getOwnPropertyDescriptor(t, k) {
                proxyTrap++;
                return { value: 7, writable: true, enumerable: true, configurable: true };
            },
        });
        const dProxy = Object.getOwnPropertyDescriptor(proxy, 'a');
        const dGlobal = Object.getOwnPropertyDescriptor(globalThis, 'Object');
        return [
            dInline.value + ':' + dInline.writable + ':' + dInline.enumerable + ':' + dInline.configurable,
            dOutside.value,
            dCustom.value + ':' + dCustom.writable + ':' + dCustom.enumerable + ':' + dCustom.configurable,
            typeof dGetter.get + ':' + String(dGetter.set) + ':' + dGetter.enumerable + ':' + dGetter.configurable,
            String(dSetter.get) + ':' + typeof dSetter.set + ':' + dSetter.enumerable,
            typeof dBoth.get + ':' + typeof dBoth.set,
            String(missingInterned) + ':' + String(missingDynamic) + ':' + String(dEmpty) + ':' + String(dEmptyDynamic),
            dSym.value,
            dDict.value + ':' + dDict.writable + ':' + typeof dDictAcc.get + ':' + dDictAcc.enumerable + ':' + String(dDictMissing),
            protoSetters + ':' + dProtoData.value + ':' + (typeof dProtoAcc.get),
            keyCalls + ':' + String(keyEmpty) + ':' + keyHit.value,
            String(dInherited),
            dArr0.value + ':' + dArr0.writable + ':' + dArr0.enumerable + ':' + dArr0.configurable,
            dArrLen.value + ':' + dArrLen.writable + ':' + dArrLen.enumerable + ':' + dArrLen.configurable,
            dStr0.value + ':' + dStr0.writable + ':' + dStr0.enumerable + ':' + dStr0.configurable,
            dStrLen.value + ':' + dStrLen.writable + ':' + dStrLen.enumerable + ':' + dStrLen.configurable,
            nullErr + ':' + undefErr,
            dProxy.value + ':' + proxyTrap,
            (dGlobal.value === Object),
        ].join('|');
    })()"#);
    assert_eq!(
        out,
        "1:true:true:true|9|5:false:false:false|function:undefined:true:true|undefined:function:true|function:function|undefined:undefined:undefined:undefined|9|5:true:function:true:undefined|0:2:function|2:undefined:1|undefined|10:true:true:true|2:true:false:false|a:false:true:false|2:false:false:false|TypeError:TypeError|7:1|true"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var gdData = { a: 1, b: 2 }; \
             var gdAcc = { get a() { return 3; } }; \
             var gdDict = {}; \
             for (var i = 0; i < 80; i++) gdDict['k' + i] = i; \
             var gdSym = Symbol('s'); \
             var gdSymObj = { [gdSym]: 5 }; \
             Object.getOwnPropertyDescriptor(gdData, 'a'); \
             Object.getOwnPropertyDescriptor(gdAcc, 'a'); \
             Object.getOwnPropertyDescriptor(gdDict, 'k5'); \
             Object.getOwnPropertyDescriptor(gdSymObj, gdSym); \
             Object.getOwnPropertyDescriptor(gdData, 'missing'); 0",
        )
        .expect("warm descriptors");
    let before = crate::counters::total(crate::counters::Event::BuiltinCall);
    let sum = engine
        .eval_script(
            "let s = 0; for (let i = 0; i < 200; i++) { \
                 s += Object.getOwnPropertyDescriptor(gdData, 'a').value; \
                 s += Object.getOwnPropertyDescriptor(gdAcc, 'a').get ? 1 : 0; \
                 s += Object.getOwnPropertyDescriptor(gdDict, 'k5').value; \
                 s += Object.getOwnPropertyDescriptor(gdSymObj, gdSym).value; \
                 if (Object.getOwnPropertyDescriptor(gdData, 'missing') === undefined) s += 1; \
             } s",
        )
        .expect("descriptor loop");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
    assert_eq!(sum, "2600");
    let mut realm = Realm::new().expect("realm");
    let mut host = PageHost::default();
    let page = realm.vm.alloc_host_object(HostHandle::new(1), false);
    let atom = realm.vm.intern("page");
    realm.vm.declare_global(atom, page, true);
    let value = realm
        .vm
        .eval_source(
            "const dk = Object.getOwnPropertyDescriptor(page, 'k'); \
             const dv = Object.getOwnPropertyDescriptor(page, 'value'); \
             const dm = Object.getOwnPropertyDescriptor(page, 'missing'); \
             [dk.value, dk.writable, dk.enumerable, dk.configurable, dv.value, \
              dm === undefined].join(',')",
            &mut host,
        )
        .expect("host descriptor");
    let text = ops::to_string_value_with_host(&mut realm.vm, &mut host, value).expect("str");
    let id = text.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(id),
        "7,true,true,true,9,true"
    );
}
