// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;

fn check(src: &str, expected: &str) {
    let got = crate::eval_fresh(src).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(got, expected);
}

fn failure(src: &str) -> ErrorKind {
    crate::eval_fresh(src).expect_err("expected error").kind
}

#[test]
fn shared_array_buffer_slice_uses_species_constructor() {
    check(
        "var b=new SharedArrayBuffer(8);new Uint8Array(b).set([1,2,3,4,5,6,7,8]);\
         b.constructor={[Symbol.species]:function(n){var r=new SharedArrayBuffer(n+2);\
         new Uint8Array(r).set([9,9,9,9,9,9]);return r;}};var r=b.slice(2,6);\
         [r.byteLength,Array.from(new Uint8Array(r)).join(',')].join('|')",
        "6|3,4,5,6,9,9",
    );
    check(
        "var b=new SharedArrayBuffer(4);new Uint8Array(b).set([1,2,3,4]);\
         b.constructor={[Symbol.species]:null};var r=b.slice(1,3);\
         [r instanceof SharedArrayBuffer,Array.from(new Uint8Array(r)).join(',')].join('|')",
        "true|2,3",
    );
    check(
        "var b=new SharedArrayBuffer(8);new Uint8Array(b).set([1,2,3,4,5,6,7,8]);\
         var r=b.slice(2,6);[r.byteLength,Array.from(new Uint8Array(r)).join(',')].join('|')",
        "4|3,4,5,6",
    );
    let throwing = [
        "var b=new SharedArrayBuffer(8);b.constructor={[Symbol.species]:function(){return b;}};\
         b.slice()",
        "var b=new SharedArrayBuffer(8);b.constructor={[Symbol.species]:function(){return {};}};\
         b.slice()",
        "var b=new SharedArrayBuffer(8);b.constructor={[Symbol.species]:function(){\
         return new SharedArrayBuffer(4);}};b.slice()",
        "var b=new SharedArrayBuffer(8);b.constructor={[Symbol.species]:function(){\
         return new ArrayBuffer(8);}};b.slice()",
        "var b=new SharedArrayBuffer(8);b.constructor=null;b.slice()",
        "var b=new SharedArrayBuffer(8);b.constructor={[Symbol.species]:{}};b.slice()",
    ];
    for src in throwing {
        assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
    }
}

#[test]
fn set_rejects_an_immutable_buffer_before_reading_its_arguments() {
    check(
        "var calls=[];var ta=new Uint8Array(new ArrayBuffer(4).transferToImmutable());\
         try{ta.set({get length(){calls.push('length');return 1}},\
         {valueOf(){calls.push('offset');return 1}});calls.push('no')}\
         catch(e){calls.push(e.constructor.name)}calls.join(',')",
        "TypeError",
    );
}

#[test]
fn set_checks_offset_then_target_and_wraps_primitives() {
    check(
        "var ta=new Int32Array(4);Number.prototype.length=4;Number.prototype[3]=-1;\
         try{ta.set(456);Array.from(ta).join(',')}\
         finally{delete Number.prototype.length;delete Number.prototype[3]}",
        "0,0,0,-1",
    );
    check(
        "var ta=new Int32Array(4);ta.set('123');Array.from(ta).join(',')",
        "1,2,3,0",
    );
    check(
        "var ta=new Int32Array(4);ta.set([1,2],1);Array.from(ta).join(',')",
        "0,1,2,0",
    );
    check(
        "var ta=new Int32Array(4);ta.set(new Int16Array([5,6]),2);Array.from(ta).join(',')",
        "0,0,5,6",
    );
    check(
        "var b=new ArrayBuffer(16);var ta=new Int32Array(b);\
         try{ta.set(null,{valueOf(){throw new SyntaxError('x')}});'no'}\
         catch(e){e.constructor.name}",
        "SyntaxError",
    );
    check(
        "var b=new ArrayBuffer(16);var ta=new Int32Array(b);\
         try{ta.set([],{valueOf(){b.transfer();return -1}});'no'}\
         catch(e){e.constructor.name}",
        "RangeError",
    );
    let type_errors = [
        "var b=new ArrayBuffer(16);var ta=new Int32Array(b);\
         try{ta.set([],{valueOf(){b.transfer();return 1000000}});'no'}\
         catch(e){e.constructor.name}",
        "var b=new ArrayBuffer(16);var ta=new Int32Array(b);\
         try{ta.set([],{valueOf(){b.transfer();return 4294967296}});'no'}\
         catch(e){e.constructor.name}",
        "var b=new ArrayBuffer(16);var ta=new Int32Array(b);var sb=new ArrayBuffer(16);\
         var s=new Int32Array(sb);sb.transfer();\
         try{ta.set(s,{valueOf(){return 1000000}});'no'}catch(e){e.constructor.name}",
    ];
    for src in type_errors {
        check(src, "TypeError");
    }
}

