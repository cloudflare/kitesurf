// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a promise operation costs, counted instead of timed, and who runs the jobs.
//! Budgets are here too, because a chain of jobs is a loop without a back edge.

use alloc::format;
use alloc::string::{String, ToString};

use crate::builtins::promise::{Job, JobQueue, drain_microtasks, run_job};
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::{HostHooks, RejectionOp};
use crate::realm::Realm;
use crate::value::ObjectId;
use crate::vm::{FUEL_EXHAUSTED_MESSAGE, Vm};
use crate::{DefaultHost, Engine};

#[derive(Debug, PartialEq)]
struct Cost {
    closures: u32,
    functions: u32,
    objects: u64,
    jobs: usize,
}

fn cost_of(realm: &mut Realm, source: &str) -> Cost {
    let counts = |realm: &Realm| {
        let objects = realm.vm.heap.alloc_count();
        (
            total(Event::Closure),
            total(Event::StatefulFunction),
            objects,
        )
    };
    let before = counts(realm);
    let host = &mut DefaultHost;
    realm.vm.eval_source(source, host).expect(source);
    let jobs = drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let after = counts(realm);
    Cost {
        closures: after.0 - before.0,
        functions: after.1 - before.1,
        objects: after.2 - before.2,
        jobs,
    }
}

/// The cost of one more pass through a loop in `body`, so that whatever the call and the
/// script around it need does not count.
fn cost_per_pass(setup: &str, body: &str) -> Cost {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let source = format!(
        "{setup}; async function run(count) {{ for (let i = 0; i < count; i++) {{ {body} }} }}"
    );
    realm.vm.eval_source(&source, host).expect("setup");
    cost_of(&mut realm, "run(3)");
    let [few, many] = ["run(10)", "run(110)"].map(|call| cost_of(&mut realm, call));
    Cost {
        closures: (many.closures - few.closures) / 100,
        functions: (many.functions - few.functions) / 100,
        objects: (many.objects - few.objects) / 100,
        jobs: (many.jobs - few.jobs) / 100,
    }
}

#[test]
fn promise_costs_are_records_and_jobs_not_closures() {
    let cost = |closures, functions, objects, jobs| Cost {
        closures,
        functions,
        objects,
        jobs,
    };
    let setup = "const done = Promise.resolve(1), f = v => v, start = () => {}, \
                 one = r => r(1), two = (r, j) => r(1); \
                 async function leaf() { return 1; } async function waits() { await 1; }";
    let rows = [
        ("await done;", cost(0, 0, 0, 1)),
        ("await i;", cost(0, 0, 0, 1)),
        ("done.then(f);", cost(0, 0, 1, 1)),
        ("done.catch(f);", cost(0, 0, 1, 1)),
        ("await done.then(f);", cost(0, 0, 1, 2)),
        ("Promise.resolve(i);", cost(0, 0, 1, 0)),
        ("new Promise(start);", cost(0, 0, 1, 0)),
        ("new Promise(one);", cost(0, 0, 1, 0)),
        ("new Promise(two);", cost(0, 0, 1, 0)),
        ("leaf();", cost(0, 0, 1, 0)),
        ("await leaf();", cost(0, 0, 0, 1)),
        ("waits();", cost(0, 0, 2, 1)),
        ("await waits();", cost(0, 0, 1, 2)),
        ("done.finally(f);", cost(0, 0, 1, 3)),
    ];
    for (body, expected) in rows {
        let actual = cost_per_pass(setup, body);
        assert_eq!(
            (actual.closures, actual.functions, actual.jobs),
            (expected.closures, expected.functions, expected.jobs),
            "{body}"
        );
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(actual.objects, expected.objects, "{body}");
        }
    }
}

#[test]
fn plain_finally_shortcut_and_fallback_edge_cases() {
    let run = |source: &str| -> String {
        let mut realm = Realm::new().expect("realm");
        let host = &mut DefaultHost;
        realm.vm.eval_source(source, host).expect(source);
        drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
        let log = realm.vm.eval_source("log.join('|')", host).expect("log");
        realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(log.as_string().expect("string"))
    };
    assert_eq!(
        run("var log = []; Promise.resolve(10).finally(function () { \
             log.push('f:' + arguments.length); return 99; }) \
             .then(v => log.push('v:' + v));"),
        "f:0|v:10"
    );
    assert_eq!(
        run(
            "var log = []; Promise.reject('e').finally(() => { log.push('r'); }) \
             .catch(e => log.push('c:' + e));"
        ),
        "r|c:e"
    );
    assert_eq!(
        run("var log = []; \
             Promise.resolve(1).finally(() => { throw 'boom'; }) \
               .catch(e => log.push('t1:' + e)); \
             Promise.reject('old').finally(() => { throw 'new'; }) \
               .catch(e => log.push('t2:' + e));"),
        "t1:boom|t2:new"
    );
    assert_eq!(
        run(
            "var log = [], go; var wait = new Promise(r => { go = r; }); \
             Promise.resolve(7).finally(() => { log.push('f'); return wait; }) \
               .then(v => log.push('v:' + v)); \
             Promise.resolve().then(() => { log.push('resolve'); go(42); });"
        ),
        "f|resolve|v:7"
    );
    assert_eq!(
        run("var log = []; \
             const thenable = { then(resolve) { log.push('then'); resolve(55); } }; \
             Promise.resolve(1).finally(() => { log.push('f'); return thenable; }) \
               .then(v => log.push('v:' + v));"),
        "f|then|v:1"
    );
    assert_eq!(
        run("var log = []; \
             Promise.resolve(1).finally(() => { log.push('f'); return Promise.reject('bad'); }) \
               .catch(e => log.push('c:' + e));"),
        "f|c:bad"
    );
    assert_eq!(
        run(
            "var log = []; Promise.resolve(5).finally(123).then(v => log.push('nc:' + v)); \
             Promise.reject('x').finally().catch(e => log.push('ncr:' + e));"
        ),
        "nc:5|ncr:x"
    );
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var log = [], calls = 0; const origThen = Promise.prototype.then; \
             Promise.resolve(1).finally(() => { \
               Promise.prototype.then = function (a, b) { calls++; return origThen.call(this, a, b); }; \
               return 2; \
             }).then(v => log.push('v:' + v));",
            host,
        )
        .expect("patched then");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    assert_eq!(
        realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(log.as_string().expect("string")),
        "v:1"
    );
    let calls = realm.vm.eval_source("calls", host).expect("calls");
    assert!(calls.as_i32().is_some_and(|count| count >= 1));
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var log = [], speciesCalls = 0; \
             Promise.resolve(1).finally(() => { log.push('f'); return 2; }) \
               .then(v => log.push('v:' + v)); \
             Promise.resolve().then(() => { \
               Object.defineProperty(Promise, Symbol.species, { \
                 configurable: true, \
                 get() { speciesCalls++; return Promise; } \
               }); \
             });",
            host,
        )
        .expect("species");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    assert_eq!(
        realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(log.as_string().expect("string")),
        "f|v:1"
    );
    let calls = realm.vm.eval_source("speciesCalls", host).expect("calls");
    assert!(calls.as_i32().is_some_and(|count| count >= 1));
    assert_eq!(
        run("var log = []; class Sub extends Promise {}; \
             var sub = Sub.resolve(1).finally(() => {}); \
             log.push(String(sub instanceof Sub)); sub.then(() => {});"),
        "true"
    );
}

