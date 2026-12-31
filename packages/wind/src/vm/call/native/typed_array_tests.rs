// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::counters::{Event, total};
use crate::{Engine, RealmOptions, eval_fresh, eval_fresh_with_options};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval_proposals(source: &str) -> String {
    eval_fresh_with_options(source, RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn typed_array_and_data_view_shortcuts_avoid_builtin_calls() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var bytes = new Uint8Array(256);
        for (var k = 0; k < 256; k++) bytes[k] = k;
        var dst = new Uint8Array(256);
        var f32 = new Float32Array(16);
        var dv = new DataView(new ArrayBuffer(32));
        function run(n) {
            var sum = 0;
            for (var i = 0; i < n; i++) {
                var s = bytes.subarray(8, 64);
                var s2 = s.subarray(2, 10);
                var full = bytes.subarray(0, 256);
                dst.set(bytes);
                dst.set(s, 4);
                dst.set(dst.subarray(0, 16), 8);
                f32.fill(1.5, 0, 4);
                bytes.fill(i & 255, 1, 5);
                var a = new Float32Array(16);
                var b = new Uint8Array(64);
                var c = new Int16Array();
                var d = new Uint32Array(undefined);
                var e = new BigInt64Array(4);
                dv.setInt8(0, -5);
                dv.setUint8(1, i & 255);
                dv.setInt16(2, -12, true);
                dv.setUint16(4, 0x1234, false);
                dv.setInt32(8, -1000, false);
                dv.setUint32(12, i, true);
                dv.setFloat32(16, 2.5, true);
                sum += s2.length + full.length + a.length + b.length + c.length
                    + d.length + e.length + dv.getInt8(0) + dv.getUint8(1)
                    + dv.getInt16(2, true) + dv.getUint16(4, false)
                    + dv.getInt32(8, false) + dv.getUint32(12, true)
                    + dv.getFloat32(16, true);
            }
            return sum;
        }
        run(2);
    "#;
    engine.eval_script(setup).expect("setup");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        engine.eval_script("run(8)").expect("run");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    } else {
        engine.eval_script("run(4)").expect("run");
    }
}

#[test]
fn typed_array_from_array_ctor_avoids_builtin_calls() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var f32 = new Float32Array(16);
        function run(n) {
            var sum = 0;
            for (var i = 0; i < n; i++) {
                var a = new Float64Array([1, 2, 3, 4]);
                var b = new Uint8Array(64);
                var c = new Float32Array(16);
                var d = new Int32Array([1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17]);
                f32.fill(1.5, 1, 4);
                sum += a[0] + a[1] + a[2] + a[3] + b[0] + b[63] + c[0] + c[15]
                    + d[0] + d[16] + f32[1] + f32[3];
            }
            return sum;
        }
        run(2);
    "#;
    engine.eval_script(setup).expect("setup");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        assert_eq!(engine.eval_script("run(8)").expect("run"), "248");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    } else {
        assert_eq!(engine.eval_script("run(4)").expect("run"), "124");
    }
}

#[test]
fn typed_array_set_preserves_overlap() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var src = new Uint8Array(1048576); src[0] = 5; src[1048575] = 6; \
             var dst = new Uint8Array(1048576);",
        )
        .expect("setup");
    assert_eq!(
        engine
            .eval_script("dst.set(src); dst[0] + ',' + dst[1048575] + ',' + src[1048575]")
            .expect("copy"),
        "5,6,6"
    );
    assert_eq!(
        engine
            .eval_script(
                "var t = new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]); \
                 t.set(t.subarray(0, 4), 2); t.join(',')"
            )
            .expect("overlap"),
        "1,2,1,2,3,4,7,8"
    );
}

