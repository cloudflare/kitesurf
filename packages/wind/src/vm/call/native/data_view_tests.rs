// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::typed_array::view::{FAST_DATA_VIEW, externalize_buffer};
use crate::counters::{Event, total};
use crate::host::HostHandle;
use crate::realm::RealmOptions;
use crate::value::ObjectId;
use crate::{DefaultHost, Engine, eval_fresh, eval_fresh_with_options};

fn global_id(engine: &mut Engine, name: &str) -> ObjectId {
    let atom = engine.realm_mut().vm.atoms.intern(name);
    engine
        .realm()
        .vm
        .global_binding(atom)
        .expect(name)
        .value
        .as_object()
        .expect(name)
}

fn payload(engine: &mut Engine, name: &str) -> u64 {
    let id = global_id(engine, name);
    engine.realm().vm.heap.header(id).payload
}

#[test]
fn packed_data_view_header_and_clearing_on_transfer_and_externalize() {
    let mut engine = Engine::with_options(RealmOptions::with_proposals()).expect("engine");
    engine
        .eval_script(
            "var ab = new ArrayBuffer(16);
             var dv = new DataView(ab), sub = new DataView(ab, 0, 8);
             var shifted = new DataView(ab, 4, 8);
             var rab = new ArrayBuffer(16, { maxByteLength: 32 });
             var rdv = new DataView(rab);
             var sab = new SharedArrayBuffer(16), sdv = new DataView(sab);
             var iab = new ArrayBuffer(16).transferToImmutable();
             var idv = new DataView(iab);
             var ab2 = new ArrayBuffer(16), dv2 = new DataView(ab2);",
        )
        .expect("setup");
    for name in ["dv", "sub", "dv2"] {
        let p = payload(&mut engine, name);
        assert_eq!((p >> 32) as u32 & 0xF, FAST_DATA_VIEW, "{name}");
        assert_ne!(p >> 36, 0, "{name}");
    }
    for name in ["shifted", "rdv", "sdv", "idv"] {
        assert_eq!(payload(&mut engine, name) >> 32, 0, "{name}");
    }
    engine.eval_script("ab.transfer()").expect("transfer");
    for name in ["dv", "sub"] {
        assert_eq!(payload(&mut engine, name) >> 32, 0, "{name}");
    }
    let thrown = engine
        .eval_script(
            "(() => {
               const out = [];
               for (const f of [() => dv.byteLength, () => dv.getFloat64(0, true),
                   () => dv.setFloat64(0, 1.5, true), () => sub.byteLength]) {
                 try { f(); out.push('ok'); } catch (e) { out.push(e.name); }
               }
               return out.join(',');
             })()",
        )
        .expect("detached");
    assert_eq!(thrown, "TypeError,TypeError,TypeError,TypeError");
    let ab2 = global_id(&mut engine, "ab2");
    externalize_buffer(&mut engine.realm_mut().vm, ab2, HostHandle::new(7), 16);
    assert_eq!(payload(&mut engine, "dv2") >> 32, 0);
}

#[test]
fn packed_data_view_indexed_properties_stay_ordinary() {
    let source = r#"(() => {
        const ab = new ArrayBuffer(8);
        const dv = new DataView(ab);
        const empty = new DataView(new ArrayBuffer(0));
        for (let i = 0; i < 10; i++) {
            dv[0] = 42;
            dv[100] = 99;
            empty[0] = 7;
        }
        const bytes = new Uint8Array(ab);
        let sum = 0;
        for (let i = 0; i < 8; i++) sum += bytes[i];
        return [dv[0], dv[100], empty[0], String(dv[1]), String(dv[200]), sum].join(',');
    })()"#;
    assert_eq!(
        eval_fresh(source).expect("indexed"),
        "42,99,7,undefined,undefined,0"
    );
}

