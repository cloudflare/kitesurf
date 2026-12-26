// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::keyed::{
    lookup, map_get, map_has, map_store, next_entry, remove, set_add_value, set_has, size,
};
use crate::Engine;
use crate::builtins::collections_ops::{COMPARISONS, hash_value, same_value_zero};
use crate::heap::{Heap, MapData, SetData};
use crate::string::JsStringData;
use crate::value::{StringId, Value};

/// Zeal collects before every object allocation, so long scripts would not finish in time.
/// The shorter runs still pass every size at which a store changes its representation.
const STEPS: u32 = if cfg!(feature = "gc_zeal") { 400 } else { 2400 };

fn run(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{error}: {source}"))
}

#[test]
fn random_operations_match_a_list_that_never_compacts() {
    let source = "(function (seed, universe, steps) {
        const random = (n) => {
            seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
            return (seed >>> 8) % n;
        };
        const map = new Map(), set = new Set(), model = [], cursors = [];
        let count = 0;
        const find = (key) => model.findIndex((entry) => entry !== null && entry[0] === key);
        const check = (ok, what) => { if (!ok) throw new Error(what); };
        const advance = (cursor) => {
            while (!cursor.done && model[cursor.at] === null) cursor.at++;
            if (cursor.at >= model.length) cursor.done = true;
            const entry = cursor.done ? undefined : model[cursor.at++];
            const got = cursor.map.next(), value = cursor.set.next();
            check(got.done === cursor.done && value.done === cursor.done, 'done');
            if (!entry) return check(got.value === undefined, 'end');
            check(got.value[0] === entry[0] && got.value[1] === entry[1], 'entry');
            check(value.value === entry[0], 'value');
        };
        const store = (key, value) => {
            const at = find(key);
            if (at < 0) { model.push([key, value]); count++; } else model[at] = [key, value];
            map.set(key, value); set.add(key);
        };
        const remove = (key) => {
            const at = find(key);
            if (at >= 0) { model[at] = null; count--; }
            check(map.delete(key) === at >= 0 && set.delete(key) === at >= 0, 'delete');
        };
        for (let step = 0; step < steps; step++) {
            const key = 'k' + random(universe), choice = random(100);
            const grow = step % 200 < 120;
            if (choice < (grow ? 45 : 15)) store(key, step);
            else if (choice < 60) remove(key);
            else if (choice === 60) { map.clear(); set.clear(); model.fill(null); count = 0; }
            else if (choice < 66) {
                cursors[random(6)] = { map: map.entries(), set: set.values(), at: 0, done: false };
            } else {
                const cursor = cursors[random(6)];
                if (cursor) advance(cursor);
            }
            const at = find(key);
            check(map.has(key) === at >= 0 && set.has(key) === at >= 0, 'has');
            check(map.get(key) === (at < 0 ? undefined : model[at][1]), 'get');
            check(map.size === count && set.size === count, 'size');
        }
        const live = model.filter((entry) => entry !== null);
        check([...map].join() === live.join(), 'map order');
        check([...set].join() === live.map((entry) => entry[0]).join(), 'set order');
        return 'ok';
    })";
    for (seed, universe) in [(1, 3), (2, 12), (3, 60), (4, 300)] {
        assert_eq!(run(&format!("{source}({seed}, {universe}, {STEPS})")), "ok");
    }
}

#[test]
fn iteration_sees_appended_and_readded_entries_but_no_removed_ones() {
    let source = "const out = [];
        const chain = new Map([[0, 0]]);
        for (const [key] of chain) {
            out.push(key);
            chain.delete(key);
            if (key < 40) chain.set(key + 1, 0);
        }
        const set = new Set(Array.from({ length: 20 }, (_, i) => i));
        const seen = [];
        set.forEach((value) => {
            seen.push(value);
            if (value !== 12 || seen.length > 13) return;
            for (let i = 0; i < 16; i++) set.delete(i);
            set.add(3).add(12);
        });
        [out.length, out[40], seen.slice(13).join(), [...set].join()].join('|')";
    assert_eq!(run(source), "41|40|16,17,18,19,3,12|16,17,18,19,3,12");
}

#[test]
fn clear_restarts_running_iterations_and_leaves_finished_ones_done() {
    let source = "const results = [];
        for (const size of [3, 30]) {
            const map = new Map(Array.from({ length: size }, (_, i) => [i, i]));
            const finished = map.keys();
            while (!finished.next().done);
            const seen = [];
            for (const key of map.keys()) {
                seen.push(key);
                if (key !== 1) continue;
                map.clear();
                map.set('x', 0).set(0, 0);
            }
            results.push(seen.join(), map.size, finished.next().done);
        }
        results.join('|')";
    assert_eq!(run(source), "0,1,x,0|2|true|0,1,x,0|2|true");
}