#[test]
fn job_queue_wraparound_growth_and_shrink() {
    let job = |i: u32| Job::report_rejection(ObjectId::from_raw(i + 1).expect("id"));
    let mut queue = JobQueue::new();
    queue.discard_front();
    assert_eq!(queue.len(), 0);
    assert!(queue.front().is_none());
    for i in 0..20 {
        queue.push_back(job(i));
    }
    for i in 0..10 {
        assert_eq!(queue.pop_front(), Some(job(i)));
    }
    for i in 20..40 {
        queue.push_back(job(i));
    }
    assert_eq!(queue.len(), 30);
    assert_eq!(queue.peek_ahead(0), Some(&job(10)));
    assert_eq!(queue.peek_ahead(29), Some(&job(39)));
    assert_eq!(queue.peek_ahead(30), None);
    for i in 10..40 {
        assert_eq!(queue.pop_front(), Some(job(i)));
    }
    assert_eq!(queue.iter().count(), 0);
    for i in 0..1100 {
        queue.push_back(job(i % 40));
    }
    assert!(queue.capacity() >= 1100);
    let mut drained = 0;
    while let Some(actual) = queue.pop_front() {
        assert_eq!(actual, job((drained % 40) as u32));
        drained += 1;
    }
    assert_eq!(drained, 1100);
    queue.shrink_to_fit();
    assert_eq!(queue.capacity(), 0);
    assert_eq!(queue.iter().count(), 0);
    for i in 0..20 {
        queue.push_back(job(i));
    }
    for i in 0..10 {
        assert_eq!(queue.pop_front(), Some(job(i)));
    }
    for i in 20..40 {
        queue.push_back(job(i));
    }
    for i in 10..20 {
        assert_eq!(queue.pop_front(), Some(job(i)));
    }
    assert_eq!(queue.len(), 20);
    for i in 20..40 {
        assert_eq!(queue.front(), Some(&job(i)));
        queue.discard_front();
    }
    assert_eq!(queue.len(), 0);
    assert!(queue.front().is_none());
}

/// Plain `all` and `allSettled` on plain arrays allocate only the combinator record and one
/// function; `race` over settled values allocates none. Self-hosted paths create the pair.
#[test]
fn combinators_create_no_functions_that_nobody_can_see() {
    let setup = "const done = Promise.resolve(1), no = Promise.reject(1), \
                 own = Promise.resolve(1); own.then = own.then; no.catch(() => {});";
    for (body, expected) in [
        ("Promise.all([done, i, done]);", 1),
        ("Promise.allSettled([done, i, done]);", 1),
        ("Promise.allSettled([done, no, i]);", 1),
        ("Promise.any([no, done]);", 2),
        ("Promise.race([done, i]);", 0),
        ("Promise.all([own, done]);", 2),
        ("Promise.allSettled([own, done]);", 2),
        ("Promise.any([own, done]);", 2),
        ("Promise.race([own, done]);", 2),
    ] {
        assert_eq!(cost_per_pass(setup, body).functions, expected, "{body}");
    }
}

#[test]
fn combinators_plain_array_fast_path_and_bailouts() {
    let mut engine = Engine::new().expect("engine");
    let body = r#"
const out = [];
const part = s => out.push(s);
const e1 = await Promise.all([]);
const e2 = await Promise.allSettled([]);
part("empty:" + e1.length + "," + e2.length);
let r1;
const p1 = new Promise(r => { r1 = r; });
const p2 = Promise.resolve(20);
const dup = Promise.all([p1, p2, 3, p1]);
r1(10);
part("dup:" + (await dup).join(","));
let ra, rb;
const pa = new Promise(r => { ra = r; });
const pb = new Promise((_, j) => { rb = j; });
const rejAll = Promise.all([pa, pb]);
rb("boom");
ra("late");
try {
  await rejAll;
  part("rej:ok");
} catch (e) {
  part("rej:err:" + e);
}
let s1, s2;
const sp1 = new Promise(r => { s1 = r; });
const sp2 = new Promise((_, j) => { s2 = j; });
const settled = Promise.allSettled([sp1, 2, sp2]);
s2("no");
s1(1);
part("settled:" + JSON.stringify(await settled));
Object.prototype[1] = 99;
try {
  part("hole:" + (await Promise.all([1, , 3])).join(","));
} finally {
  delete Object.prototype[1];
}
const grow = [1, 2, 3];
grow[0] = { get then() { grow.push(Promise.resolve(4)); return resolve => resolve(1); } };
part("grow:" + (await Promise.all(grow)).join(","));
let pthenCalls = 0;
try {
  Array.prototype.then = function (resolve) { pthenCalls++; resolve("from-proto"); };
  const v = await Promise.all([]);
  part("pthen:" + v + ":" + pthenCalls);
} finally {
  delete Array.prototype.then;
}
const p5 = Promise.resolve(5);
let rgetCount = 0;
const origResolve = Promise.resolve;
const resolveDesc = Object.getOwnPropertyDescriptor(Promise, "resolve");
try {
  Object.defineProperty(Promise, "resolve", {
    get() { rgetCount++; return origResolve; },
    configurable: true
  });
  const v = await Promise.all([p5, 6]);
  part("rget:" + v.join(",") + ":" + rgetCount);
} finally {
  Object.defineProperty(Promise, "resolve", resolveDesc);
}
const p7 = Promise.resolve(7);
const origThen = Promise.prototype.then;
let thenCalls = 0;
try {
  Promise.prototype.then = function (a, b) { thenCalls++; return origThen.call(this, a, b); };
  const v = await Promise.all([p7, 8]);
  part("tpatch:" + v.join(",") + ":" + (thenCalls > 0));
} finally {
  Promise.prototype.then = origThen;
}
const iterProto = Object.getPrototypeOf([][Symbol.iterator]());
const origNext = iterProto.next;
let nextCalls = 0;
try {
  iterProto.next = function () { nextCalls++; return origNext.call(this); };
  const v = await Promise.all([Promise.resolve(9)]);
  part("iter:" + v.join(",") + ":" + nextCalls);
} finally {
  iterProto.next = origNext;
}
return out.join("|");
"#;
    let source = format!(
        "var __res = 'pending'; (async () => {{ {body} }})().then(\
         v => {{ __res = String(v); }}, e => {{ __res = 'ERR:' + e; }}); 0"
    );
    assert_eq!(engine.eval_script(&source).expect("start"), "0");
    let expected = r#"empty:0,0|dup:10,20,3,10|rej:err:boom|settled:[{"status":"fulfilled","value":1},{"status":"fulfilled","value":2},{"status":"rejected","reason":"no"}]|hole:1,99,3|grow:1,2,3,4|pthen:from-proto:1|rget:5,6:1|tpatch:7,8:true|iter:9:2"#;
    assert_eq!(engine.eval_script("__res").expect("res"), expected);
}

