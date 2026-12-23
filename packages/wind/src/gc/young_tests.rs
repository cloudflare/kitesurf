// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Young collections: what they keep, what they free and what they leave alone. Each of them is
//! also followed by the checks in `check`.

use super::{collect, collect_young};
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::heap::{Heap, ObjHeader, ObjectKind, SlabClass};
use crate::host::{HostHooks, NoopHostHooks};
use crate::value::{ObjectId, Value};
use crate::vm::{NativeFnPtr, Vm};
use crate::{DefaultHost, Engine};

pub(super) const ZEAL: bool = cfg!(feature = "gc_zeal");

fn object(heap: &mut Heap, next: Option<ObjectId>) -> ObjectId {
    let id = heap.alloc_object(SlabClass::Class1, ObjHeader::new(ObjectKind::Ordinary));
    if let Some(next) = next {
        assert!(heap.set_inline(id, 0, Value::from_object(next)));
    }
    id
}

/// Leaves only the head of the chain on the root stack.
/// It refers to the object before it, and so on.
fn chain(heap: &mut Heap, len: usize) -> ObjectId {
    let mut head = object(heap, None);
    heap.roots.push(Value::from_object(head));
    for _ in 1..len {
        let next = object(heap, Some(head));
        heap.roots.pop();
        heap.roots.push(Value::from_object(next));
        head = next;
    }
    head
}

#[test]
fn an_old_structure_that_nobody_touches_costs_a_young_collection_nothing() {
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    let head = chain(&mut heap, 1000);
    // Three pages of 341 cells each have room for 1,023 objects of this size.
    // The other 23 cells are in the page that new objects go to.
    let stats = collect(&mut heap, &[], hooks);
    assert!(stats.full);
    assert_eq!((stats.objects_visited, stats.cells_swept), (1000, 23));
    let young = object(&mut heap, None);
    heap.roots.push(Value::from_object(young));
    let stats = collect_young(&mut heap, &[], hooks);
    assert!(!stats.full);
    assert_eq!((stats.objects_visited, stats.cells_swept), (1, 22));
    assert_eq!((stats.objects_freed, stats.objects_live), (0, 1001));
    let dead = object(&mut heap, Some(head));
    let stats = collect_young(&mut heap, &[], hooks);
    assert_eq!((stats.objects_visited, stats.cells_swept), (0, 22));
    assert_eq!((stats.objects_freed, stats.objects_live), (1, 1001));
    assert!(!heap.is_live(dead));
    let stats = collect_young(&mut heap, &[], hooks);
    assert_eq!((stats.objects_visited, stats.cells_swept), (0, 0));
    assert!(heap.set_inline(head, 1, Value::TRUE));
    assert!(heap.set_inline(head, 1, Value::FALSE));
    let stats = collect_young(&mut heap, &[], hooks);
    assert_eq!((stats.objects_visited, stats.cells_swept), (0, 0));
    assert!(heap.set_inline(head, 1, Value::from_object(young)));
    let stats = collect_young(&mut heap, &[], hooks);
    assert_eq!((stats.objects_visited, stats.cells_swept), (1, 0));
    let stats = collect_young(&mut heap, &[], hooks);
    assert_eq!(stats.objects_visited, 0);
}

#[test]
fn a_dead_old_object_stays_until_a_full_collection() {
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    let head = chain(&mut heap, 3);
    let text = heap.alloc_latin1(b"held by the head");
    assert!(heap.set_inline(head, 1, Value::from_string(text)));
    collect(&mut heap, &[], hooks);
    heap.roots.pop();
    for _ in 0..2 {
        let stats = collect_young(&mut heap, &[], hooks);
        assert_eq!(stats.total_freed, 0);
    }
    assert!(heap.is_live(head) && heap.strings.get(text).is_some());
    let stats = collect(&mut heap, &[], hooks);
    assert_eq!((stats.objects_freed, stats.strings_freed), (3, 1));
    assert_eq!((stats.objects_live, stats.live_bytes), (0, 0));
}