#[test]
fn keys_follow_same_value_zero_at_every_size() {
    let source = "const wide = (n) => String.fromCharCode(256) + n;
        const object = {}, symbol = Symbol('s'), big = 2n ** 100n;
        const pairs = [
            [-0, 0], [NaN, 0 / 0], [1, 3 - 2], [1.5, 3 / 2], [2 ** 40, 2 ** 41 / 2],
            [1n, BigInt('1')], [big, BigInt(String(big))], [-1n, 0n - 1n],
            [true, !0], [false, !1], [null, null], [undefined, void 0],
            [object, object], [symbol, symbol], ['1', String(1)], ['', 'a'.slice(1)],
            ['true', String(true)], ['null', String(null)], [wide(7), wide(7)],
            [Symbol.iterator, Symbol.iterator], [Symbol.for('r'), Symbol.for('r')],
        ];
        const bad = [];
        for (const filler of [0, 40]) {
            for (const [stored, probe] of pairs) {
                const map = new Map([[stored, 'v']]), set = new Set([stored]);
                for (let i = 0; i < filler; i++) { map.set('f' + i, i); set.add('f' + i); }
                if (map.get(probe) !== 'v' || !set.has(probe)) bad.push(String(stored));
                map.set(probe, 'w'); set.add(probe);
                if (map.size !== filler + 1 || set.size !== filler + 1) bad.push('dup');
                const hits = pairs.filter(([, other]) => map.has(other)).length;
                if (hits !== 1) bad.push('alias ' + String(stored));
                if (map.has({}) || map.has(Symbol('s'))) bad.push('identity');
                if (!map.delete(probe) || !set.delete(probe) || map.has(stored)) bad.push('left');
            }
        }
        const all = new Map(pairs);
        const zero = all.keys().next().value;
        [bad.join(), all.size, Object.is(zero, 0), pairs.every(([k]) => all.has(k))].join('|')";
    assert_eq!(run(source), "|21|true|true");
}

fn latin1(heap: &mut Heap, text: &[u8]) -> StringId {
    heap.strings.intern_latin1(text)
}

fn strings_reading_cafe(heap: &mut Heap) -> Vec<Value> {
    let flat = latin1(heap, b"caf\xe9");
    let (head, tail) = (latin1(heap, b"ca"), latin1(heap, b"f\xe9"));
    let rope = heap.strings.rope(head, tail);
    let narrow = latin1(heap, b"<caf\xe9>");
    let slice = heap.strings.slice(narrow, 1, 4);
    let wide = heap
        .strings
        .intern_utf16(&[0x100, 0x63, 0x61, 0x66, 0xe9, 0x101]);
    let wide_slice = heap.strings.slice(wide, 1, 4);
    let prefix = heap.strings.slice(wide, 1, 2);
    let mixed = heap.strings.rope(prefix, tail);
    assert!(heap.strings.is_utf16(wide_slice) && heap.strings.is_utf16(mixed));
    let ids = [flat, rope, slice, wide_slice, mixed];
    ids.into_iter().map(Value::from_string).collect()
}

fn groups_of_equal_keys(heap: &mut Heap) -> Vec<Vec<Value>> {
    let (int, float) = (Value::from_i32, Value::from_f64);
    let mut groups = vec![
        vec![int(0), float(0.0), float(-0.0)],
        vec![int(7), float(7.0)],
        vec![int(-7), float(-7.0)],
        vec![int(i32::MAX), float(2_147_483_647.0)],
        vec![int(i32::MIN), float(-2_147_483_648.0)],
        vec![float(2_147_483_648.0), float(2f64.powi(31))],
        vec![
            float(f64::NAN),
            float(f64::from_bits(0xfff8_0000_0000_0001)),
        ],
        strings_reading_cafe(heap),
    ];
    let source = latin1(heap, b"xyx");
    let sliced = heap.strings.slice_view(source, 0, 1);
    let single = latin1(heap, b"x");
    assert!(sliced.is_gc_managed() && !single.is_gc_managed());
    groups.push(vec![Value::from_string(single), Value::from_string(sliced)]);
    let units = [0x394, 0xd83d, 0xde00];
    let greek = heap.strings.intern_utf16(&units);
    let (head, tail) = (&units[..2], &units[2..]);
    let (head, tail) = (
        heap.strings.intern_utf16(head),
        heap.strings.intern_utf16(tail),
    );
    let rope = heap.strings.rope(head, tail);
    groups.push(vec![Value::from_string(greek), Value::from_string(rope)]);
    for value in [7_i128, -7, 1 << 100] {
        let twice = [value, value].map(|value| heap.alloc_bigint(value.into()));
        groups.push(twice.map(Value::from_bigint).to_vec());
    }
    groups
}

#[test]
fn equal_keys_hash_alike_in_every_representation() {
    let mut heap = Heap::new();
    let groups = groups_of_equal_keys(&mut heap);
    for (at, group) in groups.iter().enumerate() {
        for (&left, &right) in group.iter().zip(group.iter().skip(1)) {
            assert!(same_value_zero(left, right, &heap), "{left:?} {right:?}");
        }
        for &key in group {
            assert_eq!(hash_value(key, &mut heap), hash_value(group[0], &mut heap));
            for other in groups.iter().skip(at + 1).flatten() {
                assert!(!same_value_zero(key, *other, &heap), "{key:?} {other:?}");
            }
        }
    }
}

