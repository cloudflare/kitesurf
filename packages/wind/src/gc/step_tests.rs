// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Programs that change objects while a full collection has read some of them. Every end of such a
//! collection is also compared with a complete marking, see `step_check`.

use super::steps::{MARK_STEP, Progress, advance, finish, next_round, start};
use super::young_tests::{ZEAL, engine as plain_engine, run};
use super::{GcStats, collect, collect_young};
use crate::DefaultHost;
use crate::Engine;
use crate::counters::{Event, take};
use crate::error::JsError;
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, NoopHostHooks};
use crate::value::{ObjectId, Value};
use crate::vm::{NativeFnPtr, Vm};

type Host<'a> = &'a mut dyn HostHooks<Vm>;
type R = Result<Value, JsError>;

fn begin(vm: &mut Vm, _host: Host<'_>, _this: Value, _args: &[Value]) -> R {
    let limit = vm.heap.live_bytes() * 2;
    vm.start_marking(limit);
    Ok(Value::UNDEFINED)
}

/// Follows the given number of references or sweeps as much, and returns whether the collection
/// still goes on. It does nothing when none is under way.
fn step(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R {
    let count = args.first().and_then(|count| count.as_i32()).unwrap_or(1);
    let count = count.max(1) as usize;
    if vm.heap.is_sweeping() {
        vm.heap.sweep_pieces(count);
    } else if vm.heap.marking.is_some() {
        vm.mark_some(host, count);
    }
    let goes_on = vm.heap.marking.is_some() || vm.heap.is_sweeping();
    Ok(if goes_on { Value::TRUE } else { Value::FALSE })
}

fn end(vm: &mut Vm, host: Host<'_>, _this: Value, _args: &[Value]) -> R {
    if vm.heap.marking.is_some() {
        vm.mark_some(host, usize::MAX);
    }
    assert!(vm.heap.marking.is_none());
    Ok(Value::UNDEFINED)
}

fn followed(vm: &mut Vm, _host: Host<'_>, _this: Value, _args: &[Value]) -> R {
    let marking = vm.heap.marking.as_ref();
    let count = marking.map_or(0, |marking| marking.followed());
    Ok(Value::from_i32(count as i32))
}

/// `places` returns all kinds of places that can hold one value, each as a function that puts one
/// there and one that reads it. `almost` stops `left` references before the end of marking.
const HELPERS: &str = "
    const give = (v) => v;
    class Hidden { #v = null; put(v) { this.#v = v } get() { return this.#v } }
    const places = () => {
        const plain = { v: null }, table = { w: 0, v: null }, list = [null], sparse = [];
        const wide = { a: 0, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7, i: 8, v: null };
        const map = new Map(), set = new Set(), key = {}, weak = new WeakMap([[key, null]]);
        const child = {}, hidden = new Hidden();
        let variable = null, bound = give.bind(null, null);
        const generator = (function* () { let v = null;
            for (;;) { const next = yield v; if (next !== undefined) v = next } })();
        generator.next(); delete table.w; sparse[4e9] = null;
        return [
            [(v) => { plain.v = v }, () => plain.v],
            [(v) => { wide.v = v }, () => wide.v],
            [(v) => { table.v = v }, () => table.v],
            [(v) => { list[0] = v }, () => list[0]],
            [(v) => { list.length = 1; list.push(0, v) }, () => list[2]],
            [(v) => { sparse[4e9] = v }, () => sparse[4e9]],
            [(v) => { variable = v }, () => variable],
            [(v) => { map.clear(); map.set('v', v) }, () => map.get('v')],
            [(v) => { set.clear(); set.add(v) }, () => [...set][0]],
            [(v) => { weak.set(key, v) }, () => weak.get(key)],
            [(v) => { Object.setPrototypeOf(child, { v }) }, () => child.v],
            [(v) => { bound = give.bind(null, v) }, () => bound()],
            [(v) => { hidden.put(v) }, () => hidden.get()],
            [(v) => { generator.next(v) }, () => generator.next().value],
            [(v) => { plain.later = { v } }, () => plain.later && plain.later.v],
        ];
    };
    const almost = (left) => {
        begin(); step(1e9); const all = followed(); begin(); step(Math.max(1, all - left)) };
    0";

fn engine() -> Engine {
    let mut engine = plain_engine();
    let vm = &mut engine.realm_mut().vm;
    let natives: [(&str, NativeFnPtr); 4] = [
        ("begin", begin),
        ("step", step),
        ("end", end),
        ("followed", followed),
    ];
    for (name, function) in natives {
        let atom = vm.intern(name);
        let value = vm.register_native(atom, function);
        vm.declare_global(atom, value, true);
    }
    run(&mut engine, HELPERS);
    engine
}

/// Marking stops at many of the last references, where it reads the variables of functions. Then
/// each place hands its value to its neighbour, so values move from unread places to read ones.
#[test]
fn a_value_survives_moving_between_places_at_any_time() {
    let source = "{
        const rotate = (order) => { let carried = order.at(-1)[1]();
            for (const [put, get] of order) { const own = get(); put(carried); carried = own } };
        const bad = [];
        for (let left = 0; left < 600; left += STRIDE) {
            const order = places(); if (left / STRIDE % 2) order.reverse();
            order.forEach(([put], id) => put({ id, text: 'text' + id, inner: [{ id }] }));
            almost(left); rotate(order); step(5); end(); churn();
            order.forEach(([, get], at) => {
                const { id, text, inner } = get(), expected = (at || order.length) - 1;
                if (id !== expected || text !== 'text' + id || inner[0].id !== id)
                    bad.push([left, at, id]);
            });
        }
        bad.join(';')
    }";
    let stride = if ZEAL { "75" } else { "5" };
    let source = source.replace("STRIDE", stride);
    assert_eq!(run(&mut engine(), &source), "");
}

#[test]
fn random_programs_match_a_model_while_collections_go_on() {
    let rounds = if ZEAL { 60 } else { 1500 };
    let source = "{
        let seed = 5;
        const random = (n) =>
            (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);
        const all = [...places(), ...places(), ...places()], expected = [], bad = [];
        const fill = (at, id) => { all[at][0]({ id, text: 's' + id }); expected[at] = id };
        const move = (from, to, id) => { all[to][0](all[from][1]()); expected[to] = expected[from];
            if (from !== to) fill(from, id) };
        all.forEach((_, at) => fill(at, at));
        for (let round = 0; round < ROUNDS; round++) {
            const at = random(all.length);
            if (random(3)) move(random(all.length), at, 1000 + round); else fill(at, 1000 + round);
            if (!step(random(5) ? 1 + random(60) : 1 + random(20000)) && random(4) === 0) begin();
            if (random(60) === 0) young(); else if (random(60) === 0) full();
            const probe = random(all.length), found = all[probe][1]();
            if (found.id !== expected[probe] || found.text !== 's' + found.id) bad.push(round);
        }
        end();
        all.forEach(([, get], at) => { if (get().id !== expected[at]) bad.push('end ' + at) });
        bad.join()
    }";
    let source = source.replace("ROUNDS", &rounds.to_string());
    let mut engine = engine();
    assert_eq!(run(&mut engine, &source), "");
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

/// These hold a value where no script can look until they go on. The promise `early` is there
/// before marking begins, and the others are made while it is under way.
#[test]
fn whatever_waits_keeps_its_values_while_collections_go_on() {
    let mut engine = engine();
    let (stride, count) = if ZEAL { (100, 4) } else { (8, 50) };
    let source = "
        var log = [], open = [];
        const gate = () => new Promise((resolve) => { open.push(resolve) });
        const waiting = [
            (v) => { gate().then(() => log.push(read(v))) },
            async (v) => { await gate(); log.push(read(v)) },
            (v) => { const g = (async function* () { yield v })();
                gate().then(() => g.next()).then(({ value }) => log.push(read(value))) },
            (v) => { Promise.all([v, gate()]).then(([kept]) => log.push(read(kept))) },
        ];
        const hand = (early, from, wait) => { const { v } = from; from.v = null; wait(v);
            early.then(() => log.push(read(v))) };
        for (let i = 0; i < COUNT; i++) {
            const early = gate(), kept = waiting.map(() => ({ v: i % 2 ? make() : link() }));
            almost(i * STRIDE); waiting.forEach((wait, at) => hand(early, kept[at], wait));
            step(7); end(); churn();
        } 0"
    .replace("STRIDE", &stride.to_string())
    .replace("COUNT", &count.to_string());
    run(&mut engine, &source);
    let resume = "begin(); step(500); open.forEach((resolve) => resolve()); 0";
    run(&mut engine, resume);
    let result = "end(); [log.length, log.every((n) => n === 7)].join()";
    assert_eq!(run(&mut engine, result), format!("{},true", count * 8));
}

#[test]
fn weak_references_and_finalizers_see_the_end_of_a_collection_in_steps() {
    let mut engine = engine();
    for source in [
        "var log = [], registry = new FinalizationRegistry((held) => { log.push(held) });
         var kept = { a: {}, b: {} };
         var refs = [new WeakRef({}), new WeakRef(kept.a), new WeakRef(kept.b)];
         var map = new WeakMap([[{}, make()], [kept.a, make()]]);
         registry.register({}, 'dead'); registry.register(kept.a, 'a');
         registry.register(kept.b, 'b'); 0",
        // Marking has read `b` when it dies, so this collection still counts it as alive.
        "begin(); step(1e9); kept.b = null; kept.c = {}; map.set(kept.c, link()); 0",
        "end(); 0",
    ] {
        run(&mut engine, source);
    }
    let state = "[log.join('+'), refs.map((ref) => ref.deref() !== undefined).join('+'),
         read(map.get(kept.a)), read(map.get(kept.c))].join()";
    let seen = run(&mut engine, state);
    assert!(seen == "dead,false+true+true,7,7" || ZEAL, "{seen}");
    run(&mut engine, "full(); 0");
    run(&mut engine, "0");
    assert_eq!(run(&mut engine, state), "dead+b,false+true+false,7,7");
}

