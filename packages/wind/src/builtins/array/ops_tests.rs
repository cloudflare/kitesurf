// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::error::ErrorKind;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn failure(source: &str) -> ErrorKind {
    crate::eval_fresh(source).expect_err("expected error").kind
}

#[test]
#[rustfmt::skip]
fn index_of_respects_length_change_and_proxy_has() {
    let rows: &[(&str, &str)] = &[
        ("(function(){var log=[];var arr=[1,null,3];Object.setPrototypeOf(arr,new Proxy(Array.prototype,new Proxy({has:function(t,pk){log.push('Has:'+String(pk));return Reflect.has(t,pk)}},{get:function(t,pk,r){if(pk in t)return Reflect.get(t,pk,r);throw new Error('Unexpected trap '+String(pk))}})));Array.prototype.indexOf.call(arr,100,{valueOf:function(){arr.length=0;return 0}});return log.join(',')})()", "Has:0,Has:1,Has:2"),
        ("(function(){var log=[];var arr=[5,undefined,7];Object.setPrototypeOf(arr,new Proxy(Array.prototype,new Proxy({has:function(t,pk){log.push('Has:'+String(pk));return Reflect.has(t,pk)}},{get:function(t,pk,r){if(pk in t)return Reflect.get(t,pk,r);throw new Error('trap')}})));Array.prototype.lastIndexOf.call(arr,100,{valueOf:function(){arr.length=0;return 2}});return log.join(',')})()", "Has:2,Has:1,Has:0"),
        ("[1,2,3].indexOf(2)+'|'+[1,2,3].lastIndexOf(2)+'|'+[1,2,3].includes(2)+'|'+[1,2,3].indexOf(9)", "1|1|true|-1"),
        ("(function(){var a=[1,2,3];var r=a.indexOf(3,{valueOf:function(){a.length=1;return 0}});return r+'|'+a.indexOf(1)})()", "-1|0"),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn a_part_of_an_array_follows_the_constructor() {
    let source = "(() => {
        class Other extends Array {}
        const log = [], Plain = Array;
        const cut = (list) => { const part = list.slice(1); log.push(part.constructor.name + part.length) };
        cut([1, 2, 3]); cut(new Other(1, 2, 3)); cut(Object.assign([1, 2], { constructor: Other }));
        Array.prototype.constructor = Other; cut([1, 2, 3]);
        let reads = 0; const get = () => { reads++; return Plain };
        Object.defineProperty(Array.prototype, 'constructor', { get, configurable: true });
        cut([1, 2, 3]); log.push(reads);
        delete Array.prototype.constructor; cut([1, 2, 3]);
        return log.join();
    })()";
    let expected = "Array2,Other2,Other1,Other2,Array2,2,Object2";
    assert_eq!(eval(source), expected);
}

#[test]
fn an_array_iterator_keeps_its_place_however_it_is_advanced() {
    let rows = [
        (
            "const it = [1, 2, 3, 4].values(), log = [it.next().value]; \
             it.extra = 1; log.push(it.next().value); Object.freeze(it); \
             for (const item of it) log.push(item); log.push(it.next().done); log.join()",
            "1,2,3,4,true",
        ),
        (
            "const it = new Uint8Array([1, 2, 3]).values(), log = [it.next().value]; \
             Object.freeze(it); log.push(...it); log.push(it.next().done); log.join()",
            "1,2,3,true",
        ),
        (
            "const it = [1, 2].values(); \
             const seen = [Object.keys(it).length, JSON.stringify([it]), it.next().value]; \
             try { it.next.call({ ...it }) } catch (e) { seen.push(e.name) } seen.join()",
            "0,[{}],1,TypeError",
        ),
        (
            "function* list() { yield* [1, 2, 3] } const it = list(), log = [it.next().value]; \
             Object.getPrototypeOf([].values()).return = function () { \
             log.push(this.next().value); return {} }; it.return(); log.join()",
            "1,2",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), expected, "{source}");
    }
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