#[test]
fn equal_keys_find_each_other_in_scanned_and_indexed_tables() {
    let count = groups_of_equal_keys(&mut Heap::new()).len();
    for (group, filler) in (0..count).flat_map(|group| [(group, 0), (group, 40)]) {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let keys = groups_of_equal_keys(&mut vm.heap).swap_remove(group);
        for &stored in &keys {
            let map = vm.heap.maps.alloc_raw(MapData::default());
            let set = vm.heap.sets.alloc_raw(SetData::default());
            for fill in 0..filler {
                map_store(vm, map, Value::from_i32(1000 + fill), Value::NULL);
                set_add_value(vm, set, Value::from_i32(1000 + fill));
            }
            map_store(vm, map, stored, Value::NULL);
            set_add_value(vm, set, stored);
            for (at, &probe) in keys.iter().enumerate() {
                map_store(vm, map, probe, Value::from_i32(at as i32));
                set_add_value(vm, set, probe);
                let found = lookup::<(Value, Value)>(vm, map, stored).map(|entry| entry.1);
                assert_eq!(
                    found,
                    Some(Value::from_i32(at as i32)),
                    "{stored:?} {probe:?}"
                );
                assert!(
                    lookup::<Value>(vm, set, probe).is_some(),
                    "{stored:?} {probe:?}"
                );
            }
            assert_eq!(size::<(Value, Value)>(vm, map), filler as usize + 1);
            assert_eq!(size::<Value>(vm, set), filler as usize + 1);
            let last = keys[keys.len() - 1];
            assert!(remove::<(Value, Value)>(vm, map, last) && remove::<Value>(vm, set, last));
            assert_eq!(lookup::<Value>(vm, set, stored), None);
            assert_eq!(size::<Value>(vm, set), filler as usize);
        }
    }
}

#[test]
fn negative_zero_is_stored_as_positive_zero() {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let set = vm.heap.sets.alloc_raw(SetData::default());
    set_add_value(vm, set, Value::from_f64(-0.0));
    let stored: Option<Value> = next_entry(vm, set, &mut 0);
    let number = stored.and_then(Value::as_f64).expect("number");
    assert!(number == 0.0 && number.is_sign_positive());
}

#[test]
fn hashing_a_rope_flattens_it_once_and_keeps_its_parts() {
    let mut heap = Heap::new();
    let (left, right) = (latin1(&mut heap, b"left"), latin1(&mut heap, b"right"));
    let inner = heap.strings.rope(left, right);
    let outer = heap.strings.rope(inner, right);
    let bytes = heap.strings.live_bytes();
    let hash = heap.strings.hash_of(outer);
    let data = heap.strings.get(outer).expect("outer");
    assert_eq!(data.ascii_str(), Some("leftrightright"));
    assert_eq!(data.known_hash_raw(), hash);
    assert!(matches!(
        heap.strings.get(inner),
        Some(JsStringData::Rope { .. })
    ));
    // The flat copy replaces the outer rope, and ropes count towards the heap.
    // The inner one is still a rope, so only one of the two is given back.
    let node = size_of::<crate::string::JsStringData>();
    assert_eq!(heap.strings.live_bytes(), bytes - node + 14);
    assert_eq!(heap.strings.hash_of(outer), hash);
}

#[test]
fn string_keys_match_across_every_representation() {
    let source = "const join = (a, b) => a + b;
        const text = 'caf\\u00e9-table';
        const narrow = [text, join('caf\\u00e9', '-table'), ('<<' + text + '>>').slice(2, 12),
            ('\\u0100' + text).slice(1), join(join('c', 'af'), join('\\u00e9-t', 'able'))];
        const word = '\\u0394\\ud83d\\ude00z';
        const broad = [word, join('\\u0394\\ud83d', '\\ude00z'), ('ab' + word + 'cd').slice(2, 6)];
        const lone = ['\\ud800', ('\\ud800' + '\\udc00').slice(0, 1)];
        const single = ['q', 'aqa'.slice(1, 2), ('\\u0100q').slice(1)];
        const bad = [];
        for (const filler of [0, 40]) for (const group of [narrow, broad, lone, single]) {
            for (const stored of group) {
                const map = new Map([[stored, 1]]);
                for (let i = 0; i < filler; i++) map.set(join('f', i), i);
                for (const probe of group) if (map.get(probe) !== 1) bad.push(probe);
                for (const probe of group) map.set(probe, 2);
                if (map.size !== filler + 1 || map.get(group[0]) !== 2) bad.push('size');
                if (map.has('caf\\u00e9-tablE') || map.has('\\ud801')) bad.push('alias');
            }
        }
        bad.length";
    assert_eq!(run(source), "0");
}

#[test]
fn set_algebra_and_grouping_keep_order_past_the_scanned_sizes() {
    let source = "const range = (from, to) => Array.from({ length: to - from }, (_, i) => from + i);
        const a = new Set(range(0, 30)), b = new Set(range(20, 50));
        const same = (set, list) => [...set].join() === list.join();
        const shrinking = new Set(range(0, 30));
        const visited = [];
        const other = { size: 99, keys() {}, has(value) {
            visited.push(value);
            if (value === 5) for (let i = 0; i < 25; i++) shrinking.delete(i);
            if (value === 25) shrinking.add(5);
            return true;
        } };
        const groups = Map.groupBy(range(0, 60), (n) => 'g' + n % 20);
        [same(a.union(b), range(0, 50)), same(a.intersection(b), range(20, 30)),
            same(a.difference(b), range(0, 20)),
            same(a.symmetricDifference(b), [...range(0, 20), ...range(30, 50)]),
            shrinking.isSubsetOf(other), visited.join() === '0,1,2,3,4,5,25,26,27,28,29,5',
            groups.size, [...groups.keys()].slice(0, 3).join(), groups.get('g19').join()].join('|')";
    assert_eq!(
        run(source),
        "true|true|true|true|true|true|20|g0,g1,g2|19,39,59"
    );
}

