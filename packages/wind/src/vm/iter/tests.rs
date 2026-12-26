// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::promise::drain_microtasks;
use crate::realm::Realm;
use crate::DefaultHost;

fn run_settled(setup: &str, expr: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    realm
        .vm
        .eval_source(setup, &mut host)
        .unwrap_or_else(|e| panic!("{setup}: {e}"));
    drain_microtasks(&mut realm.vm, &mut host, 4096).expect("drain");
    let value = realm
        .vm
        .eval_source(expr, &mut host)
        .unwrap_or_else(|e| panic!("{expr}: {e}"));
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
        .expect("toString");
    let id = text.as_string().expect("string");
    String::from_utf16_lossy(&realm.vm.heap.string_code_units(id))
}

#[test]
#[rustfmt::skip]
fn iterator_steps_read_plain_properties_and_call_getters() {
    let rows: &[(&str, &str)] = &[
        ("(() => { const log = []; const it = { [Symbol.iterator]: () => ({ next: () => ({ get value() { log.push('v'); return 1 }, get done() { log.push('d'); return true } }) }) }; const r = [...it]; return r.length + '|' + log.join(',') })()", "0|d"),
        ("(() => { const step = Object.create({ done: false, value: 5 }); const it = { [Symbol.iterator]: () => { let n = 0; return { next: () => (n++ === 0 ? step : { done: true, value: 0 }) } } }; return [...it].join(',') })()", "5"),
        ("(() => { const step = new Proxy({ value: 3, done: false }, { get: (t, k) => k === 'done' ? true : t[k] }); const it = { [Symbol.iterator]: () => ({ next: () => step }) }; return [...it].length })()", "0"),
        ("(() => { const it = { [Symbol.iterator]: () => { let i = 0; return { next: () => ({ value: i, done: i++ >= 3 }) } } }; return [...it].join(',') })()", "0,1,2"),
    ];
    for (source, expected) in rows {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
#[rustfmt::skip]
fn spread_and_iterator_protocol_validate_methods_and_results() {
    let rows: &[(&str, &str)] = &[
        ("try{[...{}];'no'}catch(e){e.name}", "TypeError"),
        ("try{(function(){}(...{}));'no'}catch(e){e.name}", "TypeError"),
        ("try{new (function(){})(...{});'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator]:'potato'};try{[...it];'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator](){return 1}};try{[...it];'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator](){return {next(){return 1}}}};try{[...it];'no'}catch(e){e.name}", "TypeError"),
        ("var it=[][Symbol.iterator]();try{Object.create(it).next();'no'}catch(e){e.name}", "TypeError"),
        ("var it={[Symbol.iterator]:null};try{for(var v of it){};'no'}catch(e){e.name}", "TypeError"),
        ("try{[...null];'no'}catch(e){e.name}", "TypeError"),
        ("try{[...undefined];'no'}catch(e){e.name}", "TypeError"),
        ("function f(){};try{f(...null);'no'}catch(e){e.name}", "TypeError"),
        ("function F(){};try{new F(...null);'no'}catch(e){e.name}", "TypeError"),
        ("try{[1,...null];'no'}catch(e){e.name}", "TypeError"),
        ("try{var [a]={[Symbol.iterator](){return 1}};'no'}catch(e){e.name}", "TypeError"),
        ("try{var [a]={[Symbol.iterator](){return {next(){return 1}}}};'no'}catch(e){e.name}", "TypeError"),
        ("[...'ab'].join('|')", "a|b"),
        ("[...new Map([['a',1],['b',2]])].map(function(e){return e[0]+'='+e[1]}).join('|')", "a=1|b=2"),
        ("var a=[1,,3];[...a].map(function(v){return String(v)}).join('|')", "1|undefined|3"),
        ("function* g(){yield 1;yield 2};[...g()].join('|')", "1|2"),
    ];
    for (source, expected) in rows {
        let result = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(result, *expected, "{source}");
    }
}

#[test]
#[rustfmt::skip]
fn async_from_sync_continuation_and_return_ticks() {
    let rows: &[(&str, &str, &str)] = &[
        (
            r#"var result = ""; var closed = 0; var it = { [Symbol.iterator]() { return { next() { var p = Promise.resolve(1); Object.defineProperty(p, "constructor", { get() { throw new Error("x"); } }); return { done: false, value: p }; }, return() { closed++; return {}; } }; } }; (async () => { try { for await (var x of it) {} } catch (e) {} result = String(closed); })();"#,
            "result",
            "1",
        ),
        (
            r#"var result = ""; var closed = 0; var it = { [Symbol.iterator]() { return { next() { return { done: false, get value() { throw new Error("v"); } }; }, return() { closed++; return {}; } }; } }; (async () => { try { for await (var x of it) {} } catch (e) {} result = String(closed); })();"#,
            "result",
            "1",
        ),
        (
            r#"var result = ""; var p = Promise.resolve(42); var iter = { [Symbol.asyncIterator]() { var d = false; return { next() { if (d) return { done: true }; d = true; return { done: false, value: p }; } }; } }; (async () => { for await (var x of iter) { result = String(x === p); return; } })();"#,
            "result",
            "true",
        ),
        (
            r#"var result = ""; var it = { [Symbol.iterator]() { return { next() { return { done: false, value: 1 }; }, return() { throw new Error("r"); } }; } }; (async () => { try { for await (var x of it) { break; } } catch (e) { result = e.message; } })();"#,
            "result",
            "r",
        ),
        (
            r#"var actual = []; async function* g1() {} async function* g2() { return; } async function* g3() { return undefined; } async function* g4() { return void 0; } Promise.resolve(0).then(() => actual.push("tick 1")).then(() => actual.push("tick 2")); g1().next().then(() => actual.push("g1 ret")); g2().next().then(() => actual.push("g2 ret")); g3().next().then(() => actual.push("g3 ret")); g4().next().then(() => actual.push("g4 ret"));"#,
            "actual.join(',')",
            "tick 1,g1 ret,g2 ret,tick 2,g3 ret,g4 ret",
        ),
        (
            r#"var result = ""; var p = Promise.resolve(1); var ai = { [Symbol.asyncIterator]() { return this; }, next() { return { done: false, value: p }; }, get return() { throw new Error("return"); }, get throw() { throw new Error("throw"); } }; async function* f() { yield* ai; } (async () => { var r = await f().next(); result = String(r.value === p); })();"#,
            "result",
            "true",
        ),
        (
            r#"var result = ""; async function* f() { yield* [Promise.resolve(5)]; } (async () => { var r = await f().next(); result = String(r.value); })();"#,
            "result",
            "5",
        ),
    ];
    for (setup, query, expected) in rows {
        assert_eq!(run_settled(setup, query), *expected, "{setup}");
    }
}

#[test]
fn await_suspends_an_async_generator() {
    let rows = [
        (
            r#"var actual = [];
            async function pushAwait() { actual.push('await'); }
            async function* callAsync() { for (let i = 0; i < 2; i++) { await pushAwait(); } return 0; }
            callAsync().next();
            new Promise(function(resolve){ actual.push(1); resolve(); }).then(function(){ actual.push(2); });"#,
            "actual.join(',')",
            "await,1,await,2",
        ),
        (
            r#"var disposed = false;
            var release;
            var p = new Promise(function(r){ release = r; });
            var resource = { [Symbol.dispose]() { disposed = true; } };
            async function* f() { using _ = resource; yield; await p; }
            var g = f();
            var before = disposed;
            var afterFirst;
            var afterSecond;
            g.next().then(function(){ afterFirst = disposed; var n = g.next(); afterSecond = disposed; release(); return n; });"#,
            "[before, afterFirst, afterSecond, disposed].join(',')",
            "false,false,false,true",
        ),
        (
            r#"var log = [];
            var release;
            var p = new Promise(function(r){ release = r; });
            async function* f(){ log.push('before'); await p; log.push('after'); }
            var g = f();
            g.next();"#,
            "log.join(',')",
            "before",
        ),
        (
            r#"var actual = [];
            async function* g(){ yield Promise.resolve(3); }
            g().next().then(function(r){ actual.push(r.value); });"#,
            "String(actual[0])",
            "3",
        ),
        (
            r#"var out = [];
            function* g(){ yield 1; return 2; }
            var it = g();
            out.push(it.next().value, it.next().value);"#,
            "out.join(',')",
            "1,2",
        ),
    ];
    for (setup, query, expected) in rows {
        assert_eq!(run_settled(setup, query), expected, "{setup}");
    }
}

#[test]
fn async_generator_return_rows_match_v8() {
    let rows: &[(&str, &str, &str)] = &[
        (
            r#"var log=[]; var out=[];
            async function* g(){ try { yield 1; } catch(e){ log.push("caught"); yield 3; } finally { log.push("cleanup"); } }
            var it=g();
            (async function(){ out.push(await it.next()); out.push(await it.return(8)); out.push(await it.next()); })();"#,
            "log.join(',')+'|'+JSON.stringify(out[1])+'|'+JSON.stringify(out[2])",
            r#"cleanup|{"value":8,"done":true}|{"done":true}"#,
        ),
        (
            r#"var log=[]; var out=[];
            async function* g(){ try { yield 1; } finally { log.push("cleanup "+await Promise.resolve(1)); } }
            var it=g();
            (async function(){ await it.next(); out.push(await it.return(8)); out.push(await it.next()); })();"#,
            "log.join(',')+'|'+JSON.stringify(out[0])+'|'+JSON.stringify(out[1])",
            r#"cleanup 1|{"value":8,"done":true}|{"done":true}"#,
        ),
        (
            r#"var out=[];
            async function* g(){ try { yield 1; } finally { yield 9; } }
            var it=g();
            (async function(){ await it.next(); out.push(await it.return(8)); out.push(await it.next()); out.push(await it.next()); })();"#,
            "out.map(JSON.stringify).join('|')",
            r#"{"value":9,"done":false}|{"value":8,"done":true}|{"done":true}"#,
        ),
        (
            r#"var out=[];
            async function* g(){ try { yield 1; } finally { return 5; } }
            var it=g();
            (async function(){ await it.next(); out.push(await it.return(8)); out.push(await it.next()); })();"#,
            "out.map(JSON.stringify).join('|')",
            r#"{"value":5,"done":true}|{"done":true}"#,
        ),
        (
            r#"var msg="";
            async function* g(){ try { yield 1; } finally { throw new Error("fin"); } }
            var it=g();
            (async function(){ await it.next(); try { await it.return(8); } catch(e) { msg=e.message; } })();"#,
            "msg",
            "fin",
        ),
        (
            r#"var log=[]; var out=[];
            async function* g(){ try { yield 1; } catch(e){ log.push("caught "+e.message); yield "caught:"+e.message; } }
            var it=g();
            (async function(){ await it.next(); out.push(await it.return(Promise.reject(new Error("rej")))); out.push(await it.next()); })();"#,
            "log.join(',')+'|'+JSON.stringify(out[0])+'|'+JSON.stringify(out[1])",
            r#"caught rej|{"value":"caught:rej","done":false}|{"done":true}"#,
        ),
        (
            r#"var out=[];
            async function* g(){ yield 1; yield 2; }
            var it=g();
            (async function(){ await it.next(); out.push(await it.return(8)); out.push(await it.next()); })();"#,
            "out.map(JSON.stringify).join('|')",
            r#"{"value":8,"done":true}|{"done":true}"#,
        ),
        (
            r#"var log=[]; var ready=false;
            async function* g(){ try { yield 1; } finally { log.push("fin"); } }
            var it=g();
            (async function(){
              await it.next();
              Promise.resolve().then(function(){ log.push("p1"); });
              var r=it.return(8);
              r.then(function(){ log.push("ret"); });
              Promise.resolve().then(function(){ log.push("p2"); });
              Promise.resolve().then(function(){ return Promise.resolve().then(function(){ log.push("p3"); }); });
              Promise.resolve().then(function(){ return Promise.resolve().then(function(){ return Promise.resolve().then(function(){ log.push("p4"); }); }); });
              await r;
              await Promise.resolve().then(function(){ return Promise.resolve().then(function(){ return Promise.resolve().then(function(){}); }).then(function(){}); });
              ready=true;
            })();"#,
            "log.join(',')",
            "p1,fin,p2,ret,p3,p4",
        ),
        (
            r#"var log=[];
            async function* g(){ yield 1; }
            var it=g();
            (async function(){
              await it.next();
              var p=it.return({then:function(res){ log.push("then"); res(8); }});
              p.then(function(){ log.push("resolved"); });
              Promise.resolve().then(function(){ log.push("m1"); });
              Promise.resolve().then(function(){ return Promise.resolve().then(function(){ log.push("m2"); }); });
              await p;
            })();"#,
            "log.join(',')",
            "then,m1,m2,resolved",
        ),
        (
            r#"var log=[]; var out=[];
            async function* g(){ try { yield 1; } finally { return {then:function(res){ log.push("fthen"); res(5); }}; } }
            var it=g();
            (async function(){
              await it.next();
              var p=it.return(8);
              p.then(function(r){ log.push("done:"+JSON.stringify(r)); });
              Promise.resolve().then(function(){ log.push("m1"); });
              Promise.resolve().then(function(){ return Promise.resolve().then(function(){ log.push("m2"); }); });
              await p;
            })();"#,
            "log.join(',')",
            r#"m1,fthen,m2,done:{"value":5,"done":true}"#,
        ),
    ];
    for (setup, query, expected) in rows {
        assert_eq!(run_settled(setup, query), *expected, "{setup}");
    }
}

#[test]
fn generator_start_semantics_match_v8() {
    let source = r#"
var out = [];
function* defGen({ a = (out.push("default"), "default") } = {}, b = (out.push("b"), "b")) {
  out.push("body");
  yield 15;
}
var dg = defGen();
out.push("after-call");
out.push(dg.next().value);
function* pGen() { yield 1; }
var customProto = { tag: "custom" };
Object.setPrototypeOf(customProto, Object.getPrototypeOf(pGen.prototype));
pGen.prototype = customProto;
var pg = pGen();
out.push(Object.getPrototypeOf(pg) === customProto);
out.push(pg.tag);
out.push(pg.next().value);
pGen.prototype = 123;
var pg2 = pGen();
out.push(Object.getPrototypeOf(pg2) === Object.getPrototypeOf(customProto));
out.push(pg2.next().value);
function* nGen() { yield 1; yield 2; }
var g4 = nGen();
g4.next = function() { return 99; };
out.push(g4.next());
var g5 = nGen();
g5[Symbol.iterator] = function() { return [0][Symbol.iterator](); };
out.push([...g5][0]);
function* rGen() { yield 1; }
var rg = rGen();
var rr = rg.return(42);
out.push(rr.value, rr.done, rg.next().done);
var tg = rGen();
try { tg.throw("boom"); } catch (e) { out.push("caught:" + e); }
out.push(tg.next().done);
function* sloppyGen() {
  yield [this === globalThis, typeof this, arguments.length, arguments[0], arguments[1]].join(":");
}
function* strictGen() {
  "use strict";
  yield [this, arguments.length, arguments[0], arguments[1]].join(":");
}
out.push(sloppyGen().next().value);
out.push(sloppyGen.call(42, 1, 2).next().value);
out.push(strictGen().next().value);
out.push(strictGen.call(null, 1, 2).next().value);
out.push(strictGen.call(42).next().value);
class C {
  constructor() { this.v = 5; }
  *m(x = 0) { yield this.v + x; }
}
var c = new C();
out.push(c.m().next().value);
out.push(c.m(3).next().value);
var bound = C.prototype.m.bind({ v: 10 }, 4);
out.push(bound().next().value);
try { new rGen(); } catch (e) { out.push("new:" + e.name); }
var sg;
function* selfResume() {
  try { sg.next(); } catch (e) { out.push("self:" + e.name); }
  yield 1;
}
sg = selfResume();
sg.next();
out.join("|");
"#;
    let result = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    let expected = concat!(
        "default|b|after-call|body|15|true|custom|1|true|1|99|0|42|true|true|",
        "caught:boom|true|true:object:0::|false:object:2:1:2|:0::|:2:1:2|42:0::|",
        "5|8|14|new:TypeError|self:TypeError"
    );
    assert_eq!(result, expected);
}

#[test]
fn generator_prototype_method_replacements_and_nested_gc() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let methods = r#"
var out = [];
var gp = Object.getPrototypeOf((function*(){}).prototype);
var origNext = gp.next;
var origReturn = gp.return;
var origIter = gp[Symbol.iterator];
var counts = [0, 0, 0];
gp.next = function(v) {
  counts[0]++;
  var r = origNext.call(this, v);
  if (!r.done) out.push("n:" + r.value);
  return r;
};
function* g() { yield 1; yield 2; }
var it = g();
it.next(); it.next(); it.next();
gp.next = origNext;
gp.return = function(v) {
  counts[1]++;
  var r = origReturn.call(this, v);
  out.push("r:" + r.value);
  return r;
};
function* rg() { try { yield 1; } finally { return 1; } }
for (var x of rg()) { break; }
gp.return = origReturn;
gp[Symbol.iterator] = function() {
  counts[2]++;
  var i = 0;
  return {
    next: function() {
      i++;
      if (i <= 2) { out.push("i:" + i); return { value: i, done: false }; }
      return { value: undefined, done: true };
    }
  };
};
for (var y of g()) {}
gp[Symbol.iterator] = origIter;
out.join("|") + "|counts=" + counts.join(",");
"#;
    let value = realm
        .vm
        .eval_source(methods, &mut host)
        .unwrap_or_else(|e| panic!("{methods}: {e}"));
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
        .expect("toString");
    let id = text.as_string().expect("string");
    let actual = String::from_utf16_lossy(&realm.vm.heap.string_code_units(id));
    assert_eq!(actual, "n:1|n:2|r:1|i:1|i:2|counts=3,1,1");
    let setup = r#"
var unstarted = [];
for (var i = 0; i < 64; i++) {
  var rec = {
    base: 10,
    *leaf(x) { yield x; },
    *make() {
      for (var v of [1]) {
        yield* this.leaf(v);
      }
      yield this.base;
    }
  };
  unstarted.push(rec.make());
}
rec = null;
"#;
    realm
        .vm
        .eval_source(setup, &mut host)
        .unwrap_or_else(|e| panic!("{setup}: {e}"));
    realm.vm.collect_garbage(&mut host);
    let query = r#"
var sum = 0;
for (var i = 0; i < 64; i++) sum += unstarted[i].next().value;
var later = unstarted[63].next().value + unstarted[0].next().value;
"sum=" + sum + ",later=" + later;
"#;
    let value = realm
        .vm
        .eval_source(query, &mut host)
        .unwrap_or_else(|e| panic!("{query}: {e}"));
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
        .expect("toString");
    let id = text.as_string().expect("string");
    let actual = String::from_utf16_lossy(&realm.vm.heap.string_code_units(id));
    assert_eq!(actual, "sum=64,later=20");
    assert_eq!(realm.vm.heap.miscounted(), []);
}

#[test]
fn unstarted_zero_arg_generator_has_empty_saved_buffer() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let setup = r#"
var o = {
  v: 9,
  *m() { let a = 1, b = 2, c = 3; yield this.v + a + b + c; }
};
var g = o.m();
var g2 = o.m();
"#;
    realm
        .vm
        .eval_source(setup, &mut host)
        .unwrap_or_else(|e| panic!("{setup}: {e}"));
    realm.vm.collect_garbage(&mut host);
    for name in ["g", "g2"] {
        let value = realm
            .vm
            .eval_source(name, &mut host)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let id = value.as_object().expect("generator object");
        assert_eq!(
            realm.vm.heap.kind_of(id),
            crate::heap::ObjectKind::Generator
        );
        let payload = realm.vm.heap.header(id).payload as u32;
        let data = realm
            .vm
            .heap
            .generators
            .get_raw(payload)
            .expect("generator data");
        assert_eq!(data.saved.capacity(), 0, "{name}");
        assert!(data.inline_this().is_some(), "{name}");
    }
    let value = realm
        .vm
        .eval_source("g.next().value + g2.next().value", &mut host)
        .expect("next");
    let text = crate::vm::ops::to_string_value_with_host(&mut realm.vm, &mut host, value)
        .expect("toString");
    let id = text.as_string().expect("string");
    let actual = String::from_utf16_lossy(&realm.vm.heap.string_code_units(id));
    assert_eq!(actual, "30");
    assert!(realm.vm.heap.miscounted().is_empty());
}

