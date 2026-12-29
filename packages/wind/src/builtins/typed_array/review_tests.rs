// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Focused tests for TypedArray and Atomics review fixes.

use alloc::string::String;

use crate::error::ErrorKind;
use crate::realm::RealmOptions;

fn eval(source: &str) -> String {
    crate::eval_fresh_with_options(source, RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn fill_refreshes_the_view_after_argument_conversions() {
    let src = "var b = new ArrayBuffer(8, { maxByteLength: 16 }); var a = new Uint8Array(b); \
               a.set([1, 2, 3, 4, 5, 6, 7, 8]); \
               a.fill({ valueOf: function () { b.resize(4); return 9; } }); \
               [a.length, a.join(',')].join('|')";
    assert_eq!(eval(src), "4|9,9,9,9");
    let noop = "var b = new ArrayBuffer(8, { maxByteLength: 16 }); var a = new Uint8Array(b); \
                a.fill({ valueOf: function () { b.resize(2); return 7; } }, 4); \
                [a.length, a.join(',')].join('|')";
    assert_eq!(eval(noop), "2|0,0");
    let oob = "var b = new ArrayBuffer(8, { maxByteLength: 16 }); \
               var a = new Uint8Array(b, 0, 4); \
               try { a.fill({ valueOf: function () { b.resize(2); return 1; } }); 'no'; } \
               catch (error) { error.name; }";
    assert_eq!(eval(oob), "TypeError");
}

#[test]
fn copying_methods_return_intrinsic_prototypes() {
    let src = "class S extends Uint8Array {} var a = new S([3, 1, 2]); \
               var outs = [a.toReversed(), a.toSorted(), \
               a.toSorted(function (x, y) { return x - y; }), a.with(0, 9)]; \
               [outs.every(function (r) { \
                   return Object.getPrototypeOf(r) === Uint8Array.prototype; }), \
               outs.some(function (r) { return r instanceof S; }), \
               outs.map(function (r) { return r.join(''); }).join('|')].join(';')";
    assert_eq!(eval(src), "true;false;213|123|123|912");
}

#[test]
fn default_species_constructors_use_realm_intrinsics() {
    let ta = "var Original = Uint8Array; var a = new Original([1, 2]); \
              Original.prototype.constructor = undefined; \
              globalThis.Uint8Array = function () { throw new Error('mutated'); }; \
              var result = a.map(function (x) { return x + 1; }); \
              [Object.getPrototypeOf(result) === Original.prototype, result.join(',')].join('|')";
    assert_eq!(eval(ta), "true|2,3");
    let ab = "var Original = ArrayBuffer; var ab = new Original(4); \
              new Uint8Array(ab).set([1, 2, 3, 4]); \
              Original.prototype.constructor = undefined; \
              globalThis.ArrayBuffer = function () { throw new Error('mutated'); }; \
              var result = ab.slice(1, 3); \
              [Object.getPrototypeOf(result) === Original.prototype, \
              new Uint8Array(result).join(',')].join('|')";
    assert_eq!(eval(ab), "true|2,3");
    let sab = "var Original = SharedArrayBuffer; var ab = new Original(4); \
               new Uint8Array(ab).set([5, 6, 7, 8]); \
               Original.prototype.constructor = undefined; \
               globalThis.SharedArrayBuffer = function () { throw new Error('mutated'); }; \
               var result = ab.slice(0, 2); \
               [Object.getPrototypeOf(result) === Original.prototype, \
               new Uint8Array(result).join(',')].join('|')";
    assert_eq!(eval(sab), "true|5,6");
}

#[test]
fn subarray_fast_path_and_custom_species() {
    assert_eq!(
        eval(
            "var b = new Uint8Array(16); var s = b.subarray(4, 12); [s.buffer === b.buffer, s.byteOffset, s.length, Object.getPrototypeOf(s) === Uint8Array.prototype].join('|')"
        ),
        "true|4|8|true"
    );
    assert_eq!(
        eval(
            "var b = new Uint8Array(16); var reads = 0; Object.defineProperty(b, 'constructor', { get: function () { reads++; return Uint8Array; } }); var s = b.subarray(2, 6); [reads, s.byteOffset, s.length].join('|')"
        ),
        "1|2|4"
    );
}
#[test]
fn length_construction_fast_path_and_subclass() {
    assert_eq!(
        eval(
            "var a = new Uint8Array(4); [a.length, a.byteLength, a[0], Object.getPrototypeOf(a) === Uint8Array.prototype].join('|')"
        ),
        "4|4|0|true"
    );
    assert_eq!(
        eval(
            "class T extends Uint8Array {} var a = new T(3); var bad = ''; try { new Uint8Array(-1); } catch (e) { bad = e.name; } [a instanceof T, a.length, bad].join('|')"
        ),
        "true|3|RangeError"
    );
}

#[test]
fn array_like_construction_charges_fuel_per_element() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine
        .eval_value("new Uint8Array({ length: 20000000 })")
        .expect_err("fuel");
    assert_eq!(error.kind, ErrorKind::InternalError);
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn atomics_rejects_out_of_bounds_fixed_views_with_type_error() {
    let src = "var b = new ArrayBuffer(8, { maxByteLength: 16 }); \
               var fixed = new Int32Array(b, 0, 2); \
               b.resize(4); \
               var b2 = new ArrayBuffer(8, { maxByteLength: 16 }); \
               var tracked = new Int32Array(b2); \
               b2.resize(0); \
               var out = []; \
               try { Atomics.load(fixed, 0); out.push('no'); } catch (error) { out.push(error.name); } \
               try { Atomics.load(tracked, 0); out.push('no'); } catch (error) { out.push(error.name); } \
               out.join(',')";
    assert_eq!(eval(src), "TypeError,RangeError");
}
#[test]
fn dataview_access_keeps_bounds_endianness_and_detachment() {
    let src = "var b = new ArrayBuffer(8); var v = new DataView(b, 2, 4); \
        v.setUint32(0, 0x01020304, true); v.setUint16(2, 0x0506, false); \
        var out = [[v.getUint8(0), v.getUint8(1), v.getUint8(2), v.getUint8(3)].join(','), \
        v.getUint16(0, true), v.getUint16(0, false), v.getUint16(2, false)].join('|'); \
        var errs = []; \
        try { v.getUint32(1); errs.push('no'); } catch (e) { errs.push(e.name); } \
        try { v.setUint8(-1, 1); errs.push('no'); } catch (e) { errs.push(e.name); } \
        var detached = new ArrayBuffer(4); var dv = new DataView(detached); \
        detached.transfer(); \
        try { dv.getUint8(0); errs.push('no'); } catch (e) { errs.push(e.name); } \
        try { dv.setUint8(0, 1); errs.push('no'); } catch (e) { errs.push(e.name); } \
        out + '|' + errs.join(',');";
    assert_eq!(
        eval(src),
        "4,3,5,6|772|1027|1286|RangeError,RangeError,TypeError,TypeError"
    );
}

#[test]
fn fill_fast_paths_cover_widths_values_and_detachment() {
    let src = "var out = []; \
        var u8 = new Uint8Array(4); u8.fill(258); out.push(u8.join(',')); \
        var i8 = new Int8Array(3); i8.fill(-1); out.push(i8.join(',')); \
        var c8 = new Uint8ClampedArray(3); c8.fill(300); out.push(c8.join(',')); \
        var i32 = new Int32Array(3); i32.fill(-2); out.push(i32.join(',')); \
        var f32 = new Float32Array(2); f32.fill(0.5); out.push(f32.join(',')); \
        var f64 = new Float64Array(2); f64.fill(-0); \
        out.push([Object.is(f64[0], -0), Object.is(f64[1], -0)].join(',')); \
        var b = new ArrayBuffer(4); var d = new Uint8Array(b); b.transfer(); \
        try { d.fill(1); out.push('no'); } catch (e) { out.push(e.name); } \
        var b2 = new ArrayBuffer(8); var t = new Uint8Array(b2); var bad = ''; \
        try { t.fill({ valueOf: function () { b2.transfer(); return 1; } }); } \
        catch (e) { bad = e.name; } \
        out.push(bad); \
        out.join('|');";
    assert_eq!(
        eval(src),
        "2,2,2,2|-1,-1,-1|255,255,255|-2,-2,-2|0.5,0.5|true,true|TypeError|TypeError"
    );
}

#[test]
fn buffer_resize_and_transfer_check_lengths_before_charging_fuel() {
    let mut engine = crate::Engine::new().expect("engine");
    for (setup, source, kind) in [
        (
            "var b = new ArrayBuffer(0, { maxByteLength: 8 });",
            "b.resize(0xFFFFFFFF)",
            ErrorKind::RangeError,
        ),
        (
            "var b = new ArrayBuffer(0, { maxByteLength: 8 });",
            "b.transfer(0xFFFFFFFF)",
            ErrorKind::RangeError,
        ),
        (
            "var b = new ArrayBuffer(0, { maxByteLength: 8 }); b.transfer();",
            "b.resize(0)",
            ErrorKind::TypeError,
        ),
    ] {
        engine.eval_script(setup).expect(setup);
        engine.realm_mut().vm.reset_fuel(1_000_000);
        let err = engine.eval_script(source).expect_err(source);
        assert_eq!(err.kind, kind, "{source}");
        assert!(engine.realm().vm.fuel > 0, "{source} spent all fuel");
    }
}

#[test]
fn bulk_buffer_copies_keep_contents() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var b = new ArrayBuffer(16); var u = new Uint8Array(b); \
             for (var i = 0; i < 16; i++) u[i] = i + 1;",
        )
        .expect("setup");
    assert_eq!(
        engine
            .eval_script(
                "var s = new Uint8Array(b.slice(4, 8)); var t = new Uint8Array(b.transfer()); \
                 s.join(',') + '|' + t.join(',') + '|' + b.byteLength"
            )
            .expect("copies"),
        "5,6,7,8|1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16|0"
    );
}