#[test]
fn upserts_survive_callbacks_that_reshape_the_map() {
    let source = "const map = new Map([['a', 1]]);
        const made = map.getOrInsertComputed('b', (key) => {
            for (let i = 0; i < 30; i++) map.set('n' + i, i);
            for (let i = 0; i < 25; i++) map.delete('n' + i);
            return key + '!';
        });
        const kept = map.getOrInsertComputed('c', () => { map.set('c', 1); return 2; });
        [made, kept, map.getOrInsert('n29', 0), map.getOrInsert(-0, 7), map.get(0), map.size,
            [...map.keys()].join()].join('|')";
    assert_eq!(run(source), "b!|2|29|7|7|9|a,n25,n26,n27,n28,n29,b,c,0");
}

#[test]
fn fresh_keys_survive_collections_while_a_collection_is_built_and_walked() {
    let source = "const garbage = () => { const list = []; for (let i = 0; i < 3; i++) list.push({ i }); };
        function* entries() {
            for (let i = 0; i < 24; i++) {
                garbage();
                yield { get 0() { garbage(); return i % 3 ? { i } : 'k' + i; },
                    get 1() { garbage(); return { value: i }; } };
            }
        }
        const map = new Map(entries()), symbols = new Set();
        for (let i = 0; i < 24; i++) { symbols.add(Symbol('s' + i)); garbage(); }
        const seen = [];
        for (const [key, box] of map) {
            garbage();
            seen.push(typeof key === 'object' ? key.i : +key.slice(1));
            if (box.value % 2) map.delete(key);
            if (box.value === 7) map.set({ i: 100 }, { value: 100 });
        }
        const kept = [...map].every(([key, box]) => map.get(key) === box);
        const described = [...symbols].every((s, i) => s.description === 's' + i && symbols.has(s));
        [seen.length, seen.slice(-2).join(), map.size, kept, described, map.has({ i: 0 })].join('|')";
    assert_eq!(run(source), "25|23,100|13|true|true|false");
}

#[test]
fn deleted_keys_do_not_match_the_values_that_reuse_their_ids() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var map = new Map(), set = new Set();
        for (let i = 0; i < 40; i++) { map.set({ i }, i); set.add('first' + i); }
        for (const key of [...map.keys()].slice(5)) map.delete(key);
        for (const key of [...set].slice(5)) set.delete(key);";
    engine.eval_value(setup).expect("setup");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let probe = "var hits = 0;
        for (let i = 0; i < 80; i++) hits += map.has({ i }) + set.has('other' + i);
        [hits, map.size, set.size, set.has('first4'), set.has('first5')].join('|')";
    assert_eq!(
        engine.eval_script(probe).expect("probe"),
        "0|5|5|true|false"
    );
}

#[test]
fn keyed_operations_compare_a_bounded_number_of_keys() {
    let keys = "const n = 1000, keys = Array.from({ length: n }, (_, i) => 'key' + i);";
    let cases = [
        (
            "Map.set",
            "const m = new Map(); for (const k of keys) m.set(k, 0); m.size",
        ),
        (
            "Set.add",
            "const s = new Set(); for (const k of keys) s.add(k); s.size",
        ),
        (
            "Map.get",
            "const m = new Map(keys.map((k) => [k, 1])); let sum = 0;
            for (let i = 0; i < n; i++) sum += m.get('key' + i); sum",
        ),
        (
            "Set.has",
            "const s = new Set(keys); let misses = 0;
            for (let i = 0; i < n; i++) misses += !s.has('miss' + i); misses",
        ),
        (
            "Map.delete",
            "const m = new Map(keys.map((k) => [k, 1])); let gone = 0;
            for (const k of [...keys].reverse()) gone += m.delete(k); gone",
        ),
        ("Map.groupBy", "Map.groupBy(keys, (k) => k).size"),
    ];
    let mut over = Vec::new();
    for (name, body) in cases {
        COMPARISONS.set(0);
        assert_eq!(
            run(&format!("(() => {{ {keys} {} }})()", returning(body))),
            "1000",
            "{name}"
        );
        let spent = COMPARISONS.get();
        if spent > 4000 {
            over.push(format!("{name}: {spent}"));
        }
    }
    assert!(over.is_empty(), "comparisons for 1000 keys: {over:?}");
}

fn returning(body: &str) -> String {
    let split = body.rfind(';').map_or(0, |at| at + 1);
    format!("{} return {};", &body[..split], &body[split..])
}

#[test]
fn old_map_updates_preserve_young_values_across_collections() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var map = new Map(), set = new Set();
        for (let i = 0; i < 600; i++) { map.set(i, i); set.add(i); }";
    engine.eval_value(setup).expect("setup");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let updates = "map.set(5, { tag: 'low' });
        map.set(550, { tag: 'high' });
        map.set(10, 999);
        set.add({ tag: 'setObj' });
        var garbage = [];
        for (let i = 0; i < 64; i++) garbage.push({ temp: i });
        garbage = null;";
    engine.eval_value(updates).expect("updates");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let probe = "[map.get(5).tag, map.get(550).tag, map.get(10), map.size, set.size,
        [...set].filter((v) => typeof v === 'object')[0].tag].join('|')";
    assert_eq!(
        engine.eval_script(probe).expect("probe"),
        "low|high|999|600|601|setObj"
    );
}