/// Reading a weak reference makes its target reachable again. That can be after marking has read
/// everything that could have led there.
#[test]
fn a_target_that_is_fetched_from_a_weak_place_survives() {
    let mut engine = engine();
    run(
        &mut engine,
        "var strong = [], key = {}, holder = {}, ref, map = new WeakMap();
         (() => { const lone = { v: make() }; ref = new WeakRef(lone); map.set(key, link()) })(); 0",
    );
    run(
        &mut engine,
        "begin(); step(1e9); holder.v = ref.deref(); strong.push(map.get(key)); map.delete(key);
         end(); 0",
    );
    run(&mut engine, "churn()");
    let fetched = "[holder.v ? read(holder.v.v) : 'gone', read(strong[0])].join()";
    let seen = run(&mut engine, fetched);
    assert!(seen == "7,7" || (ZEAL && seen == "gone,7"), "{seen}");
}

/// Marking stops in the middle of long lists here. Then values move from the part that it has not
/// read to the one that it has.
#[test]
fn values_that_move_within_a_long_list_survive() {
    if ZEAL {
        return;
    }
    let source = "{
        const size = 10000, last = size - 1, bad = [];
        for (let at = 2000; at < 90000; at += 8000) {
            const list = [], map = new Map(), set = new Set(), dict = {};
            for (let i = 0; i < size; i++) {
                list.push({ i }); map.set(i, { i }); set.add({ i }); dict['k' + i] = { i };
            }
            begin(); step(at);
            list.reverse(); map.set(0, map.get(last)); map.delete(last);
            dict.k0 = dict['k' + last]; delete dict['k' + last];
            const tail = [...set].slice(-10); set.clear(); tail.forEach((v) => set.add(v));
            for (let n = 0; n < 9; n++) step(300);
            end(); churn();
            const kept = [...set].every(({ i }, n) => i === size - 10 + n) && set.size === 10;
            if (!list.every(({ i }, n) => i === last - n) || !kept) bad.push(at);
            if (map.get(0).i !== last || dict.k0.i !== last) bad.push(-at);
            for (let i = 1; i < last; i++)
                if (map.get(i).i !== i || dict['k' + i].i !== i) bad.push(at + ':' + i);
        }
        bad.join()
    }";
    assert_eq!(run(&mut engine(), source), "");
}