#[test]
fn all_settled_fast_path_keeps_entries_rejections_and_microtask_order() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let src = r#"
        var log = [];
        var p1 = Promise.resolve(1), p2 = Promise.reject("no");
        Promise.allSettled([p1, 2, p2, Promise.resolve(3)]).then(v => log.push(JSON.stringify(v)));
        queueMicrotask(() => log.push("micro"));
        var custom = { then(resolve, reject) { log.push("then"); reject("bad"); } };
        Promise.allSettled([custom]).then(v => log.push(v[0].status + ":" + v[0].reason));
        Promise.resolve().then(() => log.push("tick"));
        0;
    "#;
    realm.vm.eval_source(src, host).expect("setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    let log = log.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(log),
        "micro|then|tick|[{\"status\":\"fulfilled\",\"value\":1},{\"status\":\"fulfilled\",\"value\":2},{\"status\":\"rejected\",\"reason\":\"no\"},{\"status\":\"fulfilled\",\"value\":3}]|rejected:bad"
    );
}

#[derive(Default)]
struct QueueingHost {
    declines: bool,
    offered: usize,
}

impl HostHooks<Vm> for QueueingHost {
    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> Option<()> {
        self.offered += 1;
        if self.declines {
            return None;
        }
        vm.push_host_microtask(job);
        Some(())
    }
}

const MIXED_JOBS: &str = "var log = []; const push = n => () => { log.push(n); }; \
    Promise.resolve().then(push(1)).then(push(5)); queueMicrotask(push(2)); \
    (async () => { await 0; log.push(3); await Promise.resolve({ then(r) { log.push(6); r(); } }); \
    log.push(7); })(); Promise.reject().catch(push(4));";

#[test]
fn promise_jobs_are_offered_to_the_host_queue_first() {
    for declines in [false, true] {
        let mut realm = Realm::new().expect("realm");
        let mut host = QueueingHost {
            declines,
            ..QueueingHost::default()
        };
        let vm = &mut realm.vm;
        vm.eval_source(MIXED_JOBS, &mut host).expect("setup");
        assert_eq!(vm.microtasks.len(), if declines { 5 } else { 0 });
        let mut ran = drain_microtasks(vm, &mut host, usize::MAX).expect("drain");
        while let Some(job) = vm.pop_host_microtask() {
            run_job(vm, &mut host, job).expect("job");
            ran += 1;
        }
        assert_eq!(ran, host.offered, "declines: {declines}");
        let log = vm.eval_source("log.join()", &mut host).expect("log");
        let log = log.as_string().expect("string");
        assert_eq!(vm.heap.strings.to_rust_string_lossy(log), "1,2,3,4,5,6,7");
    }
}

#[test]
fn a_job_the_host_could_not_schedule_is_dropped_once() {
    let mut realm = Realm::new().expect("realm");
    let mut host = QueueingHost::default();
    let vm = &mut realm.vm;
    vm.eval_source("queueMicrotask(eval); Promise.resolve().then()", &mut host)
        .expect("setup");
    let [first, second] = [vm.pop_host_microtask(), vm.pop_host_microtask()].map(Option::unwrap);
    vm.push_host_microtask(first);
    vm.drop_last_host_microtask(second);
    assert_eq!(vm.pop_host_microtask(), Some(first));
    vm.drop_last_host_microtask(first);
    assert_eq!(vm.pop_host_microtask(), None);
}

fn drain_with_fuel(source: &str, fuel: u64) -> (Result<usize, JsError>, Engine) {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    vm.reset_fuel(fuel);
    vm.eval_source(source, &mut DefaultHost).expect(source);
    let outcome = drain_microtasks(vm, &mut DefaultHost, usize::MAX);
    (outcome, engine)
}

#[test]
fn promise_jobs_stop_when_the_fuel_is_gone() {
    let endless = "const endless = { [Symbol.iterator]() { \
                   return { next() { return { value: 1, done: false }; } }; } };";
    let sources = [
        "function f() { return Promise.resolve().then(f); } f();",
        "async function f() { for (;;) await 0; } f();",
        "async function f() { for (;;) { try { await 0; } catch {} } } f();",
        "async function f() { await 0; return f(); } f();",
        "const t = { then(resolve) { resolve(t); } }; Promise.resolve(t);",
        "async function* g() { for (;;) yield 1; } (async () => { for await (const x of g()); })();",
        &format!("{endless} Promise.resolve().then(() => Promise.all(endless));"),
        &format!("{endless} Promise.resolve().then(() => Promise.race(endless));"),
    ];
    for source in sources {
        let (outcome, mut engine) = drain_with_fuel(source, 2_000);
        assert_eq!(engine.realm().vm.fuel, 0, "{source}");
        if let Err(error) = outcome {
            assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{source}");
        }
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        engine.realm_mut().vm.microtasks.clear();
        let later = "var later = 0; Promise.resolve(3).then(v => { later = v; });";
        engine.eval_script(later).expect("later");
        assert_eq!(engine.eval_script("later").expect("value"), "3");
    }
}

#[test]
fn a_finite_budget_that_is_large_enough_changes_nothing() {
    let (outcome, engine) = drain_with_fuel(MIXED_JOBS, 1_000);
    let (unlimited, _) = drain_with_fuel(MIXED_JOBS, u64::MAX);
    assert_eq!(outcome.expect("finite"), unlimited.expect("unlimited"));
    assert!(engine.realm().vm.fuel > 900);
}

#[test]
fn promise_keeps_its_own_key_order_and_the_other_constructors() {
    let keys = "[Reflect.ownKeys(Promise), Reflect.ownKeys(Promise.prototype)] \
                .map(keys => keys.map(String).join()).join('|')";
    assert_eq!(
        crate::eval_fresh(keys).expect("keys"),
        "length,name,prototype,resolve,reject,all,allSettled,any,race,withResolvers,try,\
         Symbol(Symbol.species)|constructor,then,catch,finally,Symbol(Symbol.toStringTag)"
    );
    let same = "class P extends Promise {} const own = P.resolve(1), plain = Promise.resolve(2); \
                [P.try(() => own) === own, P.try(() => plain) === plain, \
                 Promise.try(() => plain) === plain].join()";
    assert_eq!(crate::eval_fresh(same).expect("try"), "true,false,true");
    let others = "[Array, String].every(C => C.prototype.constructor === C)";
    assert_eq!(crate::eval_fresh(others).expect("others"), "true");
}

#[test]
fn a_page_that_replaces_promise_does_not_change_async_functions() {
    let source = "var log = []; const Original = Promise; Promise = class { constructor() { \
                  log.push('page'); } static resolve() { log.push('page'); } }; \
                  const p = (async () => { log.push(await 1); return 2; })(); \
                  log.push(p instanceof Original); p.then(v => log.push(v)); \
                  (async function* () { yield 3; })().next().then(r => log.push(r.value));";
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(source).expect("setup");
    assert_eq!(engine.eval_script("log.join()").expect("log"), "true,1,2,3");
}

