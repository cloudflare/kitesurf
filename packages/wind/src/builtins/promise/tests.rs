// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise builtins against a host that records what it is told, which is how embedders
//! learn about rejections nobody handled.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::host::HostHooks;
use super::*;
use crate::builtins::err;
use crate::error::ErrorKind;
use crate::host::RejectionOp;
use crate::realm::Realm;
use crate::vm::ops;

#[derive(Default)]
pub(super) struct RecordingHost {
    events: Vec<(ObjectId, RejectionOp)>,
}

impl HostHooks<Vm> for RecordingHost {
    fn on_promise_rejection(&mut self, _vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        self.events.push((promise, op));
    }
}

pub(super) fn make_realm() -> Realm {
    let mut realm = Realm::with_proposals().expect("realm");
    let mut vm = std::mem::take(&mut realm.vm);
    vm.installing_builtins = true;
    crate::builtins::generator::install_iterator_builtins(&mut vm, &mut crate::DefaultHost);
    let mut intrinsics = vm.intrinsics;
    install_promise_builtins(&mut vm, &mut intrinsics);
    vm.chunks.mark_builtins();
    vm.installing_builtins = false;
    realm.vm = vm;
    realm
}

fn eval_value(realm: &mut Realm, host: &mut RecordingHost, src: &str) -> R<Value> {
    realm.vm.eval_source(src, host)
}

pub(super) fn eval_drain(realm: &mut Realm, host: &mut RecordingHost, src: &str) -> R<String> {
    let value = eval_value(realm, host, src)?;
    let text = ops::to_string_value_with_host(&mut realm.vm, host, value)?;
    let id = text
        .as_string()
        .ok_or_else(|| err(ErrorKind::TypeError, "no string"))?;
    let result = realm.vm.heap.strings.to_rust_string_lossy(id);
    drain_microtasks(&mut realm.vm, host, 1024)?;
    Ok(result)
}

#[test]
fn pending_jobs_survive_promise_replacement_and_collection() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let source = "var log = []; \
        Promise.resolve(1).then(n => log.push(n)); \
        Promise = null; \
        queueMicrotask(() => { log.push(2); queueMicrotask(() => log.push(4)); }); \
        queueMicrotask(() => log.push(3));";
    eval_value(&mut realm, &mut host, source).expect("queue");
    realm.vm.collect_garbage(&mut host);
    let first = drain_microtasks(&mut realm.vm, &mut host, 2);
    assert_eq!(first.expect("first"), 2);
    realm.vm.collect_garbage(&mut host);
    let rest = drain_microtasks(&mut realm.vm, &mut host, 10);
    assert_eq!(rest.expect("rest"), 2);
    let log = eval_drain(&mut realm, &mut host, "log.join()");
    assert_eq!(log.expect("log"), "1,2,3,4");
}

#[test]
fn promise_chains_and_microtasks_are_fifo() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let src = r#"
        var order = [];
        order.push("a");
        Promise.resolve(1)
          .then(function(v) { order.push("b" + v); return v + 1; })
          .then(function(v) { order.push("c" + v); });
        queueMicrotask(function() { order.push("q"); });
        order.push("z");
        order.join(",");
    "#;
    assert_eq!(eval_drain(&mut realm, &mut host, src).expect("eval"), "a,z");
    let result = eval_drain(&mut realm, &mut host, "order.join(',')").expect("result");
    assert_eq!(result, "a,z,b1,q,c2");
}