#[test]
fn the_interpreter_marks_a_large_heap_in_steps() {
    if ZEAL {
        return;
    }
    let mut engine = engine();
    take(Event::LongestMarkStep);
    let before = engine.realm().vm.heap.gc_count();
    let source = "
        var all = [], size = 60000;
        for (let i = 0; i < size; i++) all.push({ i, list: [i], before: all[i - 1000] });
        for (let i = 0; i < 4 * size; i++) {
            const at = i * 7919 % size;
            all[at] = { i: at, list: [at], before: all[(at + 1) % size] };
            all[at].before.before = null;
        }
        all.every((o, i) => o.i === i && o.list[0] === i)";
    assert_eq!(run(&mut engine, source), "true");
    let heap = &engine.realm().vm.heap;
    assert!(heap.gc_count() > before + 2);
    // There are at least 120,000 objects. No pause may have read more than a part of them, and
    // that includes what was left for the end.
    let longest = take(Event::LongestMarkStep) as usize;
    assert!(longest > 0 && longest <= 2 * MARK_STEP, "{longest}");
    assert_eq!(heap.miscounted(), []);
}

fn object(heap: &mut Heap, next: Option<ObjectId>) -> ObjectId {
    let id = heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
    if let Some(next) = next {
        assert!(heap.set_inline(id, 0, Value::from_object(next)));
    }
    id
}