#[test]
fn integer_keys_compare_a_bounded_number_of_times() {
    COMPARISONS.set(0);
    let source = "const m = new Map();
        for (let i = 0; i < 1000; i++) m.set(i, i);
        let sum = 0;
        for (let i = 0; i < 1000; i++) sum += m.get(i);
        sum";
    assert_eq!(run(source), "499500");
    assert!(
        COMPARISONS.get() <= 4000,
        "comparisons: {}",
        COMPARISONS.get()
    );
}

#[test]
fn map_and_set_fast_paths_handle_numeric_keys_object_kinds_and_bad_receivers() {
    let source = "(() => {
        const m = new Map(), s = new Set();
        for (let i = 0; i < 20; i++) { m.set('pad' + i, i); s.add('pad' + i); }
        const f = (x) => x + 0.5 - 0.5;
        m.set(-0, 'z'); m.set(NaN, 'n'); m.set(1, 'one');
        m.set(2147483647, 'max'); m.set(-2147483648, 'min');
        s.add(-0); s.add(NaN); s.add(1); s.add(2147483647); s.add(-2147483648);
        const zKey = [...m.keys()].find((k) => k === 0);
        const objs = [{}, [], () => {}, new Date(0), /a/, new Map(), new Set(),
            new Proxy({}, {}), Symbol('s'), 10n];
        objs.forEach((o, i) => { m.set(o, i); s.add(o); });
        const bad = [];
        for (const recv of [{}, [], new Set(), new Date(0), null, 1]) {
            for (const fn of [Map.prototype.get, Map.prototype.has, Map.prototype.set]) {
                try { fn.call(recv, 1, 2); bad.push('map'); }
                catch (e) { if (!(e instanceof TypeError)) bad.push(e.name); }
            }
        }
        for (const recv of [{}, [], new Map(), new Date(0), null, 1]) {
            for (const fn of [Set.prototype.has, Set.prototype.add]) {
                try { fn.call(recv, 1); bad.push('set'); }
                catch (e) { if (!(e instanceof TypeError)) bad.push(e.name); }
            }
        }
        return [
            m.get(0), m.get(-0), m.get(f(0)), Object.is(zKey, 0),
            m.get(0 / 0), m.has(NaN), m.get(f(1)), m.get(f(2147483647)), m.get(f(-2147483648)),
            s.has(0), s.has(-0), s.has(0 / 0), s.has(f(1)), s.has(f(2147483647)),
            s.has(f(-2147483648)),
            objs.every((o, i) => m.get(o) === i && m.has(o) && s.has(o)),
            bad.length,
        ].join('|');
    })()";
    assert_eq!(
        run(source),
        "z|z|z|true|n|true|one|max|min|true|true|true|true|true|true|true|0"
    );
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let map = vm.heap.maps.alloc_raw(MapData::default());
    let set = vm.heap.sets.alloc_raw(SetData::default());
    for i in 0..20 {
        map_store(vm, map, Value::from_i32(100 + i), Value::from_i32(i));
        set_add_value(vm, set, Value::from_i32(100 + i));
    }
    for (stored, probe, expected) in [
        (
            Value::from_f64(-0.0),
            Value::from_i32(0),
            Value::from_i32(1),
        ),
        (
            Value::from_i32(i32::MAX),
            Value::from_f64(2_147_483_647.0),
            Value::from_i32(2),
        ),
        (
            Value::from_i32(i32::MIN),
            Value::from_f64(-2_147_483_648.0),
            Value::from_i32(3),
        ),
        (
            Value::from_f64(f64::NAN),
            Value::from_f64(f64::from_bits(0xfff8_0000_0000_0001)),
            Value::from_i32(4),
        ),
    ] {
        map_store(vm, map, stored, expected);
        set_add_value(vm, set, stored);
        assert_eq!(map_get(vm, map, probe), expected);
        assert!(map_has(vm, map, probe) && set_has(vm, set, probe));
    }
}

#[test]
fn old_map_keeps_young_keys_and_values_across_young_collection() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var map = new Map(); for (let i = 0; i < 64; i++) map.set(i, i);";
    engine.eval_value(setup).expect("setup");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let mutate = "map.set(5, { tag: 'updated' });
        map.set({ k: 'yk' }, { tag: 'inserted' });
        var garbage = [];
        for (let i = 0; i < 64; i++) garbage.push({ temp: i });
        garbage = null;";
    engine.eval_value(mutate).expect("mutate");
    let _ = engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    let probe = "var objKey = [...map.keys()].find((k) => typeof k === 'object');
        [map.get(5).tag, objKey.k, map.get(objKey).tag, map.has(objKey), map.size].join('|')";
    assert_eq!(
        engine.eval_script(probe).expect("probe"),
        "updated|yk|inserted|true|65"
    );
}