#[test]
fn subarray_handles_bounds_species_subclasses_and_special_buffers() {
    let src = r#"(() => {
        const u = new Uint8Array([10, 20, 30, 40, 50, 60]);
        const sub1 = [
            u.subarray(1, 4).join(),
            u.subarray(-3, -1).join(),
            u.subarray(4, 2).join(),
            u.subarray(100, 200).join(),
            u.subarray(-100, 2).join(),
            u.subarray(2).join(),
            u.subarray().join(),
        ].join("|");
        const chained = u.subarray(1, 5).subarray(1, 3);
        const full = u.subarray(0, 6);
        const sub2 = [chained.join(), chained.byteOffset, full.byteOffset].join("|");

        class SubU8 extends Uint8Array {}
        const su = new SubU8([1, 2, 3, 4]);
        const ss = su.subarray(1, 3);
        const subClass = [
            ss instanceof SubU8,
            ss.join(),
            Object.getPrototypeOf(ss) === SubU8.prototype,
        ].join(",");

        const ownCtor = new Uint8Array([1, 2, 3, 4]);
        ownCtor.constructor = { [Symbol.species]: SubU8 };
        const oc = ownCtor.subarray(1, 3);
        const subOwn = [oc instanceof SubU8, oc.join()].join(",");

        const a = new Uint8Array([1, 2, 3, 4]);
        Object.defineProperty(Uint8Array, Symbol.species, {
            configurable: true,
            get() { return SubU8; },
        });
        const r1 = a.subarray(1, 3);
        delete Uint8Array[Symbol.species];
        const r2 = a.subarray(1, 3);
        const subSpCtor = [
            r1 instanceof SubU8,
            r1.join(),
            r2 instanceof SubU8,
            r2 instanceof Uint8Array,
        ].join(",");

        const TA = Object.getPrototypeOf(Uint8Array);
        const taDesc = Object.getOwnPropertyDescriptor(TA, Symbol.species);
        Object.defineProperty(TA, Symbol.species, {
            configurable: true,
            get() { return SubU8; },
        });
        const r3 = a.subarray(1, 3);
        Object.defineProperty(TA, Symbol.species, taDesc);
        const r4 = a.subarray(1, 3);
        const subSpBase = [r3 instanceof SubU8, r4 instanceof SubU8].join(",");

        const protoDesc = Object.getOwnPropertyDescriptor(Uint8Array.prototype, "constructor");
        Object.defineProperty(Uint8Array.prototype, "constructor", {
            configurable: true,
            writable: true,
            value: SubU8,
        });
        const r5 = a.subarray(1, 3);
        Object.defineProperty(Uint8Array.prototype, "constructor", protoDesc);
        const r6 = a.subarray(1, 3);
        const subProtoCtor = [r5 instanceof SubU8, r6 instanceof SubU8].join(",");

        const origProto = Object.getPrototypeOf(Uint8Array);
        Object.setPrototypeOf(Uint8Array, { [Symbol.species]: SubU8 });
        const r7 = a.subarray(1, 3);
        Object.setPrototypeOf(Uint8Array, origProto);
        const r8 = a.subarray(1, 3);
        const subSetProto = [r7 instanceof SubU8, r8 instanceof SubU8].join(",");

        const r9 = a.subarray(
            {
                valueOf() {
                    Object.defineProperty(Uint8Array, Symbol.species, {
                        configurable: true,
                        get() { return SubU8; },
                    });
                    return 1;
                },
            },
            3,
        );
        delete Uint8Array[Symbol.species];
        const subValOf = [r9 instanceof SubU8, r9.join()].join(",");

        let detErr = "none";
        const ab = new ArrayBuffer(8);
        const det = new Uint8Array(ab);
        ab.transfer();
        try { det.subarray(0, 2); } catch (e) { detErr = e.name; }

        const rab = new ArrayBuffer(4, { maxByteLength: 8 });
        const ra = new Uint8Array(rab);
        const rs = ra.subarray(1);
        rab.resize(6);
        const subRab = [rs.length, ra.length].join(",");

        return [
            sub1, sub2, subClass, subOwn, subSpCtor,
            subSpBase, subProtoCtor, subSetProto, subValOf, detErr, subRab,
        ].join(";");
    })()"#;
    let expected = "20,30,40|40,50|||10,20|30,40,50,60|10,20,30,40,50,60;\
        30,40|2|0;true,2,3,true;true,2,3;true,2,3,false,true;\
        true,false;true,false;true,false;true,2,3;TypeError;5,6";
    assert_eq!(eval(src), expected);
}