#[test]
fn for_in_closure_and_function_proto_fast_path_and_invalidations() {
    let mut engine = crate::Engine::new().expect("engine");
    let source = r#"
        function keysOf(x) {
            const out = [];
            for (var k in x) out.push(k);
            return out.join(",");
        }
        function Fresh() {}
        const freshArrow = () => {};
        var Mat = function Mat() {};
        Mat.prototype.m = function () {};
        function WithStatic() {}
        WithStatic.prototype.m = function () {};
        WithStatic.a = 1;
        WithStatic.b = 2;
        class Base { static s = 1; }
        class Sub extends Base {}
        const nullProtoFn = function () {};
        Object.setPrototypeOf(nullProtoFn, null);
        nullProtoFn.z = 9;
        const proxyProtoFn = function () {};
        Object.setPrototypeOf(proxyProtoFn, new Proxy({ px: 1 }, {}));

        let warm = [];
        for (let i = 0; i < 4; i++) {
            warm = [
                keysOf(Fresh),
                keysOf(freshArrow),
                keysOf(Mat),
                keysOf(WithStatic),
                keysOf(Function.prototype),
                keysOf(Sub),
                keysOf(nullProtoFn),
                keysOf(proxyProtoFn),
            ];
        }

        const origName = Object.getOwnPropertyDescriptor(Function.prototype, "name");
        const origLen = Object.getOwnPropertyDescriptor(Function.prototype, "length");
        let fpMut, shadowFn, shadowArrow;
        Function.prototype.fp = 1;
        Function.prototype.prototype = 4;
        Object.defineProperty(Function.prototype, "name", {
            value: 2, enumerable: true, configurable: true,
        });
        Object.defineProperty(Function.prototype, "length", {
            value: 3, enumerable: true, configurable: true,
        });
        try {
            fpMut = keysOf(Mat);
            shadowFn = keysOf(function () {});
            shadowArrow = keysOf(() => {});
        } finally {
            delete Function.prototype.fp;
            delete Function.prototype.prototype;
            Object.defineProperty(Function.prototype, "name", origName);
            Object.defineProperty(Function.prototype, "length", origLen);
        }

        const afterRestore = keysOf(Mat);
        let fpElem, opElem;
        Function.prototype[0] = "f0";
        try {
            fpElem = keysOf(Mat);
        } finally {
            delete Function.prototype[0];
        }
        const afterFpElem = keysOf(Mat);
        Object.prototype[0] = "o0";
        try {
            opElem = keysOf(Mat);
        } finally {
            delete Object.prototype[0];
        }
        const afterOpElem = keysOf(Mat);

        var __extends = function (d, b) {
            for (var p in b) if (Object.prototype.hasOwnProperty.call(b, p)) d[p] = b[p];
            function T() { this.constructor = d; }
            T.prototype = b.prototype;
            d.prototype = new T();
        };
        function D1() {}
        __extends(D1, Mat);
        function D2() {}
        __extends(D2, WithStatic);
        const ext = [
            new D1() instanceof Mat,
            new D1().constructor === D1,
            D2.a,
            D2.b,
            new D2() instanceof WithStatic,
            new D2().constructor === D2,
        ].join(",");

        [
            warm.join("/"),
            fpMut,
            shadowFn,
            shadowArrow,
            afterRestore,
            fpElem,
            afterFpElem,
            opElem,
            afterOpElem,
            ext,
        ].join("|");
    "#;
    let actual = engine.eval_script(source).expect("for-in closure");
    assert_eq!(
        actual,
        "///a,b//s/z/px|fp|fp|fp,prototype||0||0||true,true,1,2,true,true"
    );
    let mat_atom = engine.realm_mut().vm.intern("Mat");
    let mat_id = engine
        .realm()
        .vm
        .global_binding(mat_atom)
        .and_then(|binding| binding.value.as_object())
        .expect("Mat global");
    assert_eq!(
        engine.realm().vm.heap.header(mat_id).flags & crate::heap::FLAG_IS_PROTO,
        0
    );
}