#[test]
fn promise_statics_and_resolvers_work() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let all = r#"
        var allResult = "";
        Promise.all([Promise.resolve(1), 2, Promise.resolve(3)])
          .then(function(v) { allResult = v.join("|"); });
        Promise.allSettled([Promise.resolve(1), Promise.reject("bad")])
          .then(function(v) {
            settledResult = v[0].status + ":" + v[0].value + ":" + v[1].reason;
          });
        Promise.race([new Promise(function() {}), Promise.resolve("fast")])
          .then(function(v) { raceResult = v; });
        Promise.any([Promise.reject("no"), Promise.resolve(9)])
          .then(function(v) { anyResult = String(v); });
        Promise.any([Promise.reject("a"), Promise.reject("b")])
          .catch(function(e) { anyError = e.name + ":" + e.errors.join(""); });
        var w = Promise.withResolvers();
        w.promise.then(function(v) { resolverResult = v; });
        w.resolve(7);
        Promise.try(function(a, b) { return a + b; }, 2, 3)
          .then(function(v) { tryResult = v; });
        Promise.resolve({ then: function(resolve) { resolve(41); } })
          .then(function(v) { thenableResult = v + 1; });
        "ok";
    "#;
    assert_eq!(eval_drain(&mut realm, &mut host, all).expect("all"), "ok");
    let checks = r#"
        allResult + "," + settledResult + "," + raceResult + "," +
        anyResult + "," + anyError + "," + resolverResult + "," +
        tryResult + "," + thenableResult;
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, checks).expect("checks"),
        "1|2|3,fulfilled:1:bad,fast,9,AggregateError:ab,7,5,42"
    );
    let self_resolve = r#"
        var w = Promise.withResolvers();
        w.resolve(w.promise);
        w.promise.catch(function(e) { selfError = e.name; });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, self_resolve).expect("self"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "selfError").expect("err"),
        "TypeError"
    );
    let finally = r#"
        var trace = "";
        Promise.resolve(5)
          .finally(function() { trace = trace + "f"; })
          .then(function(v) { trace = trace + v; });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, finally).expect("finally"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "trace").expect("trace"),
        "f5"
    );
    let try_throw = r#"
        Promise.try(function() { throw new Error("boom"); })
          .catch(function(e) { caught = e.message; });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, try_throw).expect("try"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "caught").expect("caught"),
        "boom"
    );
    let neg = r#"
        var bad = false;
        try { Promise(); } catch (e) { bad = e.name === "TypeError"; }
        bad;
    "#;
    assert_eq!(eval_drain(&mut realm, &mut host, neg).expect("neg"), "true");
}

#[test]
fn keyed_combinators_build_null_prototype_results() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        Promise.allKeyed({ a: Promise.resolve(1), b: 2 }).then(function(v) {
          keyedAll = [Object.getPrototypeOf(v) === null, v.a, v.b].join("|");
        });
        Promise.allSettledKeyed({ a: Promise.resolve(1), b: Promise.reject(3) }).then(function(v) {
          keyedSettled = [
            Object.getPrototypeOf(v) === null,
            v.a.status, v.a.value, v.b.status, v.b.reason
          ].join("|");
        });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "keyedAll").expect("allKeyed"),
        "true|1|2"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "keyedSettled").expect("allSettledKeyed"),
        "true|fulfilled|1|rejected|3"
    );
}

#[test]
fn unhandled_rejections_report_and_handlers_clear_them() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let src = r#"
        var unhandled = Promise.reject("first");
        var handled = Promise.reject("second");
        handled.catch(function() {});
        "ok";
    "#;
    assert_eq!(eval_drain(&mut realm, &mut host, src).expect("eval"), "ok");
    assert_eq!(host.events.len(), 1);
    assert_eq!(host.events[0].1, RejectionOp::Reject);
    let attached = r#"
        var late = Promise.reject("third");
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, attached).expect("late"),
        "ok"
    );
    assert_eq!(host.events.len(), 2);
    assert_eq!(host.events[1].1, RejectionOp::Reject);
    assert_eq!(
        eval_drain(
            &mut realm,
            &mut host,
            "late.catch(function(v) { caught = v; }); 'ok'"
        )
        .expect("catch"),
        "ok"
    );
    assert_eq!(host.events.len(), 3);
    assert_eq!(host.events[2].1, RejectionOp::Handle);
    assert_eq!(
        eval_drain(&mut realm, &mut host, "caught").expect("caught"),
        "third"
    );
    let neg = r#"
        var clean = Promise.resolve(1);
        clean.then(function() {});
        "ok";
    "#;
    let before = host.events.len();
    assert_eq!(eval_drain(&mut realm, &mut host, neg).expect("neg"), "ok");
    assert_eq!(host.events.len(), before);
}