#[test]
fn array_ctor_fast_path_handles_lengths_subclasses_and_reflect() {
    let plain = "(() => {
        const empty = new Array();
        const zero = new Array(0);
        const negZero = new Array(-0);
        const small = new Array(4);
        const callForm = Array(3);
        const oneStr = new Array('x');
        const multi = new Array(1, 2, 3);
        const huge = new Array(2000000);
        const bigU32 = new Array(2147483648);
        huge[5] = 42;
        return [
            empty.length,
            zero.length,
            negZero.length,
            small.length,
            0 in small,
            Object.getPrototypeOf(small) === Array.prototype,
            callForm.length,
            0 in callForm,
            oneStr.length,
            oneStr[0],
            multi.join(),
            huge.length,
            huge[5],
            0 in huge,
            bigU32.length,
        ].join('|');
    })()";
    assert_eq!(
        eval(plain),
        "0|0|0|4|false|true|3|false|1|x|1,2,3|2000000|42|false|2147483648"
    );

    for src in [
        "new Array(-1)",
        "new Array(1.5)",
        "new Array(NaN)",
        "new Array(Infinity)",
        "new Array(4294967296)",
        "Array(-1)",
    ] {
        assert_eq!(failure(src), ErrorKind::RangeError, "{src}");
    }

    let custom = "(() => {
        class Sub extends Array {}
        const sub = new Sub(4);
        const subMulti = new Sub('a', 'b');
        const customProto = { tag: 7 };
        function Custom() {}
        Custom.prototype = customProto;
        const rc = Reflect.construct(Array, [3], Custom);
        function PrimitiveProto() {}
        PrimitiveProto.prototype = 42;
        const fallback = Reflect.construct(Array, [2], PrimitiveProto);
        const same = Reflect.construct(Array, [5], Array);
        const log = [];
        const Spy = new Proxy(function () {}, {
            get(t, key, receiver) {
                if (key === 'prototype') {
                    log.push('proto');
                    return customProto;
                }
                return Reflect.get(t, key, receiver);
            },
        });
        try { Reflect.construct(Array, [-1], Spy); } catch (e) { log.push(e.name); }
        const p = new Proxy(Array, {});
        const fromProxy = new p(2);
        return [
            sub instanceof Sub,
            Object.getPrototypeOf(sub) === Sub.prototype,
            sub.length,
            0 in sub,
            Object.getPrototypeOf(subMulti) === Sub.prototype,
            subMulti.join(),
            Object.getPrototypeOf(rc) === customProto,
            rc.length,
            rc.tag,
            Object.getPrototypeOf(fallback) === Array.prototype,
            fallback.length,
            Object.getPrototypeOf(same) === Array.prototype,
            same.length,
            log.join(),
            Object.getPrototypeOf(fromProxy) === Array.prototype,
            fromProxy.length,
        ].join('|');
    })()";
    assert_eq!(
        eval(custom),
        "true|true|4|false|true|a,b|true|3|7|true|2|true|5|proto,RangeError|true|2"
    );
}