#[test]
fn a_header_copy_does_not_carry_the_age_of_its_object() {
    let mut heap = Heap::new();
    let hooks = &mut NoopHostHooks;
    let before = chain(&mut heap, 1);
    let copy = heap.header(before);
    collect(&mut heap, &[], hooks);
    assert_eq!(heap.header(before), copy);
    heap.set_header(before, &copy);
    assert_eq!(heap.written, [before]);
    let twin = heap.alloc_object(SlabClass::Class1, heap.header(before));
    heap.roots.push(Value::from_object(twin));
    assert!(heap.set_inline(twin, 0, Value::from_object(before)));
    let stats = collect_young(&mut heap, &[], hooks);
    assert!(stats.objects_visited == 2 || ZEAL);
    assert!(heap.is_live(twin) && heap.written.is_empty());
}

fn full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn young(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_young(host);
    Ok(Value::UNDEFINED)
}

/// `make` builds a chain from its end, so the object that is stored refers to older ones, and
/// `link` gives it a younger one afterwards. `churn` takes the place of what was freed.
const HELPERS: &str = "
    const make = () => ({ next: { next: [{ n: 7 }] } });
    const link = () => { const o = { next: null }; o.next = { next: null };
                         o.next.next = [0]; o.next.next[0] = { n: 7 }; return o };
    const read = (o) => o.next.next[0].n;
    const churn = () => {
        const kept = [];
        for (let i = 0; i < 12; i++) {
            kept.push({ i }, 'junk' + i, () => i, new Map([[i, i]]), [i, 'x' + i], [[], [i]]);
        }
        return kept.length;
    };
    0";

pub(super) fn engine() -> Engine {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    for (name, function) in [("full", full as NativeFnPtr), ("young", young)] {
        let atom = vm.intern(name);
        let value = vm.register_native(atom, function);
        vm.declare_global(atom, value, true);
    }
    run(&mut engine, HELPERS);
    engine
}

pub(super) fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{error}: {source}"))
}

/// Makes `setup` old, stores something young with `write`, and reads it back with `value` after
/// a young collection. `$` in `write` stands for the young value.
fn assert_kept(cases: &[(&str, &str, &str)]) {
    for &(setup, write, value) in cases {
        for source in ["make()", "link()"] {
            let write = write.replace('$', source);
            let script = format!(
                "{{ {setup}; full(); {write}; young(); churn(); young(); churn(); read({value}) }}"
            );
            assert_eq!(run(&mut engine(), &script), "7", "{script}");
        }
    }
}

#[test]
fn old_objects_keep_young_values_in_properties() {
    assert_kept(&[
        ("const o = { a: 1 }", "o.a = $", "o.a"),
        ("const o = { a: 1 }", "o.b = $", "o.b"),
        (
            "const set = (o, v) => { o.a = v }, o = { a: 0 }, p = { a: 0 };
             for (let i = 0; i < 9; i++) set(p, i)",
            "set(o, $)",
            "o.a",
        ),
        (
            "const add = (o, v) => { o.b = v }, o = { a: 0 };
             for (let i = 0; i < 9; i++) add({ a: 0 }, i)",
            "add(o, $)",
            "o.b",
        ),
        (
            "const set = (o, v) => { o.a = v }, o = { a: 0 }, p = { b: 1, a: 0 };
             for (let i = 0; i < 9; i++) { set(p, i); set({ a: 0 }, i); set({}, i) }",
            "set(p, 1); set(o, $)",
            "o.a",
        ),
        (
            "const o = {}; for (let i = 0; i < 12; i++) o['p' + i] = i",
            "o.p11 = $",
            "o.p11",
        ),
        (
            "const o = {}, set = (v) => { o.p11 = v };
             for (let i = 0; i < 12; i++) o['p' + i] = i;
             for (let i = 0; i < 9; i++) set(i)",
            "set($)",
            "o.p11",
        ),
        (
            "const o = {}; for (let i = 0; i < 8; i++) o['p' + i] = i",
            "o.p8 = $",
            "o.p8",
        ),
        (
            "const eight = () => ({ a: 0, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7 }),
                 add = (o, v) => { o.i = v }, o = eight();
             for (let i = 0; i < 9; i++) add(eight(), i);
             o.i = 1; delete o.i",
            "add(o, $)",
            "o.i",
        ),
        (
            "const o = { a: 0, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7 };
             o.i = {}; o.j = {}; delete o.j; delete o.i",
            "o.i = $",
            "o.i",
        ),
        ("const o = { a: 1, b: 2 }; delete o.a", "o.b = $", "o.b"),
        ("const o = { a: 1, b: 2 }; delete o.a", "o.c = $", "o.c"),
        ("const o = { a: 1, b: 2 }", "delete o.a; o.b = $", "o.b"),
        ("const o = { a: 1, b: 2 }", "o.b = $; delete o.a", "o.b"),
        (
            "const o = { get a() { return 1 }, b: 2 }; delete o.a",
            "o.b = $",
            "o.b",
        ),
        (
            "const o = { get a() { return 1 }, b: 2 }; delete o.a",
            "o['c' + 1] = $",
            "o.c1",
        ),
        ("const o = {}", "o['key' + 1] = $", "o.key1"),
        (
            "const o = { a: 1 }",
            "Object.defineProperty(o, 'a', { get: ((v) => () => v)($) })",
            "o.a",
        ),
        (
            "class C { #p = 1; set(v) { this.#p = v } get() { return this.#p } } const o = new C()",
            "o.set($)",
            "o.get()",
        ),
        ("const o = {}", "Object.setPrototypeOf(o, $)", "o"),
        ("const o = {}", "Object.assign(o, $)", "o"),
        ("globalThis.g = 1", "g = $", "globalThis.g"),
        ("const o = new Error('x')", "o.stack = $", "o.stack"),
    ]);
}