#[test]
fn inline_async_functions_match_v8_across_returns_throws_finally_and_this() {
    let source = r#"
        var out = "";
        function run() {
          out = "";
          const log = [];
          const add = v => { out += (out ? "|" : "") + String(v); };
          const settle = p => p.then(
            v => String(v),
            e => e && e.name === "SyntaxError" ? e.name : (e && e.message ? e.message : e),
          );
          const obj = { tag: "o", valueOf() { return "o"; } };
          async function empty() {}
          async function retObj(o) { return o && o.a !== undefined ? o.a : o; }
          const inner = Promise.resolve(7);
          async function retProm(p) { return p; }
          async function retThenable(v) { return { then(res) { res(v + 1); } }; }
          async function retThrowThen() {
            return { get then() { throw new Error("bad-then"); } };
          }
          async function syncThrow() { throw "boom"; }
          function helperThrow() { throw "from-helper"; }
          async function callHelperThrow() { return helperThrow(); }
          async function builtinThrow() { return JSON.parse("{"); }
          async function finRetOver() { try { return 1; } finally { return 2; } }
          async function finRetKeep() { try { return 1; } finally { log.push("fin"); } }
          async function finThrowOver() { try { throw 1; } finally { return 2; } }
          async function finRetThrow() { try { return 1; } finally { throw "fin-err"; } }
          async function sloppyThis() {
            return this === globalThis ? "g" : typeof this + ":" + this;
          }
          async function strictThis() {
            "use strict";
            return this === undefined ? "u" : typeof this + ":" + this;
          }
          const bound = retObj.bind(null, 99);
          try { new empty(); } catch (e) { add(e.name); }
          const wrapped = retProm(inner);
          const results = [
            settle(empty()),
            settle(retObj({ a: 1 })),
            settle(wrapped.then(v => (wrapped !== inner) + ":" + v)),
            settle(retThenable(4)),
            settle(retThrowThen()),
            settle(syncThrow()),
            settle(callHelperThrow()),
            settle(builtinThrow()),
            settle(finRetOver()),
            settle(finRetKeep()),
            settle(finThrowOver()),
            settle(finRetThrow()),
            settle(sloppyThis()),
            settle(sloppyThis.call(1)),
            settle(sloppyThis.call(obj)),
            settle(strictThis()),
            settle(bound()),
          ];
          add(log.join());
          Promise.all(results).then(values => { for (const v of values) add(v); });
        }
    "#;
    let expected = "TypeError|fin|undefined|1|true:7|5|bad-then|boom|from-helper|SyntaxError|\
                    2|1|2|fin-err|g|object:1|object:o|u|99";
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(source).expect("setup");
    assert_eq!(engine.eval_script("run(); 0").expect("pass 1"), "0");
    assert_eq!(engine.eval_script("out").expect("out 1"), expected);
    assert_eq!(engine.eval_script("out = ''; 0").expect("reset"), "0");
    assert_eq!(engine.eval_script("run(); 0").expect("pass 2"), "0");
    assert_eq!(engine.eval_script("out").expect("out 2"), expected);

    let mut lazy = Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    let lazy_source = r#"
        async function lazySync(x) { return x + 1; }
        async function lazyWait(x) { return (await x) + 1; }
    "#;
    lazy.eval_script(lazy_source).expect("lazy setup");
    lazy.eval_script(
        "var lazyOut = ''; Promise.all([lazySync(1), lazySync(2), lazyWait(10)]) \
         .then(v => { lazyOut = v.join(','); }); 0",
    )
    .expect("lazy run");
    assert_eq!(lazy.eval_script("lazyOut").expect("lazy out"), "2,3,11");

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source("async function syncLeaf(x) { return x + 1; }", host)
        .expect("sync leaf setup");
    realm.vm.eval_source("syncLeaf(0)", host).expect("warm");
    let before_nested = total(Event::NestedRun);
    let before_slow = total(Event::SlowCall);
    realm
        .vm
        .eval_source("for (let i = 0; i < 50; i++) syncLeaf(i);", host)
        .expect("calls");
    assert_eq!(total(Event::NestedRun) - before_nested, 1);
    assert_eq!(total(Event::SlowCall) - before_slow, 0);
}

#[test]
fn plain_promise_resolve_then_catch_and_handler_fast_paths_match_v8() {
    let source = r#"
        var out = "";
        function run() {
          const orig = Promise.resolve(10);
          class Sub extends Promise {}
          const subRes = Sub.resolve(orig);
          const subThen = subRes.then(v => v + 1);
          const subCatch = Sub.reject("e").catch(e => e + "!");
          const outcome = p => p.then(v => String(v), e => e && e.name ? e.name : String(e));
          const entries = [
            Promise.resolve(),
            Promise.resolve("hi"),
            Promise.resolve({ x: 42 }).then(v => v.x),
            Promise.resolve(orig).then(v => (Promise.resolve(orig) === orig) + ":" + v),
            Promise.resolve({ then(res) { res(5); } }),
            Promise.resolve({ get then() { throw "getter-err"; } }),
            Promise.all([subThen, subCatch]).then(([v]) => [
              subRes instanceof Sub, subThen instanceof Sub, subCatch instanceof Sub, v,
            ].join(":")),
            subCatch,
            Promise.resolve(2).then(function (v) {
              return (this === globalThis ? "g" : "x") + ":" + v;
            }),
            Promise.resolve(3).then(function (v) {
              "use strict";
              return (this === undefined ? "u" : "x") + ":" + v;
            }),
            Promise.resolve(14).then((function (v) { return this.tag + v; }).bind({ tag: "b" })),
            Promise.resolve(5).then(async v => v + 10),
            Promise.resolve(6).then(class C {}),
            Promise.resolve(7).then(() => { throw "h-err"; }),
            Promise.resolve(8).then(123),
            Promise.resolve(9).then(new Proxy(v => v * 3 + 1, {})),
          ];
          Promise.all(entries.map(outcome)).then(values => { out = values.join("|"); });
        }
    "#;
    let expected = "undefined|hi|42|true:10|5|getter-err|true:true:true:11|e!|\
                    g:2|u:3|b14|15|TypeError|h-err|8|28";
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(source).expect("setup");
    engine.eval_script("run(); 0").expect("run");
    assert_eq!(engine.eval_script("out").expect("out"), expected);

    let mutated = r#"
        var out = "";
        function run() {
          const p1 = Promise.resolve(1);
          Object.defineProperty(p1, "constructor", {
            get() {
              out += "own-ctor,";
              return { [Symbol.species]: class extends Promise {} };
            },
          });
          const d1 = p1.then(v => v + 1);
          const p2 = Promise.reject("x");
          p2.then = function (a, b) {
            out += "own-then:";
            return Promise.prototype.then.call(this, a, b);
          };
          const d2 = p2.catch(e => e + "!");
          Promise.all([d1, d2]).then(([v1, v2]) => {
            out += String(d1.constructor.species) + ":" + typeof d2.then + "|" + v1 + "," + v2;
          });
        }
    "#;
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(mutated).expect("mutated setup");
    engine.eval_script("run(); 0").expect("mutated run");
    assert_eq!(
        engine.eval_script("out").expect("mutated out"),
        "own-ctor,own-then:undefined:function|2,x!"
    );
}

