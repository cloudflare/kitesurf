// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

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

#[test]
fn shaped_collection_prototypes_and_size_accessor() {
    let mut engine = Engine::new().expect("engine");
    {
        let vm = &mut engine.realm_mut().vm;
        for name in ["Map", "Set", "WeakMap", "WeakSet"] {
            let ctor = crate::builtins::object::get_global(vm, name)
                .and_then(crate::value::Value::as_object)
                .unwrap_or_else(|| panic!("missing {name}"));
            let proto_atom = vm.atom_prototype;
            let proto = crate::builtins::object::own_entry(vm, ctor, proto_atom)
                .and_then(|entry| entry.value.as_object())
                .unwrap_or_else(|| panic!("missing {name}.prototype"));
            assert!(vm.heap.shape_of(proto).is_dynamic(), "{name}.prototype");
        }
    }
    let script = "const out = [];
        const d = Object.getOwnPropertyDescriptor(Map.prototype, 'size');
        out.push([typeof d.get, d.set === undefined, d.enumerable, d.configurable].join(','));
        try { Map.prototype.size; out.push('no'); } catch (e) { out.push(e.name); }
        const m = new Map([[1, 10]]);
        const s = new Set([1, 2]);
        out.push(m.size + ':' + s.size);
        try { (function(){ 'use strict'; Map.prototype.size = 9; })(); out.push('no'); } catch (e) { out.push(e.name); }
        try { (function(){ 'use strict'; m.size = 9; })(); out.push('no'); } catch (e) { out.push(e.name); }
        m.size = 9;
        out.push(m.size + ':' + Object.prototype.hasOwnProperty.call(m, 'size'));
        function readM(x) { return x.get(1); }
        for (let i = 0; i < 4; i++) readM(m);
        Map.prototype.get = function(k) { return k + 99; };
        out.push(readM(m));
        Object.defineProperty(Map.prototype, 'get', { configurable: true, get() { return function(k) { return k + 200; }; } });
        out.push(readM(m));
        let setSeen = 0;
        Object.defineProperty(Map.prototype, 'size', { configurable: true, set(v) { setSeen = v; } });
        m.size = 7;
        out.push(m.size + ':' + setSeen);
        function readS(x) { return x.size; }
        for (let i = 0; i < 4; i++) readS(s);
        Object.defineProperty(Set.prototype, 'size', { configurable: true, value: 42 });
        out.push(readS(s));
        delete Set.prototype.size;
        out.push(String(readS(s)));
        out.join('|')";
    assert_eq!(
        run(script),
        "function,true,false,true|TypeError|1:2|TypeError|TypeError|1:false|100|201|1:7|42|undefined"
    );
    let delete_script = "const s = new Set([1, 2]);
        function readS(x) { return x.size; }
        for (let i = 0; i < 4; i++) readS(s);
        const before = readS(s);
        const ok = delete Set.prototype.size;
        [before, ok, String(readS(s)), String(Object.getOwnPropertyDescriptor(Set.prototype, 'size'))].join('|')";
    assert_eq!(run(delete_script), "2|true|undefined|undefined");
}

#[test]
fn weak_map_last_key_cache_updates_deletes_and_gc_reuses_ids() {
    let script = "const wm = new WeakMap(), a = {}, b = {}, c = {}, sym = Symbol('w');
        wm.set(a, 10);
        const out = [wm.get(a), wm.has(a), wm.has(b), wm.get(b)];
        wm.set(a, 20);
        out.push(wm.get(a));
        wm.set(b, 30);
        out.push(wm.get(a), wm.get(a), wm.get(b), wm.has(c), wm.get(1), wm.has(1));
        wm.set(sym, 40);
        out.push(wm.get(sym), wm.has(sym));
        out.push(wm.delete(b), wm.has(b), wm.get(b), wm.get(a));
        out.push(wm.delete(a), wm.has(a), wm.get(a));
        out.map(String).join('|')";
    assert_eq!(
        run(script),
        "10|true|false|undefined|20|20|20|30|false|undefined|false|40|true|true|false|undefined|20|true|false|undefined"
    );
    let mut engine = Engine::new().expect("engine");
    let setup = "var wm = new WeakMap();
        (function () {
            var k = {};
            wm.set(k, 99);
            if (wm.get(k) !== 99 || !wm.has(k)) throw new Error('miss');
        })();";
    engine.eval_value(setup).expect("setup");
    collect(&mut engine);
    assert_eq!(entry_counts(&engine).0, 0);
    for (_, data) in engine.realm().vm.heap.weak_maps.iter_live() {
        assert!(data.last_key.is_empty() && data.last_value.is_empty());
    }
    let probe = "var hits = 0, keep = [];
        for (let i = 0; i < 80; i++) {
            const o = { i };
            keep.push(o);
            hits += wm.has(o) + (wm.get(o) !== undefined);
        }
        hits";
    assert_eq!(engine.eval_script(probe).expect("probe"), "0");
}