#[test]
fn standalone_microtask_queue_is_fifo_and_bounded() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var seq = [];
        var fns = [
          function() { seq.push(1); },
          function() { seq.push(2); },
          function() { seq.push(3); }
        ];
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("init"),
        "ok"
    );
    let functions: Vec<Value> = (0..3)
        .map(|index| eval_value(&mut realm, &mut host, &format!("fns[{index}]")).expect("fn"))
        .collect();
    let mut queue = MicrotaskQueue::new();
    for function in functions {
        queue.enqueue(function);
    }
    assert_eq!(queue.len(), 3);
    assert!(!queue.is_empty());
    let first = queue.drain_microtasks(&mut realm.vm, &mut host, 1);
    assert_eq!(first.expect("step"), 1);
    assert_eq!(
        eval_drain(&mut realm, &mut host, "seq.join(',')").expect("seq"),
        "1"
    );
    assert_eq!(queue.len(), 2);
    let rest = queue.drain_microtasks(&mut realm.vm, &mut host, 10);
    assert_eq!(rest.expect("rest"), 2);
    assert!(queue.is_empty());
    assert_eq!(
        eval_drain(&mut realm, &mut host, "seq.join(',')").expect("seq"),
        "1,2,3"
    );
    let mut fresh = MicrotaskQueue::new();
    let empty = fresh.drain_microtasks(&mut realm.vm, &mut host, 5);
    assert_eq!(empty.expect("empty"), 0);
}

#[test]
fn plain_array_combinators_keep_the_slow_path_for_what_a_page_can_see() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var raceValue = "unset", fastRace = "unset", patched = "unset", calls = 0, later = null;
        var obj = {}, held = Promise.resolve(obj);
        obj.then = function(r) { later = r; };
        Promise.race([held, Promise.resolve("second")])
          .then(function(v) { raceValue = v; });
        Promise.race([Promise.resolve(1), Promise.resolve(2), 3])
          .then(function(v) { fastRace = v; });
        var original = Promise.resolve;
        Promise.resolve = function(v) { calls++; return original.call(Promise, v); };
        Promise.all([1, 2]).then(function(v) { patched = v.join("+") + ":" + calls; });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let _ = eval_drain(&mut realm, &mut host, "later('late')");
    let values = eval_drain(
        &mut realm,
        &mut host,
        "[raceValue, fastRace, patched].join('|')",
    )
    .expect("values");
    assert_eq!(values, "late|1|1+2:2");
}

#[test]
fn finally_passes_its_own_outcome_through_and_waits_for_a_thenable() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var out = [];
        Promise.resolve(5).finally(function() {}).then(function(v) { out.push("v" + v); });
        Promise.reject("r").finally(function() {}).catch(function(e) { out.push("e" + e); });
        Promise.resolve(6).finally(function() { return { then: function(r) { r(9); } }; })
          .then(function(v) { out.push("t" + v); });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let out = eval_drain(&mut realm, &mut host, "out.sort().join(',')").expect("out");
    assert_eq!(out, "er,t6,v5");
}

#[test]
fn new_promise_takes_its_prototype_from_the_new_target() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var value = 0, ownProto = false, threw = "none";
        new Promise(function(resolve) { resolve(4); }).then(function(v) { value = v; });
        class Sub extends Promise {}
        ownProto = Object.getPrototypeOf(new Sub(function(resolve) { resolve(5); })) ===
          Sub.prototype;
        try { Promise(function() {}); } catch (e) { threw = e.name; }
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let text =
        eval_drain(&mut realm, &mut host, "[value, ownProto, threw].join('|')").expect("text");
    assert_eq!(text, "4|true|TypeError");
}

