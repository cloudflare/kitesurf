// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Young collections between the steps of code that waits: promises, queued jobs, suspended
//! frames, bindings that instructions remember, and functions that are not compiled yet.

use alloc::format;

use super::young_tests::{ZEAL, engine, run, young_from_outside};
use crate::{DefaultHost, Engine};
use crate::builtins::promise::{Job, drain_microtasks, run_job};
use crate::host::HostHooks;
use crate::vm::Vm;

/// A function that alone holds a young value until it runs.
/// `$` stands for the value.
const KEEP: &str = "((kept) => () => { seen.push(read(kept)) })($)";

/// The gc_zeal build collects for each of the many objects here, so one source is enough there.
/// It makes young and old values in every order anyway.
fn sources() -> &'static [&'static str] {
    if ZEAL {
        &["link()"]
    } else {
        &["make()", "link()"]
    }
}

fn age(engine: &mut Engine) {
    for _ in 0..2 {
        run(engine, "young(); churn()");
    }
}

/// Makes what `setup` creates old, lets `write` give it something young, and runs `finish` after
/// two young collections. That has to add one 7 to `seen`.
fn assert_seen(setup: &str, write: &str, finish: &str) {
    for &source in sources() {
        let mut engine = engine();
        run(&mut engine, &format!("var seen = []; {setup}; full(); 0"));
        let write = write.replace("KEEP", KEEP).replace('$', source);
        run(&mut engine, &format!("{write}; 0"));
        age(&mut engine);
        run(&mut engine, &format!("{finish}; 0"));
        assert_eq!(run(&mut engine, "seen.join()"), "7", "{setup}; {write}");
    }
}

#[test]
fn an_old_promise_keeps_young_reactions_of_every_kind() {
    let gate = "var settle, gate = new Promise((resolve) => { settle = resolve })";
    for reaction in [
        "gate.then(KEEP)",
        "gate.then((v) => v).then(KEEP)",
        "class P extends Promise {} gate.constructor = { [Symbol.species]: P };
         gate.then((v) => v).then(KEEP)",
        "new Promise((resolve) => resolve(gate)).then(KEEP)",
        "gate.finally(KEEP)",
        "Promise.race([gate]).then(KEEP)",
        "Promise.all([gate, $]).then(([, kept]) => { seen.push(read(kept)) })",
        "Promise.allSettled([gate, $]).then(([, kept]) => { seen.push(read(kept.value)) })",
        "Promise.any([gate.then(() => { throw 0 }), new Promise((_, reject) => reject($))])
             .catch((error) => { seen.push(read(error.errors[1])) })",
        "(async () => { const kept = $; await gate; seen.push(read(kept)) })()",
        "(async () => { let kept; const get = () => kept; kept = $; await gate;
             seen.push(read(get())) })()",
        "(async function* () { const kept = $; await gate; seen.push(read(kept)) })().next()",
    ] {
        assert_seen(gate, reaction, "settle(1)");
    }
}

#[test]
fn old_records_of_promises_keep_young_values() {
    let gate =
        "var settle, gate = new Promise((resolve, reject) => { settle = [resolve, reject] })";
    let add = "(kept) => { seen.push(read(kept)) }";
    assert_seen(gate, "settle[0]($)", &format!("gate.then({add})"));
    let handled = format!("{gate}; gate.catch(() => {{}})");
    assert_seen(&handled, "settle[1]($)", &format!("gate.catch({add})"));
    let wait = "var settle = []; const wait = () => new Promise((resolve) => settle.push(resolve))";
    let all = format!("{wait}; Promise.all([wait(), wait()]).then(([kept]) => ({add})(kept))");
    assert_seen(&all, "settle[0]($)", "settle[1](1)");
    let settled =
        format!("{wait}; Promise.allSettled([wait(), wait()]).then(([e]) => ({add})(e.value))");
    assert_seen(&settled, "settle[0]($)", "settle[1](1)");
    // The executor that a foreign constructor gets is old here before it is called.
    // Nothing else holds the functions that it stores.
    let foreign = "function Foreign(executor) {
        full(); executor(KEEP, () => {}); young(); churn(); young(); churn() }";
    assert_seen(
        "",
        &format!("{foreign} Promise.resolve.call(Foreign, 1)"),
        "",
    );
}

#[test]
fn an_old_async_generator_keeps_young_requests() {
    let waiting = |body: &str| {
        format!(
            "var open, it = (async function* () {{
                 await new Promise((resolve) => {{ open = resolve }}); {body} }})();
             it.next()"
        )
    };
    let two = "yield 1; yield 2";
    let caught = "try { yield 1 } catch (kept) { seen.push(read(kept)) }";
    for (body, call) in [
        ("seen.push(read(yield))", "it.next($)"),
        (two, "it.next().then(KEEP)"),
        (
            two,
            "it.return($).then((result) => { seen.push(read(result.value)) })",
        ),
        (caught, "it.throw($)"),
    ] {
        assert_seen(&waiting(body), call, "open()");
    }
    let locals = "var it = (async function* () { const kept = yield; const get = () => kept; yield;
        seen.push(read(get())) })(); it.next()";
    assert_seen(locals, "it.next($)", "it.next()");
}