#[test]
fn sort_and_to_sorted_read_length_once_in_v8_order() {
    let proxy = "const run = (t, fn) => { \
        const log = []; \
        const p = new Proxy(t, { \
            has(a, k) { log.push('has:' + String(k)); return Reflect.has(a, k) }, \
            get(a, k, r) { log.push('get:' + String(k)); return Reflect.get(a, k, r) }, \
            set(a, k, v, r) { \
                log.push('set:' + String(k) + '=' + String(v)); \
                return Reflect.set(a, k, v, r); \
            }, \
            deleteProperty(a, k) { \
                log.push('del:' + String(k)); \
                return Reflect.deleteProperty(a, k); \
            }, \
        }); \
        fn(p); \
        return log.join(); \
    }; const cmp = (a, b) => a - b;";
    let cases: &[(&str, &str)] = &[
        (
            "(() => { let n = 0; const o = { get length() { n++; return 2 }, 0: 2, 1: 1 }; \
             Array.prototype.sort.call(o); return [n, o[0], o[1]].join() })()",
            "1,1,2",
        ),
        (
            "(() => { let n = 0; const o = { get length() { n++; return 2 }, 0: 2, 1: 1 }; \
             Array.prototype.sort.call(o, (a, b) => a - b); return [n, o[0], o[1]].join() })()",
            "1,1,2",
        ),
        (
            "(() => { let n = 0; const o = { get length() { n++; return 2 }, 0: 2, 1: 1 }; \
             const r = Array.prototype.toSorted.call(o); return [n, r[0], r[1]].join() })()",
            "1,1,2",
        ),
        (
            "(() => { let n = 0; const o = { get length() { n++; return 2 }, 0: 2, 1: 1 }; \
             const r = Array.prototype.toSorted.call(o, (a, b) => a - b); \
             return [n, r[0], r[1]].join() })()",
            "1,1,2",
        ),
        (
            "(() => { let n = 0; \
             const o = { length: { valueOf() { n++; return 2 } }, 0: 2, 1: 1 }; \
             Array.prototype.sort.call(o); return [n, o[0], o[1]].join() })()",
            "1,1,2",
        ),
        (
            "(() => { const log = []; const o = { \
             get length() { log.push('len'); return 3 }, \
             get 0() { log.push('get0'); return 2 }, set 0(v) { log.push('set0=' + v) }, \
             get 1() { log.push('get1'); return undefined }, set 1(v) { log.push('set1=' + v) }, \
             get 2() { log.push('get2'); return 1 }, set 2(v) { log.push('set2=' + v) } }; \
             Array.prototype.sort.call(o); return log.join() })()",
            "len,get0,get1,get2,set0=1,set1=2,set2=undefined",
        ),
        (
            "(() => { const log = []; const o = { \
             get length() { log.push('len'); return 3 }, \
             get 0() { log.push('get0'); return 2 }, \
             get 1() { log.push('get1'); return undefined }, \
             get 2() { log.push('get2'); return 1 } }; \
             Array.prototype.toSorted.call(o); return log.join() })()",
            "len,get0,get1,get2",
        ),
        (
            "(() => { const log = [], t = { length: 3, 0: 3, 1: 1, 2: 2 }; \
             const p = new Proxy(t, { \
                 has(a, k) { log.push('has:' + String(k)); return Reflect.has(a, k) }, \
                 get(a, k, r) { \
                     log.push('get:' + String(k)); \
                     if (k === '0') a.length = 1; \
                     return Reflect.get(a, k, r); \
                 }, \
                 set(a, k, v, r) { \
                     log.push('set:' + String(k) + '=' + String(v)); \
                     return Reflect.set(a, k, v, r); \
                 }, \
                 deleteProperty(a, k) { \
                     log.push('del:' + String(k)); \
                     return Reflect.deleteProperty(a, k); \
                 }, \
             }); \
             Array.prototype.sort.call(p); return log.join() })()",
            "get:length,has:0,get:0,has:1,get:1,has:2,get:2,set:0=1,set:1=2,set:2=3",
        ),
        (
            "(() => { const log = []; \
             const p = new Proxy({ length: 2, 0: 2, 1: 1 }, { \
                 get(a, k, r) { log.push('get:' + String(k)); return Reflect.get(a, k, r) }, \
             }); \
             for (const m of ['sort', 'toSorted']) { \
                 try { Array.prototype[m].call(p, 42) } catch (e) { log.push(e.name) } \
             } return log.join() })()",
            "TypeError,TypeError",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
    let proxy_cases: &[(&str, &str)] = &[
        (
            "run({ length: 0 }, (p) => Array.prototype.sort.call(p))",
            "get:length",
        ),
        (
            "run({ length: 0 }, (p) => Array.prototype.sort.call(p, cmp))",
            "get:length",
        ),
        (
            "run({ length: 1, 0: 9 }, (p) => Array.prototype.sort.call(p))",
            "get:length",
        ),
        (
            "run({ length: 1, 0: 9 }, (p) => Array.prototype.sort.call(p, cmp))",
            "get:length",
        ),
        (
            "run({ length: 1 }, (p) => Array.prototype.sort.call(p))",
            "get:length",
        ),
        (
            "run({ length: 2, 0: 2, 1: 1 }, (p) => Array.prototype.sort.call(p))",
            "get:length,has:0,get:0,has:1,get:1,set:0=1,set:1=2",
        ),
        (
            "run({ length: 2, 0: 2, 1: 1 }, (p) => Array.prototype.sort.call(p, cmp))",
            "get:length,has:0,get:0,has:1,get:1,set:0=1,set:1=2",
        ),
        (
            "run([2, 1], (p) => Array.prototype.sort.call(p))",
            "get:length,has:0,get:0,has:1,get:1,set:0=1,set:1=2",
        ),
        (
            "run([2, 1], (p) => Array.prototype.sort.call(p, cmp))",
            "get:length,has:0,get:0,has:1,get:1,set:0=1,set:1=2",
        ),
        (
            "run({ length: 4, 0: 2, 2: undefined, 3: 1 }, (p) => Array.prototype.sort.call(p))",
            "get:length,has:0,get:0,has:1,has:2,get:2,has:3,get:3,\
             set:0=1,set:1=2,set:2=undefined,del:3",
        ),
        (
            "run({ length: 4, 0: 2, 2: undefined, 3: 1 }, \
             (p) => Array.prototype.sort.call(p, cmp))",
            "get:length,has:0,get:0,has:1,has:2,get:2,has:3,get:3,\
             set:0=1,set:1=2,set:2=undefined,del:3",
        ),
        (
            "run([2, , undefined, 1], (p) => Array.prototype.sort.call(p))",
            "get:length,has:0,get:0,has:1,has:2,get:2,has:3,get:3,\
             set:0=1,set:1=2,set:2=undefined,del:3",
        ),
        (
            "run({ length: 0 }, (p) => Array.prototype.toSorted.call(p))",
            "get:length",
        ),
        (
            "run({ length: 1, 0: 9 }, (p) => Array.prototype.toSorted.call(p))",
            "get:length,get:0",
        ),
        (
            "run({ length: 1, 0: 9 }, (p) => Array.prototype.toSorted.call(p, cmp))",
            "get:length,get:0",
        ),
        (
            "run({ length: 4, 0: 2, 2: undefined, 3: 1 }, \
             (p) => Array.prototype.toSorted.call(p))",
            "get:length,get:0,get:1,get:2,get:3",
        ),
        (
            "run({ length: 4, 0: 2, 2: undefined, 3: 1 }, \
             (p) => Array.prototype.toSorted.call(p, cmp))",
            "get:length,get:0,get:1,get:2,get:3",
        ),
        (
            "run([2, 1], (p) => Array.prototype.toSorted.call(p))",
            "get:length,get:0,get:1",
        ),
    ];
    for (expr, expected) in proxy_cases {
        let source = format!("(() => {{ {proxy} return {expr} }})()");
        assert_eq!(eval(&source), *expected, "{expr}");
    }
}

#[test]
fn dense_array_search_handles_all_needle_kinds_and_holes() {
    let rows: &[(&str, &str)] = &[
        (
            r#"(() => {
  const a = [10, 20, 30, 40, 50, 60, 70, 80, 90, 20, 100];
  return [
    a.indexOf(20), a.indexOf(20, 2), a.indexOf(20.0), a.indexOf(20.5),
    a.indexOf(NaN), a.indexOf(Infinity), a.indexOf(2147483648), a.indexOf("20"),
    a.includes(100), a.includes(NaN), a.includes(20, 10),
    a.lastIndexOf(20), a.lastIndexOf(20, 8), a.lastIndexOf(20, undefined),
    a.lastIndexOf(10, undefined), a.lastIndexOf(10, -0), a.lastIndexOf(20, NaN),
    a.lastIndexOf(10, -100),
    [0, 1, 2, 3, 4].indexOf(-0), [0, 1, 2, 3, 4].includes(-0), [0, 1, 2, 3, 4].lastIndexOf(-0),
    [].indexOf(1), [].includes(undefined), [].lastIndexOf(1),
  ].join("|");
})()"#,
            "1|9|1|-1|-1|-1|-1|-1|true|false|false|9|1|-1|0|0|-1|-1|0|true|0|-1|false|-1",
        ),
        (
            r#"(() => {
  const a = [1.5, -0.0, NaN, 2.5, Infinity, -Infinity, 1.5, 0.0, NaN, 3.5];
  return [
    a.indexOf(NaN), a.lastIndexOf(NaN), a.includes(NaN), a.includes(NaN, 3),
    a.includes(NaN, 9), a.indexOf(0), a.lastIndexOf(0), a.indexOf(-0),
    a.indexOf(Infinity), a.lastIndexOf(-Infinity), a.indexOf(1.5, 1),
    a.lastIndexOf(1.5, 5), a.indexOf("1.5"),
  ].join("|");
})()"#,
            "-1|-1|true|true|false|1|7|1|4|5|6|0|-1",
        ),
        (
            r#"(() => {
  const o1 = {}, o2 = {}, o3 = {};
  const s1 = Symbol("a"), s2 = Symbol("a");
  const rope = ("hel" + "lo").slice(0);
  const sliceA = "xxayy".slice(2, 3);
  const sliceEmpty = "abc".slice(1, 1);
  const utf16 = "\u0394" + "x";
  const big1 = 1n, bigLarge = (1n << 80n) + 7n;
  const mixed = [
    o1, true, false, null, undefined, s1, -0.0, 1.5, NaN,
    "hello", "a", "", utf16, big1, bigLarge, o2, 42, o1,
  ];
  function probe() {
    return [
      mixed.indexOf(o1), mixed.lastIndexOf(o1), mixed.indexOf(o3), mixed.includes(o2),
      mixed.indexOf(true), mixed.indexOf(false), mixed.indexOf(null), mixed.indexOf(undefined),
      mixed.indexOf(s1), mixed.indexOf(s2),
      mixed.indexOf(0), mixed.includes(-0), mixed.lastIndexOf(0),
      mixed.indexOf(42), mixed.indexOf(42.0), mixed.indexOf(1.5),
      mixed.indexOf(NaN), mixed.lastIndexOf(NaN), mixed.includes(NaN),
      mixed.indexOf(rope), mixed.lastIndexOf("hel" + "lo"),
      mixed.indexOf(sliceA), mixed.indexOf(sliceEmpty),
      mixed.indexOf("\u0394x"), mixed.includes("\u0394" + "x"),
      mixed.indexOf(1n), mixed.indexOf(2n - 1n), mixed.indexOf(1),
      mixed.indexOf((1n << 80n) + 7n), mixed.lastIndexOf((1n << 80n) + 7n),
    ].join("|");
  }
  const first = probe(), second = probe();
  return (first === second) + "|" + first;
})()"#,
            "true|0|17|-1|true|1|2|3|4|5|-1|6|true|6|16|16|7|-1|-1|true|9|9|10|11|12|true|13|13|-1|14|14",
        ),
        (
            r#"(() => {
  const h = [1, , 3, , 5];
  const clean = [
    h.indexOf(undefined), h.lastIndexOf(undefined), h.includes(undefined),
    h.indexOf(3), h.lastIndexOf(1), h.includes(5),
    [, ,].includes(undefined), [, ,].indexOf(undefined), [, ,].lastIndexOf(undefined),
  ].join(",");
  const log = [], proto = {};
  Object.defineProperty(proto, 0, { get() { log.push("g0"); return "hit"; } });
  const h2 = [, 2];
  Object.setPrototypeOf(h2, proto);
  const getters = [
    Array.prototype.indexOf.call(h2, "hit"),
    Array.prototype.indexOf.call(h2, NaN),
    Array.prototype.lastIndexOf.call(h2, 2),
    Array.prototype.lastIndexOf.call(h2, "hit"),
    Array.prototype.lastIndexOf.call(h2, NaN),
    Array.prototype.includes.call(h2, undefined),
    Array.prototype.includes.call(h2, "hit"),
    log.join(","),
  ].join(",");
  return clean + "|" + getters;
})()"#,
            "-1,-1,true,2,0,true,true,-1,-1|0,-1,1,0,-1,false,true,g0,g0,g0,g0,g0,g0",
        ),
        (
            r#"(() => {
  const a = [1, , 3];
  const before = [a.indexOf(99), a.includes(undefined), a.lastIndexOf(99)].join(",");
  Array.prototype[1] = 99;
  const during = [a.indexOf(99), a.includes(undefined), a.lastIndexOf(99), a.indexOf(3)].join(",");
  delete Array.prototype[1];
  const after = [a.indexOf(99), a.includes(undefined), a.lastIndexOf(99)].join(",");
  return before + "|" + during + "|" + after;
})()"#,
            "-1,true,-1|1,false,1,2|-1,true,-1",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(eval(source), *expected, "{source}");
    }
}

