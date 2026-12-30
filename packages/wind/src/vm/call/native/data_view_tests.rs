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

#[test]
fn data_view_direct_table_byte_order_bounds_and_fallbacks() {
    assert_eq!(
        eval_fresh(
            r#"(() => {
                const dv = new DataView(new ArrayBuffer(16));
                dv.setUint32(0, 0x01020304);
                dv.setUint32(4, 0x01020304, true);
                return [
                    dv.getUint16(0), dv.getUint16(2), dv.getUint16(0, false),
                    dv.getUint16(0, undefined), dv.getUint16(0, true),
                    dv.getUint16(4, 1), dv.getUint16(4, 0),
                    dv.getUint16(0, ""), dv.getUint16(0, "yes"),
                    dv.getInt16(0, false), dv.getInt32(0, false),
                    dv.getUint32(4, true), dv.getInt8(0), dv.getUint8(3),
                ].join('|');
            })()"#
        )
        .expect("byte order"),
        "258|772|258|258|513|772|1027|258|513|258|16909060|16909060|1|4"
    );
    assert_eq!(
        eval_fresh(
            r#"(() => {
                const dv = new DataView(new ArrayBuffer(32));
                dv.setInt16(0, -1, false);
                dv.setUint16(2, 0x12345, false);
                dv.setInt8(4, -128);
                dv.setUint8(5, 255);
                dv.setUint8(6, 256.9);
                const i16 = dv.getInt16(0, false);
                const u16zero = dv.getUint16(0, false);
                const u16 = dv.getUint16(2, false);
                const i16two = dv.getInt16(2, false);
                const i8 = dv.getInt8(4);
                const u8a = dv.getUint8(4);
                const u8b = dv.getUint8(5);
                const u8c = dv.getUint8(6);
                dv.setFloat32(8, 1.5, false);
                const f32be = dv.getFloat32(8, false);
                dv.setFloat32(12, 1.5, true);
                const f32le = dv.getFloat32(12, true);
                dv.setFloat32(16, -0, false);
                const f32neg0be = Object.is(dv.getFloat32(16, false), -0);
                dv.setFloat32(20, -0, true);
                const f32neg0le = Object.is(dv.getFloat32(20, true), -0);
                dv.setFloat32(24, NaN, false);
                const f32nanbe = Number.isNaN(dv.getFloat32(24, false));
                dv.setFloat32(28, NaN, true);
                const f32nanle = Number.isNaN(dv.getFloat32(28, true));
                dv.setFloat64(0, -3.25, false);
                const f64be = dv.getFloat64(0, false);
                dv.setFloat64(8, -3.25, true);
                const f64le = dv.getFloat64(8, true);
                return [
                    i16, u16zero, u16, i16two,
                    i8, u8a, u8b, u8c, f32be, f32le, f32neg0be, f32neg0le,
                    f32nanbe, f32nanle, f64be, f64le,
                ].join('|');
            })()"#
        )
        .expect("writes"),
        "-1|65535|9029|9029|-128|128|255|0|1.5|1.5|true|true|true|true|-3.25|-3.25"
    );
    assert_eq!(
        eval_fresh(
            r#"(() => {
                const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
                const dv = new DataView(new ArrayBuffer(16));
                dv.setUint32(12, 0xA1B2C3D4, false);
                const sentinel = dv.getUint32(12, false);
                const oob = [
                    err(() => dv.getUint16(15)),
                    err(() => dv.getUint32(13)),
                    err(() => dv.setUint32(13, 1)),
                    err(() => dv.getFloat32(13)),
                    err(() => dv.getFloat64(9)),
                    err(() => dv.getUint8(16)),
                    err(() => dv.getUint16(-1)),
                    err(() => dv.getUint16(0x7fffffff)),
                ].join(',');
                return oob + '|' + (dv.getUint32(12, false) === sentinel);
            })()"#
        )
        .expect("oob"),
        "RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError,RangeError|true"
    );
    assert_eq!(
        eval_fresh(
            r#"(() => {
                const dv = new DataView(new ArrayBuffer(16));
                dv.setUint16(0, 0x1234, false);
                const omittedGet = dv.getUint16().toString(16);
                dv.setUint16(2, 0xABCD, false);
                const strRead = dv.getUint8('2').toString(16);
                const fracRead = dv.getUint8(1.9).toString(16);
                dv.setUint16(0);
                const omittedSet = dv.getUint16(0).toString(16);
                dv.setUint32(0, 0x11223344, false);
                const nanRead = dv.getUint16(NaN).toString(16);
                dv.setUint32(NaN, 0x55667788, false);
                const nanWrite = dv.getUint32(0, false).toString(16);
                const log = [];
                const off = { valueOf() { log.push('off'); return 2; } };
                const val = { valueOf() { log.push('val'); return 0x3344; } };
                dv.setUint16(off, val, false);
                const order = log.join(':') + '|' + dv.getUint16(2, false).toString(16);
                return [
                    omittedGet, omittedSet, strRead, fracRead, nanRead, nanWrite, order,
                ].join('|');
            })()"#
        )
        .expect("coercion"),
        "1234|0|ab|34|1122|55667788|off:val|3344"
    );
    assert_eq!(
        eval_fresh(
            r#"(() => {
                const errs = [];
                const ab1 = new ArrayBuffer(8);
                const dv1 = new DataView(ab1);
                try {
                    dv1.setUint16({ valueOf() { ab1.transfer(); return 0; } }, 7);
                    errs.push('ok');
                } catch (e) { errs.push(e.name); }
                const ab2 = new ArrayBuffer(8);
                const dv2 = new DataView(ab2);
                try {
                    dv2.setUint16(0, { valueOf() { ab2.transfer(); return 7; } });
                    errs.push('ok');
                } catch (e) { errs.push(e.name); }
                return errs.join('|');
            })()"#
        )
        .expect("detach valueOf"),
        "TypeError|TypeError"
    );
    assert_eq!(
        eval_fresh(
            r#"(() => {
                const err = (f) => { try { f(); return 'none'; } catch (e) { return e.name; } };
                const rab = new ArrayBuffer(8, { maxByteLength: 16 });
                const rv = new DataView(rab);
                rv.setUint32(0, 0x11223344, false);
                const before = rv.getUint32(0, false).toString(16);
                rab.resize(2);
                const shrunk = rv.getUint16(0, false).toString(16);
                const shrinkErr = err(() => rv.getUint32(0, false));
                rab.resize(12);
                rv.setUint32(8, 0x55667788, false);
                const grown = rv.getUint32(8, false).toString(16);
                const ab = new ArrayBuffer(16);
                const full = new DataView(ab);
                const shifted = new DataView(ab, 4, 8);
                shifted.setUint32(2, 0x01020304, false);
                const shiftedRead = shifted.getUint32(2, false).toString(16);
                const fullRead = full.getUint32(6, false).toString(16);
                const pastGet = err(() => shifted.getUint32(6, false));
                const pastSet = err(() => shifted.setUint32(6, 1));
                const nonDvGet = err(() => DataView.prototype.getUint16.call({}, 0));
                const nonDvSet = err(
                    () => DataView.prototype.setUint32.call(new Uint8Array(8), 0, 1),
                );
                return [
                    before, shrunk, shrinkErr, grown, shiftedRead, fullRead,
                    pastGet, pastSet, nonDvGet, nonDvSet,
                ].join('|');
            })()"#
        )
        .expect("views"),
        "11223344|1122|RangeError|55667788|1020304|1020304|RangeError|RangeError|TypeError|TypeError"
    );

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var dvab = new ArrayBuffer(16);
                var dv = new DataView(dvab);
                function runAll(o, collect) {
                    const out = [];
                    const call = (f) => {
                        if (!collect) { f(); }
                        else {
                            try { f(); out.push('ok'); }
                            catch (e) { out.push(e.name); }
                        }
                    };
                    call(() => o.setInt8(0, 1));
                    call(() => o.getInt8(0));
                    call(() => o.setUint8(0, 1));
                    call(() => o.getUint8(0));
                    call(() => o.setInt16(0, 1));
                    call(() => o.getInt16(0));
                    call(() => o.setUint16(0, 1));
                    call(() => o.getUint16(0));
                    call(() => o.setInt32(0, 1));
                    call(() => o.getInt32(0));
                    call(() => o.setUint32(0, 1));
                    call(() => o.getUint32(0));
                    call(() => o.setFloat32(0, 1));
                    call(() => o.getFloat32(0));
                    call(() => o.setFloat64(0, 1));
                    call(() => o.getFloat64(0));
                    return out.join(',');
                }
                for (let i = 0; i < 8; i++) runAll(dv, false);
            "#,
        )
        .expect("warm all");
    engine.eval_script("dvab.transfer()").expect("detach");
    let expected = ["TypeError"; 16].join(",");
    assert_eq!(
        engine
            .eval_script("runAll(dv, true)")
            .expect("detached all"),
        expected
    );
}