/// Adds private members to an old object while a collection runs between two of them, and then
/// overwrites one. The caches are empty in the first round and full in the second.
#[test]
fn old_objects_keep_young_values_in_private_members() {
    for object in [
        "{ a: 1 }",
        "[1]",
        "() => 1",
        "new Map()",
        "new Proxy({}, {})",
        "{ a: 0, b: 1, c: 2, d: 3, e: 4, f: 5, g: 6, h: 7 }",
        "(() => { const o = { a: 1, b: 2 }; delete o.a; return o })()",
        "(() => { const o = { get a() { return 1 }, b: 2 }; delete o.a; return o })()",
    ] {
        for (rounds, during) in [(0, "young"), (4, "young"), (4, "full")] {
            let script = format!(
                "{{ let create = () => 0, during = create;
                 class Stamp extends (function (o) {{ return o }}) {{
                     #a = create(); #b = (during(), create()); #c = create();
                     static all(o) {{ return [o.#a, o.#b, o.#c] }} static set(o) {{ o.#b = link() }} }}
                 for (let i = 0; i < {rounds}; i++) {{
                     const other = {object}; new Stamp(other); Stamp.set(other); Stamp.all(other) }}
                 const o = {object}, check = () => {{ young(); churn(); young(); churn();
                     return Stamp.all(o).map(read).join('') }};
                 full(); create = make; during = {during}; new Stamp(o); const added = check();
                 full(); Stamp.set(o); added + check() }}"
            );
            assert_eq!(run(&mut engine(), &script), "777777", "{script}");
        }
    }
}

#[test]
fn old_arrays_keep_young_values_in_every_representation() {
    assert_kept(&[
        ("const o = []", "o[0] = $", "o[0]"),
        ("const o = []", "o.push($)", "o[0]"),
        ("const o = [1, 2]", "o[1] = $", "o[1]"),
        ("const o = [1, 2]", "o[2] = $", "o[2]"),
        ("const o = [0.5, 1.5]", "o[1] = $", "o[1]"),
        ("const o = [0.5, 1.5]", "o.push($)", "o[2]"),
        ("const o = ['x', null]", "o[1] = $", "o[1]"),
        ("const o = ['x', null]", "o[2] = $", "o[2]"),
        ("const o = ['x', , 1]", "o[1] = $", "o[1]"),
        ("const o = []; o[4e9] = 1", "o[4e9] = $", "o[4e9]"),
        ("const o = ['x']", "o[4e9] = $", "o[4e9]"),
        ("const o = ['x', 1]", "o.splice(0, 1, $)", "o[0]"),
        ("const o = ['x', 1]", "o.unshift($)", "o[0]"),
        ("const o = ['x', 1]", "o.fill($)", "o[1]"),
        ("const o = { 0: 1 }", "o[0] = $", "o[0]"),
        (
            "const put = (a, i, v) => { a[i] = v }, o = ['x', null];
             for (let i = 0; i < 9; i++) put(o, i & 1, 'y')",
            "put(o, 1, $)",
            "o[1]",
        ),
    ]);
}

#[test]
fn old_array_and_iterator_scalar_writes_keep_managed_values() {
    let source = r#"{
        const o = [1, 2, 3];
        const it = o[Symbol.iterator]();
        full();
        o[0] = 10;
        it.next();
        o[1] = 2.5;
        o[1] = make();
        young();
        churn();
        young();
        churn();
        o[2] = 99;
        const kept = it.next().value;
        const end = it.next().value;
        [read(kept), read(o[1]), end, o[0]].join(':')
    }"#;
    assert_eq!(run(&mut engine(), source), "7:7:99:10");
}

#[test]
fn old_variables_keep_young_values() {
    assert_kept(&[
        (
            "let set, get; (() => { let x = 1; set = (v) => { x = v }; get = () => x })()",
            "set($)",
            "get()",
        ),
        // The variable leaves its register after the collection that made its cell old.
        // What the register holds by then is young.
        (
            "let get",
            "(() => { let x = 1; get = () => x; full(); x = $ })()",
            "get()",
        ),
        (
            "let get",
            "(() => { let x = 1; get = () => x; const set = (v) => { x = v }; full(); set($) })()",
            "get()",
        ),
        // The variable stays in its register for as long as the collections run.
        // Its old cell only says which register that is.
        (
            "let out",
            "(() => { let x = 1; const get = () => x; full(); x = $; young(); churn(); out = get() })()",
            "out",
        ),
        (
            "const gets = []",
            "for (let i = 0; i < 3; i++) { let x = i; gets.push(() => x); full(); x = $ }",
            "gets[1]()",
        ),
        (
            "let get; function* g() { let x = 1; get = () => x; for (;;) x = yield }
             const o = g(); o.next()",
            "o.next($)",
            "get()",
        ),
        (
            "let o",
            "(function (a) { o = arguments; full(); a = $ })(1)",
            "o[0]",
        ),
        (
            "let out; const pass = (v) => v;
             const forward = function () { young(); churn(); return pass.apply(null, arguments) }",
            "out = forward($)",
            "out",
        ),
        (
            "let set, o; (function (a) { o = arguments; set = (v) => { a = v } })(1)",
            "set($)",
            "o[0]",
        ),
        (
            "let get, o; (function (a) { o = arguments; get = () => a })(1)",
            "o[0] = $",
            "get()",
        ),
        (
            "const o = { f: null }",
            "o.f = ((v) => v).bind(null, $)",
            "o.f()",
        ),
        (
            "function* g() { const kept = yield; yield; yield kept } const o = g(); o.next()",
            "o.next($)",
            "o.next().value",
        ),
        (
            "let get; function* g() { let kept = yield; get = () => kept; yield; kept = yield }
             const o = g(); o.next(); o.next(1); o.next()",
            "o.next($)",
            "get()",
        ),
    ]);
}

#[test]
fn old_collections_keep_young_values() {
    let large = "for (let i = 0; i < 20; i++)";
    let large_map = format!("const m = new Map(); {large} m.set('k' + i, i)");
    let large_set = format!("const s = new Set(); {large} s.add('k' + i)");
    assert_kept(&[
        ("const m = new Map([[1, 2]])", "m.set(1, $)", "m.get(1)"),
        ("const m = new Map([[1, 2]])", "m.set(2, $)", "m.get(2)"),
        ("const m = new Map()", "m.set($, 1)", "[...m.keys()][0]"),
        (&large_map, "m.set('k5', $)", "m.get('k5')"),
        (&large_map, "m.set($, 1)", "[...m.keys()][20]"),
        ("const s = new Set([1])", "s.add($)", "[...s][1]"),
        (&large_set, "s.add($)", "[...s][20]"),
        (
            "const k = {}, m = new WeakMap([[{}, 1]])",
            "m.set(k, $)",
            "m.get(k)",
        ),
        (
            "const o = { k: null }, m = new WeakMap()",
            "o.k = {}; m.set(o.k, $)",
            "m.get(o.k)",
        ),
    ]);
}

#[test]
fn old_values_keep_young_text_symbols_and_bigints() {
    let mut engine = engine();
    let source = "{
        const o = { text: '', symbol: null, big: null, pattern: /a/ }, seven = 'ab'.length + 5;
        full();
        o.text = 'ab'.repeat(40) + seven;
        o.symbol = Symbol('s' + seven);
        o.big = BigInt('7' + '0'.repeat(30));
        o.pattern.compile('x' + seven);
        young(); churn(); young(); churn();
        [o.text.slice(-3), o.symbol.description, o.big, o.pattern.source].join()
    }";
    let expected = format!("ab7,s7,7{},x7", "0".repeat(30));
    assert_eq!(run(&mut engine, source), expected);
}

#[test]
fn an_old_promise_keeps_young_reactions_and_results() {
    let mut engine = engine();
    run(
        &mut engine,
        "var settle, seen = [], gate = new Promise((resolve) => { settle = resolve });
         (async () => { const kept = make(); await gate; seen.push(read(kept)) })(); full(); 0",
    );
    run(
        &mut engine,
        "gate.then(((kept) => () => { seen.push(read(kept)) })(make())); young(); churn()",
    );
    run(&mut engine, "young(); settle(link()); young(); churn()");
    run(
        &mut engine,
        "young(); churn(); gate.then((value) => { seen.push(read(value)) }); 0",
    );
    assert_eq!(run(&mut engine, "seen.join()"), "7,7,7");
}

pub(super) fn young_from_outside(engine: &mut Engine) {
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
}

fn weak_entries(engine: &Engine) -> (usize, usize) {
    let heap = &engine.realm().vm.heap;
    let maps = heap.weak_maps.iter_live().map(|(_, map)| map.entries.len());
    let sets = heap.weak_sets.iter_live().map(|(_, set)| set.entries.len());
    (maps.sum(), sets.sum())
}

#[test]
fn weak_collections_lose_young_keys_at_once_and_old_ones_in_a_full_collection() {
    let mut engine = engine();
    run(
        &mut engine,
        "var map = new WeakMap(), set = new WeakSet(), refs = [], held = [], first = {};
         map.set(first, { i: 'first' }); full(); 0",
    );
    run(
        &mut engine,
        "(() => { for (let i = 0; i < 10; i++) {
             const key = { i };
             map.set(key, { i, key }); set.add(key); refs.push(new WeakRef(key));
             if (i < 3) held.push(key);
         } })(); 0",
    );
    young_from_outside(&mut engine);
    // The gc_zeal build made the last key old before the function let go of it.
    // Only a full collection can free it there.
    if ZEAL {
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    }
    assert_eq!(weak_entries(&engine), (4, 3));
    let alive = "refs.map((ref) => ref.deref() ? 1 : 0).join('')";
    assert_eq!(run(&mut engine, alive), "1110000000");
    let values = "churn(); held.map((key) => map.get(key).i + ':' + set.has(key)).join()";
    assert_eq!(run(&mut engine, values), "0:true,1:true,2:true");
    assert_eq!(run(&mut engine, "map.get(first).i"), "first");
    run(&mut engine, "held.length = 0");
    young_from_outside(&mut engine);
    assert!(weak_entries(&engine) == (4, 3) || ZEAL);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(weak_entries(&engine), (1, 0));
    assert_eq!(run(&mut engine, alive), "0000000000");
}

