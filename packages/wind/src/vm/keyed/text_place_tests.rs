// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for `StringArena::text_places` and `get_elem_by_name` text-keyed fast paths.
//! Covers cache hits, proven `StringId` reuse across young and lazy sweeps, bounds, and fallbacks.

use alloc::string::String;

use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::string::{MAX_CACHED_SHAPE, TextPlaceSlot};
use crate::value::{ShapeId, StringId, Value};
use crate::{DefaultHost, Engine};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn global_string(engine: &mut Engine, name: &str) -> StringId {
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom)
        .expect(name)
        .value
        .as_string()
        .expect("string global")
}

fn global_shape(engine: &mut Engine, name: &str) -> ShapeId {
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern(name);
    let id = vm
        .global_binding(atom)
        .expect(name)
        .value
        .as_object()
        .expect("object global");
    vm.heap.shape_of(id)
}

/// Inline slots, outside overflow slots, and `""` populate `text_places` and return exact values
/// across repeated reads without colliding with empty slots or failing on outside reads.
#[test]
fn text_place_cache_hits_inline_outside_and_empty_key() {
    let mut engine = Engine::new().expect("engine");
    let setup = "
        globalThis.wide = { a: 1, b: 2, '': 4 };
        for (let i = 0; i < 12; i++) wide['prop_slot_' + i] = 100 + i;
        function readWide(k) { return [wide[k], wide[k], wide[k]].join(','); }
        [readWide(''), readWide('b'), readWide('prop_slot_11'),
         readWide('prop_slot_0'), readWide('prop_slot_10')].join('|')
    ";
    assert_eq!(
        engine.eval_script(setup).expect("setup"),
        "4,4,4|2,2,2|111,111,111|100,100,100|110,110,110"
    );
    let shape = global_shape(&mut engine, "wide");
    assert!(shape.is_dynamic());
    if !cfg!(feature = "gc_zeal") {
        let vm = &engine.realm().vm;
        assert!(
            vm.heap
                .strings
                .text_places
                .find(shape, StringId::EMPTY)
                .is_some()
        );
    }
}

/// A dead computed key's `StringId` is reused by a different computed key reading another object
/// of the same shape after both a young collection and a stepwise sweep run to completion.
#[test]
fn text_place_cache_clears_when_freed_string_id_is_reused() {
    let mut engine = Engine::new().expect("engine");
    let setup = "
        globalThis.pfx = 'key_';
        globalThis.sfxAlpha = 'alpha';
        globalThis.sfxBravo = 'bravo';
        globalThis.obj1 = { key_alpha: 111, key_bravo: 222 };
        globalThis.obj2 = { key_alpha: 333, key_bravo: 444 };
        globalThis.probeKey = null;
        globalThis.probeKeys = [];
        function primeAlpha() {
            const k = pfx + sfxAlpha;
            probeKey = k;
            return obj1[k] + obj1[k] + obj1[k];
        }
        function readOldProbe() { return obj1[probeKey] + obj1[probeKey] + obj1[probeKey]; }
        function dropProbe() { probeKey = null; return 0; }
        function allocBravo() {
            const k = pfx + sfxBravo;
            probeKeys.push(k);
            probeKey = k;
            return obj2[k] + obj2[k];
        }
        0
    ";
    assert_eq!(engine.eval_script(setup).expect("setup"), "0");
    let shape1 = global_shape(&mut engine, "obj1");
    let shape2 = global_shape(&mut engine, "obj2");
    assert_eq!(shape1, shape2);
    assert!(shape1.is_dynamic());

    assert_eq!(
        engine.eval_script("primeAlpha()").expect("prime young"),
        "333"
    );
    let freed_id = global_string(&mut engine, "probeKey");
    assert!(freed_id.is_gc_managed());
    if !cfg!(feature = "gc_zeal") {
        assert!(
            engine
                .realm()
                .vm
                .heap
                .strings
                .text_places
                .find(shape1, freed_id)
                .is_some()
        );
    }
    assert_eq!(engine.eval_script("dropProbe()").expect("drop young"), "0");
    {
        let vm = &mut engine.realm_mut().vm;
        if cfg!(feature = "gc_zeal") {
            vm.collect_garbage(&mut DefaultHost);
        } else {
            let stats = vm.collect_young(&mut DefaultHost);
            assert!(stats.strings_freed > 0);
            assert!(vm.heap.strings.text_places.find(shape1, freed_id).is_none());
        }
    }
    let mut reused_young = false;
    for _ in 0..64 {
        assert_eq!(
            engine.eval_script("allocBravo()").expect("bravo young"),
            "888"
        );
        if global_string(&mut engine, "probeKey") == freed_id {
            reused_young = true;
            break;
        }
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(
            reused_young,
            "expected freed id {freed_id:?} to be reused after young GC"
        );
    }

    assert_eq!(
        engine
            .eval_script("probeKeys.length = 0; primeAlpha()")
            .expect("prime"),
        "333"
    );
    let lazy_id = global_string(&mut engine, "probeKey");
    assert!(lazy_id.is_gc_managed());
    let base = if !cfg!(feature = "gc_zeal") {
        let vm = &mut engine.realm_mut().vm;
        let frame = vm.heap.roots.push_frame();
        for _ in 0..176_000 {
            let id = vm
                .heap
                .alloc_object(SlabClass::Class4, ObjHeader::new(ObjectKind::Ordinary));
            vm.heap.roots.push(Value::from_object(id));
        }
        vm.collect_young(&mut DefaultHost);
        Some(frame)
    } else {
        None
    };
    assert_eq!(
        engine.eval_script("readOldProbe()").expect("reprime"),
        "333"
    );
    if !cfg!(feature = "gc_zeal") {
        assert!(
            engine
                .realm()
                .vm
                .heap
                .strings
                .text_places
                .find(shape1, lazy_id)
                .is_some()
        );
    }
    assert_eq!(engine.eval_script("dropProbe()").expect("drop lazy"), "0");
    {
        let vm = &mut engine.realm_mut().vm;
        if let Some(frame) = base {
            vm.heap.roots.pop_frame(frame);
        }
        vm.collect_all(&mut DefaultHost, false);
        if !cfg!(feature = "gc_zeal") {
            assert!(vm.heap.unswept.is_some());
            assert!(vm.heap.strings.text_places.find(shape1, lazy_id).is_none());
        }
        while vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
        }
        assert!(vm.heap.strings.unswept.is_none());
    }
    let mut reused_lazy = false;
    for _ in 0..64 {
        assert_eq!(
            engine.eval_script("allocBravo()").expect("bravo lazy"),
            "888"
        );
        if global_string(&mut engine, "probeKey") == lazy_id {
            reused_lazy = true;
            break;
        }
    }
    if !cfg!(feature = "gc_zeal") {
        assert!(
            reused_lazy,
            "expected freed id {lazy_id:?} to be reused after lazy sweep"
        );
    }
}