#[test]
fn data_view_f64_fast_and_slow_paths() {
    let source = r#"(() => {
        const out = [];
        const ab = new ArrayBuffer(24);
        const dv = new DataView(ab);
        const shifted = new DataView(ab, 8, 8);
        dv.setFloat64(0, -0, true);
        out.push(String(Object.is(dv.getFloat64(0, true), -0)));
        dv.setFloat64(0, 42, false);
        out.push(String(dv.getFloat64(0, false)));
        dv.setFloat64(0, 1.5, true);
        out.push(String(dv.getFloat64(0.9, 1)));
        dv.setFloat64(0, 3.25, true);
        out.push(String(dv.getFloat64(NaN, {})));
        try { shifted.getFloat64(1); out.push('ok'); } catch (e) { out.push(e.name); }
        try { dv.getFloat64(-1); out.push('ok'); } catch (e) { out.push(e.name); }
        const order = [];
        const off = { valueOf() { order.push('off'); return 0; } };
        const val = { valueOf() { order.push('val'); return 7.5; } };
        dv.setFloat64(off, val, false);
        out.push(order.join(':'));
        out.push(String(dv.getFloat64(0)));
        const rab = new ArrayBuffer(16, { maxByteLength: 32 });
        const rdv = new DataView(rab, 0, 8);
        rdv.setFloat64(0, 2.5, false);
        rab.resize(4);
        try { rdv.getFloat64(0); out.push('ok'); } catch (e) { out.push(e.name); }
        rab.resize(16);
        out.push(String(rdv.getFloat64(0, false)));
        const ab2 = new ArrayBuffer(16);
        const dv2 = new DataView(ab2);
        ab2.transfer();
        try { dv2.getFloat64(0); out.push('ok'); } catch (e) { out.push(e.name); }
        try { dv2.setFloat64(0, 1); out.push('ok'); } catch (e) { out.push(e.name); }
        return out.join(',');
    })()"#;
    assert_eq!(
        eval_fresh(source).expect("fast and slow"),
        "true,42,1.5,3.25,RangeError,RangeError,off:val,7.5,TypeError,2.5,TypeError,TypeError"
    );
    let shared = r#"(() => {
        const out = [];
        const sab = new SharedArrayBuffer(16);
        const sdv = new DataView(sab);
        sdv.setFloat64(0, 6.25, true);
        out.push(String(sdv.getFloat64(0, true)));
        const ab = new ArrayBuffer(16);
        const dv = new DataView(ab);
        dv.setFloat64(0, 4.5, false);
        const iab = ab.transferToImmutable();
        const idv = new DataView(iab);
        out.push(String(idv.getFloat64(0, false)));
        try { idv.setFloat64(0, 9, false); out.push('ok'); } catch (e) { out.push(e.name); }
        out.push(String(idv.getFloat64(0, false)));
        return out.join(',');
    })()"#;
    assert_eq!(
        eval_fresh_with_options(shared, RealmOptions::with_proposals()).expect("shared"),
        "6.25,4.5,TypeError,4.5"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var dv = new DataView(new ArrayBuffer(16));
             function loopSwap(n) {
               for (let i = 0; i < n; i++) {
                 const o = (i & 1) * 8;
                 const v = dv.getFloat64(o, true);
                 dv.setFloat64(o, v + 1, false);
               }
             }
             loopSwap(2);",
        )
        .expect("setup");
    let before = total(Event::BuiltinCall);
    engine.eval_script("loopSwap(20)").expect("loop");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
}

#[test]
fn data_view_byte_length_ic_hits_and_invalidations() {
    let source = r#"(() => {
        const out = [];
        const ab = new ArrayBuffer(16);
        const dv = new DataView(ab);
        const sub = new DataView(ab, 0, 8);
        const shifted = new DataView(ab, 10);
        const ta = new Uint16Array(5);
        function len(o) { return o.byteLength; }
        function tryLen(o) {
            try { return String(len(o)); } catch (e) { return e.name; }
        }
        len(dv);
        out.push([len(dv), len(sub), len(shifted), len(ab), len(ta)].join(':'));
        out.push(tryLen(Object.create(DataView.prototype)));
        out.push(tryLen(Object.setPrototypeOf(new Uint8Array(8), DataView.prototype)));
        const ab2 = new ArrayBuffer(12);
        const dv2 = new DataView(ab2);
        const moved = ab2.transfer();
        out.push(String(len(moved)));
        out.push(tryLen(dv2));
        const shadow = new DataView(new ArrayBuffer(8));
        Object.defineProperty(shadow, 'byteLength', { value: 123, configurable: true });
        out.push(String(len(shadow)));
        const dv3 = new DataView(new ArrayBuffer(20));
        const desc = Object.getOwnPropertyDescriptor(DataView.prototype, 'byteLength');
        Object.defineProperty(DataView.prototype, 'myLen', {
            configurable: true,
            get: desc.get,
        });
        function lenAlias(o) { return o.myLen; }
        out.push(String(lenAlias(dv3)));
        delete DataView.prototype.myLen;
        out.push(String(len(dv3)));
        out.push(String(lenAlias(dv3)));
        Object.defineProperty(DataView.prototype, 'byteLength', {
            configurable: true,
            get() { return 777; },
        });
        out.push(String(len(dv3)));
        delete DataView.prototype.byteLength;
        out.push(String(len(dv3)));
        return out.join(',');
    })()"#;
    assert_eq!(
        eval_fresh(source).expect("byteLength"),
        "16:8:6:16:10,TypeError,TypeError,12,TypeError,123,20,20,undefined,777,undefined"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var dv = new DataView(new ArrayBuffer(24));
             function readLen(o) { return o.byteLength; }
             function loopLen(n) {
               let s = 0;
               for (let i = 0; i < n; i++) s += readLen(dv);
               return s;
             }
             loopLen(4);",
        )
        .expect("setup");
    let misses = total(Event::ReadMiss);
    let nested = total(Event::NestedRun);
    assert_eq!(engine.eval_script("loopLen(50)").expect("loop"), "1200");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::ReadMiss) - misses, 0);
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(engine.eval_script("loopLen(10)").expect("gc loop"), "240");
}

