// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reactions, jobs and suspended frames are roots only through what can still run them.
//! Weak references tell what survived, and arena counts that nothing was left behind.

use alloc::format;
use alloc::string::String;

#[cfg(not(feature = "gc_zeal"))]
use crate::builtins::promise::drain_microtasks;
use crate::error::JsError;
use crate::gc::RootStack;
use crate::heap::PromiseState;
use crate::host::HostHandle;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;
use crate::{DefaultHost, Engine};

fn engine(source: &str) -> Engine {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(source).expect("setup");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine
}

fn eval(engine: &mut Engine, source: &str) -> String {
    engine.eval_script(source).expect(source)
}

const ALIVE: &str = "refs.map(ref => ref.deref() === undefined ? 'gone' : 'kept').join()";

#[test]
fn an_await_that_nobody_can_settle_is_collected() {
    let cases = [
        "(() => { const held = {}, never = new Promise(() => {}); \
         const f = async () => { await never; return held; }; \
         refs = [held, never, f()].map(o => new WeakRef(o)); })();",
        "(() => { const held = {}, thenable = { then() {} }; \
         const f = async () => { await thenable; return held; }; \
         refs = [held, thenable, f()].map(o => new WeakRef(o)); })();",
        "(() => { const held = {}, handler = () => held, never = new Promise(() => {}); \
         refs = [held, handler, never.then(handler)].map(o => new WeakRef(o)); })();",
        "(() => { const held = {}, never = new Promise(() => {}); \
         refs = [held, never, Promise.all([never, held])].map(o => new WeakRef(o)); })();",
        "(() => { const held = {}; const it = (async function* () { \
         await new Promise(() => {}); yield held; })(); \
         refs = [held, it, it.next()].map(o => new WeakRef(o)); })();",
        "(() => { const held = {}, list = [held]; const f = async () => { \
         for (const x of list) { try { await new Promise(() => {}); } finally { x; } } }; \
         refs = [held, list, f()].map(o => new WeakRef(o)); })();",
    ];
    for source in cases {
        let mut engine = engine(&format!("var refs; {source}"));
        assert_eq!(eval(&mut engine, ALIVE), "gone,gone,gone", "{source}");
    }
}

#[test]
fn a_promise_that_can_settle_keeps_its_waiting_frames() {
    let source = "var refs, go, result; (() => { \
        const held = { text: 'held' }, wait = new Promise(resolve => { go = resolve; }); \
        const f = async () => { const v = await wait; return held.text + v; }; \
        f().then(v => { result = v; }); refs = [held, wait].map(o => new WeakRef(o)); })();";
    let mut engine = engine(source);
    assert_eq!(eval(&mut engine, ALIVE), "kept,kept");
    eval(&mut engine, "go('!')");
    assert_eq!(eval(&mut engine, "result"), "held!");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(eval(&mut engine, "refs[0].deref() === undefined"), "true");
}

#[test]
fn a_waiting_frame_forgets_a_captured_value_that_a_closure_replaced() {
    let source = "var ref, replace, go, seen; const make = () => { const o = {}; \
        ref = new WeakRef(o); return o; }; (async () => { let value = make(); \
        replace = () => { value = 'new'; }; await new Promise(resolve => { go = resolve; }); \
        seen = value; })(); replace();";
    let mut engine = engine(source);
    assert_eq!(eval(&mut engine, "ref.deref() === undefined"), "true");
    eval(&mut engine, "go()");
    assert_eq!(eval(&mut engine, "seen"), "new");
}

#[test]
fn queued_jobs_keep_what_they_will_use() {
    let mut engine = Engine::new().expect("engine");
    let source = "var log = []; (() => { const say = text => ({ text }); \
        Promise.resolve(say('value')).then(v => { log.push(v.text); }); \
        Promise.resolve({ then(r) { r(say('thenable')); } }).then(v => { log.push(v.text); }); \
        (async () => { const own = say('frame'); await say('operand'); log.push(own.text); })(); \
        Promise.reject(say('reason')).catch(e => { log.push(e.text); }); })();";
    engine.eval_value(source).expect("setup");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine.eval_script("0").expect("checkpoint");
    assert_eq!(
        eval(&mut engine, "log.join()"),
        "value,frame,reason,thenable"
    );
}