#[test]
fn dense_slice_and_splice_keep_results_for_int_double_and_mixed_arrays() {
    let source = "(() => { const kinds = [[1, 2, 3, 4], [1.5, 2.5, 3.5, 4.5], [1, 2.5, 'x', 4]]; \
        return kinds.map((a) => a.slice(1, 3).join() + '|' + a.splice(1, 1, 9).join() + '|' + \
        a.join()).join(';'); })()";
    assert_eq!(
        eval(source),
        "2,3|2|1,9,3,4;2.5,3.5|2.5|1.5,9,3.5,4.5;2.5,x|2.5|1,9,x,4"
    );
}

#[test]
fn splice_and_join_keep_materialization_and_output_bounds() {
    let wide = "var a = []; a.length = 1048577; a.splice(0, 1048577).length";
    assert_eq!(crate::eval_fresh(wide).expect("eval"), "1048577");
    let sliced = "Array.prototype.slice.call({ length: 1048577 }, 0, 1048577).length";
    assert_eq!(crate::eval_fresh(sliced).expect("eval"), "1048577");
    assert_eq!(
        eval("var a = [1, 2, 3, 4]; a.splice(1, 2).join(',') + '|' + a.join(',')"),
        "2,3|1,4"
    );
    assert_eq!(eval("new Uint8Array([1, 2, 3]).join('-')"), "1-2-3");
    assert_eq!(
        eval("['a', 'b', 'c', 'd'].join(',') + '|' + [1, 2, 3].join('')"),
        "a,b,c,d|123"
    );
}