/// Leaves the head of a chain of `len` objects as the only root.
fn chain(heap: &mut Heap, len: usize) -> ObjectId {
    let mut head = object(heap, None);
    for _ in 1..len {
        heap.roots.push(Value::from_object(head));
        head = object(heap, Some(head));
        heap.roots.pop();
    }
    heap.roots.push(Value::from_object(head));
    head
}

/// Allocates `burst` objects between two looks at the size of the heap, until marking is done, and
/// keeps every tenth. Also returns how far the heap went beyond the limit.
fn mark_while_allocating(burst: usize) -> (GcStats, usize) {
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    let holder = chain(&mut heap, 4 * MARK_STEP);
    collect(&mut heap, &[], hooks);
    let limit = heap.next_collection_at();
    while heap.live_bytes() < heap.first_step_at(limit) {
        object(&mut heap, None);
    }
    start(&mut heap, &[], limit);
    let mut last = holder;
    loop {
        for index in 0..burst {
            let id = object(&mut heap, None);
            if index % 10 == 0 {
                assert!(heap.set_inline(last, 1, Value::from_object(id)));
                last = id;
            }
        }
        if heap.live_bytes() < heap.gc_threshold() {
            continue;
        }
        let beyond = heap.live_bytes().saturating_sub(limit);
        let count = heap.next_step().expect("marking");
        match advance(&mut heap, count) {
            Progress::More => {}
            Progress::NeedsRoots => next_round(&mut heap, &[]),
            Progress::CanFinish => {
                let stats = finish(&mut heap, &[], hooks);
                assert!(heap.is_live(holder) && heap.is_live(last));
                let before = heap.object_count();
                heap.complete_sweep();
                assert!(heap.object_count() < before || beyond > 0, "{stats:?}");
                assert!(heap.is_live(holder) && heap.is_live(last));
                assert_eq!(heap.miscounted(), []);
                return (stats, beyond);
            }
        }
    }
}