#[test]
fn in_loop_promise_ctor_and_inline_resolving_match_v8() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var out = [];
        var r0, j0;
        new Promise((r, j) => { r0 = r; j0 = j; });
        var ctorErr = "";
        try { new r0(); } catch (e) { ctorErr = e.name; }
        out.push("meta:" + r0.length + ":" + r0.name + ":" + ("prototype" in r0) +
          ":" + j0.length + ":" + ctorErr);
        var p0 = new Promise(() => ({ x: 1 }));
        out.push("p0:" + (p0 instanceof Promise));
        new Promise((r) => { r("one"); r("dup"); return { x: 2 }; })
          .then(v => out.push("one:" + v));
        new Promise((r) => { r("ok"); throw "swallowed"; }).then(v => out.push("sw:" + v));
        new Promise(() => { throw "thrown"; }).catch(e => out.push("th:" + e));
        new Promise((r, j) => { j("rej"); r("late"); throw "sw2"; })
          .catch(e => out.push("rj:" + e));
        new Promise((r) => { try { throw "x"; } finally { r("finR"); return 1; } })
          .then(v => out.push("fr:" + v));
        new Promise(() => { try { return 1; } finally { throw "finT"; } })
          .catch(e => out.push("ft:" + e));
        new Promise((...a) => { out.push("rest:" + a.length); a[0]("r"); })
          .then(v => out.push("rv:" + v));
        new Promise((r = 1, j = 2) => {
          out.push("def:" + typeof r + ":" + typeof j); r("d");
        }).then(v => out.push("dv:" + v));
        new Promise(function (r) {
          "use strict"; out.push("sa:" + arguments.length + ":" + (this === undefined));
          r("s");
        }).then(v => out.push("sv:" + v));
        new Promise(function (r) {
          out.push("sl:" + arguments.length + ":" + (this === globalThis)); r("l");
        }).then(v => out.push("lv:" + v));
        new Promise(function (r) {
          "use strict"; out.push("ev:" + eval("arguments.length")); r("e");
        }).then(v => out.push("evv:" + v));
        class Cls {}
        new Promise(Cls).catch(e => out.push("cls:" + e.name));
        new Promise((r, j) => {
          r({ get then() { j("inner"); return undefined; } });
        }).then(v => out.push("re:" + typeof v));
        var selfR;
        var pSelf = new Promise((r) => { selfR = r; });
        selfR(pSelf);
        pSelf.catch(e => out.push("cyc:" + e.name));
        var th2 = { then(r, j) { out.push("t2"); r("deep"); j("no"); } };
        var th1 = { then(r, j) { out.push("t1"); r(th2); throw "no"; } };
        new Promise((r, j) => { r(th1); j("no"); throw "no"; })
          .then(v => out.push("dp:" + v));
        new Promise((r) => r.call(null, "c")).then(v => out.push("c:" + v));
        new Promise((r) => Reflect.apply(r, null, ["ra"]))
          .then(v => out.push("ra:" + v));
        new Promise((r) => r()).then(v => out.push("z:" + String(v)));
        function NT() {}
        NT.prototype = { mark: 9 };
        var rc = Reflect.construct(Promise, [(r) => r("rc")], NT);
        out.push("rc:" + (Object.getPrototypeOf(rc) === NT.prototype) + ":" + rc.mark);
        Promise.prototype.then.call(rc, v => out.push("rcv:" + v));
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let out = eval_drain(&mut realm, &mut host, "out.join('|')").expect("out");
    assert_eq!(
        out,
        concat!(
            "meta:1::false:1:TypeError|p0:true|rest:2|def:function:function|sa:2:true|",
            "sl:2:true|ev:2|rc:true:9|one:one|sw:ok|th:thrown|rj:rej|fr:finR|ft:finT|",
            "rv:r|dv:d|sv:s|lv:l|evv:e|cls:TypeError|re:object|cyc:TypeError|t1|c:c|",
            "ra:ra|z:undefined|rcv:rc|t2|dp:deep"
        )
    );
    assert!(host.events.is_empty());
}