#[test]
fn live_iterators_survive_gc_with_poisoned_array_prototype() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let first_src = realm
        .vm
        .eval_source("['x', 'y', 'z']", &mut host)
        .expect("arr1");
    let t1 = super::get_iter(&mut realm.vm, &mut host, first_src, 0).expect("t1");
    let _ = super::iter_next(&mut realm.vm, &mut host, t1).expect("step1");
    realm
        .vm
        .eval_source(
            r#"for (const key of ["0", "1"]) Object.defineProperty(Array.prototype, key, {
              configurable: true, set() { throw new Error("poison"); },
            });"#,
            &mut host,
        )
        .expect("poison");
    let second_src = realm.vm.eval_source("'ab'", &mut host).expect("str2");
    let t2 = super::get_iter(&mut realm.vm, &mut host, second_src, 0).expect("t2");
    assert_eq!(realm.vm.iterators.iter().flatten().count(), 2);
    realm.vm.collect_garbage(&mut host);
    let (v1, d1) = super::iter_next(&mut realm.vm, &mut host, t1).expect("v1");
    let (v2, d2) = super::iter_next(&mut realm.vm, &mut host, t2).expect("v2");
    assert!(!d1 && !d2);
    assert_eq!(
        String::from_utf16_lossy(&realm.vm.heap.string_code_units(v1.as_string().unwrap())),
        "y"
    );
    assert_eq!(
        String::from_utf16_lossy(&realm.vm.heap.string_code_units(v2.as_string().unwrap())),
        "a"
    );
}

