// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;
use std::println;

use crate::error::ErrorKind;

fn run(src: &str) -> String {
    crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{error}"))
}

fn check(src: &str, expected: &str) {
    assert_eq!(run(src), expected, "{src}");
}

fn failure(src: &str) -> ErrorKind {
    crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
        .expect_err("expected error")
        .kind
}

#[test]
fn bulk_search_covers_kinds_and_edge_values() {
    check(
        "var a=new Uint8Array([1,2,3,2,1]);[a.indexOf(2),a.indexOf(2,2),\
         a.lastIndexOf(2),a.lastIndexOf(2,2),a.includes(2),a.includes(9),\
         a.indexOf('2'),a.includes('2'),a.indexOf(256),a.indexOf(-1),\
         a.includes(1,5)].join(',')",
        "1,3,3,1,true,false,-1,false,-1,-1,false",
    );
    check(
        "var b=new Int32Array([-1,0,2,0,2]);[b.indexOf(0),b.indexOf(0,2),\
         b.lastIndexOf(0),b.lastIndexOf(0,2),b.includes(2,-2),b.indexOf(2,-2),\
         b.lastIndexOf(2,-2),b.includes(0,5)].join(',')",
        "1,3,3,1,true,4,2,false",
    );
    check(
        "var f=new Float64Array([-0,NaN,1,NaN,-0]);[f.indexOf(NaN),\
         f.lastIndexOf(NaN),f.includes(NaN),f.includes(NaN,4),f.indexOf(0),\
         f.lastIndexOf(0),f.indexOf(-0),f.indexOf(0,1),f.lastIndexOf(0,2),\
         f.includes(-0),f.indexOf(1),f.indexOf(1.5)].join(',')",
        "-1,-1,true,false,0,4,0,4,0,true,2,-1",
    );
    check(
        "var g=new BigInt64Array([1n,-2n,3n,1n]);var z=new BigInt64Array([0n]);\
         [g.indexOf(1n),g.lastIndexOf(1n),g.includes(3n),g.indexOf(1),\
         g.includes(1),g.lastIndexOf(1),g.indexOf(-2n),g.lastIndexOf(-2n),\
         g.includes(1n,1),z.indexOf(4294967296n*4294967296n),\
         z.includes(4294967296n*4294967296n),g.indexOf('1')].join(',')",
        "0,3,true,-1,false,-1,1,1,true,-1,false,-1",
    );
    check(
        "var c=new Uint8ClampedArray([0,1,255,1]);[c.indexOf(1),\
         c.lastIndexOf(1),c.includes(255),c.indexOf(1.5),c.includes(1.5),\
         c.indexOf(300),c.includes(-1),c.indexOf(-0),c.includes(0,1)].join(',')",
        "1,3,true,-1,false,-1,false,0,false",
    );
}

#[test]
fn copy_within_handles_overlap_both_directions() {
    check(
        "var a=new Uint8Array([1,2,3,4,5]);a.copyWithin(0,1,5);\
         var b=new Int32Array([1,2,3,4,5]);b.copyWithin(1,0,4);\
         var c=new Float64Array([1,2,3,4]);c.copyWithin(-2,0,2);\
         var d=new Uint8Array([1,2,3,4,5]);[a.join(','),b.join(','),c.join(','),\
         d.copyWithin(2,0,10).join(','),d.copyWithin(0,3).join(',')].join('|')",
        "2,3,4,5,5|1,1,2,3,4|1,2,1,2|1,2,1,2,3|2,3,1,2,3",
    );
}

#[test]
fn search_and_copy_within_coerce_from_index_without_touching_search() {
    check(
        "var calls=[];var f={valueOf:function(){calls.push('from');return 1;}};\
         var a=new Uint8Array([1,2,1]);\
         var o={valueOf:function(){calls.push('search');return 1;}};\
         [a.indexOf(1,f),a.lastIndexOf(1,f),a.includes(1,f),a.indexOf(o),\
         a.includes(o),calls.join('+')].join(',')",
        "2,0,true,-1,false,from+from+from",
    );
    check(
        "var calls=0;var ta=new Int32Array(\
         new ArrayBuffer(16).transferToImmutable());\
         var arg={valueOf:function(){calls++;return 0;}};var name='';\
         try{ta.copyWithin(arg,0,1)}catch(e){name=e.constructor.name}\
         name+','+calls",
        "TypeError,0",
    );
}

