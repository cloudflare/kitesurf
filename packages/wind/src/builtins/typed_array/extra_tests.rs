// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::borrow::ToOwned;

use crate::error::ErrorKind;

fn check(src: &str, expected: &str) {
    let got = crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(got, expected);
}

fn failure(src: &str) -> ErrorKind {
    crate::eval_fresh_with_options(src, crate::RealmOptions::with_proposals())
        .expect_err("expected error")
        .kind
}

#[test]
fn shared_array_buffer_has_species_getter() {
    check(
        "var d = Object.getOwnPropertyDescriptor(SharedArrayBuffer, Symbol.species); \
         [typeof d.get, d.get.name, d.get.length, d.enumerable, d.configurable, \
          SharedArrayBuffer[Symbol.species] === SharedArrayBuffer].join('|')",
        "function|get [Symbol.species]|0|false|true|true",
    );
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

#[cfg(feature = "local-date-parse")]
#[test]
fn t262_16_date_non_iso_parsing() {
    let equal = [
        "new Date('1997-03-08 1:1:1.01').getTime()===new Date('1997-03-08T01:01:01.01').getTime()",
        "new Date('1997-03-08 11:19:20').getTime()===new Date('1997-03-08T11:19:20').getTime()",
        "new Date('1997-3-08 11:19:20').getTime()===new Date('1997-03-08T11:19:20').getTime()",
        "new Date('1997-3-8 11:19:20').getTime()===new Date('1997-03-08T11:19:20').getTime()",
        "new Date('+001997-3-8 11:19:20').getTime()===new Date('1997-03-08T11:19:20').getTime()",
        "new Date('+001997-03-8 11:19:20').getTime()===new Date('1997-03-08T11:19:20').getTime()",
        "new Date('1997-03-08 11:19').getTime()===new Date('1997-03-08T11:19').getTime()",
        "new Date('1997-03-08 1:19').getTime()===new Date('1997-03-08T01:19').getTime()",
        "new Date('1997-03-08 1:1').getTime()===new Date('1997-03-08T01:01').getTime()",
        "new Date('1997-03-08 1:1:01').getTime()===new Date('1997-03-08T01:01:01').getTime()",
        "new Date('1997-03-08 1:1:1').getTime()===new Date('1997-03-08T01:01:01').getTime()",
        "new Date('1997-03-08 11:19:10-07').getTime()===new Date('1997-03-08 11:19:10-0700').getTime()",
    ];
    for src in equal {
        check(src, "true");
    }
    let invalid = [
        "new Date('1997-03-08 11').getTime()",
        "new Date('1997-03-08T11').getTime()",
        "new Date('1997-03-08T11:19:10-07').getTime()",
        "new Date('1997-03-08T').getTime()",
        "new Date('1997-3-8T11:19:20').getTime()",
        "new Date('1997-03-8T11:19:20').getTime()",
        "new Date('+001997-3-8T11:19:20').getTime()",
        "new Date('+001997-3-08T11:19:20').getTime()",
        "new Date('1997-03-08T1:19').getTime()",
        "new Date('1997-03-08T1:1').getTime()",
        "new Date('1997-03-08T1:1:01').getTime()",
        "new Date('1997-03-08T1:1:1').getTime()",
    ];
    for src in invalid {
        check(&format!("Number.isNaN({src})"), "true");
    }
    check(
        "new Date('1997-03-08T11:19:10-07:00').getTime()===new Date('1997-03-08T18:19:10Z').getTime()",
        "true",
    );
}

#[cfg(feature = "local-math-cold")]
#[test]
fn t262_16_data_view_index_range_and_detach_order() {
    let error = |call: &str| {
        format!("(function(){{try{{{call};return 'none'}}catch(e){{return e.name}}}})()")
    };
    let buffer = "var b=new ArrayBuffer(2),v=new DataView(b);";
    for fun in ["getInt8", "setInt8", "getInt16", "setInt16"] {
        for index in [
            "-10",
            "-Infinity",
            "Infinity",
            "Math.pow(2,53)",
            "Math.pow(2,54)",
        ] {
            check(
                &format!("{buffer}{}", error(&format!("v.{fun}({index})"))),
                "RangeError",
            );
        }
    }
    check(&format!("{buffer}v.getInt8(undefined)"), "0");
    check(&format!("{buffer}v.getInt8(NaN)"), "0");
    check(
        &format!("{buffer}{}", error("v.getInt8(Math.pow(2,53)-1)")),
        "RangeError",
    );
    let detached = "var b=new ArrayBuffer(2),v=new DataView(b);b.transfer();";
    for call in [
        "v.getInt8(0)",
        "v.setInt8(0,0)",
        "v.getInt8(Math.pow(2,53)-1)",
        "v.setInt8(Math.pow(2,53)-1,0)",
    ] {
        check(&format!("{detached}{}", error(call)), "TypeError");
    }
    check(
        &format!("{detached}{}", error("v.getInt8(-10)")),
        "RangeError",
    );
    check(
        &format!("{detached}{}", error("v.getInt8(Infinity)")),
        "RangeError",
    );
}

#[cfg(feature = "local-math-cold")]
#[test]
fn t262_16_atanh_accuracy_and_specials() {
    let rows = [
        ("Math.atanh(-0.9999983310699463)", "-6.998237084679027"),
        ("Math.atanh(-0.9999978542327881)", "-6.87257975132917"),
        ("Math.atanh(1e-300)", "1e-300"),
    ];
    for (src, expected) in rows {
        check(src, expected);
    }
    check(
        "Math.abs(Math.atanh(0.3) - 0.30951960420311175) < 1e-16",
        "true",
    );
    check(
        "Math.abs(Math.atanh(-0.9999983310699463) - -6.998237084679027) < 1e-12",
        "true",
    );
    check(
        "[Math.atanh(1),Math.atanh(-1),Math.atanh(2),Object.is(Math.atanh(-0),-0)].join('|')",
        "Infinity|-Infinity|NaN|true",
    );
}

#[test]
fn t262_16_typed_array_iterator_and_slice_bits() {
    check(
        "var a=new Uint8Array(4);a.set([1,2,3,4]);\
         Object.defineProperty(a,'length',{value:0});\
         var it=a[Symbol.iterator]();var out=[];var step;\
         while(!(step=it.next()).done)out.push(step.value);out.join(',')+'|'+it.next().done",
        "1,2,3,4|true",
    );
    check(
        "var a=new Uint8Array(2);Object.defineProperty(a,'length',{get(){throw TypeError}});\
         var it=a[Symbol.iterator]();var step;var n=0;\
         while(!(step=it.next()).done)n++;n",
        "2",
    );
    check(
        "var a=new Uint8Array(8);Object.defineProperty(a,'length',{value:0});\
         var it=a[Symbol.iterator]();it.next=Array.prototype[Symbol.iterator]().next;\
         var n=0;while(!it.next().done)n++;n",
        "8",
    );
    check(
        "var a=new Uint8Array(1);var it=a[Symbol.iterator]();\
         [Object.getPrototypeOf(it)===Object.getPrototypeOf([].values()),\
          Object.prototype.hasOwnProperty.call(it,'next')].join('|')",
        "true|false",
    );
    check(
        "(function(){var ta=new Uint8Array(4),it=ta[Symbol.iterator]();\
         try{it.next.call(Object.create(it));return 'none'}catch(e){return e.name}})()",
        "TypeError",
    );
    check(
        "var bits=[0x7F800001|0,0x7FBFFFFF|0,0x7FC00000|0,0x7FFFFFFF|0,\
         0xFF800001|0,0xFFBFFFFF|0,0xFFC00000|0,0xFFFFFFFF|0];\
         var f=new Float32Array(bits.length),i=new Int32Array(f.buffer);\
         for(var k=0;k<bits.length;k++)i[k]=bits[k];\
         var r=new Int32Array(f.slice(0).buffer);\
         bits.every(function(b,k){return r[k]===b})",
        "true",
    );
    check(
        "var b=new ArrayBuffer(8),f=new Float64Array(b),i=new Int32Array(b);\
         i[0]=1;i[1]=0x7FF00000|0;var r=new Int32Array(f.slice(0).buffer);\
         [r[0],r[1]].join(',')",
        "1,2146435072",
    );
    check(
        "var f=new Float32Array([1.5,2.5]);f.constructor=Float64Array;\
         Array.from(f.slice(0)).join(',')",
        "1.5,2.5",
    );
}

#[test]
fn t262_16_typed_array_constructor_detach_order() {
    let error = |call: &str| {
        format!("(function(){{try{{{call};return 'none'}}catch(e){{return e.name}}}})()")
    };
    let buffer = "var b=new ArrayBuffer(16);";
    check(
        &format!(
            "{buffer}var o={{valueOf(){{throw new RangeError('x')}}}};\
             {}",
            error("new Int32Array(b,o,0)")
        ),
        "RangeError",
    );
    check(
        &format!(
            "{buffer}var l={{valueOf(){{throw new RangeError('x')}}}};\
             {}",
            error("new Int32Array(b,0,l)")
        ),
        "RangeError",
    );
    check(
        &format!(
            "{buffer}var o={{valueOf(){{b.transfer();return 0}}}},l={{valueOf(){{throw new RangeError('x')}}}};\
             {}",
            error("new Int32Array(b,o,l)")
        ),
        "RangeError",
    );
    check(
        &format!("{buffer}b.transfer();{}", error("new Int32Array(b,1,0)")),
        "RangeError",
    );
    check(
        &format!(
            "{buffer}var o={{valueOf(){{b.transfer();return 1}}}};{}",
            error("new Int32Array(b,o,0)")
        ),
        "RangeError",
    );
    check(
        &format!("{buffer}b.transfer();{}", error("new Int32Array(b,0)")),
        "TypeError",
    );
    check(
        &format!("{buffer}b.transfer();{}", error("new Int32Array(b,64)")),
        "TypeError",
    );
    check(
        &format!(
            "{buffer}var o={{valueOf(){{b.transfer();return 64}}}};{}",
            error("new Int32Array(b,o)")
        ),
        "TypeError",
    );
    check(
        &format!(
            "{buffer}b.transfer();var l={{valueOf(){{return 64}}}};{}",
            error("new Int32Array(b,0,l)")
        ),
        "TypeError",
    );
    check(
        &format!(
            "{buffer}var o={{valueOf(){{b.transfer();return 0}}}};{}",
            error("new Int32Array(b,o,0)")
        ),
        "TypeError",
    );
    check(
        &format!(
            "{buffer}var l={{valueOf(){{b.transfer();return 0}}}};{}",
            error("new Int32Array(b,0,l)")
        ),
        "TypeError",
    );
    check(
        &format!(
            "{buffer}var p=new Proxy({{}},{{get(){{throw new RangeError('poison')}}}});\
             var nt=Object.defineProperty(function(){{}}.bind(null),'prototype',\
             {{get(){{throw new SyntaxError('proto')}}}});\
             (function(){{try{{Reflect.construct(Int32Array,[b,p,0],nt);return 'none'}}\
             catch(e){{return e.name}}}})()"
        ),
        "SyntaxError",
    );
    check(
        "var view=new Int32Array(new ArrayBuffer(16),4,2);view.length",
        "2",
    );
}

#[test]
fn slice_copies_forward_when_same_buffer_target_starts_inside_source() {
    check(
        "var ta=new Int32Array([10,20,30,40,50,60]);\
         ta.constructor={[Symbol.species]:function(){\
         return new Int32Array(ta.buffer,2*Int32Array.BYTES_PER_ELEMENT);}};\
         var r=ta.slice(1,4);\
         [ta.join(','),r.join(',')].join('|')",
        "10,20,20,20,20,60|20,20,20,60",
    );
    check(
        "var ab=new Int32Array(10).map(function(v,i){return i+1}).buffer;\
         var ta=new Int32Array(ab,0,6);\
         ta.constructor={[Symbol.species]:function(len){\
         return new Int32Array(ab,2*Int32Array.BYTES_PER_ELEMENT,len);}};\
         var r=ta.slice(0);\
         [ta.join(','),r.join(','),new Int32Array(ab).join(',')].join('|')",
        "1,2,1,2,1,2|1,2,1,2,1,2|1,2,1,2,1,2,1,2,9,10",
    );
    check(
        "var ab=new Int32Array(10).map(function(v,i){return i}).buffer;\
         var ta=new Int32Array(ab,2*Int32Array.BYTES_PER_ELEMENT,6);\
         ta.constructor={[Symbol.species]:function(len){\
         return new Int32Array(ab,0,len);}};\
         var r=ta.slice(0);\
         [ta.join(','),r.join(','),new Int32Array(ab).join(',')].join('|')",
        "4,5,6,7,6,7|2,3,4,5,6,7|2,3,4,5,6,7,6,7,8,9",
    );
    check(
        "var ta=new Int32Array([1,2,3,4,5,6,7,8,9,10]);\
         ta.constructor={[Symbol.species]:function(len){\
         return new Int32Array(ta.buffer,6*Int32Array.BYTES_PER_ELEMENT,len);}};\
         var r=ta.slice(0,2);\
         [ta.join(','),r.join(','),new Int32Array(ta.buffer).join(',')].join('|')",
        "1,2,3,4,5,6,1,2,9,10|1,2|1,2,3,4,5,6,1,2,9,10",
    );
}

#[test]
fn to_locale_string_passes_its_arguments_to_each_element() {
    check(
        "Number.prototype.toLocaleString = function (...a) { return this + ':' + a.join('/'); }; \
         new Uint8Array([1, 2]).toLocaleString('de', 'opts')",
        "1:de/opts,2:de/opts",
    );
}
