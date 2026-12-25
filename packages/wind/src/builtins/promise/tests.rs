// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise builtins against a host that records what it is told, which is how embedders
//! learn about rejections nobody handled.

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