#[test]
fn detached_buffers_throw_type_error() {
    let detached = [
        "var b=new ArrayBuffer(16);var a=new Uint8Array(b);b.transfer();a.indexOf(0)",
        "var b=new ArrayBuffer(16);var a=new Uint8Array(b);b.transfer();a.lastIndexOf(0)",
        "var b=new ArrayBuffer(16);var a=new Uint8Array(b);b.transfer();a.includes(0)",
        "var b=new ArrayBuffer(16);var a=new Uint8Array(b);b.transfer();a.copyWithin(0,1)",
    ];
    for src in detached {
        assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
    }
}

#[test]
fn mid_call_search_keeps_initial_bounds() {
    let rows = [
        (
            "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
             String(a.indexOf(0,{valueOf:function(){b.transfer();return 0}}))",
            "-1",
        ),
        (
            "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
             String(a.indexOf(undefined,{valueOf:function(){b.transfer();return 0}}))",
            "-1",
        ),
        (
            "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
             String(a.lastIndexOf(0,{valueOf:function(){b.transfer();return 0}}))",
            "-1",
        ),
        (
            "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
             String(a.includes(0,{valueOf:function(){b.transfer();return 0}}))",
            "false",
        ),
        (
            "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
             String(a.includes(undefined,{valueOf:function(){b.transfer();return 0}}))",
            "true",
        ),
        (
            "var b=new ArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;\
             String(a.indexOf(9,{valueOf:function(){b.resize(16);a[2]=9;return 0}}))",
            "-1",
        ),
        (
            "var b=new ArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;\
             String(a.includes(9,{valueOf:function(){b.resize(16);a[2]=9;return 0}}))",
            "false",
        ),
        (
            "var b=new ArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;\
             String(a.lastIndexOf(9,{valueOf:function(){b.resize(16);a[2]=9;return 1}}))",
            "-1",
        ),
        (
            "var b=new ArrayBuffer(8,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;\
             String(a.includes(undefined,{valueOf:function(){b.resize(16);return 0}}))",
            "false",
        ),
        (
            "var b=new ArrayBuffer(16,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;a[2]=3;a[3]=4;\
             String(a.indexOf(3,{valueOf:function(){b.resize(8);return 0}}))",
            "-1",
        ),
        (
            "var b=new ArrayBuffer(16,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;a[2]=3;a[3]=4;\
             String(a.lastIndexOf(2,{valueOf:function(){b.resize(8);return 3}}))",
            "1",
        ),
        (
            "var b=new ArrayBuffer(16,{maxByteLength:32});var a=new Int32Array(b);\
             a[0]=1;a[1]=2;a[2]=3;a[3]=4;\
             String(a.includes(undefined,{valueOf:function(){b.resize(8);return 0}}))",
            "true",
        ),
        (
            "var b=new ArrayBuffer(16,{maxByteLength:32});var a=new Int32Array(b,0,4);\
             a[0]=1;\
             String(a.indexOf(1,{valueOf:function(){b.resize(8);return 0}}))",
            "-1",
        ),
    ];
    for (src, expected) in rows {
        check(src, expected);
    }
}

#[test]
fn mid_call_copy_within_checks_bounds_only_when_copying() {
    let mid_call = [
        "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
         a.copyWithin({valueOf:function(){b.transfer();return 0}},0,1)",
        "var b=new ArrayBuffer(16);var a=new Int32Array(b);\
         a.copyWithin(0,{valueOf:function(){b.transfer();return 0}},1)",
    ];
    for src in mid_call {
        assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
    }
    let rows = [
        (
            "var b=new ArrayBuffer(16,{maxByteLength:32});var a=new Int32Array(b,0,4);\
             var r=a.copyWithin(0,2,{valueOf:function(){b.resize(8);return 2}});\
             [r===a,a.length].join(',')",
            "true,0",
        ),
        (
            "var b=new ArrayBuffer(16,{maxByteLength:32});var a=new Int32Array(b,0,4);\
             var r=a.copyWithin({valueOf:function(){b.resize(8);return 4}},0,1);\
             [r===a,a.length].join(',')",
            "true,0",
        ),
    ];
    for (src, expected) in rows {
        check(src, expected);
    }
}

#[test]
#[ignore]
fn bench_typedarray_bulk() {
    let src = "var u=new Uint8Array(4096);var a=new Int32Array(4096);\
        for(var i=0;i<4096;i++){u[i]=i&255;a[i]=i;}\
        for(var n=0;n<5000;n++){\
        u.indexOf(200);u.lastIndexOf(200);u.includes(200);\
        u.copyWithin(1,0,4095);a.indexOf(200);a.lastIndexOf(200);\
        a.includes(200);a.copyWithin(1,0,4095);}'ok'";
    let started = std::time::Instant::now();
    let got = run(src);
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(got, "ok");
    println!("bench_typedarray_bulk: {:.2} ms", millis);
}