#[test]
fn a_registry_learns_of_dead_targets_in_a_full_collection() {
    let mut engine = engine();
    run(
        &mut engine,
        "var log = [], registry = new FinalizationRegistry((held) => { log.push(read(held)) });
         full(); 0",
    );
    run(&mut engine, "registry.register({}, make(), {}); 0");
    young_from_outside(&mut engine);
    assert!(engine.realm().vm.heap.pending_finalizations.is_empty() || ZEAL);
    run(&mut engine, "young(); churn()");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let vm = &mut engine.realm_mut().vm;
    crate::end_microtask_job(vm, &mut DefaultHost).expect("cleanup");
    assert_eq!(run(&mut engine, "young(); log.join()"), "7");
}

#[test]
fn random_writes_match_a_model_across_both_kinds_of_collection() {
    let steps = if ZEAL { 40 } else { 1500 };
    let source = "{
        let seed = 7;
        const random = (n) =>
            (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);
        const kinds = [
            () => { const o = { v: 0 }; return [(v) => { o.v = v }, () => o.v] },
            () => { const o = {}; for (let i = 0; i < 10; i++) o['p' + i] = i;
                    return [(v) => { o.p9 = v }, () => o.p9] },
            () => { const o = { v: 0, w: 0 }; delete o.w;
                    return [(v) => { o.v = v }, () => o.v] },
            () => { const a = [0, 1]; return [(v) => { a[1] = v }, () => a[1]] },
            () => { const a = [];
                    return [(v) => { if (a.length > 4) a.length = 0; a.push(v) }, () => a.at(-1)] },
            () => { const a = []; a[4e9] = 0; return [(v) => { a[4e9] = v }, () => a[4e9]] },
            () => { let x; return [(v) => { x = v }, () => x] },
            () => { const m = new Map();
                    return [(v) => { m.clear(); m.set(v, v) }, () => [...m.values()][0]] },
            () => { const s = new Set();
                    return [(v) => { s.clear(); s.add(v) }, () => [...s][0]] },
            () => { const k = {}, m = new WeakMap();
                    return [(v) => { m.set(k, v) }, () => m.get(k)] },
            () => { const o = {}; return [(v) => { Object.setPrototypeOf(o, { v }) }, () => o.v] },
            () => { const g = (function* () { let v;
                        for (;;) { const next = yield v; if (next) v = next } })();
                    g.next(); return [(v) => { g.next(v) }, () => g.next().value] },
        ];
        const cells = [], expected = [], bad = [];
        const store = (at, id) => { cells[at][0]({ id, text: 's' + id }); expected[at] = id };
        for (let i = 0; i < 36; i++) { cells.push(kinds[i % kinds.length]()); store(i, i) }
        full();
        for (let step = 0; step < STEPS; step++) {
            const at = random(cells.length), from = random(cells.length);
            if (random(4)) store(at, step);
            else { cells[at][0](cells[from][1]()); expected[at] = expected[from] }
            if (random(3) === 0) young(); else if (random(20) === 0) full();
            const probe = random(cells.length), found = cells[probe][1]();
            if (found.id !== expected[probe] || found.text !== 's' + found.id) bad.push(step);
        }
        bad.join()
    }";
    let source = source.replace("STEPS", &steps.to_string());
    assert_eq!(run(&mut engine(), &source), "");
}