#[test]
fn sparse_hole_probing_does_not_intern_index_atoms() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var sparse = []; sparse.length = 400; sparse[399] = 1; \
             function scan() { Array.prototype.indexOf.call(sparse, 2); \
             Array.prototype.reverse.call(sparse); }",
        )
        .expect("setup");
    let before = engine.realm().vm.atoms.len();
    engine.eval_script("scan()").expect("scan");
    assert_eq!(engine.realm().vm.atoms.len(), before);
    assert_eq!(
        engine
            .eval_script(
                "Array.prototype[7] = 'p'; var hit = Array.prototype.indexOf.call(sparse, 'p'); \
                 delete Array.prototype[7]; hit"
            )
            .expect("prototype"),
        "7"
    );
}

#[test]
fn splice_rejects_a_delete_count_past_the_spec_array_limit() {
    let huge = "var flag=false,o={length:9007199254740991};Object.defineProperty(o,'0',{get:function(){flag=true;return 1}});try{Array.prototype.splice.call(o,0);'none'}catch(e){e.name+'|'+e.message+'|'+flag}";
    assert_eq!(
        crate::eval_fresh(huge).expect("huge splice"),
        "RangeError|Invalid array length|false"
    );
    assert_eq!(
        eval(
            "(function(){var o={0:'a',1:'b',length:2};var r=Array.prototype.splice.call(o,0,1);return r.join()+o[0]+o.length})()"
        ),
        "ab1"
    );
}

