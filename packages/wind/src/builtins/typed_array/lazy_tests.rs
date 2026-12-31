// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::Engine;
use crate::RealmOptions;

fn new_engine() -> Engine {
    Engine::new().expect("engine")
}

fn proposals_engine() -> Engine {
    Engine::with_options(RealmOptions::with_proposals()).expect("engine")
}

fn eval(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn buffer_bytes(engine: &Engine) -> usize {
    engine.realm().vm.heap.buffer_bytes()
}

fn lazy_bytes(engine: &Engine) -> u64 {
    engine.realm().vm.heap.array_buffers.lazy_logical_bytes()
}

fn check_accounting(engine: &Engine) {
    let heap = &engine.realm().vm.heap;
    assert!(heap.miscounted().is_empty());
    assert_eq!(
        heap.array_buffers.lazy_logical_bytes(),
        heap.array_buffers.recompute_lazy_logical_bytes()
    );
}

#[test]
fn lazy_buffer_reads_zero_and_grows_only_on_nonzero_writes() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         [u8[0], u8[500000], u8[1048575], u8[1048576] === undefined].join(',')",
    );
    assert_eq!(out, "0,0,0,true");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "u8[500000] = 0; u8[500000] = 256; \
         var c = new Uint8ClampedArray(ab); c[500002] = -5; \
         [u8[500000], c[500002]].join(',')",
    );
    assert_eq!(out, "0,0");
    assert_eq!(buffer_bytes(&engine), 0);
    check_accounting(&engine);

    eval(&mut engine, "u8[10] = 42");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "u8[1048575] = 7; [u8[10], u8[500000], u8[1048575]].join(',')",
    );
    assert_eq!(out, "42,0,7");
    assert_eq!(buffer_bytes(&engine), 1 << 20);
    assert_eq!(lazy_bytes(&engine), 0);
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_value_conversion_and_side_effects_before_write() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         var out = []; \
         u8[500000] = 0.5; out.push(u8[500000]); \
         u8[500000] = '0'; out.push(u8[500000]); \
         u8[500000] = null; out.push(u8[500000]); \
         try { u8[500000] = 1n; } catch (e) { out.push(e.name); } \
         out.join(',')",
    );
    assert_eq!(out, "0,0,0,TypeError");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "var ab2 = new ArrayBuffer(1 << 20); var u82 = new Uint8Array(ab2); \
         var threw = false; \
         try { u82[500000] = { valueOf() { ab2.transfer(); return 7; } }; } \
         catch (e) { threw = true; } \
         var ab3 = new ArrayBuffer(1 << 20); var u83 = new Uint8Array(ab3); \
         u83[500000] = { valueOf() { u83[500000] = 9; u83[500001] = 11; return 0; } }; \
         [ab2.detached && !threw, u83[499999], u83[500000], \
          u83[500001]].join(',')",
    );
    assert_eq!(out, "true,0,0,11");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_negative_zero_float16_and_bigint64() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var a16 = new ArrayBuffer(1 << 20); var f16 = new Float16Array(a16); \
         var a32 = new ArrayBuffer(1 << 20); var f32 = new Float32Array(a32); \
         var a64 = new ArrayBuffer(1 << 20); var f64 = new Float64Array(a64); \
         f16[50000] = 0; f32[50000] = 0; f64[50000] = 0; \
         [f16[50000], f32[50000], f64[50000]].join(',')",
    );
    assert_eq!(out, "0,0,0");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 3 * (1 << 20));
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "f16[50000] = -0; f32[50000] = -0; f64[50000] = -0; \
         [Object.is(f16[50000], -0), Object.is(f32[50000], -0), \
          Object.is(f64[50000], -0)].join(',')",
    );
    assert_eq!(out, "true,true,true");
    assert_eq!(buffer_bytes(&engine), 1 << 20);
    assert_eq!(lazy_bytes(&engine), 3 * (1 << 20));
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab16 = new ArrayBuffer(1 << 20); var f16 = new Float16Array(ab16); \
         var sub16 = new Float16Array(ab16, 4096); \
         var ab64 = new ArrayBuffer(1 << 20); var b64 = new BigInt64Array(ab64); \
         var sub64 = new BigInt64Array(ab64, 4096); \
         [String(f16[500000]), String(sub16[100000]), \
          String(f16[f16.length]), String(sub16[sub16.length]), \
          String(b64[100000]), String(sub64[50000]), \
          String(b64[b64.length]), String(sub64[sub64.length])].join(',')",
    );
    assert_eq!(out, "0,0,undefined,undefined,0,0,undefined,undefined");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 2 * (1 << 20));
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "f16[10] = 1.5; b64[10] = 7n; \
         [String(f16[10]), String(b64[10])].join(',')",
    );
    assert_eq!(out, "1.5,7");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 2 * (1 << 20));
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_sequential_and_last_byte_first_growth() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         for (let i = 0; i < 300000; i++) u8[i] = 1;",
    );
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    let out = eval(&mut engine, "[u8[0], u8[299999], u8[300000]].join(',')");
    assert_eq!(out, "1,1,0");
    check_accounting(&engine);

    let mut engine = new_engine();
    eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         u8[1048575] = 1;",
    );
    assert_eq!(buffer_bytes(&engine), 1 << 20);
    assert_eq!(lazy_bytes(&engine), 0);
    let out = eval(&mut engine, "[u8[0], u8[1048575]].join(',')");
    assert_eq!(out, "0,1");
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_subarray_dataview_atomics_and_immutable() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         var sub = u8.subarray(4096); sub[500000] = 0; \
         [sub[500000], sub[1044479], sub[1044480] === undefined].join(',')",
    );
    assert_eq!(out, "0,0,true");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
    let out = eval(
        &mut engine,
        "sub[500000] = 5; [sub[500000], u8[504096]].join(',')",
    );
    assert_eq!(out, "5,5");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var dv = new DataView(ab); \
         var zeros = [dv.getUint32(500000, true), dv.getFloat64(500000, true), \
                      dv.getUint8(500000)]; \
         dv.setUint32(500000, 0, true); dv.setFloat64(500000, 0, true); \
         dv.setUint8(500000, 0); \
         [zeros.join(','), dv.getUint32(500000, true), \
          dv.getFloat64(500000, true)].join('|')",
    );
    assert_eq!(out, "0,0,0|0|0");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
    let out = eval(
        &mut engine,
        "dv.setFloat64(500000, -0, true); \
         String(Object.is(dv.getFloat64(500000, true), -0))",
    );
    assert_eq!(out, "true");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         u8[0] = 1; var dv = new DataView(ab); \
         dv.setUint32(262142, 0x11223344, false); \
         [u8[262142], u8[262143], u8[262144], u8[262145], \
          dv.getUint32(262142, false)].join(',')",
    );
    assert_eq!(out, "17,34,51,68,287454020");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var sab = new SharedArrayBuffer(1 << 20); var i32 = new Int32Array(sab); \
         var zeros = [Atomics.load(i32, 50000), Atomics.store(i32, 50000, 0), \
                      Atomics.load(i32, 50000)]; \
         zeros.join(',')",
    );
    assert_eq!(out, "0,0,0");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
    let out = eval(
        &mut engine,
        "Atomics.add(i32, 50000, 5); String(Atomics.load(i32, 50000))",
    );
    assert_eq!(out, "5");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var sab = new SharedArrayBuffer(1 << 20); var b64 = new BigInt64Array(sab); \
         var zeros = [String(Atomics.load(b64, 100000)), \
                      String(Atomics.store(b64, 100000, 0n)), \
                      String(Atomics.load(b64, 100000))]; \
         zeros.join(',')",
    );
    assert_eq!(out, "0,0,0");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
    let out = eval(
        &mut engine,
        "Atomics.store(b64, 100000, 7n); String(Atomics.load(b64, 100000))",
    );
    assert_eq!(out, "7");
    assert_eq!(buffer_bytes(&engine), 1 << 20);
    assert_eq!(lazy_bytes(&engine), 0);
    check_accounting(&engine);

    let mut engine = proposals_engine();
    let out = eval(
        &mut engine,
        "var src = new ArrayBuffer(1 << 20); \
         var imm = src.transferToImmutable(); var view = new Uint8Array(imm); \
         var strict = ''; \
         try { (function(){ 'use strict'; view[500000] = 0; })(); } \
         catch (e) { strict += e.name; } \
         try { (function(){ 'use strict'; view[500000] = 7; })(); } \
         catch (e) { strict += ',' + e.name; } \
         view[500000] = 0; view[500000] = 7; \
         [strict, view[500000], src.detached, imm.detached].join('|')",
    );
    assert_eq!(out, "TypeError,TypeError|0|true|false");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_bulk_ops_search_sort_resize_transfer_and_iterators() {
    let mut engine = new_engine();
    eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var a = new Int32Array(ab); a.fill(0);",
    );
    assert_eq!(buffer_bytes(&engine), 0);
    let out = eval(
        &mut engine,
        "a.fill(5, 0, 10); [a[0], a[9], a[10]].join(',')",
    );
    assert_eq!(out, "5,5,0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var b = new Uint8Array(1 << 20); \
         [b.indexOf(0), b.lastIndexOf(0), b.includes(0), \
          b.indexOf(1), b.lastIndexOf(1), b.includes(1)].join(',')",
    );
    assert_eq!(out, "0,1048575,true,-1,-1,false");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var b = new Uint8Array(ab); \
         b[0] = 7; b[1] = 8;",
    );
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    eval(&mut engine, "b.copyWithin(500000, 0, 2)");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    eval(&mut engine, "b.copyWithin(0, 500000, 500002)");
    eval(&mut engine, "b.copyWithin(0, 600000, 600002)");
    let out = eval(&mut engine, "[b[0], b[1], b[500000], b[500001]].join(',')");
    assert_eq!(out, "0,0,7,8");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var v = new Uint8Array(ab); \
         var zeros = new Uint8Array(1 << 20); v.set(zeros); \
         var sliced = zeros.slice(); \
         [v[0], sliced[1048575], sliced.length].join(',')",
    );
    assert_eq!(out, "0,0,1048576");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 3 * (1 << 20));
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab1 = new ArrayBuffer(1 << 20); \
         var s = new Int32Array(ab1, 0, 3); \
         s[0] = 5; s[1] = 0; s[2] = -3; s.sort(); \
         var ab2 = new ArrayBuffer(1 << 20); \
         var r = new Int32Array(ab2, 0, 3); \
         r[0] = 5; r[1] = 0; r[2] = -3; r.reverse(); \
         var sf = new Int32Array(new ArrayBuffer(1 << 20)); \
         sf[0] = 5; sf[1] = -3; sf.sort(); \
         var sortedFull = [sf[0], sf[1], sf[sf.length - 1]].join(','); \
         sf.reverse(); \
         var reversedFull = [sf[0], sf[1], sf[sf.length - 1]].join(','); \
         [[s[0], s[1], s[2]].join(','), [r[0], r[1], r[2]].join(','), \
          sortedFull, reversedFull].join('|')",
    );
    assert_eq!(out, "-3,0,5|-3,0,5|-3,0,5|5,0,-3");
    assert_eq!(buffer_bytes(&engine), 3 * 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 2 * (1 << 20));
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(4, { maxByteLength: 1 << 20 }); \
         var dv = new DataView(ab); dv.setUint32(0, 0x01020304, true); \
         ab.resize(1 << 20); var f64 = new Float64Array(ab); \
         var expBuf = new ArrayBuffer(8); var expDv = new DataView(expBuf); \
         expDv.setUint32(0, 0x01020304, true); \
         var expected = expDv.getFloat64(0, true); \
         var u = new Uint8Array(ab); \
         [u[0], u[1], u[4], Object.is(f64[0], expected)].join(',')",
    );
    assert_eq!(out, "4,3,0,true");
    assert_eq!(buffer_bytes(&engine), 4 + 8);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
    eval(&mut engine, "ab.resize(2)");
    let out = eval(
        &mut engine,
        "[new Uint8Array(ab).join(','), ab.byteLength].join('|')",
    );
    assert_eq!(out, "4,3|2");
    assert_eq!(buffer_bytes(&engine), 2 + 8);
    assert_eq!(lazy_bytes(&engine), 0);
    check_accounting(&engine);
    eval(&mut engine, "ab.resize(1 << 20)");
    let out = eval(
        &mut engine,
        "var u = new Uint8Array(ab); \
         [u[0], u[1], u[2], u[1000000]].join(',')",
    );
    assert_eq!(out, "4,3,0,0");
    assert_eq!(buffer_bytes(&engine), 2 + 8);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var v = new Uint8Array(ab); \
         v[10] = 42; var moved = ab.transfer(); var mv = new Uint8Array(moved); \
         [ab.detached, moved.byteLength, mv[10], mv[500000]].join(',')",
    );
    assert_eq!(out, "true,1048576,42,0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var v = new Uint8Array(ab); \
         v[0] = 9; v[1] = 11; var [a, b, c, d] = v; var list = []; \
         for (const x of v.subarray(0, 4)) list.push(x); \
         [a, b, c, d].join(',') + '|' + list.join(',')",
    );
    assert_eq!(out, "9,11,0,0|9,11,0,0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let value = engine
        .eval_value(
            "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
             u8[10] = 42; ab",
        )
        .expect("eval");
    let id = value.as_object().expect("buffer object");
    let vm = &engine.realm().vm;
    let committed =
        crate::builtins::typed_array::external::buffer_committed_bytes(vm, id).expect("committed");
    assert_eq!(committed.len(), 256 * 1024);
    assert_eq!(committed[10], 42);
    let full = crate::builtins::typed_array::external::buffer_bytes(vm, id).expect("bytes");
    assert_eq!(full.len(), 1 << 20);
    assert_eq!(full[10], 42);
    assert_eq!(full[500000], 0);
    assert_eq!(full[1048575], 0);
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_miss_threshold_promotes_sweeps_without_promoting_oob() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         for (let i = 0; i < 2000; i++) u8[1048576]; \
         for (let i = 0; i < 2000; i++) u8[1048576] = 1; \
         String(u8[1048576])",
    );
    assert_eq!(out, "undefined");
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    eval(&mut engine, "for (let i = 0; i < 1023; i++) u8[i];");
    assert_eq!(buffer_bytes(&engine), 0);
    check_accounting(&engine);
    eval(&mut engine, "u8[1023]");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u8 = new Uint8Array(ab); \
         for (let i = 0; i < 1023; i++) u8[i] = 0;",
    );
    assert_eq!(buffer_bytes(&engine), 0);
    check_accounting(&engine);
    eval(&mut engine, "u8[1023] = 0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_four_gib_live_cap_and_gc_reclaim() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var list = []; var err = ''; \
         try { for (let i = 0; i < 5; i++) list.push(new ArrayBuffer(1 << 30)); } \
         catch (e) { err = e.name + ':' + e.message; } \
         [list.length, err].join('|')",
    );
    assert_eq!(out, "4|RangeError:Array buffer allocation failed");
    assert_eq!(lazy_bytes(&engine), 4 * 1024 * 1024 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var total = 0; \
         for (let i = 0; i < 10; i++) { \
           let b = new ArrayBuffer(1 << 30); total += b.byteLength; \
         } total",
    );
    assert_eq!(out, "10737418240");
    assert!(lazy_bytes(&engine) <= 4 * 1024 * 1024 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var keep = new ArrayBuffer(512 << 20, { maxByteLength: 1536 << 20 }); \
         var list = []; \
         for (let i = 0; i < 3; i++) list.push(new ArrayBuffer(1 << 30)); \
         var err = ''; \
         try { keep.resize(1536 << 20); } catch (e) { err = e.name; } \
         [err, keep.byteLength].join('|')",
    );
    assert_eq!(out, "RangeError|536870912");
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var list = []; \
         for (let i = 0; i < 3; i++) list.push(new ArrayBuffer(1 << 30)); \
         var src = new ArrayBuffer(1 << 30); var err = ''; \
         try { src.transfer(1536 << 20); } catch (e) { err = e.name; } \
         [err, src.byteLength, src.detached].join('|')",
    );
    assert_eq!(out, "RangeError|1073741824|false");
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_copy_within_and_set_partial_commit_boundaries() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var b = new Uint8Array(ab); \
         b[0] = 7; b[262143] = 9; b.copyWithin(262144, 0, 524288); \
         [b[0], b[262143], b[262144], b[524287], b[524288]].join(',')",
    );
    assert_eq!(out, "7,9,7,9,0");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var b = new Uint8Array(ab); \
         b[100] = 3; b[262143] = 5; b.copyWithin(500000, 100, 300100); \
         [b[500000], b[762043], b[762044]].join(',')",
    );
    assert_eq!(out, "3,5,0");
    assert_eq!(buffer_bytes(&engine), 768 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var b = new Uint8Array(ab); \
         b[0] = 7; b[100000] = 8; b[262143] = 9; \
         b.copyWithin(0, 100000, 300000); \
         [b[0], b[162143], b[162144], b[199999]].join(',')",
    );
    assert_eq!(out, "8,9,0,0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var s = new Uint8Array(ab); \
         s[0] = 1; s[1] = 2; s.set(s.subarray(0, 2), 1); \
         var fwd = [s[0], s[1], s[2], s[3]].join(','); \
         s.set(s.subarray(1, 3), 0); \
         var bwd = [s[0], s[1], s[2], s[3]].join(','); \
         fwd + '|' + bwd",
    );
    assert_eq!(out, "1,1,2,0|1,2,2,0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var i32 = new Int32Array(ab, 0, 1); \
         i32[0] = -1; var u = new Uint8Array(ab); u.set(i32, 300000); \
         [u[300000], u[300001], u[300002], u[300003]].join(',')",
    );
    assert_eq!(out, "255,0,0,0");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u = new Uint8Array(ab); u[0] = 5; \
         var sub = u.subarray(500000, 500004); sub.set([1, 2, 3, 4]); \
         [sub[0], sub[1], sub[2], sub[3], u[500003]].join(',')",
    );
    assert_eq!(out, "1,2,3,4,4");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u = new Uint8Array(ab); \
         u[0] = 1; u[1] = 2; u[262143] = 3; \
         var copy = ab.slice(0, 1 << 20); var cu = new Uint8Array(copy); \
         var sliced = [copy.byteLength, cu[0], cu[1], cu[262143], cu[500000], \
                       cu[1048575]].join(','); \
         var ab2 = new ArrayBuffer(1 << 20); var s = new Uint8Array(ab2); \
         s[0] = 1; s[1] = 2; \
         class Species extends Uint8Array { \
           static get [Symbol.species]() { \
             return function(len) { return new Uint8Array(ab2, 1, len); }; \
           } \
         } \
         var sp = new Species(ab2); var r = sp.slice(0, 2); \
         sliced + '|' + [s[0], s[1], s[2], s[3]].join(',') + '|' + \
         [r[0], r[1]].join(',')",
    );
    assert_eq!(out, "1048576,1,2,3,0,0|1,1,1,0|1,1");
    assert_eq!(buffer_bytes(&engine), 768 * 1024);
    check_accounting(&engine);
}

