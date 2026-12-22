// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn failure(source: &str) -> ErrorKind {
    crate::eval_fresh(source).expect_err("expected error").kind
}

#[test]
fn array_iterator_next_checks_typed_array_bounds() {
    let throwing = [
        "var rab=new ArrayBuffer(16,{maxByteLength:32});var ta=new Int32Array(rab,0,4);\
         var it=Array.prototype.keys.call(ta);it.next();rab.resize(8);it.next()",
        "var rab=new ArrayBuffer(16,{maxByteLength:32});var ta=new Int32Array(rab,0,4);\
         rab.resize(8);var it=Array.prototype.values.call(ta);it.next()",
        "var b=new ArrayBuffer(8);var ta=new Int32Array(b);\
         var it=Array.prototype.keys.call(ta);b.transfer();it.next()",
    ];
    for src in throwing {
        assert_eq!(failure(src), ErrorKind::TypeError, "{src}");
    }
    let returning = [
        (
            "var rab=new ArrayBuffer(16,{maxByteLength:32});var w=new Int32Array(rab);\
             w.set([0,2,4,6]);var ta=new Int32Array(rab);var out=[];\
             for(var v of Array.prototype.values.call(ta)){out.push(v);\
             if(out.length===2)rab.resize(12);}out.join(',')",
            "0,2,4",
        ),
        (
            "var rab=new ArrayBuffer(16,{maxByteLength:32});var w=new Int32Array(rab);\
             w.set([0,2,4,6]);var ta=new Int32Array(rab);var out=[];\
             for(var p of Array.prototype.entries.call(ta)){out.push(p[0]+':'+p[1]);\
             if(out.length===2)rab.resize(12);}out.join(',')",
            "0:0,1:2,2:4",
        ),
        (
            "var rab=new ArrayBuffer(16,{maxByteLength:32});var ta=new Int32Array(rab,0,4);\
             ta.set([1,2,3,4]);Array.from(Array.prototype.keys.call(ta)).join(',')",
            "0,1,2,3",
        ),
        (
            "Array.from(Array.prototype.keys.call(new DataView(new ArrayBuffer(8)))).length",
            "0",
        ),
        ("[1,2,3].keys().next().value", "0"),
    ];
    for (src, expected) in returning {
        assert_eq!(eval(src), expected, "{src}");
    }
}