#[test]
fn the_interpreter_only_looks_at_young_objects_while_they_die() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let mut full = vm.collect_garbage(&mut DefaultHost);
    while vm.heap.wants_full_collection() {
        full = vm.collect_garbage(&mut DefaultHost);
    }
    run(&mut engine, "for (let i = 0; i < 2000; i++) ({ i }); 0");
    let due = engine.realm_mut().vm.collect_due(&mut DefaultHost);
    assert!((!due.full && due.objects_freed >= 2000) || ZEAL);
    assert!(due.objects_visited < full.objects_visited / 4 || ZEAL);
}

#[test]
fn writes_to_old_objects_do_not_leave_the_loop() {
    let mut engine = engine();
    run(
        &mut engine,
        "var o = { a: 0 }, mixed = [{ a: 0 }, { b: 0, a: 0 }, { c: 0, a: 0 }];
         function set(n) { for (let i = 0; i < n; i++) o.a = i }
         function setMixed(n) { for (let i = 0; i < n; i++) mixed[i % 3].a = i }
         function add(n) { for (let i = 0; i < n; i++) { const x = { p: i }; x.q = i } }
         set(20); setMixed(20); add(20); full(); 0",
    );
    let before = total(Event::WriteMiss);
    run(
        &mut engine,
        "set(20); setMixed(20); add(20); full(); set(20); 0",
    );
    assert_eq!(total(Event::WriteMiss), before);
}