#[test]
fn marking_ends_before_the_heap_reaches_its_limit() {
    if ZEAL {
        return;
    }
    for burst in [40, 800, 4000] {
        let (stats, beyond) = mark_while_allocating(burst);
        assert_eq!(beyond, 0, "{burst}");
        assert!(stats.full && stats.steps >= 4, "{burst}: {stats:?}");
        assert!(stats.longest_step <= 2 * MARK_STEP, "{burst}: {stats:?}");
    }
}

/// The first look after the start finds the heap beyond its limit here. Marking then has to end
/// at once, as every further step would let the heap grow more.
#[test]
fn a_heap_that_grows_too_fast_is_collected_in_one_go() {
    if ZEAL {
        return;
    }
    let (stats, beyond) = mark_while_allocating(3 * MARK_STEP);
    assert!(beyond > 0);
    assert_eq!(stats.steps, 1);
    assert!(stats.longest_step >= 4 * MARK_STEP, "{stats:?}");
}

/// Someone who asks for a collection gets the same result as without steps. What was marked before
/// can be dead by then.
#[test]
fn a_collection_on_demand_starts_over() {
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    let head = chain(&mut heap, 2);
    let next = heap.get_inline(head, 0).and_then(Value::as_object);
    let next = next.expect("next");
    let limit = heap.live_bytes() * 2;
    start(&mut heap, &[], limit);
    assert_eq!(advance(&mut heap, 100), Progress::NeedsRoots);
    assert!(heap.marks.contains(next.raw()));
    assert!(heap.set_inline(head, 0, Value::UNDEFINED));
    // The roots of a young collection are not complete, so this must not touch anything.
    collect_young(&mut heap, &[], hooks);
    assert!(heap.marking.is_some() && heap.is_live(head));
    let stats = collect(&mut heap, &[], hooks);
    assert!(stats.full && heap.marking.is_none());
    assert!(heap.is_live(head) && !heap.is_live(next));
    assert_eq!((stats.objects_live, stats.steps), (1, 0));
}

/// Embedders and tests ask the VM, which knows all roots. Whichever kind they ask for, nothing
/// that is dead may stay because marking had already read it.
#[test]
fn the_vm_collects_completely_while_marking_is_under_way() {
    for is_full in [true, false] {
        let mut engine = engine();
        run(
            &mut engine,
            "var held = { v: {} }, ref = new WeakRef(held.v); 0",
        );
        run(&mut engine, "begin(); step(1e9); held.v = null; 0");
        let vm = &mut engine.realm_mut().vm;
        assert!(vm.heap.marking.is_some() || ZEAL);
        let stats = match is_full {
            true => vm.collect_garbage(&mut DefaultHost),
            false => vm.collect_young(&mut DefaultHost),
        };
        assert!(stats.full || ZEAL);
        assert!(vm.heap.marking.is_none());
        let is_gone = run(&mut engine, "ref.deref() === undefined") == "true";
        assert!(is_gone || (ZEAL && !is_full));
        assert_eq!(run(&mut engine, "churn()"), "72");
    }
}

/// Stores a reference like a write that forgot to report it. Marking has read the object by then
/// and does not come back.
fn write_in_secret(heap: &mut Heap) {
    let lone = object(heap, None);
    heap.roots.push(Value::from_object(lone));
    let first = chain(heap, 20);
    heap.roots.pop();
    heap.roots.pop();
    heap.roots.push(Value::from_object(first));
    let limit = heap.live_bytes() * 2;
    start(heap, &[], limit);
    advance(heap, 1);
    assert!(heap.marks.contains(first.raw()));
    heap.cells[first.raw() as usize + 2][1] = Value::from_object(lone).to_bits();
}

#[test]
#[should_panic(expected = "marking was not told")]
fn a_step_notices_a_write_that_was_not_reported() {
    let mut heap = Heap::new();
    write_in_secret(&mut heap);
    for _ in 0..10 {
        advance(&mut heap, 1);
    }
}

#[test]
#[should_panic(expected = "has no mark")]
fn the_end_notices_a_reachable_object_without_a_mark() {
    let mut heap = Heap::new();
    write_in_secret(&mut heap);
    finish(&mut heap, &[], &mut NoopHostHooks);
}