#[test]
fn async_fn_nested_await_then_getter_and_async_gen_loops_preserve_state() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var out1 = []; \
             async function inner(x) { \
               const a = await Promise.resolve(x + 1); \
               return a * 2; \
             } \
             async function outer(x) { \
               let acc = x; \
               const thenable = { \
                 get then() { \
                   inner(10).then(v => out1.push('inner:' + v)); \
                   return (resolve) => resolve(acc + 5); \
                 } \
               }; \
               acc = await thenable; \
               try { \
                 await Promise.reject('bad'); \
               } catch (e) { \
                 out1.push('caught:' + e); \
               } \
               const b = await Promise.resolve(acc + 1); \
               return b; \
             } \
             outer(3).then(v => { out1.push('done:' + v); });",
        )
        .expect("setup");
    assert_eq!(
        engine.eval_script("out1.join('|')").expect("out1"),
        "inner:22|caught:bad|done:9"
    );
    engine
        .eval_script(
            "var out2 = []; \
             async function* leaf(prefix) { \
               let n = 0; \
               for (let i = 0; i < 3; i++) { \
                 n += await Promise.resolve(i + 1); \
                 yield prefix + ':' + n; \
               } \
             } \
             async function* wrap() { \
               for await (const v of leaf('a')) yield v; \
               yield* leaf('b'); \
             } \
             (async () => { \
               for await (const x of wrap()) out2.push(x); \
             })();",
        )
        .expect("setup2");
    assert_eq!(
        engine.eval_script("out2.join('|')").expect("out2"),
        "a:1|a:3|a:6|b:1|b:3|b:6"
    );
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn old_promises_keep_young_results_and_reactions_across_gc() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let setup = "var p1, p2, p3, p4, r1, r2, r4, out1, out2, out3, out4; \
        p1 = new Promise(r => { r1 = r; }); \
        p2 = new Promise(r => { r2 = r; }); \
        p4 = new Promise(r => { r4 = r; }); \
        p3 = Promise.resolve({ tag: 'old' });";
    realm.vm.eval_source(setup, host).expect("setup");
    realm.vm.collect_garbage(host);
    let settle = "r1({ tag: 'young' }); r2(42); \
        p1.then(v => { out1 = v.tag; }); \
        p2.then(v => { out2 = v; }); \
        p3.then(v => { out3 = v.tag; }); \
        p4.then(v => { out4 = v.tag; });";
    realm.vm.eval_source(settle, host).expect("settle");
    realm.vm.collect_young(host);
    realm
        .vm
        .eval_source("r4({ tag: 'late' });", host)
        .expect("settle late");
    realm.vm.collect_young(host);
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let value = realm
        .vm
        .eval_source("[out1, out2, out3, out4].join('|')", host)
        .expect("out");
    let text = value.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(text),
        "young|42|old|late"
    );
}

#[test]
fn drain_slot_matches_v8_turn_order_and_multi_reaction_settle() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            var log = [];
            const tick = (n) => {
              if (n > 5) return;
              Promise.resolve().then(() => { log.push("t" + n); tick(n + 1); });
            };
            tick(1);
            Promise.resolve(1)
              .then(() => { log.push("h1"); return Promise.resolve(2); })
              .catch(() => { log.push("no"); })
              .then(v => { log.push("h2:" + v); return { k: 3 }; })
              .then(v => { log.push("h3:" + v.k); });
            let selfP;
            selfP = Promise.resolve().then(() => selfP);
            selfP.catch(e => { log.push("cyc:" + e.name); });
            let resMany;
            const multi = new Promise(r => { resMany = r; });
            multi.then(v => log.push("m1:" + v));
            multi.then(v => log.push("m2:" + v));
            multi.then(v => log.push("m3:" + v));
            resMany("ok");
            0;
            "#,
        )
        .expect("setup");
    assert_eq!(
        engine.eval_script("log.join('|')").expect("log"),
        "t1|h1|m1:ok|m2:ok|m3:ok|t2|cyc:TypeError|t3|t4|t5|h2:2|h3:3"
    );
    assert!(engine.realm().vm.active_job.is_none());
    assert!(engine.realm().vm.heap.promises.accounting_exact());
}

#[test]
fn promise_shortcuts_handle_plain_and_fallback_paths() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "function plainChain(x) { \
             return Promise.resolve(x).then(v => v + 1).catch(e => e); } \
             plainChain(1); 0",
        )
        .expect("warm");
    if !cfg!(feature = "gc_zeal") {
        let before = total(Event::BuiltinCall);
        engine
            .eval_script(
                "for (let i = 0; i < 20; i++) plainChain(i); \
                 Promise.resolve({ a: 1 }).then(v => v.a); 0",
            )
            .expect("calls");
        assert_eq!(total(Event::BuiltinCall) - before, 0);
    }
    engine
        .eval_script(
            r#"
            var out = [];
            const p = Promise.resolve(7);
            out.push(Promise.resolve(p) === p);
            const plain = { a: 1 };
            Promise.resolve(plain).then(v => out.push("plain:" + (v === plain)));
            const thenable = { then(r) { r(9); } };
            Promise.resolve(thenable).then(v => out.push("thenable:" + v));
            let getterRan = 0;
            const withGetter = {
              get then() { getterRan++; return (r) => r(11); }
            };
            Promise.resolve(withGetter).then(v => out.push("getter:" + v + ":" + getterRan));
            class Sub extends Promise {}
            out.push("sub:" + (Promise.resolve.call(Sub, 1) instanceof Sub));
            const ownCtor = Promise.resolve(5);
            ownCtor.constructor = Sub;
            out.push("ownCtor:" + (Promise.resolve(ownCtor) !== ownCtor));
            const subInst = new Sub(r => r(3));
            out.push("subThen:" + (subInst.then(x => x + 1) instanceof Sub));
            let badThis = "";
            try { Promise.prototype.then.call({}, () => {}); } catch (e) {
              badThis = e.name;
            }
            out.push("badThis:" + badThis);
            const origThen = Promise.prototype.then;
            const origCatch = Promise.prototype.catch;
            const calls = [];
            Promise.prototype.then = function(a, b) {
              calls.push(typeof a + ":" + typeof b);
              return origThen.call(this, a, b);
            };
            origCatch.call(Promise.reject("e"), x => "caught:" + x)
              .then(v => out.push(v));
            Promise.prototype.then = origThen;
            out.push("calls:" + calls.join(","));
            Promise.prototype.then.call(Promise.resolve("c"), v => out.push("call:" + v));
            Promise.prototype.then.apply(
              Promise.resolve("a"), [v => out.push("apply:" + v)]);
            Promise.prototype.then.bind(Promise.resolve("b"))(
              v => out.push("bind:" + v));
            0;
            "#,
        )
        .expect("fallback setup");
    assert_eq!(
        engine.eval_script("out.join('|')").expect("out"),
        "true|sub:true|ownCtor:true|subThen:true|badThis:TypeError|\
         calls:undefined:function,function:undefined|plain:true|call:c|apply:a|\
         bind:b|thenable:9|getter:11:1|caught:e"
    );
    engine
        .eval_script(
            r#"
            var seen = [];
            Object.defineProperty(Object.prototype, "then", {
              configurable: true,
              get() { seen.push("get"); return (r) => r("fromProto"); }
            });
            Promise.resolve({}).then(v => seen.push("r:" + v));
            Promise.resolve().then(() => ({})).then(v => seen.push("h:" + v));
            0;
            "#,
        )
        .expect("proto setup");
    assert_eq!(
        engine
            .eval_script("delete Object.prototype.then; seen.join('|')")
            .expect("seen"),
        "get|get|r:fromProto|h:fromProto"
    );
}

#[derive(Default)]
struct GcOnHandleHost {
    handled: usize,
}