#[test]
fn accessor_fast_entry_covers_ordinary_non_ordinary_and_proxy_on_shape_mismatch() {
    let source = r#"(() => {
        const out = [];
        class Box {
            constructor() { this._v = 0; }
            get v() { return this._v; }
            set v(x) { this._v = x; }
        }
        const b = new Box();
        function getV(o) { return o.v; }
        function setV(o, x) { o.v = x; }
        setV(b, 5);
        out.push(String(getV(b)));
        const arr = [10];
        Object.setPrototypeOf(arr, Box.prototype);
        setV(arr, 77);
        out.push(String(getV(arr)));
        setV(arr, 88);
        out.push(String(getV(arr)));
        const proxy = new Proxy({}, {
            get(t, k) { return 'trap:' + String(k); },
        });
        out.push(String(getV(proxy)));
        const plain = { v: 33, extra: 1 };
        out.push(String(getV(plain)));
        const dict = {};
        Object.defineProperty(dict, 'd', {
            configurable: true,
            get() { return this._d; },
            set(x) { this._d = x; },
        });
        function getD(o) { return o.d; }
        function setD(o, x) { o.d = x; }
        for (let i = 0; i < 4; i++) {
            setD(dict, 15);
            getD(dict);
        }
        out.push(String(getD(dict)));
        return out.join(',');
    })()"#;
    assert_eq!(
        eval_fresh(source).expect("accessors"),
        "5,77,88,trap:v,33,15"
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class Box {
               constructor() { this._v = 0; }
               get v() { return this._v; }
               set v(x) { this._v = x; }
             }
             var box = new Box();
             function run(n) {
               let sum = 0;
               for (let i = 0; i < n; i++) {
                 box.v = i;
                 sum += box.v;
               }
               return sum;
             }
             run(4);",
        )
        .expect("setup");
    let misses = engine.realm().vm.proto_cache.getter_misses();
    let nested = total(Event::NestedRun);
    assert_eq!(engine.eval_script("run(20)").expect("run"), "190");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(engine.realm().vm.proto_cache.getter_misses(), misses);
        assert_eq!(total(Event::NestedRun) - nested, 1);
    }
}

#[test]
fn data_view_f64_shortcut_avoids_builtin_calls() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var dv = new DataView(new ArrayBuffer(16));
             function run(n) {
                 let sum = 0;
                 for (let i = 0; i < n; i++) {
                     dv.setFloat64(0, i + 0.5, true);
                     sum += dv.getFloat64(0, true);
                 }
                 return sum;
             }
             run(2);",
        )
        .expect("setup");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("run(8)").expect("run"), "32");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    } else {
        assert_eq!(engine.eval_script("run(8)").expect("run"), "32");
    }
    let forwarded = engine
        .eval_script(
            "var fwd = new DataView(new ArrayBuffer(16));
             fwd.setFloat64.call(fwd, 0, 3.25, true);
             fwd.getFloat64.call(fwd, 0, true);",
        )
        .expect("forwarded");
    assert_eq!(forwarded, "3.25");
}