fn full_gc(
    vm: &mut crate::vm::Vm,
    host: &mut dyn crate::host::HostHooks<crate::vm::Vm>,
    _this: crate::value::Value,
    _args: &[crate::value::Value],
) -> Result<crate::value::Value, crate::error::JsError> {
    vm.collect_garbage(host);
    Ok(crate::value::Value::UNDEFINED)
}

const REUSE: &str = "function reuse() {
    full();
    const junk = [];
    for (let i = 0; i < 64; i++) junk.push({ junk: i }, () => i, [i]);
    return junk.length;
}";

#[test]
fn splice_keeps_a_species_value_while_the_proxy_trap_getter_runs() {
    // The getter returns the object without storing it, so only splice_generic's local
    // holds it when the species proxy's `get defineProperty` runs reuse().
    let source = r#"
        const src = [0];
        Object.defineProperty(src, 0, { get() { return { tag: 'kept' }; } });
        let leaked;
        src.constructor = {
            [Symbol.species]: function () {
                return new Proxy({}, {
                    get defineProperty() {
                        reuse();
                        return (t, k, d) => { if (k === '0') leaked = d.value; return true; };
                    },
                });
            },
        };
        src.splice(0, 1);
        return String(leaked && leaked.tag);
    "#;
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("full");
    let full = vm.register_native(atom, full_gc as crate::vm::NativeFnPtr);
    vm.declare_global(atom, full, true);
    engine
        .eval_script(&format!("{REUSE}; 0"))
        .expect("reuse helper");
    let wrapped = format!("(() => {{ try {{ {source} }} catch (e) {{ return 'threw ' + e }} }})()");
    assert_eq!(engine.eval_script(&wrapped).expect("eval"), "kept");
}