impl HostHooks<Vm> for GcOnHandleHost {
    fn on_promise_rejection(&mut self, vm: &mut Vm, _promise: ObjectId, op: RejectionOp) {
        if op == RejectionOp::Handle {
            self.handled += 1;
            vm.collect_garbage(&mut DefaultHost);
        }
    }
}

#[test]
fn drain_slot_gc_in_rejection_handle_and_fuel_step() {
    let mut realm = Realm::new().expect("realm");
    let mut host = GcOnHandleHost::default();
    realm
        .vm
        .eval_source(
            "var rej = Promise.reject({ tag: 'boom' }); var caught = ''; 0",
            &mut host,
        )
        .expect("setup");
    drain_microtasks(&mut realm.vm, &mut host, usize::MAX).expect("drain report");
    realm
        .vm
        .eval_source("rej.catch(e => { caught = e.tag; }); 0", &mut host)
        .expect("catch");
    drain_microtasks(&mut realm.vm, &mut host, usize::MAX).expect("drain catch");
    assert_eq!(host.handled, 1);
    let caught = realm.vm.eval_source("caught", &mut host).expect("caught");
    let caught = caught.as_string().expect("string");
    assert_eq!(realm.vm.heap.strings.to_rust_string_lossy(caught), "boom");

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            r#"
            var ran = [];
            queueMicrotask(() => ran.push('cb'));
            Promise.resolve(1).then(v => ran.push('p' + v));
            Promise.resolve(2).then(v => ran.push('p' + v));
            0
            "#,
            host,
        )
        .expect("fuel setup");
    realm.vm.reset_fuel(2);
    let err = drain_microtasks(&mut realm.vm, host, usize::MAX).expect_err("fuel");
    assert_eq!(err.message, FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(realm.vm.fuel, 0);
    assert!(realm.vm.active_job.is_none());
    realm.vm.reset_fuel(u64::MAX);
    let ran = realm.vm.eval_source("ran.join(',')", host).expect("ran");
    let ran = ran.as_string().expect("string");
    assert_eq!(realm.vm.heap.strings.to_rust_string_lossy(ran), "cb,p1");
}

#[test]
fn the_microtask_queue_has_no_length_limit() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    for _ in 0..262_144 {
        super::jobs::enqueue(
            &mut realm.vm,
            host,
            Job::react(
                crate::heap::Reaction::Handlers {
                    on_fulfilled: None,
                    on_rejected: None,
                    target: crate::heap::ReactionTarget::Nothing,
                },
                Ok(crate::value::Value::UNDEFINED),
            ),
        );
    }
    realm
        .vm
        .eval_source("var ran = 0; queueMicrotask(() => { ran = 1; }); 0", host)
        .expect("queue one more");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain");
    let ran = realm.vm.eval_source("ran", host).expect("ran");
    assert_eq!(ran.as_i32(), Some(1));

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var raced = ''; Promise.race([Promise.resolve('win'), 2]).then(v => { raced = v; });",
        )
        .expect("race");
    assert_eq!(engine.eval_script("raced").expect("raced"), "win");
}

#[test]
fn promise_jobs_never_vanish_when_the_queue_is_long() {
    let (jobs, pending, raced) = if cfg!(feature = "gc_zeal") {
        (300, 100, 200)
    } else {
        (300_000, 100_000, 2_000_000)
    };
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(&format!(
            "var ran = 0; for (let i = 0; i < {jobs}; i++) \
             Promise.resolve(i).then(() => {{ ran++; }});"
        ))
        .expect("long queue");
    assert_eq!(engine.eval_script("ran").expect("ran"), jobs.to_string());
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(&format!(
            "var raced = 0; const p = new Promise(() => {{}}); \
             Promise.all(new Array({pending}).fill(p)); \
             Promise.race(new Array({raced}).fill(1)).then(v => {{ raced = v; }});"
        ))
        .expect("pending and race");
    assert_eq!(engine.eval_script("raced").expect("raced"), "1");
}

#[test]
fn all_settled_plain_and_fallback_results() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            var out = [];
            Promise.allSettled([]).then(v => out.push("empty:" + JSON.stringify(v)));
            Promise.allSettled([Promise.resolve(1), Promise.reject("e"), 3])
              .then(v => out.push("settled:" + JSON.stringify(v)));
            var res, rej;
            var p1 = new Promise(r => { res = r; });
            var p2 = new Promise((_, j) => { rej = j; });
            Promise.allSettled([p1, p2, 9])
              .then(v => out.push("pending:" + JSON.stringify(v)));
            res("ok");
            rej("bad");
            Promise.allSettled([1, 2, 3])
              .then(v => out.push("ints:" + JSON.stringify(v)));
            Promise.allSettled(new Set([Promise.resolve("s")]))
              .then(v => out.push("set:" + JSON.stringify(v)));
            "#,
        )
        .expect("allSettled eval");
    assert_eq!(
        engine.eval_script("out.join('|')").expect("out"),
        concat!(
            r#"empty:[]|"#,
            r#"settled:[{"status":"fulfilled","value":1},{"status":"rejected","reason":"e"},{"status":"fulfilled","value":3}]|"#,
            r#"pending:[{"status":"fulfilled","value":"ok"},{"status":"rejected","reason":"bad"},{"status":"fulfilled","value":9}]|"#,
            r#"ints:[{"status":"fulfilled","value":1},{"status":"fulfilled","value":2},{"status":"fulfilled","value":3}]|"#,
            r#"set:[{"status":"fulfilled","value":"s"}]"#,
        )
    );
}

#[test]
fn solo_await_preserves_interleaved_microtasks_protocol_and_upvalues() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var log = []; const ready = Promise.resolve('p'); \
             async function step(i) { return 's' + i; } \
             (async () => { \
               for (let i = 0; i < 4; i++) { \
                 if (i === 2) { \
                   Promise.resolve().then(() => log.push('then')); \
                   queueMicrotask(() => log.push('qm')); \
                 } \
                 log.push((await ready) + i); \
                 log.push(await step(i)); \
               } \
             })(); 0",
            host,
        )
        .expect("interleaved setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("interleaved drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    let log = log.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(log),
        "p0|s0|p1|s1|then|qm|p2|s2|p3|s3"
    );

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var log = [], readX; const ready = Promise.resolve(1); \
             (async () => { \
               let x = 10; \
               readX = () => x; \
               for (let i = 0; i < 4; i++) { \
                 x += 1; \
                 await ready; \
                 if (i === 1) { \
                   try { await Promise.reject('err'); } \
                   catch (e) { log.push('caught:' + e); } \
                 } else if (i === 2) { \
                   const custom = Promise.resolve(2); \
                   Object.defineProperty(custom, 'constructor', { \
                     get() { log.push('getCtor'); return Promise; } \
                   }); \
                   log.push('custom:' + (await custom)); \
                 } \
               } \
               log.push('x:' + x + ':' + readX()); \
             })(); 0",
            host,
        )
        .expect("upvalue setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("upvalue drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    let log = log.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(log),
        "caught:err|getCtor|custom:2|x:14:14"
    );

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var sum = 0, thenRan = false; const ready = Promise.resolve(1); \
             const origThen = Promise.prototype.then; \
             (async () => { \
               for (let i = 0; i < 4; i++) { \
                 if (i === 1) { \
                   Promise.prototype.then = function (a, b) { \
                     thenRan = true; \
                     return origThen.call(this, a, b); \
                   }; \
                 } \
                 sum += await ready; \
               } \
               await Promise.resolve(0).then(() => {}); \
               Promise.prototype.then = origThen; \
             })(); 0",
            host,
        )
        .expect("patched then setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("patched then drain");
    let sum = realm.vm.eval_source("sum", host).expect("sum");
    assert_eq!(sum.as_i32(), Some(4));
    let then_ran = realm.vm.eval_source("thenRan", host).expect("thenRan");
    assert_eq!(then_ran.as_bool(), Some(true));
    realm.vm.collect_garbage(host);
    assert!(realm.vm.heap.miscounted().is_empty());
}