#[test]
fn inline_resolving_keeps_promise_alive_across_gc_and_reports_executor_throw() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    assert_eq!(
        eval_drain(
            &mut realm,
            &mut host,
            "var saved, seen = ''; { const p = new Promise(r => { saved = r; }); \
             p.then(v => { seen = v.tag; }); } 'ok'"
        )
        .expect("setup"),
        "ok"
    );
    realm.vm.collect_garbage(&mut host);
    assert_eq!(
        eval_drain(
            &mut realm,
            &mut host,
            "saved({ tag: 'young' }); saved({ tag: 'ignored' }); 'ok'"
        )
        .expect("resolve"),
        "ok"
    );
    realm.vm.collect_garbage(&mut host);
    assert_eq!(
        eval_drain(
            &mut realm,
            &mut host,
            "var gcRes = ''; new Promise(r => { const a = []; \
             for (let i = 0; i < 4000; i++) a.push({ i }); r('afterGc'); }) \
             .then(v => { gcRes = v; }); 'ok'"
        )
        .expect("gc"),
        "ok"
    );
    assert_eq!(
        eval_drain(
            &mut realm,
            &mut host,
            "new Promise(() => { throw 'boom'; }); 'ok'"
        )
        .expect("throw"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "seen + '|' + gcRes").expect("values"),
        "young|afterGc"
    );
    assert_eq!(host.events.len(), 1);
    assert_eq!(host.events[0].1, RejectionOp::Reject);
}

#[test]
fn resolving_functions_work_in_every_closure_position_and_survive_gc() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var out = [];
        function capture(label) {
          var resolve;
          var p = new Promise(function(r) { resolve = r; });
          p.then(function(v) { out.push(label + ":" + String(v)); });
          return resolve;
        }
        var getResolve = capture("getter");
        var getterObject = {};
        Object.defineProperty(getterObject, "value", {
          get: getResolve, configurable: true
        });
        var getterValue = getterObject.value;
        var iteratorResolve = capture("iterator");
        var iteratorObject = {};
        iteratorObject[Symbol.iterator] = iteratorResolve;
        var iteratorValue = iteratorObject[Symbol.iterator]();
        var bindResolve = capture("bind");
        var boundResolve = bindResolve.bind(null, "bound");
        var boundValue = boundResolve();
        var forEachResolve = capture("forEach");
        ["fe1", "fe2"].forEach(forEachResolve);
        var sortResolve = capture("sort");
        [2, 1].sort(sortResolve);
        var proxyResolve = capture("proxy");
        var proxyFunction = new Proxy(proxyResolve, {});
        var proxyValue = proxyFunction("proxy");
        var toStringResolve = capture("toString");
        var toStringValue = Function.prototype.toString.call(toStringResolve);
        var keptResolve = capture("kept");
        var holders = [getResolve, iteratorResolve, bindResolve, forEachResolve,
          sortResolve, proxyResolve, toStringResolve, keptResolve, getterObject,
          iteratorObject, boundResolve, proxyFunction, toStringValue];
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    realm.vm.collect_garbage(&mut host);
    realm.vm.collect_garbage(&mut host);
    assert_eq!(
        eval_drain(&mut realm, &mut host, "keptResolve('afterGc'); 'ok'").expect("kept"),
        "ok"
    );
    let summary = eval_drain(
        &mut realm,
        &mut host,
        r#"[out.filter(v => !v.startsWith("sort:")).join("|"),
            (out.indexOf("sort:1") >= 0 || out.indexOf("sort:2") >= 0),
            toStringValue === "function () { [native code] }",
            getterValue === undefined && iteratorValue === undefined &&
              boundValue === undefined && proxyValue === undefined].join("|")"#,
    )
    .expect("summary");
    assert_eq!(
        summary,
        concat!(
            "getter:undefined|iterator:undefined|bind:bound|forEach:fe1|proxy:proxy|",
            "kept:afterGc|true|true|true"
        )
    );
    assert!(host.events.is_empty());
}