/// Accessors, shared-shape distinct prototypes, shape mutations, dense elements, proxies, and
/// string indexing (short, long, static, non-ASCII, out-of-bounds, symbol) all stay exact.
#[test]
fn text_place_cache_fallbacks_and_string_indexing_edge_cases() {
    let source = "(() => {
        let gets = 0;
        const acc = { get g() { gets++; return gets; } };
        Object.defineProperty(acc, 's', { set() {} });
        const gk = 'g', sk = 's';
        const aRes = [acc[gk], acc[gk], acc[gk], String(acc[sk]), String(acc[sk])].join(',');
        const p1 = { inh: 'p1' }, p2 = { inh: 'p2' };
        const o1 = Object.create(p1); o1.own = 1;
        const o2 = Object.create(p2); o2.own = 2;
        const ik = 'inh', ok = 'own';
        const protoRes = [o1[ok], o2[ok], o1[ok], o1[ik], o2[ik], o1[ik]].join(',');
        const mut = { x: 10, y: 20 };
        const xk = 'x', yk = 'y';
        const m1 = mut[xk] + mut[xk];
        delete mut.x;
        const m2 = String(mut[xk]);
        let yCalls = 0;
        Object.defineProperty(mut, 'y', { get() { yCalls++; return 50 + yCalls; } });
        const m3 = mut[yk] + ',' + mut[yk];
        const el = { a: 7 }; el[0] = 99;
        const elRes = el['a'] + ',' + el['0'];
        let pCalls = 0;
        const px = new Proxy({ a: 5 }, { get(t, k) { pCalls++; return t[k] + pCalls; } });
        const pxRes = px['a'] + ',' + px['a'];
        const longAscii = '0123456789abcdef';
        const nonAscii = 'caf\\u00e9';
        const strRes = [
            'hello world'[4], 'hello world'[0], 'a'[0], longAscii[15], nonAscii[3],
            String('abc'[9]), String('abc'[-1]), typeof 'hi'[Symbol.iterator],
        ].join(',');
        return [aRes, protoRes, m1, m2, m3, elRes, pxRes, strRes].join('|');
    })()";
    assert_eq!(
        eval(source),
        "1,2,3,undefined,undefined|1,2,1,p1,p2,p1|20|undefined|51,52|7,99|6,7|o,h,a,f,\u{e9},undefined,undefined,function"
    );
}

/// Boundary checks on `TextPlaceSlot`: empty placeholder, max valid shape/text/offset,
/// out-of-range rejection without bit-aliasing on lookup, and clean clones.
#[test]
fn text_place_slot_bounds_and_clone_invariants() {
    let mut empty = TextPlaceSlot::empty();
    empty.insert(ShapeId(6), StringId::EMPTY, 1);
    assert_eq!(empty.find(ShapeId(6), StringId::EMPTY), None);
    assert_eq!(empty.clone().find(ShapeId(6), StringId::EMPTY), None);

    let mut slot = TextPlaceSlot::allocated();
    let max_shape = ShapeId(MAX_CACHED_SHAPE - 1);
    let max_text = StringId((1 << 28) - 1);
    slot.insert(ShapeId(6), StringId::EMPTY, 7);
    slot.insert(max_shape, max_text, 4095);
    assert_eq!(slot.find(ShapeId(6), StringId::EMPTY), Some(7));
    assert_eq!(slot.find(max_shape, max_text), Some(4095));
    assert_eq!(slot.find(ShapeId(6), StringId(1 << 28)), None);

    slot.insert(ShapeId::EMPTY, StringId(10), 1);
    slot.insert(ShapeId::DICT, StringId(10), 1);
    slot.insert(ShapeId(MAX_CACHED_SHAPE), StringId(10), 1);
    slot.insert(ShapeId(7), StringId(1 << 28), 1);
    slot.insert(ShapeId(7), StringId(10), 4096);
    assert_eq!(slot.find(ShapeId(7), StringId(10)), None);

    let cloned = slot.clone();
    assert_eq!(cloned.find(ShapeId(6), StringId::EMPTY), None);
    assert_eq!(cloned.find(max_shape, max_text), None);
    slot.clear();
    assert_eq!(slot.find(ShapeId(6), StringId::EMPTY), None);
    assert_eq!(slot.find(max_shape, max_text), None);
}