#[test]
fn solo_await_respects_max_steps_fuel_host_queue_and_nesting() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var sum = 0, done = false; const ready = Promise.resolve(1); \
             (async () => { \
               for (let i = 1; i <= 12; i++) sum += await ready; \
               done = true; \
             })(); 0",
            host,
        )
        .expect("ready chunk setup");
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain1"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(5)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(false)
    );
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain2"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(10)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(false)
    );
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain3"), 2);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(12)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(true)
    );

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var sum = 0, done = false; async function step(i) { return i; } \
             (async () => { \
               for (let i = 1; i <= 12; i++) sum += await step(i); \
               done = true; \
             })(); 0",
            host,
        )
        .expect("handoff chunk setup");
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain1"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(15)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(false)
    );
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain2"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(55)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(false)
    );
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain3"), 2);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(78)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(true)
    );

    let fuel_sources = [
        "const ready = Promise.resolve(1); (async () => { for (;;) await ready; })();",
        "async function step() { return 1; } \
         (async () => { for (;;) await step(); })();",
    ];
    for source in fuel_sources {
        let (outcome, engine) = drain_with_fuel(source, 200);
        let error = outcome.expect_err(source);
        assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{source}");
        assert_eq!(engine.realm().vm.fuel, 0, "{source}");
    }

    for declines in [false, true] {
        let mut realm = Realm::new().expect("realm");
        let mut host = QueueingHost {
            declines,
            ..QueueingHost::default()
        };
        let vm = &mut realm.vm;
        vm.eval_source(
            "var sum = 0; const ready = Promise.resolve(1); \
             async function step(i) { return i + 1; } \
             (async () => { \
               for (let i = 0; i < 5; i++) { \
                 sum += await ready; \
                 sum += await i; \
                 sum += await step(i); \
               } \
             })(); 0",
            &mut host,
        )
        .expect("host queue setup");
        let mut ran = drain_microtasks(vm, &mut host, usize::MAX).expect("host drain");
        while let Some(job) = vm.pop_host_microtask() {
            run_job(vm, &mut host, job).expect("host job");
            ran += 1;
        }
        assert_eq!(ran, 15, "declines: {declines}");
        assert_eq!(host.offered, 15, "declines: {declines}");
        let sum = vm.eval_source("sum", &mut host).expect("sum");
        assert_eq!(sum.as_i32(), Some(30), "declines: {declines}");
    }

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var log = [], release; \
             const gate = new Promise(r => { release = r; }); \
             const ready = Promise.resolve(1); \
             async function inner() { \
               log.push('inner-start'); \
               const v = await gate; \
               log.push('inner-done:' + v); \
               return v + 1; \
             } \
             (async () => { \
               for (let i = 0; i < 3; i++) { \
                 log.push('outer-start:' + i); \
                 if (i === 1) { \
                   log.push('call-inner'); \
                   const v = await inner(); \
                   log.push('outer-inner:' + v); \
                 } else { \
                   const v = await ready; \
                   log.push('outer-ready:' + i + ':' + v); \
                 } \
               } \
               log.push('outer-end'); \
             })(); 0",
            host,
        )
        .expect("nested setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain before gate");
    assert_eq!(realm.vm.await_fast_depth(), 0);
    assert_eq!(realm.vm.await_fast_steps(), 0);
    realm
        .vm
        .eval_source("release(7); 0", host)
        .expect("release gate");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("drain after gate");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    let log = log.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(log),
        "outer-start:0|outer-ready:0:1|outer-start:1|call-inner|inner-start|\
         inner-done:7|outer-inner:8|outer-start:2|outer-ready:2:1|outer-end"
    );
    assert_eq!(realm.vm.await_fast_depth(), 0);
    assert_eq!(realm.vm.await_fast_steps(), 0);
}

#[test]
fn solo_async_throw_handles_catch_finally_upvalues_protocol_and_bailouts() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var log = [], savedCallee = [], readOuter; \
             const failPrim = async (i) => { throw i * 10; }; \
             const failObj = async (i) => { throw { tag: 'o' + i }; }; \
             const failUndef = async () => { throw undefined; }; \
             const failCapture = async (i) => { \
               let local = 'c' + i; \
               savedCallee.push(() => local); \
               throw local; \
             }; \
             const failInnerCatch = async (i) => { \
               try { throw 'in' + i; } catch (e) { return 'ok:' + e; } \
             }; \
             const failInnerFinally = async (i) => { \
               try { throw 'raw' + i; } finally { log.push('fin:' + i); } \
             }; \
             const failFinallyOverride = async (i) => { \
               try { throw 'raw' + i; } finally { return 'ret' + i; } \
             }; \
             (async () => { \
               let outer = 0; \
               readOuter = () => outer; \
               for (let i = 0; i < 4; i++) { \
                 if (i === 2) { \
                   Promise.resolve().then(() => log.push('then')); \
                   queueMicrotask(() => log.push('qm')); \
                 } \
                 let keep = 99; \
                 try { keep = await failPrim(i); } catch (e) { outer += e; log.push('p:' + e + ':' + keep); } \
                 try { await failObj(i); } catch (e) { log.push(e.tag); } \
                 try { await failCapture(i); } catch (e) { log.push(e); } \
                 try { await failPrim(i); } catch { log.push('bare:' + i); } \
               } \
               try { await failUndef(); } catch (e) { log.push('u:' + (e === undefined)); } \
               log.push(await failInnerCatch(1)); \
               try { await failInnerFinally(2); } catch (e) { log.push('if:' + e); } \
               log.push('fo:' + (await failFinallyOverride(3))); \
               let finSaw = false; \
               try { \
                 try { await failPrim(7); } finally { finSaw = true; } \
               } catch (e) { log.push('outerFin:' + finSaw + ':' + e); } \
               const deferred = failPrim(8); \
               try { await deferred; } catch (e) { log.push('def:' + e); } \
               log.push('outer:' + outer + ':' + readOuter()); \
               log.push('cap:' + savedCallee.map(f => f()).join(',')); \
             })(); 0",
            host,
        )
        .expect("solo throw setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("solo throw drain");
    let log = realm.vm.eval_source("log.join('|')", host).expect("log");
    let log = log.as_string().expect("string");
    assert_eq!(
        realm.vm.heap.strings.to_rust_string_lossy(log),
        "p:0:99|o0|c0|bare:0|p:10:99|o1|c1|bare:1|then|qm|\
         p:20:99|o2|c2|bare:2|p:30:99|o3|c3|bare:3|\
         u:true|ok:in1|fin:2|if:raw2|fo:ret3|outerFin:true:70|def:80|\
         outer:60:60|cap:c0,c1,c2,c3"
    );
    realm.vm.collect_garbage(host);
    assert!(realm.vm.heap.miscounted().is_empty());

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var sum = 0, ctorReads = 0; \
             const fail = async (i) => { throw i; }; \
             const origDesc = Object.getOwnPropertyDescriptor(Promise.prototype, 'constructor'); \
             (async () => { \
               for (let i = 1; i <= 4; i++) { \
                 if (i === 3) { \
                   Object.defineProperty(Promise.prototype, 'constructor', { \
                     configurable: true, \
                     get() { ctorReads++; return Promise; } \
                   }); \
                 } \
                 try { await fail(i); } catch (e) { sum += e; } \
               } \
               Object.defineProperty(Promise.prototype, 'constructor', origDesc); \
             })(); 0",
            host,
        )
        .expect("patched ctor setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("patched ctor drain");
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(10)
    );
    assert_eq!(
        realm
            .vm
            .eval_source("ctorReads", host)
            .expect("ctorReads")
            .as_i32(),
        Some(2)
    );
    realm.vm.collect_garbage(host);
    assert!(realm.vm.heap.miscounted().is_empty());
}

