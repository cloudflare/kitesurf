// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for `StringArena::text_places` and `get_elem_by_name` text-keyed fast paths.
//! Covers cache hits, proven `StringId` reuse across young and lazy sweeps, bounds, and fallbacks.

use alloc::string::String;

use crate::heap::{ObjHeader, ObjectKind, SlabClass};
use crate::string::{MAX_CACHED_SHAPE, MISSING_OFFSET, TextPlaceSlot};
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
    slot.insert(max_shape, max_text, 4094);
    assert_eq!(slot.find(ShapeId(6), StringId::EMPTY), Some(7));
    assert_eq!(slot.find(max_shape, max_text), Some(4094));
    assert_eq!(slot.find(ShapeId(6), StringId(1 << 28)), None);

    slot.insert(ShapeId::EMPTY, StringId(10), 1);
    slot.insert(ShapeId::DICT, StringId(10), 1);
    slot.insert(ShapeId(MAX_CACHED_SHAPE), StringId(10), 1);
    slot.insert(ShapeId(7), StringId(1 << 28), 1);
    slot.insert(ShapeId(7), StringId(10), 4095);
    assert_eq!(slot.find(ShapeId(7), StringId(10)), None);

    let cloned = slot.clone();
    assert_eq!(cloned.find(ShapeId(6), StringId::EMPTY), None);
    assert_eq!(cloned.find(max_shape, max_text), None);
    slot.clear();
    assert_eq!(slot.find(ShapeId(6), StringId::EMPTY), None);
    assert_eq!(slot.find(max_shape, max_text), None);
}