/// A function keeps one record for all its waits. The record gets old in the first of them, and
/// has to hold young registers and variables again in each of the others.
#[test]
fn a_function_that_waits_several_times_keeps_old_and_young_values() {
    let script = "var seen = [], open;
        const gate = () => new Promise((resolve, reject) => { open = [resolve, reject] });
        const steps = async (first) => {
            const all = []; let last = first; const get = () => last;
            for (let i = 0; i < 4; i++) {
                const own = $; all.push(own); last = own;
                let sent; try { sent = await gate() } catch (reason) { sent = reason }
                seen.push([first, own, get(), sent, ...all].map(read).join(''));
            }
            return $;
        };
        (async () => {
            const kept = $, result = await steps($);
            seen.push([kept, result].map(read).join(''));
        })(); 0";
    let kinds = ["young()", "full()", "full(); young()", "young(); full()"];
    for &source in sources() {
        for first in 0..kinds.len() {
            let mut engine = engine();
            run(&mut engine, &script.replace('$', source));
            for step in 0..4 {
                let collect = kinds[(first + step) % kinds.len()];
                run(
                    &mut engine,
                    &format!("{collect}; churn(); young(); churn(); 0"),
                );
                // Every other wait ends with an error.
                // The frame then goes on in the `catch`.
                run(&mut engine, &format!("open[{}]({source}); 0", step % 2));
            }
            let expected = "77777,777777,7777777,77777777,77";
            assert_eq!(
                run(&mut engine, "seen.join()"),
                expected,
                "{source} {first}"
            );
        }
    }
}

/// An embedder can have its own queue. The jobs in it are kept by the VM as well.
struct Queueing {
    accepts: bool,
}

impl HostHooks<Vm> for Queueing {
    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> Option<()> {
        self.accepts.then(|| vm.push_host_microtask(job))
    }
}

fn run_next(vm: &mut Vm, host: &mut Queueing) -> bool {
    if !host.accepts {
        return drain_microtasks(vm, host, 1).expect("job") > 0;
    }
    let job = vm.pop_host_microtask();
    job.is_some_and(|job| run_job(vm, host, job).is_ok())
}

#[test]
fn queued_jobs_keep_young_values_from_one_collection_to_the_next() {
    let jobs = "var seen = []; const add = (kept) => { seen.push(read(kept)) };
        Promise.resolve($).then(add); Promise.reject($).catch(add);
        Promise.resolve({ then(resolve) { resolve($) } }).then(add);
        queueMicrotask(((kept) => () => add(kept))($));
        (async () => { const kept = $; await 1; add(kept); add(await $) })(); 0";
    for &source in sources() {
        for accepts in [false, true] {
            let mut engine = engine();
            let host = &mut Queueing { accepts };
            let vm = &mut engine.realm_mut().vm;
            vm.eval_source(&jobs.replace('$', source), host)
                .expect("jobs");
            loop {
                vm.collect_young(host);
                vm.eval_source("churn()", host).expect("churn");
                if !run_next(vm, host) {
                    break;
                }
            }
            let seen = run(&mut engine, "seen.join()");
            assert_eq!(seen, "7,7,7,7,7,7", "{source} {accepts}");
        }
    }
}

#[test]
fn global_bindings_and_their_properties_keep_young_values() {
    for &source in sources() {
        let mut engine = engine();
        run(
            &mut engine,
            "var shared = 1; let own = 1; loose = 1;
             const set = (v) => { shared = loose = v }, setOwn = (v) => { own = v };
             for (let i = 0; i < 9; i++) { set(i); setOwn(i) } full(); 0",
        );
        run(&mut engine, &format!("set({source}); setOwn({source}); 0"));
        age(&mut engine);
        let values = "[shared, globalThis.shared, loose, own].map(read).join()";
        assert_eq!(run(&mut engine, values), "7,7,7,7");
        let in_a_loop = format!(
            "for (let i = 0; i < 40; i++) {{ shared = loose = {source}; own = {source};
                 if (i % 8 === 0) {{ young(); churn() }} }} {values}"
        );
        assert_eq!(run(&mut engine, &in_a_loop), "7,7,7,7");
        // The instructions in `set` still hold the slot of the deleted binding.
        // The new one takes that slot over.
        run(&mut engine, "delete globalThis.loose; loose = 2; full(); 0");
        run(&mut engine, &format!("set({source}); 0"));
        age(&mut engine);
        assert_eq!(run(&mut engine, values), "7,7,7,7");
    }
}