#[test]
fn data_view_direct_table_monkey_patch_shadowing_and_zero_calls() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
                var dv = new DataView(new ArrayBuffer(32));
                function run(n) {
                    let sum = 0;
                    for (let i = 0; i < n; i++) {
                        dv.setInt8(0, i);
                        sum += dv.getInt8(0);
                        dv.setUint8(1, i);
                        sum += dv.getUint8(1);
                        dv.setInt16(2, i);
                        sum += dv.getInt16(2);
                        dv.setUint16(4, i);
                        sum += dv.getUint16(4);
                        dv.setInt32(6, i);
                        sum += dv.getInt32(6);
                        dv.setUint32(10, i);
                        sum += dv.getUint32(10);
                        dv.setFloat32(14, i + 0.5);
                        sum += dv.getFloat32(14);
                        dv.setFloat64(18, i + 0.25);
                        sum += dv.getFloat64(18);
                        dv.setUint32.call(dv, 26, i);
                        sum += dv.getUint16.call(dv, 2);
                    }
                    return sum;
                }
                run(2);
            "#,
        )
        .expect("setup");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("run(8)").expect("run"), "258");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    } else {
        assert_eq!(engine.eval_script("run(4)").expect("run"), "57");
    }

    engine
        .eval_script(
            r#"
                var mdv = new DataView(new ArrayBuffer(16));
                var mdv2 = new DataView(new ArrayBuffer(16));
                mdv2.setUint16(0, 0x1234, false);
                function read16(o) { return o.getUint16(0); }
                function write32(o, v) { return o.setUint32(0, v); }
                function warmPatch(o) {
                    for (let i = 0; i < 8; i++) {
                        write32(o, i);
                        read16(o);
                    }
                }
                warmPatch(mdv);
            "#,
        )
        .expect("warm patch");
    assert_eq!(
        engine
            .eval_script(
                r#"
                    mdv.getUint16 = () => 999;
                    read16(mdv) + '|' + read16(mdv2);
                "#,
            )
            .expect("shadow"),
        "999|4660"
    );
    assert_eq!(
        engine
            .eval_script(
                r#"
                    (() => {
                        const origGet = DataView.prototype.getUint16;
                        const origSet = DataView.prototype.setUint32;
                        const log = [];
                        try {
                            DataView.prototype.getUint16 = function() {
                                log.push('get');
                                return 777;
                            };
                            DataView.prototype.setUint32 = function() {
                                log.push('set');
                                return 123;
                            };
                            const a = read16(mdv2);
                            const b = write32(mdv2, 5);
                            return [a, b, log.join(':')].join('|');
                        } finally {
                            DataView.prototype.getUint16 = origGet;
                            DataView.prototype.setUint32 = origSet;
                        }
                    })()
                "#,
            )
            .expect("patch"),
        "777|123|get:set"
    );
}