/// Fills the lazy-buffer budget with zero-memory buffers inside the prototype getter, drops
/// them, and constructs a typed array whose buffer allocation collects. The fresh prototype
/// object must survive that collection and keep its property.
#[test]
fn constructor_keeps_the_resolved_prototype_across_lazy_budget_collection() {
    let src = "var seen = 0; var C = (function () {}).bind(null); \
        Object.defineProperty(C, 'prototype', { get: function () { \
            var list = []; \
            for (var i = 0; i < 16; i++) list.push(new ArrayBuffer(256 * 1024 * 1024)); \
            list.length = 0; \
            seen += 1; \
            return { tag: seen }; \
        } }); \
        var ta = Reflect.construct(Uint8Array, [1024 * 1024], C); \
        var proto = Object.getPrototypeOf(ta); \
        var junk = []; \
        for (var i = 0; i < 4096; i++) junk.push({ a: i, b: [i] }); \
        var lenGetter = Object.getOwnPropertyDescriptor( \
            Object.getPrototypeOf(Uint8Array.prototype), 'length').get; \
        [proto === Object.getPrototypeOf(ta), proto.tag, proto !== Uint8Array.prototype, \
            ta.length, lenGetter.call(ta), ta[0], junk.length].join('|')";
    assert_eq!(eval(src), "true|1|true||1048576|0|4096");
}
