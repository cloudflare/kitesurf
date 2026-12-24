// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Edge-case, prototype-mutation, host-object, and GC tests for the plain `Object` fast paths.
//! Each test warms a cache before mutating prototypes or collecting garbage to exercise guards.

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