#[test]
fn set_handles_overlap_subarrays_cross_kind_immutable_and_errors() {
    let src = r#"(() => {
        const a = new Uint8Array([1, 2, 3, 4, 5, 6]);
        a.set(a.subarray(0, 4), 2);
        const b = new Uint8Array([1, 2, 3, 4, 5, 6]);
        b.set(b.subarray(2, 6), 0);
        const c = new Float32Array(4);
        c.set(new Float32Array([1.5, -2.5]), 1);
        const d = new Uint8Array(4);
        d.set(new Int16Array([257, -1]), 1);
        const bi = new BigInt64Array(3);
        bi.set(new BigInt64Array([10n, -20n]), 1);
        const errs = [];
        try { d.set(new Uint8Array(5)); } catch (e) { errs.push(e.name); }
        try { d.set(new Uint8Array(1), -1); } catch (e) { errs.push(e.name); }
        try { d.set(new BigInt64Array(1)); } catch (e) { errs.push(e.name); }
        const ab = new ArrayBuffer(4);
        const t = new Uint8Array(ab);
        ab.transfer();
        try { t.set(new Uint8Array(1)); } catch (e) { errs.push(e.name); }
        try { d.set(t); } catch (e) { errs.push(e.name); }
        const sab = new SharedArrayBuffer(6);
        const sv = new Uint8Array(sab);
        sv.set(new Uint8Array([7, 8, 9]), 2);
        return [a.join(), b.join(), c.join(), d.join(), bi.join(), errs.join(), sv.join()]
            .join("|");
    })()"#;
    assert_eq!(
        eval(src),
        "1,2,1,2,3,4|3,4,5,6,5,6|0,1.5,-2.5,0|0,1,255,0|0,10,-20|\
         RangeError,RangeError,TypeError,TypeError,TypeError|0,0,7,8,9,0"
    );

    let imm = r#"(() => {
        const base = new ArrayBuffer(4);
        new Uint8Array(base).set([4, 5, 6, 7]);
        const iab = base.transferToImmutable();
        const iv = new Uint8Array(iab);
        const sub = iv.subarray(1, 3);
        const out = new Uint8Array(4);
        out.set(sub, 1);
        let setErr = "none";
        let fillErr = "none";
        try { iv.set(new Uint8Array([1])); } catch (e) { setErr = e.name; }
        try { iv.fill(1); } catch (e) { fillErr = e.name; }
        return [sub.join(), out.join(), setErr, fillErr].join("|");
    })()"#;
    assert_eq!(eval_proposals(imm), "5,6|0,5,6,0|TypeError|TypeError");
}

