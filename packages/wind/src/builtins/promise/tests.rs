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
    crate::builtins::generator::install_iterator_builtins(&mut vm);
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
fn trivial_promise_resolve_shortcut_and_fallbacks() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var res = {};
        var saved;
        function makeExecutor(value) { return r => r(value); }
        new Promise(r => r()).then(v => { res.z = String(v); });
        new Promise(r => r(undefined)).then(v => { res.u = String(v); });
        new Promise(r => r(null)).then(v => { res.n = String(v); });
        new Promise(r => r(false)).then(v => { res.f = v; });
        new Promise(r => r(true)).then(v => { res.t = v; });
        new Promise(r => r(0)).then(v => { res.s0 = v; });
        new Promise(r => r(8191)).then(v => { res.s8191 = v; });
        new Promise(r => r(-8192)).then(v => { res.sneg = v; });
        new Promise(r => r(9000)).then(v => { res.s9000 = v; });
        new Promise(r => r(-9000)).then(v => { res.sneg9000 = v; });
        new Promise(r => r(1.5)).then(v => { res.f15 = v; });
        new Promise(r => r(-0)).then(v => { res.negZero = Object.is(v, -0); });
        new Promise(r => r(NaN)).then(v => { res.nan = Number.isNaN(v); });
        var loopSum = 0;
        for (let i = 0; i < 5; i++) {
          new Promise(r => r(i)).then(v => { loopSum += v; });
        }
        var eNum = makeExecutor(42), eStr = makeExecutor("hi"), eBig = makeExecutor(7n);
        new Promise(eNum).then(v => { res.closedNum = v; });
        new Promise(eStr).then(v => { res.closedStr = v; });
        new Promise(eBig).then(v => { res.closedBig = String(v); });
        new Promise((r, j) => r(11)).then(v => { res.two = v; });
        new Promise((r) => { r(12); }).then(v => { res.block = v; });
        new Promise(function (r) { r(13); }).then(v => { res.nonStrict = v; });
        var thenExec = makeExecutor({ then(ok) { ok("th-ok"); } });
        new Promise(thenExec).then(v => { res.thenable = v; });
        var obj = {};
        var objExec = makeExecutor(obj);
        new Promise(objExec).then(v => { res.obj = v === obj; });
        (() => { const p = new Promise(r => r(late)); let late = 1; return p; })()
          .catch(e => { res.tdz = e.name; });
        new Promise(r => { saved = r; }).then(v => { res.escape = v; });
        saved("late");
        new Promise((r, j) => j("bad")).catch(e => { res.reject = e; });
        new Promise((r = () => {}) => r(21)).then(v => { res.defaultParam = v; });
        class Sub extends Promise {}
        var sp = new Sub(r => r(31));
        res.subInstance = sp instanceof Sub;
        sp.then(v => { res.subValue = v; });
        Promise.resolve().then(() => { res.loopSum = loopSum; });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let summary = eval_drain(
        &mut realm,
        &mut host,
        r#"[
            res.z, res.u, res.n, res.f, res.t,
            res.s0, res.s8191, res.sneg, res.s9000, res.sneg9000,
            res.f15, res.negZero, res.nan, res.loopSum,
            res.closedNum, res.closedStr, res.closedBig,
            res.two, res.block, res.nonStrict,
            res.thenable, res.obj,
            res.tdz, res.escape, res.reject,
            res.defaultParam, res.subInstance, res.subValue
        ].map(String).join("|")"#,
    )
    .expect("summary");
    assert_eq!(
        summary,
        "undefined|undefined|null|false|true|0|8191|-8192|9000|-9000|\
         1.5|true|true|10|42|hi|7|11|12|13|th-ok|true|ReferenceError|late|bad|21|true|31"
    );
    assert!(host.events.is_empty());
    realm.vm.collect_garbage(&mut host);
    assert!(realm.vm.heap.miscounted().is_empty());
}

#[test]
fn promise_reject_fast_path_and_drain_slot_rejection_tracking() {
    #[derive(Default)]
    struct DirectRecordingHost {
        events: Vec<(ObjectId, RejectionOp)>,
    }

    impl HostHooks<Vm> for DirectRecordingHost {
        fn queues_microtasks(&self) -> bool {
            false
        }

        fn on_promise_rejection(&mut self, _vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
            self.events.push((promise, op));
        }
    }

    let mut realm = make_realm();
    let mut host = DirectRecordingHost::default();
    realm
        .vm
        .eval_source(
            "var out = [], late, typeErr = false; \
             Promise.reject(1).catch(e => out.push('p:' + e)); \
             Promise.reject({ k: 'obj' }).catch(e => out.push('o:' + e.k)); \
             class Sub extends Promise {} \
             var sp = Sub.reject('sub'); \
             out.push('subInst:' + (sp instanceof Sub)); \
             sp.catch(e => out.push('subVal:' + e)); \
             try { Promise.reject.call(1, 'bad'); } catch (e) { typeErr = e instanceof TypeError; } \
             late = Promise.reject('unhandled'); \
             const fail = async () => { throw 'solo'; }; \
             (async () => { \
               for (let i = 0; i < 4; i++) { \
                 try { await fail(); } catch (e) { if (i === 3) out.push(e); } \
               } \
             })(); 0",
            &mut host,
        )
        .expect("setup");
    drain_microtasks(&mut realm.vm, &mut host, usize::MAX).expect("drain1");
    assert_eq!(host.events.len(), 1);
    assert_eq!(host.events[0].1, RejectionOp::Reject);
    let rejected_id = host.events[0].0;

    realm
        .vm
        .eval_source("late.catch(e => out.push('late:' + e)); 0", &mut host)
        .expect("late catch");
    drain_microtasks(&mut realm.vm, &mut host, usize::MAX).expect("drain2");
    assert_eq!(host.events.len(), 2);
    assert_eq!(host.events[1], (rejected_id, RejectionOp::Handle));

    let summary = realm
        .vm
        .eval_source("out.join('|') + '|' + typeErr", &mut host)
        .expect("summary");
    assert_eq!(
        realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(summary.as_string().expect("string")),
        "subInst:true|p:1|o:obj|subVal:sub|solo|late:unhandled|true"
    );
    realm.vm.collect_garbage(&mut host);
    assert!(realm.vm.heap.miscounted().is_empty());
}