#[test]
fn lazy_buffer_iterators_spread_search_straddle_and_sab_grow() {
    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var f = new Float64Array(65536); \
         var forof = []; for (const x of f) { forof.push(x); if (forof.length === 8) break; } \
         var vals = []; for (const x of f.values()) { vals.push(x); if (vals.length === 8) break; } \
         var ents = []; for (const x of f.entries()) { ents.push(x.join(':')); if (ents.length === 8) break; } \
         var keys = []; for (const x of f.keys()) { keys.push(x); if (keys.length === 8) break; } \
         var [d0, d1, d2, d3] = f; \
         [forof.join(','), vals.join(','), ents.join(','), keys.join(','), \
          d0, d1, d2, d3].join('|')",
    );
    assert_eq!(
        out,
        "0,0,0,0,0,0,0,0|0,0,0,0,0,0,0,0|0:0,1:0,2:0,3:0,4:0,5:0,6:0,7:0|\
         0,1,2,3,4,5,6,7|0|0|0|0"
    );
    assert_eq!(buffer_bytes(&engine), 0);
    assert_eq!(lazy_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "var a = [...f]; var b = Array.from(f); \
         [a.length, a[0], a[65535], b.length, b[0], b[65535]].join(',')",
    );
    assert_eq!(out, "65536,0,0,65536,0,0");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 0);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var f = new Float64Array(65536); f[0] = 1.5; \
         var forof = []; for (const x of f) { forof.push(x); if (forof.length === 8) break; } \
         var vals = []; for (const x of f.values()) { vals.push(x); if (vals.length === 8) break; } \
         var ents = []; for (const x of f.entries()) { ents.push(x.join(':')); if (ents.length === 8) break; } \
         var keys = []; for (const x of f.keys()) { keys.push(x); if (keys.length === 8) break; } \
         var [d0, d1, d2, d3] = f; \
         [forof.join(','), vals.join(','), ents.join(','), keys.join(','), \
          d0, d1, d2, d3].join('|')",
    );
    assert_eq!(
        out,
        "1.5,0,0,0,0,0,0,0|1.5,0,0,0,0,0,0,0|0:1.5,1:0,2:0,3:0,4:0,5:0,6:0,7:0|\
         0,1,2,3,4,5,6,7|1.5|0|0|0"
    );
    assert_eq!(buffer_bytes(&engine), 256 * 1024);
    assert_eq!(lazy_bytes(&engine), 512 * 1024);
    check_accounting(&engine);

    let out = eval(
        &mut engine,
        "var a = [...f]; var b = Array.from(f); \
         [a.length, a[0], a[32768], a[65535], b.length, b[0], b[32768], \
          b[65535]].join(',')",
    );
    assert_eq!(out, "65536,1.5,0,0,65536,1.5,0,0");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 0);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(4, { maxByteLength: 1 << 20 }); \
         var dv = new DataView(ab); dv.setUint32(0, 0x01020304, true); \
         ab.resize(1 << 20); var f = new Float64Array(ab); \
         var expBuf = new ArrayBuffer(8); var expDv = new DataView(expBuf); \
         expDv.setUint32(0, 0x01020304, true); \
         var expected = expDv.getFloat64(0, true); \
         [f.length, Object.is(f[0], expected), f.indexOf(expected), f.indexOf(0), \
          f.lastIndexOf(0), f.includes(expected), f.includes(0)].join(',')",
    );
    assert_eq!(out, "131072,true,0,1,131071,true,true");
    assert_eq!(buffer_bytes(&engine), 4 + 8);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var sab = new SharedArrayBuffer(4, { maxByteLength: 1 << 20 }); \
         var i32 = new Int32Array(sab); i32[0] = 7; sab.grow(1 << 20); \
         var g = new Int32Array(sab); \
         [g.length, Atomics.load(g, 0), Atomics.add(g, 0, 5), \
          Atomics.load(g, 0), Atomics.compareExchange(g, 0, 12, 20), \
          Atomics.load(g, 0), Atomics.load(g, 100000)].join(',')",
    );
    assert_eq!(out, "262144,7,7,12,12,20,0");
    assert_eq!(buffer_bytes(&engine), 4);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
    let out = eval(
        &mut engine,
        "Atomics.add(g, 100000, 3); String(Atomics.load(g, 100000))",
    );
    assert_eq!(out, "3");
    assert_eq!(buffer_bytes(&engine), 512 * 1024);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);

    let mut engine = new_engine();
    let out = eval(
        &mut engine,
        "var ab = new ArrayBuffer(1 << 20); var u = new Uint8Array(ab); \
         u[0] = 1; u[1] = 2; u.fill(0, 0, 100); \
         var sub = new Int32Array(ab, 500000, 4); \
         var s = sub.toSorted(); var r = sub.toReversed(); \
         [u[0], u[1], s.length, s[0], r.length, r[0]].join(',')",
    );
    assert_eq!(out, "0,0,4,0,4,0");
    assert_eq!(buffer_bytes(&engine), 256 * 1024 + 32);
    assert_eq!(lazy_bytes(&engine), 1 << 20);
    check_accounting(&engine);
}