#[test]
fn fill_and_typed_array_ctor_handle_all_kinds_bounds_and_errors() {
    let fill_src = r#"(() => {
        const u8 = new Uint8Array(6); u8.fill(300, 1, 5);
        const cl = new Uint8ClampedArray(5);
        cl.fill(1.5, 0, 2); cl.fill(-5, 2, 4); cl.fill(300, 4);
        const f32 = new Float32Array(4); f32.fill(2.5, -3, -1);
        const i16 = new Int16Array(4); i16.fill(-7, 1, 3);
        const u32 = new Uint32Array(3); u32.fill(-1);
        const f64 = new Float64Array(3); f64.fill(-0.0);
        const subHost = new Uint8Array([1, 2, 3, 4, 5]);
        subHost.subarray(1, 4).fill(9);
        const ferrs = [];
        try { u8.fill(Symbol(), 5, 2); } catch (e) { ferrs.push(e.name); }
        const ab = new ArrayBuffer(4);
        const det = new Uint8Array(ab);
        ab.transfer();
        try { det.fill(1); } catch (e) { ferrs.push(e.name); }
        return [
            u8.join(), cl.join(), f32.join(), i16.join(), u32.join(),
            Object.is(f64[0], -0), subHost.join(), ferrs.join(),
        ].join("|");
    })()"#;
    assert_eq!(
        eval(fill_src),
        "0,44,44,44,44,0|2,2,0,0,255|0,2.5,2.5,0|0,-7,-7,0|\
         4294967295,4294967295,4294967295|true|1,9,9,9,5|TypeError,TypeError"
    );

    let ctor_src = r#"(() => {
        const lens = [
            new Int8Array(4).byteLength,
            new Uint8Array(4).byteLength,
            new Uint8ClampedArray(4).byteLength,
            new Int16Array(4).byteLength,
            new Uint16Array(4).byteLength,
            new Int32Array(4).byteLength,
            new Uint32Array(4).byteLength,
            new Float16Array(4).byteLength,
            new Float32Array(4).byteLength,
            new Float64Array(4).byteLength,
            new BigInt64Array(4).byteLength,
            new BigUint64Array(4).byteLength,
            new Float32Array().length,
            new Float32Array(undefined).length,
            new Float32Array(0).length,
        ];
        let sum = 0;
        const fresh = new Float32Array(16);
        for (const x of fresh) sum += x;
        const cerrs = [];
        try { new Float32Array(-1); } catch (e) { cerrs.push(e.name); }
        try { Float32Array(4); } catch (e) { cerrs.push(e.name); }
        return [lens.join(), sum, cerrs.join()].join("|");
    })()"#;
    assert_eq!(
        eval(ctor_src),
        "4,4,4,8,8,16,16,8,16,32,32,32,0,0,0|0|RangeError,TypeError"
    );
}

#[test]
fn data_view_small_shortcuts_match_endianness_offsets_and_errors() {
    let src = r#"(() => {
        const dv = new DataView(new ArrayBuffer(32));
        dv.setInt8(0, -129);
        dv.setUint8(1, 257);
        dv.setInt16(2, -2, false);
        dv.setUint16(4, 0x1234, true);
        dv.setInt32(8, -0x12345678, false);
        dv.setUint32(12, 0x89ABCDEF, true);
        dv.setFloat32(16, -3.25, true);
        dv.setFloat32(20, 1.5, false);
        const vals = [
            dv.getInt8(0),
            dv.getUint8(0),
            dv.getUint8(1),
            dv.getInt16(2),
            dv.getUint16(2),
            dv.getUint16(4, true),
            dv.getUint16(4, false),
            dv.getInt32(8),
            dv.getUint32(12, true),
            dv.getFloat32(16, true),
            dv.getFloat32(20, false),
        ];
        const abOff = new ArrayBuffer(16);
        const dvOff = new DataView(abOff, 4, 8);
        dvOff.setUint32(0, 0x01020304);
        const offRes = [dvOff.getUint16(2), new Uint8Array(abOff)[4]].join(",");
        const dvF = new DataView(new ArrayBuffer(8));
        dvF.setFloat32(0, -0.0, true);
        dvF.setFloat32(4, NaN, false);
        const fRes = [
            Object.is(dvF.getFloat32(0, true), -0),
            Number.isNaN(dvF.getFloat32(4, false)),
        ].join(",");
        const errs = [];
        try { dv.getUint16(31); } catch (e) { errs.push(e.name); }
        try { dv.setUint32(29, 1); } catch (e) { errs.push(e.name); }
        try { dv.getInt8(-1); } catch (e) { errs.push(e.name); }
        const detAb = new ArrayBuffer(8);
        const detV = new DataView(detAb);
        detAb.transfer();
        try { detV.getUint16(0); } catch (e) { errs.push(e.name); }
        try { detV.setUint32(0, 1); } catch (e) { errs.push(e.name); }
        return [vals.join(","), offRes, fRes, errs.join(",")].join("|");
    })()"#;
    assert_eq!(
        eval(src),
        "127,127,1,-2,65534,4660,13330,-305419896,2309737967,-3.25,1.5|\
         772,1|true,true|RangeError,RangeError,RangeError,TypeError,TypeError"
    );
}