#[test]
fn promise_records_are_freed_with_their_objects() {
    let mut engine = Engine::new().expect("engine");
    let counts = |engine: &mut Engine| {
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        let heap = &engine.realm().vm.heap;
        [
            heap.promises.live_len(),
            heap.native_slots.live_len(),
            heap.generators.live_len(),
        ]
    };
    let before = counts(&mut engine);
    let source = "for (let i = 0; i < 20; i++) { new Promise(r => r(i)).finally(() => {}); \
        Promise.allSettled([i, Promise.reject(i)]); (async () => { await i; })(); \
        (async function* () { yield i; })().next(); Promise.withResolvers(); }";
    eval(&mut engine, source);
    assert_eq!(counts(&mut engine), before);
}

/// An embedder writes its own caches back before a collection, so the check in the job loop
/// has to announce one like the check in a loop of the page does.
#[cfg(not(feature = "gc_zeal"))]
#[derive(Default)]
struct AnnouncedHost {
    announced: u64,
}

#[cfg(not(feature = "gc_zeal"))]
impl HostHooks<Vm> for AnnouncedHost {
    fn before_gc(&mut self, _vm: &mut Vm) {
        self.announced += 1;
    }
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn a_chain_of_jobs_without_a_loop_still_collects() {
    let mut engine = Engine::new().expect("engine");
    let mut host = AnnouncedHost::default();
    let source = "var left = 20000; const step = () => { \
        if (--left > 0) Promise.resolve({ left }).then(step); }; step();";
    engine.eval_value(source).expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let before = (vm.heap.gc_count(), vm.heap.live_bytes());
    drain_microtasks(vm, &mut host, usize::MAX).expect("drain");
    assert!(vm.heap.gc_count() > before.0);
    assert_eq!(vm.heap.gc_count() - before.0, host.announced);
    // Young objects have a mebibyte of their own, and the last job can end just before a
    // collection would be due.
    assert!(vm.heap.live_bytes() < before.1 + 2 * 1024 * 1024);
    assert_eq!(eval(&mut engine, "left"), "0");
}

#[test]
fn inline_fulfilled_promises_keep_young_payloads_alive_without_arena_slots() {
    let mut engine = Engine::new().expect("engine");
    let before = engine.realm().vm.heap.promises.live_len();
    engine
        .eval_value(
            "var p1 = Promise.resolve({ tag: 'a' + 1 }); var p2 = Promise.resolve('s' + 2); p2.extra = { k: 9 };",
        )
        .expect("setup");
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let (p1, p2) = {
        let vm = &mut engine.realm_mut().vm;
        let p1_atom = vm.intern("p1");
        let p1 = vm.global_binding(p1_atom).expect("p1").value;
        let p2_atom = vm.intern("p2");
        let p2 = vm.global_binding(p2_atom).expect("p2").value;
        (p1, p2)
    };
    let vm = &engine.realm().vm;
    assert!(matches!(
        vm.promise_state(p1),
        Some((PromiseState::Fulfilled, _))
    ));
    assert!(matches!(
        vm.promise_state(p2),
        Some((PromiseState::Fulfilled, _))
    ));
    eval(
        &mut engine,
        "var seen = ''; Promise.all([p1, p2]).then(([a, b]) => { seen = a.tag + '|' + b + '|' + p2.extra.k; });",
    );
    assert_eq!(eval(&mut engine, "seen"), "a1|s2|9");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn inline_pending_promises_skip_arena_slots_and_survive_gc() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        "var go, out = '', finalVal = 0; var gate = new Promise(r => { go = r; }); 0",
    );
    let before = engine.realm().vm.heap.promises.live_len();
    eval(
        &mut engine,
        "var p1 = gate.then(v => ({ a: v.x + 1 })); p1.extra = { tag: 'ok' }; \
         var p2 = p1.then(); Object.freeze(p2); var p3 = p2.catch(e => e); \
         var p4 = p3.then(v => { out = v.a + ':' + p1.extra.tag; return v.a * 2; }); 0",
    );
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    eval(&mut engine, "p4.then(v => { finalVal = v; }); 0");
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    let p1 = {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern("p1");
        vm.global_binding(atom).expect("p1").value
    };
    let vm = &engine.realm().vm;
    assert_eq!(
        vm.promise_state(p1),
        Some((PromiseState::Pending, Value::UNDEFINED))
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    eval(&mut engine, "go({ x: 41 }); 0");
    assert_eq!(eval(&mut engine, "out + '|' + finalVal"), "42:ok|84");
    let vm = &engine.realm().vm;
    assert!(matches!(
        vm.promise_state(p1),
        Some((PromiseState::Fulfilled, _))
    ));
    assert_eq!(vm.heap.promises.live_len(), before);
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn inline_finally_and_pooled_async_records_survive_gc() {
    let mut engine = Engine::new().expect("engine");
    let before = engine.realm().vm.heap.promises.live_len();
    eval(
        &mut engine,
        "var ran = 0, got = '', go; \
         (() => { const hold = { tag: 'keep' }; \
           var gate = new Promise(r => { go = r; }); \
           var derived = gate.finally(() => { ran++; return hold.tag; }); \
           derived.then(v => { got = v; }); })(); 0",
    );
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    eval(&mut engine, "go(42); 0");
    assert_eq!(eval(&mut engine, "ran + ':' + got"), "1:42");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());

    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("gc");
    let value = vm.register_native(atom, gc_now);
    vm.declare_global(atom, value, true);
    eval(
        &mut engine,
        "var s = 0, out = 0; async function b(i) { if (i % 10 === 0) gc(); return i; } \
         (async () => { for (let i = 0; i < 40; i++) s += await b(i); out = s; })(); 0",
    );
    assert_eq!(eval(&mut engine, "out"), "780");
    assert!(engine.realm().vm.heap.generators.accounting_exact());
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn inline_pending_promises_spill_cleanly_on_fanout_complex_reject_and_thenable() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        "var log = [], go1, go2, go3, go4, go5; \
         var g1 = new Promise(r => { go1 = r; }); \
         var g2 = new Promise(r => { go2 = r; }); \
         var g3 = new Promise(r => { go3 = r; }); \
         var g4 = new Promise(r => { go4 = r; }); \
         var g5 = new Promise(r => { go5 = r; }); \
         var fan = g1.then(v => v + 1); \
         var dual = g2.then(); \
         var rejChain = g3.then(v => { throw v; }); \
         var th = g4.then(() => ({ then(resolve) { resolve('t'); } })); \
         var lateRej = g5.then(v => { throw v; }); 0",
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    eval(
        &mut engine,
        "fan.then(v => log.push('a:' + v)); \
         rejChain.catch(e => log.push('caught:' + e)); \
         th.then(v => log.push('thenable:' + v)); \
         dual.then(v => log.push('ok:' + v), e => log.push('err:' + e)); 0",
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    eval(&mut engine, "fan.then(v => log.push('b:' + v)); 0");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    eval(
        &mut engine,
        "go1(10); go2(20); go3('boom'); go4(); go5('late'); \
         var cyc; cyc = Promise.resolve().then(() => cyc); \
         cyc.catch(e => log.push('cycle:' + e.name)); 0",
    );
    eval(&mut engine, "lateRej.catch(e => log.push('late:' + e)); 0");
    assert_eq!(
        eval(&mut engine, "log.join('|')"),
        "a:11|b:11|ok:20|caught:boom|cycle:TypeError|thenable:t|late:late"
    );
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn shortcut_then_and_drain_slot_keep_inline_pending_promises_without_arena_slots() {
    let mut engine = Engine::new().expect("engine");
    eval(
        &mut engine,
        "function attach(p, fn) { return p.then(fn); } \
         function attachCatch(p, fn) { return p.catch(fn); } \
         attach(Promise.resolve(0), v => v); \
         attachCatch(Promise.resolve(0), e => e); \
         var go, out1 = '', out2 = 0; \
         var gate = new Promise(r => { go = r; }); 0",
    );
    let before = engine.realm().vm.heap.promises.live_len();
    eval(
        &mut engine,
        "var p1 = attach(gate, v => ({ tag: v.k + '!' })); \
         var p2 = attachCatch(p1, e => e); 0",
    );
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    eval(
        &mut engine,
        "var p3 = attach(p2, v => { out1 = v.tag; return 99; }); \
         attach(p3, n => { out2 = n; }); 0",
    );
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    eval(&mut engine, "go({ k: 'ok' }); 0");
    assert_eq!(eval(&mut engine, "out1 + '|' + out2"), "ok!|99");
    assert_eq!(engine.realm().vm.heap.promises.live_len(), before);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

fn gc_now(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

#[test]
fn active_job_roots_its_objects_across_collection_inside_job() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("gc");
    let value = vm.register_native(atom, gc_now);
    vm.declare_global(atom, value, true);
    eval(
        &mut engine,
        "var out = []; \
         (() => { \
           Promise.resolve({ tag: 'a' + 1 }) \
             .then(v => { gc(); return { tag: v.tag + ':b' }; }) \
             .then(v => { out.push(v.tag); }); \
           Promise.resolve({ \
             tag: 't' + 2, \
             then(resolve) { gc(); resolve({ tag: this.tag + ':c' }); } \
           }).then(v => { out.push(v.tag); }); \
           (async () => { \
             const obj = await Promise.resolve({ tag: 'w' + 3 }); \
             gc(); \
             return { tag: obj.tag + ':d' }; \
           })().then(v => { out.push(v.tag); }); \
         })();",
    );
    assert_eq!(eval(&mut engine, "out.join('|')"), "a1:b|t2:c|w3:d");
    assert!(engine.realm().vm.active_job.is_none());
}

#[test]
fn waiting_reactions_and_requests_count_as_live_bytes() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var pending = new Promise(() => {}), noop = () => {}; \
        var requests = (async function* () { await pending; })(); requests.next(); 0";
    eval(&mut engine, setup);
    let buffers = |engine: &Engine| {
        let heap = &engine.realm().vm.heap;
        assert!(heap.promises.accounting_exact());
        assert!(heap.generators.accounting_exact());
        heap.promises.buffer_bytes() + heap.generators.buffer_bytes()
    };
    for (source, least) in [
        (
            "for (let i = 0; i < 100; i++) pending.then(noop); 0",
            100 * 20,
        ),
        ("for (let i = 0; i < 100; i++) requests.next(); 0", 100 * 16),
    ] {
        let before = buffers(&engine);
        eval(&mut engine, source);
        let added = buffers(&engine) - before;
        assert!(added >= least, "{source}: {added}");
    }
    eval(&mut engine, "pending = requests = null; 0");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(buffers(&engine), 0);
}

/// The cycle collector of an embedder follows the same edges. A host object that only a
/// suspended frame captures must be visible to it, or it would drop a live handle.
#[test]
fn host_objects_in_a_suspended_frame_are_in_the_gray_graph() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let node = vm.alloc_host_object(HostHandle::new(9), false);
    let atom = vm.atoms.intern("node");
    vm.declare_global(atom, node, true);
    let source = "var pin = new Promise(() => {}); (async () => { const own = node; \
        const read = () => own; await pin; read(); })(); node = null; pin";
    let pin = engine.eval_value(source).expect("setup");
    engine.realm_mut().vm.native_objects.push(pin);
    engine.eval_value("pin = null").expect("unpin");
    // Bootstrap leaves some roots behind, and whatever they reach counts as strongly held.
    // The question here is only what the pinned promise reaches.
    let heap = &mut engine.realm_mut().vm.heap;
    heap.roots = RootStack::new();
    let graph = heap.export_gray_graph(&[pin.as_object().expect("promise")]);
    assert_eq!(graph.owned.concat(), [9]);
}