#[test]
fn solo_async_throw_respects_max_steps_fuel_host_queue_and_uncaught() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var sum = 0, done = false; \
             async function fail(i) { throw i; } \
             (async () => { \
               for (let i = 1; i <= 12; i++) { \
                 try { await fail(i); } catch (e) { sum += e; } \
               } \
               done = true; \
             })(); 0",
            host,
        )
        .expect("max_steps setup");
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain1"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(10)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(false)
    );
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain2"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(36)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(false)
    );
    assert_eq!(drain_microtasks(&mut realm.vm, host, 5).expect("drain3"), 5);
    assert_eq!(
        realm.vm.eval_source("sum", host).expect("sum").as_i32(),
        Some(78)
    );
    assert_eq!(
        realm.vm.eval_source("done", host).expect("done").as_bool(),
        Some(true)
    );
    assert_eq!(realm.vm.await_fast_depth(), 0);
    assert_eq!(realm.vm.await_fast_steps(), 0);

    let (outcome, engine) = drain_with_fuel(
        "const fail = async () => { throw 1; }; \
         (async () => { for (;;) { try { await fail(); } catch (e) {} } })();",
        200,
    );
    let error = outcome.expect_err("fuel");
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE);
    assert_eq!(engine.realm().vm.fuel, 0);

    for declines in [false, true] {
        let mut realm = Realm::new().expect("realm");
        let mut host = QueueingHost {
            declines,
            ..QueueingHost::default()
        };
        let vm = &mut realm.vm;
        vm.eval_source(
            "var sum = 0; \
             async function fail(i) { throw i + 1; } \
             (async () => { \
               for (let i = 0; i < 5; i++) { \
                 try { await fail(i); } catch (e) { sum += e; } \
               } \
             })(); 0",
            &mut host,
        )
        .expect("host queue setup");
        let mut ran = drain_microtasks(vm, &mut host, usize::MAX).expect("host drain");
        while let Some(job) = vm.pop_host_microtask() {
            run_job(vm, &mut host, job).expect("host job");
            ran += 1;
        }
        assert_eq!(ran, 10, "declines: {declines}");
        assert_eq!(host.offered, 10, "declines: {declines}");
        assert_eq!(
            vm.eval_source("sum", &mut host).expect("sum").as_i32(),
            Some(15),
            "declines: {declines}"
        );
    }

    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .vm
        .eval_source(
            "var got = ''; \
             async function fail() { throw 'escaped'; } \
             async function outer() { await fail(); } \
             outer().catch(e => { got = e; }); 0",
            host,
        )
        .expect("uncaught setup");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("uncaught drain");
    let got = realm.vm.eval_source("got", host).expect("got");
    assert_eq!(
        realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(got.as_string().expect("string")),
        "escaped"
    );
}

#[test]
fn async_pools_and_host_microtasks_stay_unallocated_until_used() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    assert!(realm.vm.async_pools.is_none());
    assert!(realm.vm.host_microtasks.is_none());
    assert_eq!(realm.vm.microtasks.capacity(), 0);
    assert_eq!(realm.vm.await_fast_depth(), 0);
    assert_eq!(realm.vm.await_fast_steps(), 0);
    assert!(realm.vm.pop_host_microtask().is_none());
    assert!(realm.vm.host_microtasks.is_none());

    realm
        .vm
        .eval_source("let s = 0; for (let i = 0; i < 32; i++) s += i; s", host)
        .expect("sync eval");
    assert!(realm.vm.async_pools.is_none());
    assert!(realm.vm.host_microtasks.is_none());
    assert_eq!(realm.vm.microtasks.capacity(), 0);

    realm
        .vm
        .eval_source(
            "var pOut = 0; \
             Promise.resolve(10).then(v => v + 5).finally(() => {}).then(v => { pOut += v; }); \
             new Promise(r => r(3)).then(v => { pOut += v; }); 0",
            host,
        )
        .expect("promise eval");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("promise drain");
    assert_eq!(
        realm.vm.eval_source("pOut", host).expect("pOut").as_i32(),
        Some(18)
    );
    assert!(realm.vm.async_pools.is_none());
    assert!(realm.vm.host_microtasks.is_none());

    realm
        .vm
        .eval_source(
            "var aOut = 0; \
             (async () => { aOut = (await Promise.resolve(20)) + (await 7); })(); 0",
            host,
        )
        .expect("async eval");
    drain_microtasks(&mut realm.vm, host, usize::MAX).expect("async drain");
    assert_eq!(
        realm.vm.eval_source("aOut", host).expect("aOut").as_i32(),
        Some(27)
    );
    assert!(realm.vm.async_pools.is_some());
    assert_eq!(realm.vm.await_fast_depth(), 0);
    assert_eq!(realm.vm.await_fast_steps(), 0);

    let cloned = realm.vm.clone();
    assert!(cloned.async_pools.is_none());
    assert!(cloned.host_microtasks.is_none());

    let mut host_realm = Realm::new().expect("host realm");
    let mut qhost = QueueingHost::default();
    host_realm
        .vm
        .eval_source(
            "var hOut = ''; \
             (() => { const tag = { s: 'kept' }; \
               Promise.resolve(tag).then(o => { hOut = o.s; }); })(); 0",
            &mut qhost,
        )
        .expect("host queue setup");
    assert!(host_realm.vm.host_microtasks.is_some());
    assert!(host_realm.vm.async_pools.is_none());
    let host_clone = host_realm.vm.clone();
    assert!(host_clone.host_microtasks.is_some());
    host_realm.vm.collect_young(&mut qhost);
    host_realm.vm.collect_garbage(&mut qhost);
    while let Some(job) = host_realm.vm.pop_host_microtask() {
        run_job(&mut host_realm.vm, &mut qhost, job).expect("host job");
    }
    let h_out = host_realm.vm.eval_source("hOut", &mut qhost).expect("hOut");
    assert_eq!(
        host_realm
            .vm
            .heap
            .strings
            .to_rust_string_lossy(h_out.as_string().expect("string")),
        "kept"
    );
    assert!(host_realm.vm.heap.miscounted().is_empty());
}