#[test]
fn inline_typed_array_set_fill_slice_and_copy_stay_inline() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            var a = new Uint8Array(16);
            var b = new Uint8Array([1, 2, 3, 4]);
            var heapSmall = new Uint8Array(new ArrayBuffer(4));
            heapSmall[0] = 10; heapSmall[1] = 20; heapSmall[2] = 30; heapSmall[3] = 40;
            var heapBig = new Uint8Array(128);
            var heapBig2 = new Uint8Array(128);
            for (var i = 0; i < 128; i++) heapBig2[i] = i & 255;

            a.set(b);
            var rSet = a.slice(0, 6).join();
            a.set(a.slice(0, 4), 2);
            var rOverlap = a.slice(0, 6).join();
            var c = new Uint8Array([1, 2, 3, 4, 5, 6]);
            c.set(c, 0);
            var d = new Uint8Array([1, 2, 3, 4, 5, 6]);
            d.set(d.slice(0, 4), 2);
            a.set(heapSmall, 8);
            heapBig.set(b, 4);
            a.fill(7, 1, 5);
            var sl1 = a.slice(1, 5);
            var sl2 = heapBig2.slice(0, 16);
            var cp = new Uint8Array(b);
            0;
            "#,
        )
        .expect("setup");

    let check_inline = |engine: &mut Engine, expr: &str| {
        let id = engine
            .eval_value(expr)
            .expect(expr)
            .as_object()
            .expect("object");
        assert!(
            engine.realm().vm.heap.is_inline_typed(id),
            "{expr} should remain inline"
        );
    };
    check_inline(&mut engine, "a");
    check_inline(&mut engine, "b");
    check_inline(&mut engine, "c");
    check_inline(&mut engine, "d");
    check_inline(&mut engine, "sl1");
    check_inline(&mut engine, "sl2");
    check_inline(&mut engine, "cp");

    assert_eq!(
        engine
            .eval_script(
                "[rSet, rOverlap, c.join(), d.join(), a.slice(0, 12).join(), \
                  heapBig.slice(4, 8).join(), sl1.join(), sl2.slice(0, 4).join(), cp.join()].join('|')"
            )
            .expect("verify"),
        "1,2,3,4,0,0|1,2,1,2,3,4|1,2,3,4,5,6|1,2,1,2,3,4|\
         1,7,7,7,7,4,0,0,10,20,30,40|1,2,3,4|7,7,7,7|0,1,2,3|1,2,3,4"
    );

    let detach_src = r#"(() => {
        const errs = [];
        const t1 = new Uint8Array([1, 2, 3, 4]);
        try {
            t1.set(new Uint8Array([9]), {
                valueOf() { t1.buffer.transfer(); return 0; }
            });
        } catch (e) { errs.push(e.name); }
        const t2 = new Uint8Array([1, 2, 3, 4]);
        try {
            t2.fill(5, {
                valueOf() { t2.buffer.transfer(); return 0; }
            });
        } catch (e) { errs.push(e.name); }
        return errs.join("|");
    })()"#;
    assert_eq!(eval(detach_src), "TypeError|TypeError");

    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        engine
            .eval_script(
                "(function(){ for (var i = 0; i < 20; i++) { \
                    a.set(b, 0); heapBig.set(heapBig2, 0); \
                } })()",
            )
            .expect("hot set");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
        check_inline(&mut engine, "a");
        check_inline(&mut engine, "b");
    }
}
