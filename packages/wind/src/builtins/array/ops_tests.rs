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