#[test]
fn empty_maps_and_sets_allocate_no_arena_slots() {
    let mut engine = Engine::new().expect("engine");
    let source = "var m1 = new Map(), m2 = new Map([]), m3 = Map.groupBy([], x => x);
        var s1 = new Set(), s2 = new Set([]), s3 = s1.union(s2);
        var s4 = new Set([1]).intersection(new Set([2]));
        [m1.size, m1.get('x'), m1.has('x'), m1.delete('x'), m1.clear(),
         s1.size, s1.has(1), s1.delete(1), s1.clear(), s3.size, s4.size].join('|')";
    assert_eq!(
        engine.eval_script(source).expect("evaluate"),
        "0||false|false||0|false|false||0|0"
    );
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let vm = &mut engine.realm_mut().vm;
    assert_eq!(vm.heap.maps.live_len(), 0);
    assert_eq!(vm.heap.sets.live_len(), 0);
    assert!(vm.heap.miscounted().is_empty());
    let source = "m1.set('k', 7); s1.add(9); [m1.size, m1.get('k'), s1.size, s1.has(9)].join('|')";
    assert_eq!(engine.eval_script(source).expect("evaluate"), "1|7|1|true");
    let vm = &mut engine.realm_mut().vm;
    assert_eq!(vm.heap.maps.live_len(), 1);
    assert_eq!(vm.heap.sets.live_len(), 1);
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn empty_collection_iterators_and_reentrancy_match_v8() {
    let rows: &[(&str, &str)] = &[
        (
            r#"(() => { const m = new Map(), it = m.entries(); m.set('a', 1); m.set('b', 2); return JSON.stringify([it.next(), it.next(), it.next()]); })()"#,
            r#"[{"value":["a",1],"done":false},{"value":["b",2],"done":false},{"done":true}]"#,
        ),
        (
            r#"(() => { const m = new Map(), it = m.entries(), first = it.next(); m.set('a', 1); return JSON.stringify([first, it.next()]); })()"#,
            r#"[{"done":true},{"done":true}]"#,
        ),
        (
            r#"(() => { const s = new Set(), it1 = s.values(), it2 = s.values(), d1 = it2.next(); s.add(10); return JSON.stringify([it1.next(), it1.next(), d1, it2.next()]); })()"#,
            r#"[{"value":10,"done":false},{"done":true},{"done":true},{"done":true}]"#,
        ),
        (
            r#"(() => { const m = new Map([['a', 1], ['b', 2]]), seen = []; for (const [k, v] of m) { seen.push(k + ':' + v); if (k === 'a') { m.clear(); m.set('c', 3); } } return seen.join(','); })()"#,
            "a:1,c:3",
        ),
        (
            r#"(() => { const m = new Map([['a', 1]]), seen = []; m.forEach((v, k) => { seen.push(k + ':' + v); if (k === 'a') m.set('b', 2); }); return seen.join(','); })()"#,
            "a:1,b:2",
        ),
        (
            r#"(() => { const m = new Map(), r = m.getOrInsertComputed('k', () => { m.set('k', 99); return 42; }); return r + ':' + m.get('k') + ':' + m.size; })()"#,
            "42:42:1",
        ),
        (
            r#"(() => { const s = new Set(), like = { size: 1, has(v) { return v === 1; }, keys() { s.add(1); return [2][Symbol.iterator](); } }; return [...s.union(like)].join(',') + '|' + [...s].join(','); })()"#,
            "1,2|1",
        ),
        (
            r#"(() => { const s = new Set(), like = { get size() { s.add(1); return 1; }, has(v) { return v === 1; }, keys() { return [1][Symbol.iterator](); } }; return [...s.intersection(like)].join(',') + '|' + s.isSupersetOf(like) + '|' + s.isDisjointFrom(like); })()"#,
            "1|true|false",
        ),
        (
            r#"(() => { const s = new Set(), like = { size: 0, has() { return false; }, keys() { s.add(1); return [1][Symbol.iterator](); } }; return s.isSupersetOf(like) + '|' + s.size; })()"#,
            "true|1",
        ),
        (
            r#"(() => { let n = 0; for (const f of [() => Map.prototype.set.call({}, 1, 2), () => Set.prototype.add.call({}, 1)]) { try { f(); } catch (e) { if (e instanceof TypeError) n++; } } return String(n); })()"#,
            "2",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn old_empty_collection_promotes_and_sweeps_cleanly() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_value("var m = new Map(), s = new Set(); 0")
        .expect("setup");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let vm = &mut engine.realm_mut().vm;
    assert_eq!(vm.heap.maps.live_len(), 0);
    assert_eq!(vm.heap.sets.live_len(), 0);
    let mutate = "var mk = { tag: 'mk' }, mv = { tag: 'mv' }, sv = { tag: 'sv' };
        m.set(mk, mv); s.add(sv); mk = mv = sv = null; 0";
    engine.eval_value(mutate).expect("mutate");
    let _ = engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    let probe = "[...m.entries()].map(([k, v]) => k.tag + ':' + v.tag).join(',')
        + '|' + [...s].map(x => x.tag).join(',')";
    assert_eq!(engine.eval_script(probe).expect("probe"), "mk:mv|sv");
    engine.eval_value("m = null; s = null; 0").expect("drop");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let vm = &mut engine.realm_mut().vm;
    assert_eq!(vm.heap.maps.live_len(), 0);
    assert_eq!(vm.heap.sets.live_len(), 0);
    assert!(vm.heap.miscounted().is_empty());
}

#[test]
fn shortcuts_for_delete_clear_weakset_add_and_empty_ctors_match_v8() {
    let source = r#"(() => {
        const res = [];
        {
            const m = new Map();
            res.push(m.delete('x'), m.clear() === undefined, m.size);
            for (let i = 0; i < 16; i++) m.set('k' + i, i);
            res.push(m.size, m.get('k0'), m.get('k4'), m.get('k15'));
            m.set('k4', 44); m.set(-0, 'z'); m.set(NaN, 'n'); m.set(undefined, 'u');
            res.push(
                m.get('k4'), m.delete(0), m.delete(NaN),
                m.delete(), m.delete('missing'), m.size
            );
            const it = m.keys();
            res.push(it.next().value);
            m.clear();
            m.set('after', 1);
            res.push([...it].join(','), m.size);
            m.clear(); m.set('a', 1); m.clear(); m.set('b', 2);
            res.push(m.size, m.get('b'), m.has('a'));
        }
        {
            const s = new Set();
            res.push(s.delete(1), s.clear() === undefined);
            for (let i = 0; i < 16; i++) s.add('s' + i);
            const it = s.values();
            res.push(it.next().value, s.delete('s1'), s.add('s1') === s, s.delete('s15'));
            const rest = [...it];
            res.push(rest.length, rest[0], rest[rest.length - 1]);
            for (let i = 0; i < 10; i++) { s.add(i); s.clear(); }
            res.push(s.size);
        }
        {
            const ws = new WeakSet(), o = {}, sym = Symbol('local');
            res.push(
                ws.add(o) === ws, ws.add(o) === ws, ws.has(o),
                ws.add(sym) === ws, ws.has(sym)
            );
            let errs = 0;
            for (const fn of [
                () => ws.add(1), () => ws.add(), () => ws.add(Symbol.for('reg')),
                () => WeakSet.prototype.add.call({}, o),
                () => Map.prototype.delete.call({}, 'a'), () => Map.prototype.clear.call({}),
                () => Set.prototype.delete.call({}, 'a'), () => Set.prototype.clear.call({}),
            ]) {
                try { fn(); } catch (e) { if (e instanceof TypeError) errs++; }
            }
            res.push(errs);
        }
        {
            class SubMap extends Map {}
            class SubSet extends Set {}
            const m = new Map(), s = new Set();
            const sm = new SubMap(), ss = new SubSet();
            const rm = Reflect.construct(Map, [], SubMap);
            const rs = Reflect.construct(Set, [], SubSet);
            const pm = new (new Proxy(Map, {}))(), ps = new (new Proxy(Set, {}))();
            res.push(
                Object.getPrototypeOf(m) === Map.prototype,
                Object.getPrototypeOf(s) === Set.prototype,
                sm instanceof SubMap, ss instanceof SubSet,
                rm instanceof SubMap, rs instanceof SubSet,
                pm instanceof Map, ps instanceof Set
            );
            let noNew = 0;
            try { Map(); } catch (e) { if (e instanceof TypeError) noNew++; }
            try { Set(); } catch (e) { if (e instanceof TypeError) noNew++; }
            res.push(noNew);
        }
        return res.join('|');
    })()"#;
    assert_eq!(
        run(source),
        "false|true|0|16|0|4|15|44|true|true|true|false|16|k0|after|1|1|2|false|\
         false|true|s0|true|true|true|14|s2|s1|0|true|true|true|true|true|8|\
         true|true|true|true|true|true|true|true|2"
    );
    let patched = r#"(() => {
        const origDel = Map.prototype.delete, origClr = Set.prototype.clear;
        let seen = '';
        Map.prototype.delete = function(k) {
            seen += 'd:' + k + ';'; return origDel.call(this, k);
        };
        Set.prototype.clear = function() { seen += 'c;'; return origClr.call(this); };
        const m = new Map([['a', 1]]), s = new Set([1]);
        const ok = m.delete('a'); s.clear();
        Map.prototype.delete = origDel; Set.prototype.clear = origClr;
        return seen + ok + ':' + m.size + ':' + s.size;
    })()"#;
    assert_eq!(run(patched), "d:a;c;true:0:0");
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "var m = new Map(), s = new Set(), ws = new WeakSet(), o = {};
                 function spin(n) {
                     let c = 0;
                     for (let i = 0; i < n; i++) {
                         const m0 = new Map(), s0 = new Set();
                         m.set('k', i); if (m.delete('k')) c++;
                         m.set('a', i); m.clear();
                         s.add(i); if (s.delete(i)) c++;
                         s.add(i); s.clear();
                         ws.add(o); if (ws.has(o)) c++;
                         c += m0.size + s0.size;
                     }
                     return c;
                 }
                 spin(2);",
            )
            .expect("warm");
        let before = crate::counters::total(crate::counters::Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(16)").expect("spin"), "48");
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
}

