// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::collections_ops::COMPARISONS;
use crate::{DefaultHost, Engine};

fn run(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{error}: {source}"))
}

fn collect(engine: &mut Engine) {
    let _ = engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
}

fn entry_counts(engine: &Engine) -> (usize, usize) {
    let heap = &engine.realm().vm.heap;
    let maps = heap.weak_maps.iter_live().map(|(_, map)| map.entries.len());
    let sets = heap.weak_sets.iter_live().map(|(_, set)| set.entries.len());
    (maps.sum(), sets.sum())
}

#[test]
fn random_weak_operations_match_strong_collections() {
    let source = "let seed = 7;
        const random = (n) => (seed = (Math.imul(seed, 1103515245) + 12345) >>> 0, (seed >>> 8) % n);
        const keys = Array.from({ length: 50 }, (_, i) => i % 3 ? { i } : Symbol('k' + i));
        keys.push(Symbol.iterator);
        const map = new Map(), weak = new WeakMap(), set = new WeakSet(), bad = [];
        for (let step = 0; step < 1500; step++) {
            const key = keys[random(keys.length)];
            if (random(3)) { map.set(key, step); weak.set(key, step); set.add(key); }
            else if (weak.delete(key) !== map.has(key) || set.delete(key) !== map.delete(key)) {
                bad.push('delete');
            }
            const probe = keys[random(keys.length)];
            if (weak.has(probe) !== map.has(probe) || set.has(probe) !== map.has(probe)) {
                bad.push('has');
            }
            if (weak.get(probe) !== map.get(probe)) bad.push('get');
        }
        bad.join()";
    assert_eq!(run(source), "");
}

#[test]
fn dead_keys_leave_and_the_objects_that_reuse_their_ids_do_not_match() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var map = new WeakMap(), set = new WeakSet(), held = [];
        (function () {
            for (let i = 0; i < 40; i++) {
                const key = i % 2 ? { i } : Symbol('k' + i);
                map.set(key, { i }); set.add(key);
                if (i < 5) held.push(key);
            }
        })();";
    engine.eval_value(setup).expect("setup");
    collect(&mut engine);
    assert_eq!(entry_counts(&engine), (5, 5));
    let probe = "var hits = 0, fresh = [];
        for (let i = 0; i < 80; i++) {
            const key = i % 2 ? { i } : Symbol('n' + i);
            fresh.push(key);
            hits += map.has(key) + set.has(key) + (map.get(key) !== undefined);
        }
        [hits, held.map((key) => map.get(key).i).join(), held.every((k) => set.has(k))].join('|')";
    let found = engine.eval_script(probe).expect("probe");
    assert_eq!(found, "0|0,1,2,3,4|true");
}

#[test]
fn ephemeron_chains_live_and_die_with_their_first_key() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var map = new WeakMap(), first = {};
        (function () {
            let key = first;
            for (let i = 0; i < 30; i++) { const next = { i }; map.set(key, next); key = next; }
            const own = {};
            map.set(own, { own });
        })();
        function depth() {
            let key = first, count = 0;
            while (key && map.has(key)) { key = map.get(key); count++; }
            return count;
        }";
    engine.eval_value(setup).expect("setup");
    collect(&mut engine);
    assert_eq!(engine.eval_script("depth()").expect("depth"), "30");
    assert_eq!(entry_counts(&engine).0, 30);
    engine.eval_value("first = null; 0").expect("drop");
    collect(&mut engine);
    assert_eq!(entry_counts(&engine).0, 0);
}

#[test]
fn constructor_entries_stay_rooted_while_their_getters_collect() {
    let source = "const kept = [];
        const keep = () => { for (let i = 0; i < 4; i++) kept.push({ i }); };
        const entry = () => ({ get 0() { return { i: 9 }; }, get 1() { keep(); return 1; } });
        const map = new WeakMap([entry(), entry(), entry()]);
        const set = new WeakSet((function* () { for (let i = 0; i < 3; i++) { yield { i }; keep(); } })());
        kept.filter((key) => map.has(key) || set.has(key)).length";
    assert_eq!(run(source), "0");
}

#[test]
fn constructor_keys_from_native_getters_stay_rooted() {
    let source = "const kept = [];
        const keep = () => { for (let i = 0; i < 4; i++) kept.push(Object()); return 1; };
        const entry = () => Object.defineProperties({}, { 0: { get: Object }, 1: { get: keep } });
        const map = new WeakMap([entry(), entry(), entry()]);
        kept.filter((key) => map.has(key)).length";
    assert_eq!(run(source), "0");
}

#[test]
fn weak_operations_find_keys_by_identity_alone() {
    let source = "(() => {
        const keys = Array.from({ length: 1000 }, (_, i) => ({ i }));
        const map = new WeakMap(), set = new WeakSet();
        let hits = 0;
        for (const key of keys) { map.set(key, 1); set.add(key); }
        for (const key of keys) hits += map.get(key) + map.has(key) + set.has(key);
        for (const key of keys) hits += map.delete(key) + set.delete(key);
        return hits;
    })()";
    COMPARISONS.set(0);
    assert_eq!(run(source), "5000");
    let spent = COMPARISONS.get();
    assert_eq!(spent, 0, "key comparisons for 7000 operations");
}

#[test]
fn infinite_iterator_hits_the_runtime_limit() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1_000);
    let error = engine
        .eval_script(
            "var it={ [Symbol.iterator](){ return { next(){ return { value:{}, done:false }; } }; } }; \
             new Set(it);",
        )
        .expect_err("infinite iterator");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}