#[test]
fn array_splice_shortcut_semantics_gc_and_zero_calls() {
    let source = r#"(function() {
        const a = [0, 1, 2, 3, 4, 5, 6];
        const d1 = a.splice(4, 1, 40);
        const d2 = a.splice(1, 2, 10, 20);
        const d3 = a.splice(2, 2);
        const d4 = a.splice(1, 0, 7, 8);
        const d5 = a.splice(-2, 1, 99);
        const d6 = a.splice(100, 1, 101);
        const d7 = a.splice(undefined, undefined);
        const d8 = [1, 2, 3, 4, 5].splice();
        const d9 = [1, 2, 3, 4, 5].splice(2);
        const f = [1.5, 2.5, 3.5, 4.5, 5.5];
        const df = f.splice(1, 2, 9.5);
        const v = ['a', 'b', 'c', 'd', 'e'];
        const dv = v.splice(1, 2, 'B', 'C');
        const w = [1, 2, 3, 4, 5];
        const dw = w.splice(2, 1, 'mid');
        const inl0 = []; const di0 = inl0.splice(0, 0, 1);
        const inl1 = [1]; const di1 = inl1.splice(0, 1, 2);
        const inl2 = [1, 2]; const di2 = inl2.splice(1, 1, 9);
        const inl4 = [1, 2, 3, 4]; const di4 = inl4.splice(1, 2, 8);
        const holedOut = [, 'a', 'b', 'c', 'd'];
        const dho = holedOut.splice(2, 1, 'B');
        Array.prototype[0] = 'P0';
        const holedIn = [, 'a', 'b'];
        const dhi = holedIn.splice(0, 1);
        const growProto = [1, 2, 3, 4, 5];
        growProto.splice(1, 0, 9);
        delete Array.prototype[0];
        let frozenErr = '';
        try { Object.freeze([1, 2, 3]).splice(0, 1, 9); } catch (e) { frozenErr = e.name; }
        let sealedErr = '';
        try { Object.seal([1, 2, 3]).splice(0, 1); } catch (e) { sealedErr = e.name; }
        const sh1 = 'a,b,c'.split(',');
        const sh2 = 'a,b,c'.split(',');
        const dsh = sh1.splice(1, 1, 'Z');
        class Sub extends Array {}
        const sp = [1, 2, 3, 4, 5];
        sp.constructor = { [Symbol.species]: Sub };
        const dsp = sp.splice(1, 2) instanceof Sub;
        let side = 0;
        const sv = [1, 2, 3, 4, 5];
        sv.splice({ valueOf() { side += 1; return 1; } }, { valueOf() { side += 2; return 1; } }, 9);
        const origSplice = Array.prototype.splice;
        Array.prototype.splice = function() { return 'patched'; };
        const patched = [1, 2, 3].splice(0, 1, 9);
        Array.prototype.splice = origSplice;
        return [
            a.join(), d1.join(), d2.join(), d3.join(), d4.length, d5.join(), d6.length,
            d7.length, d8.length, d9.join(),
            f.join(), df.join(), v.join(), dv.join(), w.join(), dw.join(),
            inl0.join(), di0.length, inl1.join(), di1.join(), inl2.join(), di2.join(),
            inl4.join(), di4.join(),
            dho.join(), dhi.join(), growProto.join(),
            frozenErr, sealedErr, sh1.join(), sh2.join(), dsh.join(),
            dsp, side, sv.join(), patched,
        ].join('|');
    })()"#;
    assert_eq!(
        eval(source),
        "0,7,8,10,40,99,6,101|4|1,2|20,3|0|5|0|0|0|3,4,5|\
         1.5,9.5,4.5,5.5|2.5,3.5|a,B,C,d,e|b,c|1,2,mid,4,5|3|\
         1|0|2|1|1,9|2|1,8,4|2,3|b|P0|1,9,2,3,4,5|\
         TypeError|TypeError|a,Z,c|a,b,c|b|true|3|1,9,3,4,5|patched"
    );

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var gList = [{ t: 'a' }, { t: 'b' }, { t: 'c' }, { t: 'd' }, { t: 'e' }]; \
             var gDel = gList.splice(1, 2, { t: 'X' }, { t: 'Y' });",
        )
        .expect("gc setup");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("gList.map(x => x.t).join() + '|' + gDel.map(x => x.t).join()")
            .expect("gc check"),
        "a,X,Y,d,e|b,c"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);

    engine
        .eval_script("var big = []; for (var i = 0; i < 600; i++) big.push(i);")
        .expect("fuel setup");
    engine.realm_mut().vm.reset_fuel(1);
    let err = engine.eval_script("big.splice(0, 500)").unwrap_err();
    assert_eq!(err.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(engine.realm().vm.fuel, 0);

    if !cfg!(feature = "gc_zeal") {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var nums = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];")
            .expect("loop setup");
        let before = crate::counters::total(crate::counters::Event::BuiltinCall);
        let sum = engine
            .eval_script(
                "(function() { let s = 0; for (let i = 0; i < 40; i++) { \
                 s += nums.splice(4, 1, i)[0]; } return s; })()",
            )
            .expect("loop");
        assert_eq!(sum, "745");
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
}