#[test]
fn weak_map_multi_key_cache_handles_updates_undefined_deletes_and_gc() {
    let script = r#"
        const wm = new WeakMap();
        const keys = Array.from({ length: 20 }, (_, i) => ({ i }));
        wm.set(keys[0], undefined);
        for (let i = 1; i < 20; i++) wm.set(keys[i], i * 10);
        let ok = true;
        for (let round = 0; round < 4; round++) {
            for (let i = 0; i < 20; i++) {
                const expected = i === 0 ? undefined : i * 10;
                ok = ok && wm.has(keys[i]) === true && wm.get(keys[i]) === expected;
            }
        }
        const missing = {};
        ok = ok && wm.has(missing) === false && wm.get(missing) === undefined;
        for (const i of [1, 4, 9, 19]) wm.set(keys[i], i * 100 + 7);
        for (const i of [0, 1, 4, 9, 19]) {
            const expected = i === 0 ? undefined : i * 100 + 7;
            ok = ok && wm.has(keys[i]) === true && wm.get(keys[i]) === expected;
        }
        for (const i of [0, 5, 12]) {
            ok = ok && wm.delete(keys[i]) === true;
            ok = ok && wm.has(keys[i]) === false && wm.get(keys[i]) === undefined;
        }
        for (let i = 1; i < 20; i++) {
            if (i === 5 || i === 12) continue;
            const expected = (i === 1 || i === 4 || i === 9 || i === 19) ? i * 100 + 7 : i * 10;
            ok = ok && wm.has(keys[i]) === true && wm.get(keys[i]) === expected;
        }
        ok
    "#;
    assert_eq!(run(script), "true");

    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var wm = new WeakMap();
        (function () {
            var keys = Array.from({ length: 20 }, (_, i) => ({ i }));
            wm.set(keys[0], undefined);
            for (let i = 1; i < 20; i++) wm.set(keys[i], i * 10);
            for (let r = 0; r < 2; r++) for (let i = 0; i < 20; i++) {
                if (!wm.has(keys[i]) || wm.get(keys[i]) !== (i === 0 ? undefined : i * 10)) {
                    throw new Error('miss');
                }
            }
        })();
    "#;
    engine.eval_value(setup).expect("setup");
    collect(&mut engine);
    assert_eq!(entry_counts(&engine).0, 0);
    let probe = r#"
        var hits = 0, keep = [];
        for (let i = 0; i < 80; i++) {
            const o = { i };
            keep.push(o);
            hits += wm.has(o) + (wm.get(o) !== undefined);
        }
        hits
    "#;
    assert_eq!(engine.eval_script(probe).expect("probe"), "0");
}

#[test]
fn weak_map_negative_cache_tracks_set_delete_undefined_and_gc() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var wm = new WeakMap();
        var refMap = new Map();
        var keys = Array.from({ length: 320 }, (_, i) => ({ i }));
        function verifyAll() {
            for (let i = 0; i < keys.length; i++) {
                const k = keys[i];
                if (wm.has(k) !== refMap.has(k)) return "has:" + i;
                if (wm.get(k) !== refMap.get(k)) return "get:" + i;
            }
            return "ok";
        }
        for (let r = 0; r < 2; r++) {
            for (let i = 0; i < keys.length; i++) {
                if (wm.has(keys[i]) || wm.get(keys[i]) !== undefined) {
                    throw new Error("absent:" + i);
                }
            }
        }
        for (let i = 0; i < keys.length; i++) {
            const val = i % 2 === 0 ? undefined : i * 3;
            wm.set(keys[i], val);
            refMap.set(keys[i], val);
        }
        if (verifyAll() !== "ok") throw new Error("after set:" + verifyAll());
        for (let i = 0; i < keys.length; i += 3) {
            if (wm.delete(keys[i]) !== refMap.delete(keys[i])) {
                throw new Error("delete:" + i);
            }
        }
        if (verifyAll() !== "ok") throw new Error("after delete:" + verifyAll());
        for (let i = 0; i < keys.length; i += 6) {
            wm.set(keys[i], i + 1000);
            refMap.set(keys[i], i + 1000);
        }
        verifyAll();
    "#;
    assert_eq!(engine.eval_script(setup).expect("setup"), "ok");
    collect(&mut engine);
    assert_eq!(engine.eval_script("verifyAll()").expect("after gc"), "ok");
    let absent = r#"(() => {
        const fresh = Array.from({ length: 40 }, (_, i) => ({ fresh: i }));
        for (let r = 0; r < 2; r++) {
            for (let i = 0; i < fresh.length; i++) {
                if (wm.has(fresh[i]) || wm.get(fresh[i]) !== undefined) return "bad";
            }
        }
        return "ok";
    })()"#;
    assert_eq!(engine.eval_script(absent).expect("absent"), "ok");
}