#[test]
fn sort_and_callbacks_accept_callable_proxies() {
    let returning = [
        (
            "try{new Int32Array(0).sort(new Proxy(function(){},{}));'ok'}\
             catch(e){'THROW '+e.constructor.name}",
            "ok",
        ),
        (
            "new Int32Array([3,1,2]).sort(new Proxy(function(a,b){return a-b},{})).join(',')",
            "1,2,3",
        ),
        (
            "try{new Int32Array(0).sort(class {});'ok'}catch(e){'THROW '+e.constructor.name}",
            "ok",
        ),
        (
            "try{new Int32Array(0).sort(Math.max);'ok'}catch(e){'THROW '+e.constructor.name}",
            "ok",
        ),
        (
            "try{new Int32Array(0).sort(()=>{});'ok'}catch(e){'THROW '+e.constructor.name}",
            "ok",
        ),
        (
            "new Int32Array([3,1,2]).sort((a,b)=>a-b).join(',')",
            "1,2,3",
        ),
        ("new Int32Array([3,1,2]).sort().join(',')", "1,2,3"),
    ];
    for (src, expected) in returning {
        check(src, expected);
    }
    for src in [
        "try{new Int32Array(0).sort({});'no'}catch(e){e.constructor.name}",
        "try{new Int32Array(0).sort(null);'no'}catch(e){e.constructor.name}",
        "try{new Int32Array(0).sort(Symbol());'no'}catch(e){e.constructor.name}",
    ] {
        check(src, "TypeError");
    }
}

#[test]
fn buffer_length_and_options_read_prototype_before_allocation_failure() {
    let nt_ab = "var log=[];var NT=new Proxy(function(){},{get(t,k){\
                 if(k==='prototype'){log.push('proto');return Array.prototype}\
                 return t[k]}});";
    let nt_sab = "var log=[];var NT=new Proxy(function(){},{get(t,k){\
                  if(k==='prototype'){log.push('proto');return SharedArrayBuffer.prototype}\
                  return t[k]}});";
    let rows = [
        (
            format!(
                "{nt_ab}try{{Reflect.construct(ArrayBuffer,[0,{{\
                 maxByteLength:7*1125899906842624}}],NT)}}\
                 catch(e){{log.push(e.constructor.name)}}log.join(',')"
            ),
            "proto,RangeError",
        ),
        (
            format!(
                "{nt_sab}try{{Reflect.construct(SharedArrayBuffer,[0,{{\
                 maxByteLength:7*1125899906842624}}],NT)}}\
                 catch(e){{log.push(e.constructor.name)}}log.join(',')"
            ),
            "proto,RangeError",
        ),
        (
            format!(
                "{nt_ab}try{{Reflect.construct(ArrayBuffer,[8,{{maxByteLength:4}}],NT)}}\
                 catch(e){{log.push(e.constructor.name)}}log.join(',')"
            ),
            "RangeError",
        ),
        (
            format!(
                "{nt_sab}try{{Reflect.construct(SharedArrayBuffer,[8,{{maxByteLength:4}}],NT)}}\
                 catch(e){{log.push(e.constructor.name)}}log.join(',')"
            ),
            "RangeError",
        ),
        (
            format!(
                "{nt_ab}var opts={{get maxByteLength(){{log.push('max');\
                 return 7*1125899906842624}}}};\
                 try{{Reflect.construct(ArrayBuffer,[0,opts],NT)}}\
                 catch(e){{log.push(e.constructor.name)}}log.join(',')"
            ),
            "max,proto,RangeError",
        ),
        (
            "var b=new ArrayBuffer(4,{maxByteLength:8});\
             [b.byteLength,b.maxByteLength,b.resizable].join(',')"
                .to_owned(),
            "4,8,true",
        ),
        (
            "try{new ArrayBuffer(0,{maxByteLength:7*1125899906842624});'no'}\
             catch(e){e.constructor.name}"
                .to_owned(),
            "RangeError",
        ),
        (
            "try{new ArrayBuffer(0,{maxByteLength:9007199254740992});'no'}\
             catch(e){e.constructor.name}"
                .to_owned(),
            "RangeError",
        ),
        (
            "try{new SharedArrayBuffer(0,{maxByteLength:7*1125899906842624});'no'}\
             catch(e){e.constructor.name}"
                .to_owned(),
            "RangeError",
        ),
        (
            "var b=new SharedArrayBuffer(4,{maxByteLength:8});b.grow(6);\
             [b.byteLength,b.maxByteLength,b.growable].join(',')"
                .to_owned(),
            "6,8,true",
        ),
    ];
    for (src, expected) in rows {
        check(&src, expected);
    }
}
