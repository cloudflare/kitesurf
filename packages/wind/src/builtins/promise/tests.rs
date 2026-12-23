// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Promise builtins against a host that records what it is told, which is how embedders
//! learn about rejections nobody handled.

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
fn combinators_cover_primitives_promises_and_rejections() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var results = {};
        var settledLog = [];
        Promise.all([1, 2, 3]).then(function(v) { results.all = v.join(','); });
        Promise.allSettled([1]).then(function(v) {
          results.settled = v[0].status + ':' + v[0].value;
        });
        Promise.race([9, 8]).then(function(v) { results.race = String(v); });
        Promise.any([Promise.reject('no'), 7]).then(function(v) {
          results.any = String(v);
        });
        Promise.all([Promise.resolve(4), Promise.reject('bad')]).catch(function(e) {
          results.rejectAll = String(e);
        });
        Promise.allSettled([Promise.resolve(5), Promise.reject('why')]).then(function(v) {
          settledLog.push(v[0].status + ':' + v[0].value,
            v[1].status + ':' + v[1].reason);
        });
        Promise.race([Promise.reject('fast'), Promise.resolve('slow')]).catch(function(e) {
          results.rejectRace = String(e);
        });
        Promise.any([Promise.reject('a'), Promise.reject('b')]).catch(function(e) {
          results.rejectAny = e.errors.join('/');
        });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let check = r#"
        [results.all, results.settled, results.race, results.any, results.rejectAll,
          results.rejectRace, results.rejectAny, settledLog.join(',')].join('|');
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, check).expect("check"),
        "1,2,3|fulfilled:1|9|7|bad|fast|a/b|fulfilled:5,rejected:why"
    );
}

#[test]
fn combinators_accept_thenables_and_overridden_resolve() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var log = [];
        Promise.all([
          { then: function(resolve) { log.push('then1'); resolve(3); } },
          { then: function(resolve) { resolve(4); } }
        ]).then(function(v) { log.push('all:' + v.join(',')); });
        Promise.allSettled([
          { then: function(_, reject) { reject('r'); } }
        ]).then(function(v) {
          log.push('settled:' + v[0].status + ':' + v[0].reason);
        });
        var originalResolve = Promise.resolve;
        Promise.resolve = function(v) {
          log.push('custom:' + v);
          return v === 2
            ? { then: function(resolve) { resolve(20); } }
            : originalResolve.call(this, v);
        };
        Promise.all([1, 2]).then(function(v) { log.push('customAll:' + v.join(',')); });
        Promise.resolve = originalResolve;
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "log.sort().join('|')").expect("log"),
        "all:3,4|custom:1|custom:2|customAll:1,20|settled:rejected:r|then1"
    );
}

#[test]
fn combinators_interleave_with_promise_then_like_v8() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var log = [];
        Promise.all([1, Promise.resolve(2)]).then(function() { log.push('all'); });
        Promise.resolve()
          .then(function() { log.push('a'); })
          .then(function() { log.push('b'); });
        Promise.race([Promise.resolve('r'), 9]).then(function(v) { log.push('race:' + v); });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    assert_eq!(
        eval_drain(&mut realm, &mut host, "log.join(',')").expect("log"),
        "a,all,b,race:r"
    );
}

#[test]
fn combinators_work_for_a_promise_subclass() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var syncFlags = [];
        var log = [];
        class P extends Promise {}
        var ap = P.all([1, P.resolve(2)]);
        syncFlags.push(ap instanceof P);
        ap.then(function(v) { log.push('all:' + v.join(',')); });
        var sp = P.allSettled([P.resolve(3), P.reject(4)]);
        syncFlags.push(sp instanceof P);
        sp.then(function(v) {
          log.push('settled:' + v.map(function(x) {
            return x.status + (x.status === 'fulfilled' ? x.value : x.reason);
          }).join('|'));
        });
        var rp = P.race([P.resolve(5)]);
        syncFlags.push(rp instanceof P);
        rp.then(function(v) { log.push('race:' + v); });
        var yp = P.any([P.reject(6), P.resolve(7)]);
        syncFlags.push(yp instanceof P);
        yp.then(function(v) { log.push('any:' + v); });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let check = "syncFlags.join(',') + '|' + log.sort().join(',')";
    assert_eq!(
        eval_drain(&mut realm, &mut host, check).expect("check"),
        "true,true,true,true|all:1,2,any:7,race:5,settled:fulfilled3|rejected4"
    );
}

#[test]
fn combinators_close_iterators_that_throw() {
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    let setup = r#"
        var log = [];
        var make = function() {
          return {
            [Symbol.iterator]: function() {
              var i = 0;
              return {
                next: function() {
                  i += 1;
                  if (i === 3) throw new Error('boom');
                  return { value: i, done: false };
                },
                return: function() { log.push('closed'); return {}; }
              };
            }
          };
        };
        Promise.all(make()).then(function() { log.push('resolved'); }, function(e) {
          log.push('all:' + e.message);
        });
        Promise.race(make()).catch(function(e) { log.push('race:' + e.message); });
        Promise.allSettled(make()).then(function() {}, function(e) {
          log.push('settled:' + e.message);
        });
        Promise.any(make()).catch(function(e) { log.push('any:' + e.message); });
        "ok";
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, setup).expect("setup"),
        "ok"
    );
    let check = r#"
        log.filter(function(x) { return x === 'closed'; }).length + '|' +
          log.filter(function(x) { return x !== 'closed'; }).sort().join(',');
    "#;
    assert_eq!(
        eval_drain(&mut realm, &mut host, check).expect("check"),
        "0|all:boom,any:boom,race:boom,settled:boom"
    );
}

#[test]
#[ignore]
fn bench_promise_combinators() {
    use std::time::Instant;
    let mut realm = make_realm();
    let mut host = RecordingHost::default();
    eval_value(
        &mut realm,
        &mut host,
        "var prims = Array.from({ length: 100 }, function(_, i) { return i; }); \
         var proms = Array.from({ length: 100 }, function(_, i) { \
           return Promise.resolve(i); });",
    )
    .expect("setup");
    let source = "Promise.all(prims); Promise.race(proms); Promise.allSettled(proms);";
    let start = Instant::now();
    for _ in 0..1_000 {
        eval_value(&mut realm, &mut host, source).expect("combinators");
        drain_microtasks(&mut realm.vm, &mut host, 4096).expect("drain");
    }
    let elapsed = start.elapsed().as_secs_f64() * 1000.0;
    println!("bench_promise_combinators: {:.2} ms", elapsed);
}