#[test]
fn shortcuts_keep_exact_accounting_and_young_gc_barriers() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var ms = new Map([[1, 1], [2, 2], [3, 3]]);
        var mi = new Map([[1, 1], [2, 2], [3, 3], [4, 4], [5, 5], [6, 6]]);
        var ss = new Set([1, 2, 3]);
        var si = new Set([1, 2, 3, 4, 5, 6]);
        var ws = new WeakSet(), keep = { tag: 'w' };
        ws.add(keep); 0";
    engine.eval_value(setup).expect("setup");
    let _ = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let mutate = "var y1 = { tag: 'y1' }, y2 = { tag: 'y2' }, y3 = { tag: 'y3' };
        var y4 = { tag: 'y4' }, y5 = { tag: 'y5' }, y6 = { tag: 'y6' };
        ms.set(4, y1); ms.set(5, y2);
        mi.set(7, y3);
        for (var i = 8; i <= 16; i++) mi.set(i, i === 16 ? y4 : i);
        ss.add(y5); ss.add(y6);
        si.add(y5);
        ws.add(keep); ws.add(y6);
        y1 = y2 = y3 = y4 = y5 = null; 0";
    engine.eval_value(mutate).expect("mutate");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    let _ = engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    let check = "[ms.get(4).tag, ms.get(5).tag, mi.get(7).tag, mi.get(16).tag,
        [...ss].filter(x => typeof x === 'object').map(x => x.tag).join(','),
        [...si].filter(x => typeof x === 'object').map(x => x.tag).join(','),
        ws.has(keep), ws.has(y6)].join('|')";
    assert_eq!(
        engine.eval_script(check).expect("check"),
        "y1|y2|y3|y4|y5,y6|y5|true|true"
    );
    let drain = "for (var j = 1; j <= 16; j++) mi.delete(j);
        ms.clear(); ms.set('a', 1); ms.clear();
        ss.clear(); si.clear();
        [mi.size, ms.size, ss.size, si.size].join('|')";
    assert_eq!(engine.eval_script(drain).expect("drain"), "0|0|0|0");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn indexed_map_get_set_shortcut_handles_updates_collisions_and_edge_keys() {
    let source = r#"(() => {
        const m = new Map();
        for (let i = 0; i < 120; i++) m.set(i, i * 2);
        for (let i = 0; i < 120; i++) m.set(i, i * 3);
        let sum = 0;
        for (let i = 0; i < 120; i++) sum += m.get(i);
        let nz = -0;
        m.set(nz, 777);
        const negZeroKey = [...m.keys()][0];
        m.set(NaN, 11);
        m.set(NaN, 22);
        let part = "pre_";
        const sKey = part + "fix";
        m.set("pre_fix", 100);
        m.set(sKey, 200);
        let one = 1n;
        const two = one + one;
        m.set(two, 300);
        m.set(2n, 400);
        m.set(undefined, 500); m.set();
        const undefAfterEmptySet = m.get();
        m.set(1);
        const oneAfterOneArg = m.get(1);
        let badGet = "", badSet = "";
        try { Map.prototype.get.call({}, 1); } catch (e) { badGet = e.name; }
        try { Map.prototype.set.call(new WeakMap(), {}, 1); } catch (e) { badSet = e.name; }
        return [
            sum, m.size, m.get(0), m.get(nz), Object.is(negZeroKey, 0),
            m.get(NaN), m.get(part + "fix"), m.get(2n),
            undefAfterEmptySet === undefined, oneAfterOneArg === undefined,
            m.has(119), m.has(120), badGet, badSet,
        ].join("|");
    })()"#;
    assert_eq!(
        run(source),
        "21420|124|777|777|true|22|200|400|true|true|true|false|TypeError|TypeError"
    );
    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_value(
                "const m = new Map();
                 for (let i = 0; i < 120; i++) m.set(i, i);
                 function spin(n) {
                     let s = 0;
                     for (let i = 0; i < n; i++) {
                         m.set(i % 100, i);
                         s += m.get(i % 100);
                     }
                     return s;
                 }
                 spin(10);",
            )
            .expect("warm");
        let before = crate::counters::total(crate::counters::Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(200)").expect("spin"), "19900");
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall) - before,
            0
        );
    }
}