#[test]
fn method_call_resolving_functions_settle_own_promise() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var out = [];
        function two(a, b) {}
        var r1, r2;
        new Promise(r => { r1 = r; }).then(v => out.push("p1:" + v));
        new Promise(r => { r2 = r; }).then(v => out.push("p2:" + v));
        function callR(x, o) { two(0, x); two(0, o.r("for p2")); }
        callR(0, { r() {} });
        callR(0, { r: two });
        callR(r1, { r: r2 });
        var r3, j3, j4;
        new Promise((r, j) => { r3 = r; j3 = j; });
        r3("settled");
        new Promise((r, j) => { j4 = j; }).catch(e => out.push("p4:" + e));
        function callJ(x, o) { two(0, x); two(0, o.j("err p4")); }
        callJ(0, { j() {} });
        callJ(0, { j: two });
        callJ(j3, { j: j4 });
        callJ(r3, { j: j4 });
        var r5, r6;
        new Promise(r => { r5 = r; }).then(v => out.push("p5:" + v));
        new Promise(r => { r6 = r; }).then(v => out.push("p6:" + v));
        var protoA = { m() {} }, protoB = { m: r6 };
        function callProto(x, o) { two(0, x); two(0, o.m("proto p6")); }
        callProto(0, Object.create(protoA));
        callProto(0, Object.create(protoA));
        callProto(r5, Object.create(protoB));
        var r7, r8;
        new Promise(r => { r7 = r; }).then(v => out.push("p7:" + v));
        new Promise(r => { r8 = r; }).then(v => out.push("p8:" + v));
        function callViaCall(x, fn) { two(0, x); two(0, fn.call(null, "via call")); }
        callViaCall(0, two);
        callViaCall(0, two);
        callViaCall(r7, r8);
        var r9, r10;
        new Promise(r => { r9 = r; }).then(v => out.push("p9:" + v));
        new Promise(r => { r10 = r; }).then(v => out.push("p10:" + v));
        function callThen(x, o) {
          two(0, x);
          two(0, o.t({ then(res) { res("then p10"); } }));
        }
        callThen(0, { t() {} });
        callThen(0, { t: two });
        callThen(r9, { t: r10 });
        var r11, r12;
        new Promise(r => { r11 = r; }).then(v => out.push("p11:" + v));
        new Promise(r => { r12 = r; }).then(v => out.push("p12:" + v));
        String.prototype.__resolveTest = r12;
        function callStr(x, s) { two(0, x); two(0, s.__resolveTest("str p12")); }
        try {
          callStr(0, "a");
          callStr(r11, "b");
        } finally {
          delete String.prototype.__resolveTest;
        }
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "out.join('|')").expect("settled"),
        concat!(
            "p2:for p2|p4:err p4|p6:proto p6|p8:via call|",
            "p12:str p12|p10:then p10"
        )
    );
    let late = r#"r1('late p1'); r5('late p5'); r7('late p7');
        r9('late p9'); r11('late p11'); 'ok'"#;
    assert_eq!(eval_drain(&mut realm, &mut host, late).expect("late"), "ok");
    assert_eq!(
        eval_drain(&mut realm, &mut host, "out.join('|')").expect("late settled"),
        concat!(
            "p2:for p2|p4:err p4|p6:proto p6|p8:via call|",
            "p12:str p12|p10:then p10|p1:late p1|p5:late p5|",
            "p7:late p7|p9:late p9|p11:late p11"
        )
    );
    assert!(host.events.is_empty());
}
