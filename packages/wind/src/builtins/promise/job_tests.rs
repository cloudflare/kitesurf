// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a promise operation costs, counted instead of timed, and who runs the jobs.
//! Budgets are here too, because a chain of jobs is a loop without a back edge.

use crate::builtins::promise::{Job, drain_microtasks, run_job};
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::realm::Realm;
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
    let setup = "const done = Promise.resolve(1), f = v => v, start = () => {}; \
                 async function leaf() { return 1; } async function waits() { await 1; }";
    let rows = [
        ("await done;", cost(0, 0, 0, 1)),
        ("await i;", cost(0, 0, 0, 1)),
        ("done.then(f);", cost(0, 0, 1, 1)),
        ("done.catch(f);", cost(0, 0, 1, 1)),
        ("await done.then(f);", cost(0, 0, 1, 2)),
        ("Promise.resolve(i);", cost(0, 0, 1, 0)),
        ("new Promise(start);", cost(0, 2, 3, 0)),
        ("leaf();", cost(0, 0, 1, 0)),
        ("await leaf();", cost(0, 0, 1, 1)),
        ("waits();", cost(0, 0, 2, 1)),
        ("await waits();", cost(0, 0, 2, 2)),
    ];
    for (body, expected) in rows {
        assert_eq!(cost_per_pass(setup, body), expected, "{body}");
    }
}

/// A combinator only needs the pair of its result and a record. The functions for the elements
/// appear when a `then` of the page gets to see them.
#[test]
fn combinators_create_no_functions_that_nobody_can_see() {
    let setup = "const done = Promise.resolve(1), no = Promise.reject(1), \
                 own = Promise.resolve(1); own.then = own.then; no.catch(() => {});";
    for (body, expected) in [
        ("Promise.all([done, i, done]);", 1),
        ("Promise.allSettled([done, no, i]);", 1),
        ("Promise.any([no, done]);", 1),
        ("Promise.race([done, i]);", 0),
        ("Promise.all([own, done]);", 4),
        ("Promise.allSettled([own, done]);", 3),
        ("Promise.any([own, done]);", 4),
        ("Promise.race([own, done]);", 2),
    ] {
        assert_eq!(cost_per_pass(setup, body).functions, expected, "{body}");
    }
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