#[test]
fn ordered_table_hash_zero_and_probe_update_collisions() {
    let heap = Heap::new();
    let mut table = MapData::default();
    for k in 0..10 {
        let key = Value::from_i32(k);
        let val = Value::from_i32(k * 10);
        if table.needs_index() {
            table.build_index(|_| 0);
        }
        let hash = table.is_indexed().then_some(0);
        table.push((key, val), hash);
    }
    for k in 0..10 {
        let key = Value::from_i32(k);
        assert!(table.probe_has(0, key, &heap.strings, &heap.bigints));
        let got = table.probe_entry(0, key, &heap.strings, &heap.bigints);
        assert_eq!(got.map(|(_, v)| v.as_i32()), Some(Some(k * 10)));
        let updated = table.probe_update_indexed(
            0,
            key,
            (key, Value::from_i32(k * 100)),
            &heap.strings,
            &heap.bigints,
        );
        assert_eq!(updated, Some(k as usize));
    }
    for k in 0..10 {
        let key = Value::from_i32(k);
        let got = table.probe_entry(0, key, &heap.strings, &heap.bigints);
        assert_eq!(got.map(|(_, v)| v.as_i32()), Some(Some(k * 100)));
    }
    let missing = Value::from_i32(99);
    assert!(
        table
            .probe_entry(0, missing, &heap.strings, &heap.bigints)
            .is_none()
    );
    assert!(!table.probe_has(0, missing, &heap.strings, &heap.bigints));
    assert_eq!(
        table.probe_update_indexed(
            0,
            missing,
            (missing, Value::from_i32(1)),
            &heap.strings,
            &heap.bigints,
        ),
        None
    );
}