#[test]
fn text_place_missing_slot_guard_invalidation_and_epoch_saturation() {
    let mut empty = TextPlaceSlot::empty();
    empty.insert_missing(ShapeId(6), StringId(45), 11, 5);
    assert_eq!(empty.find(ShapeId(6), StringId(45)), None);
    assert!(!empty.missing_valid(11, 5));

    let mut slot = TextPlaceSlot::allocated();
    slot.insert_missing(ShapeId(6), StringId(45), 0, 5);
    assert_eq!(slot.find(ShapeId(6), StringId(45)), None);
    assert!(!slot.missing_valid(0, 5));
    slot.insert_missing(ShapeId(6), StringId(45), 11, 5);
    assert_eq!(slot.find(ShapeId(6), StringId(45)), Some(MISSING_OFFSET));
    assert!(slot.missing_valid(11, 5));
    assert!(!slot.missing_valid(12, 5));
    assert!(!slot.missing_valid(11, 6));
    assert!(!slot.missing_valid(0, 5));
    slot.insert_missing(ShapeId(6), StringId(46), 11, 6);
    assert_eq!(slot.find(ShapeId(6), StringId(45)), None);
    assert_eq!(slot.find(ShapeId(6), StringId(46)), Some(MISSING_OFFSET));
    assert!(slot.missing_valid(11, 6));
    assert!(!slot.missing_valid(11, 5));
    let cloned = slot.clone();
    assert_eq!(cloned.find(ShapeId(6), StringId(46)), None);
    assert!(!cloned.missing_valid(11, 6));
    slot.clear();
    assert_eq!(slot.find(ShapeId(6), StringId(46)), None);
    assert!(!slot.missing_valid(11, 6));

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                r#"
            globalThis.fmt = {
                p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5,
                p6: 6, p7: 7, p8: 8, p9: 9, p10: 10, p11: 11,
            };
            globalThis.dashKey = "-";
            globalThis.commaKey = ",";
            globalThis.colonKey = ":";
            (() => {
                const fmt = globalThis.fmt;
                const d = globalThis.dashKey, c = globalThis.commaKey, z = "0";
                const p = "p11";
                const reads = [fmt[d], fmt[d], fmt[c], fmt[c], fmt[z], fmt[z]];
                return [
                    reads.every((v) => v === undefined),
                    Object.hasOwn(fmt, d),
                    Object.hasOwn(fmt, p),
                ].join("|");
            })()
            "#,
            )
            .expect("fmt misses"),
        "true|false|true"
    );
    let shape = global_shape(&mut engine, "fmt");
    let dash_id = global_string(&mut engine, "dashKey");
    if !cfg!(feature = "gc_zeal") {
        let vm = &engine.realm().vm;
        assert_eq!(
            vm.heap.strings.text_places.find(shape, dash_id),
            Some(MISSING_OFFSET)
        );
    }
    assert_eq!(
        engine
            .eval_script(
                r#"
            (() => {
                const fmt = globalThis.fmt;
                const d = globalThis.dashKey, z = "0";
                function fill12(o) {
                    o.p0 = 0; o.p1 = 1; o.p2 = 2; o.p3 = 3;
                    o.p4 = 4; o.p5 = 5; o.p6 = 6; o.p7 = 7;
                    o.p8 = 8; o.p9 = 9; o.p10 = 10; o.p11 = 11;
                    return o;
                }
                const custom = fill12(Object.create({ "-": "custom" }));
                const nullObj = fill12(Object.create(null));
                const el = fill12(Object.create(null));
                el[0] = 99;
                globalThis.customObj = custom;
                globalThis.nullObj = nullObj;
                globalThis.elObj = el;
                return [
                    custom[d], String(nullObj[d]), el[z],
                    custom[d], String(nullObj[d]),
                ].join("|");
            })()
            "#,
            )
            .expect("siblings"),
        "custom|undefined|99|custom|undefined"
    );
    assert_eq!(global_shape(&mut engine, "customObj"), shape);
    assert_eq!(global_shape(&mut engine, "nullObj"), shape);
    assert_eq!(
        engine
            .eval_script(
                r#"
            (() => {
                const fmt = globalThis.fmt;
                const d = globalThis.dashKey, c = globalThis.commaKey;
                const col = globalThis.colonKey;
                Object.prototype[d] = "proto-dash";
                try {
                    const missing = fmt[col];
                    const inherited = fmt[d];
                    const own = Object.hasOwn(fmt, d);
                    Object.defineProperty(Object.prototype, c, {
                        get() {
                            globalThis.commaGets = (globalThis.commaGets || 0) + 1;
                            return "proto-comma";
                        },
                        configurable: true,
                    });
                    const g1 = fmt[c], g2 = fmt[c];
                    return [
                        missing === undefined, inherited, own,
                        g1, g2, globalThis.commaGets,
                    ].join("|");
                } finally {
                    delete Object.prototype[d];
                    delete Object.prototype[c];
                }
            })()
            "#,
            )
            .expect("prototype mutation"),
        "true|proto-dash|false|proto-comma|proto-comma|2"
    );
    assert_eq!(
        engine
            .eval_script("fmt[dashKey]; 0")
            .expect("repopulate missing"),
        "0"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.heap.shapes.set_global_proto_epoch_u32_for_test(u32::MAX);
        let _ = vm.fresh_global_proto_epoch_u32();
        assert_eq!(vm.heap.strings.text_places.find(shape, dash_id), None);
    }
    assert_eq!(
        engine
            .eval_script("String(fmt[dashKey]) + '|' + fmt['p11']")
            .expect("after saturation"),
        "undefined|11"
    );
}

