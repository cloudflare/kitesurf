// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Focused tests for TypedArray and Atomics review fixes.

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