#[test]
fn finished_iterators_release_slots_and_reuse_them() {
    let mut realm = Realm::new().expect("realm");
    let mut host = DefaultHost;
    let src = realm.vm.eval_source("'a'", &mut host).expect("s");
    let t1 = super::get_iter(&mut realm.vm, &mut host, src, 0).expect("t1");
    assert_eq!(realm.vm.iterators.len(), 1);
    let (_, d1) = super::iter_next(&mut realm.vm, &mut host, t1).expect("n1");
    let (_, d2) = super::iter_next(&mut realm.vm, &mut host, t1).expect("n2");
    assert!(!d1 && d2);
    assert!(realm.vm.iterators.iter().all(Option::is_none));
    let src2 = realm.vm.eval_source("'78'", &mut host).expect("s2");
    let t2 = super::get_iter(&mut realm.vm, &mut host, src2, 0).expect("t2");
    assert_eq!(t2.as_i32(), Some(0));
    assert_eq!(realm.vm.iterators.len(), 1);
    realm.vm.collect_garbage(&mut host);
    let (v, done) = super::iter_next(&mut realm.vm, &mut host, t2).expect("n3");
    assert!(
        !done
            && String::from_utf16_lossy(&realm.vm.heap.string_code_units(v.as_string().unwrap()))
                == "7"
    );
}