#[test]
fn loose_eq_static_and_dynamic_strings_and_coercions() {
    let mut engine = Engine::new().expect("engine");
    let got = engine
        .eval_script(
            r#"
        (() => {
            const out = [];
            const join2 = (a, b) => a + b;
            function check(a, b) {
                const eq = a == b;
                const ne = a != b;
                let branchEq = false;
                if (a == b) branchEq = true;
                let branchNe = false;
                if (a != b) branchNe = true;
                out.push([eq, ne, branchEq, branchNe].join(","));
            }
            check("\\", "\\");
            check("a", "\\");
            check("-", "\\");
            check("", "");
            check("", "a");
            check("a", "ab".slice(0, 1));
            check("", "x".slice(1));
            check(join2("ab", "c"), join2("a", "bc"));
            check(join2("ab", "c"), join2("a", "bd"));
            check("\u00e9", "\u00e9");
            check(join2("\u00e9", ""), join2("", "\u00e9"));
            check(join2("\u00e9", ""), join2("e", ""));
            check("0", 0);
            check("1", true);
            check("", false);
            check("", 0);
            check("\\", 0);
            check("a", null);
            check("a", undefined);
            check({ valueOf() { return "a"; } }, "a");
            return out.join("|");
        })()
        "#,
        )
        .expect("loose eq");
    let equal = [
        true, false, false, true, false, true, true, true, false, true, true, false, true, true,
        true, true, false, false, false, true,
    ];
    let mut expected = String::new();
    for (i, &is_equal) in equal.iter().enumerate() {
        if i > 0 {
            expected.push('|');
        }
        expected.push_str(if is_equal {
            "true,false,true,false"
        } else {
            "false,true,false,true"
        });
    }
    assert_eq!(got, expected);
}

#[test]
fn presized_overflow_add_outside_young_and_old_gc_barrier() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
    globalThis.make21 = () => ({
        p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7,
        p8: 8, p9: 9, p10: 10, p11: 11, p12: 12, p13: 13, p14: 14,
        p15: 15, p16: 16, p17: 17, p18: 18, p19: 19, p20: 20,
    });
    globalThis.add21 = (o, v) => { o.p21 = v };
    globalThis.add22 = (o, v) => { o.p22 = v };
    globalThis.add23 = (o, v) => { o.p23 = v };
    globalThis.oldObj = make21();
    (() => {
        const out = [];
        const k0 = "p0", k7 = "p7", k8 = "p8", k20 = "p20";
        for (let i = 0; i < 8; i++) {
            const o = make21();
            out.push([o[k0], o[k7], o[k8], o[k20]].join(","));
        }
        for (let i = 0; i < 12; i++) {
            const o = make21();
            add21(o, i);
            add22(o, i + 1);
            add23(o, i + 2);
        }
        return out.join("|");
    })()
"#;
    let expected_reads = "0,7,8,20|0,7,8,20|0,7,8,20|0,7,8,20\
    |0,7,8,20|0,7,8,20|0,7,8,20|0,7,8,20";
    assert_eq!(engine.eval_script(setup).expect("setup"), expected_reads);
    let old_id = {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.intern("oldObj");
        vm.global_binding(atom)
            .expect("oldObj")
            .value
            .as_object()
            .expect("object")
    };
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.heap.shape_of(old_id).is_dynamic());
        let (_, word1, word3) = vm.heap.array_header_words(old_id).expect("header");
        let buffer = crate::value::OverflowId::from_raw((word1 >> 32) as u32).expect("buffer");
        assert!(buffer.room() >= 16, "room {}", buffer.room());
        if !cfg!(feature = "gc_zeal") {
            assert_ne!(word3 as u16 & crate::heap::FLAG_CLEAN, 0);
        }
    }
    engine
        .eval_script(
            r#"
        (() => {
            const mk = (n) => "young" + n;
            const yObj1 = { tag: "young1" };
            const yObj2 = { tag: "young2" };
            const yStr1 = mk("str1");
            add21(oldObj, yObj1);
            add22(oldObj, yStr1);
            add23(oldObj, yObj2);
        })();
        0
        "#,
        )
        .expect("young writes");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut DefaultHost);
    }
    let read = r#"
    (() => {
        const o = oldObj;
        const k21 = "p21", k22 = "p22", k23 = "p23";
        return [o[k21].tag, o[k22], o[k23].tag].join("|");
    })()
"#;
    assert_eq!(
        engine.eval_script(read).expect("after young gc"),
        "young1|youngstr1|young2"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
        assert!(vm.heap.miscounted().is_empty());
    }
    assert_eq!(
        engine.eval_script(read).expect("after full gc"),
        "young1|youngstr1|young2"
    );
}