/// The function is compiled when it is first called. Everything around it is old by then, and
/// its constants are the only young things that its code refers to.
#[test]
fn a_function_that_is_compiled_late_keeps_its_constants() {
    let setup = r"const tag = (parts) => parts;
        const outer = (() => {
            const word = ['wo', 'rd'].join(''), limit = 40, kept = link();
            return (added) => ({
                inner: () => [`of ${word}`, 'a constant', limit + 2, 98765432109876543210n,
                    /a+b/gi.source, read(kept), read(added), tag`one\n${limit}two`.raw.join('-')]
                    .join('|'),
                parts: () => tag`x${limit}y`,
            });
        })();
        full(); full(); 0";
    let expected = r"of word|a constant|42|98765432109876543210|a+b|7|7|one\n-two";
    for lazy in [false, true] {
        let mut engine = engine();
        if lazy {
            engine.realm_mut().vm.enable_lazy_compilation_forced();
        }
        run(&mut engine, setup);
        run(&mut engine, "var made = outer(make()), parts; 0");
        age(&mut engine);
        assert_eq!(run(&mut engine, "made.inner()"), expected, "{lazy}");
        run(&mut engine, "parts = made.parts(); 0");
        young_from_outside(&mut engine);
        age(&mut engine);
        let again = "[made.parts() === parts, parts.join(''), made.inner()].join('|')";
        let expected = format!("true|xy|{expected}");
        assert_eq!(run(&mut engine, again), expected, "{lazy}");
        run(&mut engine, "full(); churn()");
        assert_eq!(run(&mut engine, again), expected, "{lazy}");
        let (_, compiled, _) = engine.realm().vm.lazy_run_stats();
        assert!(compiled >= 3 || !lazy, "{compiled}");
    }
}

/// A script of some megabytes has more constants than anything else that a young collection
/// starts from, so reading all of them each time would make up most of its cost.
#[test]
fn a_young_collection_reads_constants_only_once() {
    let mut engine = engine();
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let new_constants = |engine: &Engine| {
        let mut count = 0;
        let chunks = &engine.realm().vm.chunks;
        chunks.visit_new_constants(&mut |value| count += usize::from(value.is_gc_managed()));
        count
    };
    let source = "const tag = (parts) => parts.raw;
        const late = () => ['a first constant', 'a second one'].join(), text = () => tag`one`; 0";
    run(&mut engine, source);
    young_from_outside(&mut engine);
    assert_eq!(new_constants(&engine), 0);
    assert_eq!(run(&mut engine, "late()"), "a first constant,a second one");
    assert_eq!(new_constants(&engine), 2);
    young_from_outside(&mut engine);
    assert_eq!(new_constants(&engine), 0);
    // The first call stores the object that a template literal passes to its tag among the
    // constants, next to the text that it is made of.
    let same = "text() === text()";
    assert_eq!(run(&mut engine, same), "true");
    assert!(new_constants(&engine) > 1);
    young_from_outside(&mut engine);
    assert_eq!(new_constants(&engine), 0);
    assert_eq!(run(&mut engine, same), "true");
    assert_eq!(new_constants(&engine), 0);
}

/// Code that only chains jobs has no loop that would check for a due collection. The queue does
/// that instead, and it has to choose the cheap kind, which leaves dead old objects alone.
#[test]
fn a_chain_of_jobs_only_collects_young_objects() {
    let mut engine = engine();
    run(
        &mut engine,
        "var left = 0; const step = () => { if (--left > 0) Promise.resolve({ left }).then(step) }; 0",
    );
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut DefaultHost);
    while vm.heap.wants_full_collection() {
        vm.collect_garbage(&mut DefaultHost);
    }
    let setup =
        "var holder = { old: {} }, ref = new WeakRef(holder.old); full(); holder.old = null; 0";
    run(&mut engine, setup);
    let vm = &mut engine.realm_mut().vm;
    let before = vm.heap.gc_count();
    // The gc_zeal build collects everything all the time, so only the result counts there.
    // Elsewhere these jobs leave several megabytes behind.
    let count = if ZEAL { 40 } else { 80_000 };
    let start = format!("left = {count}; step(); 0");
    vm.eval_source(&start, &mut DefaultHost).expect("start");
    drain_microtasks(vm, &mut DefaultHost, usize::MAX).expect("drain");
    assert!(vm.heap.gc_count() > before + 1);
    assert_eq!(run(&mut engine, "left"), "0");
    let is_gone = "ref.deref() === undefined";
    assert!(run(&mut engine, is_gone) == "false" || ZEAL);
    run(&mut engine, "full(); 0");
    assert_eq!(run(&mut engine, is_gone), "true");
}
