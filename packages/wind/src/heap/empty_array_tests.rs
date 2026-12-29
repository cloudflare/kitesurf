// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::vec;
use alloc::vec::Vec;
#[cfg(not(feature = "gc_zeal"))]
use alloc::string::String;

use crate::heap::{BufferBytes, ElementsKind, Heap, UpvalueCell};
#[cfg(not(feature = "gc_zeal"))]
use crate::heap::{WeakMapData, WeakSetData, room};
use crate::value::Value;
use crate::{DefaultHost, Engine};

#[test]
fn empty_arrays_push_bit_and_gc_write_barrier() {
    for expr in [
        "[]",
        "new Array()",
        "Array(0)",
        "Object.keys({})",
        "''.split('', 0)",
        "[1].slice(1)",
    ] {
        let mut engine = Engine::new().expect("engine");
        let value = engine.eval_value(expr).expect(expr);
        let id = value.as_object().expect(expr);
        assert_eq!(engine.realm().vm.heap.elements_of(id), None, "{expr}");
    }
    let mut engine = Engine::new().expect("engine");
    let script = r#"(() => {
        [1].push(2);
        const log = [];
        const a = [];
        log.push(a.length, a.pop());
        a.push(10);
        log.push(a.length, a[0]);
        const b = [];
        b[0] = 42;
        log.push(b.length, b[0]);
        const f = Object.freeze([]);
        try { f.push(1); } catch (e) { log.push(e.name); }
        log.push(f.length);
        Object.defineProperty(Array.prototype, "0", {
            set(v) { log.push("set:" + v); },
            configurable: true,
        });
        try {
            const c = [];
            c.push(7);
            const d = [];
            d[0] = 8;
            log.push("lens:" + c.length + "," + d.length);
        } finally {
            delete Array.prototype[0];
        }
        return log.join("|");
    })()"#;
    let output = engine.eval_script(script).expect("script");
    assert_eq!(output, "0||1|10|1|42|TypeError|0|set:7|set:8|lens:1,0");
    engine
        .eval_script("var oldPush = []; var oldIdx = []; 0")
        .expect("init");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine
        .eval_script("oldPush.push({ k: 77 }); oldIdx[0] = { k: 88 }; 0")
        .expect("write");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("oldPush[0].k + ',' + oldIdx[0].k")
            .expect("read"),
        "77,88"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn empty_arrays_in_and_out_of_rounds() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"(() => {
        let n = 0;
        const e = [];
        e.forEach(() => { n++; });
        const mapped = e.map(() => { n++; return 1; });
        const filtered = e.filter(() => { n++; return true; });
        const found = e.find(() => { n++; return true; });
        const every = e.every(() => { n++; return true; });
        const some = e.some(() => { n++; return true; });
        const reduced = e.reduce((a, b) => { n++; return a + b; }, 9);
        return [
            n,
            mapped.length,
            filtered.length,
            found,
            every,
            some,
            reduced,
            [1, 2, 3].filter(() => false).length,
            [1, 2, 3, 4].filter(x => x % 2 === 0).join(","),
            [1.5, 0.5, 2.5].filter(x => x > 1).join(","),
            ["a", "b", "c"].filter(x => x !== "b").join(","),
        ].join("|");
    })()"#;
    let output = engine.eval_script(script).expect("script");
    assert_eq!(output, "0|0|0||true|false|9|0|2,4|1.5,2.5|a,c");
    for expr in [
        "[].map(x => x)",
        "[].filter(() => true)",
        "[1, 2, 3].filter(() => false)",
    ] {
        let value = engine.eval_value(expr).expect(expr);
        let id = value.as_object().expect(expr);
        assert_eq!(engine.realm().vm.heap.elements_of(id), None, "{expr}");
    }
    engine
        .eval_script("var kept = [{ v: 21 }, { v: 42 }].filter((o) => o.v > 0); 0")
        .expect("filter objects");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("kept[0].v + ',' + kept[1].v")
            .expect("read"),
        "21,42"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn empty_arrays_in_spread_calls() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"(() => {
        function cnt(...args) { return args.length; }
        function join(...args) { return args.join(","); }
        class Box { constructor(...args) { this.n = args.length; } }
        return [
            cnt(...[]),
            join(...[], 1, ...[], 2, ...[]),
            new Box(...[]).n,
            Math.max(...[], 3, ...[], 7),
            [...[], 1, ...[]].join(","),
        ].join("|");
    })()"#;
    let output = engine.eval_script(script).expect("script");
    assert_eq!(output, "0|1,2|0|7|1");
}

#[test]
fn empty_arrays_in_sort_collections_shared_and_sparse() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"(() => {
        let cmpCalls = 0;
        const cmp = (a, b) => { cmpCalls++; return a - b; };
        const log = [
            [].sort().length,
            [].sort(cmp).length,
            [].toSorted().length,
            [].toSorted(cmp).length,
            cmpCalls,
            new Set([]).size,
            new Map([]).size,
            new Map([[]]).size,
            new Set([1, ...[]]).has(1),
            new Set([1, ...[]]).size,
            [].join(","),
            [].join(),
        ];
        try {
            [].join({ toString() { throw new Error("sep-err"); } });
            log.push("no-throw");
        } catch (e) {
            log.push(e.message);
        }
        try {
            [].join(Symbol("s"));
            log.push("no-sym");
        } catch (e) {
            log.push(e.name);
        }
        log.push(
            [].indexOf(1),
            [].includes(1),
            [].lastIndexOf(1),
            Object.keys({}).length,
            "".split("", 0).length,
            "".split("").length,
        );
        const sp = new Array(200000);
        sp[199999] = 9;
        log.push(sp.length, sp[199999], 0 in sp);
        return log.join("|");
    })()"#;
    let output = engine.eval_script(script).expect("script");
    assert_eq!(
        output,
        "0|0|0|0|0|0|0|1|true|1|||sep-err|TypeError|-1|false|-1|0|0|0|200000|9|false"
    );
    for expr in ["[].sort()", "[].toSorted((a, b) => a - b)"] {
        let value = engine.eval_value(expr).expect(expr);
        let id = value.as_object().expect(expr);
        assert_eq!(engine.realm().vm.heap.elements_of(id), None, "{expr}");
    }
    let set = engine.eval_value("new Set([])").expect("set");
    let set_id = set.as_object().expect("set");
    assert_eq!(engine.realm().vm.heap.header(set_id).payload, 0);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn ensure_arena_room_clears_old_bytes_for_multiple_imminent_arenas() {
    let mut heap = Heap::new();
    while heap.weak_maps.imminent_growth().is_none() {
        heap.weak_maps.alloc_raw(WeakMapData::default());
    }
    let first = heap.weak_maps.imminent_growth().expect("weak_maps");
    room::set_force_move_cells(true);
    heap.ensure_arena_room();
    assert_eq!(heap.last_room_request, (first.0, first.2));
    while heap.weak_sets.imminent_growth().is_none() {
        heap.weak_sets.alloc_raw(WeakSetData::default());
    }
    let second = heap.weak_sets.imminent_growth().expect("weak_sets");
    let before = heap.cells.as_ptr();
    heap.ensure_arena_room();
    room::set_force_move_cells(false);
    let expected_ptr = if first.1 >= second.1 {
        first.0
    } else {
        second.0
    };
    assert_eq!(heap.last_room_request, (expected_ptr, first.2 + second.2));
    assert_ne!(heap.cells.as_ptr(), before);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn ensure_arena_room_rechecks_in_final_quarter_of_lookahead() {
    let mut heap = Heap::new();
    while heap.weak_maps.imminent_growth().is_none() {
        heap.weak_maps.alloc_raw(WeakMapData::default());
    }
    let first = heap.weak_maps.imminent_growth().expect("first imminent");
    assert_eq!(first.0 & 1, 0);
    room::set_force_move_cells(true);
    heap.ensure_arena_room();
    let after_first = heap.cells.as_ptr();
    // Repeated checks within the first tier deduplicate without moving `cells`.
    // Reaching the final quarter sets the urgent bit so a shrunk gap is re-checked.
    heap.ensure_arena_room();
    assert_eq!(heap.cells.as_ptr(), after_first);
    while heap
        .weak_maps
        .imminent_growth()
        .is_some_and(|r| r.0 & 1 == 0)
    {
        heap.weak_maps.alloc_raw(WeakMapData::default());
    }
    let urgent = heap.weak_maps.imminent_growth().expect("urgent imminent");
    assert_eq!(urgent.0, first.0 | 1);
    heap.ensure_arena_room();
    room::set_force_move_cells(false);
    assert_ne!(heap.cells.as_ptr(), after_first);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn large_view_clears_on_table_growth_and_arena_room_checks() {
    let mut heap = Heap::new();
    let medium_bytes = vec![0xe9; 256 * 1024];
    let large_bytes = vec![0xe9; 512 * 1024];
    let medium = heap.strings.intern_latin1(&medium_bytes);
    let large = heap.strings.intern_latin1(&large_bytes);
    let cache = |heap: &mut Heap, id| {
        heap.strings.with_view(id, false, |view| match view {
            crate::string::TextView::Wide(units) => units.len(),
            crate::string::TextView::Ascii(_) => 0,
        })
    };
    // Views below 1 MiB (512K UTF-16 units) stay cached across page opens and table growth.
    // Otherwise medium regex subjects would re-widen repeatedly in tight loops.
    assert_eq!(cache(&mut heap, medium), 256 * 1024);
    heap.ensure_arena_room();
    assert!(!heap.strings.view_is_empty());
    let needed = heap.cells.capacity() - heap.cells.len() + 1;
    heap.reserve_granules(needed);
    assert!(!heap.strings.view_is_empty());

    // Views of at least 1 MiB clear on both `ensure_arena_room` and `reserve_granules`.
    // Clearing before arena or table growth keeps multi-MiB caches from pinning `cells`.
    assert_eq!(cache(&mut heap, large), 512 * 1024);
    assert!(!heap.strings.view_is_empty());
    heap.ensure_arena_room();
    assert!(heap.strings.view_is_empty());

    assert_eq!(cache(&mut heap, large), 512 * 1024);
    let needed = heap.cells.capacity() - heap.cells.len() + 1;
    heap.reserve_granules(needed);
    assert!(heap.strings.view_is_empty());
}

#[test]
fn inline_i32_and_inline_value_storage_and_transitions() {
    use crate::heap::{FLAG_INLINE_ELEMENTS, ObjectKind, SlabClass};

    fn kind_of(engine: &mut Engine, source: &str) -> ElementsKind {
        let value = engine.eval_value(source).expect(source);
        let id = value.as_object().expect(source);
        let heap = &engine.realm().vm.heap;
        let elements = heap.elements_of(id).expect(source);
        heap.elements.get(elements).cloned().expect(source)
    }
    fn assert_inline(engine: &mut Engine, source: &str, len: u32, cap: u8, class: SlabClass) {
        let script = alloc::format!("var __inline_value = {source}; __inline_value");
        let value = engine.eval_value(&script).expect(source);
        let id = value.as_object().expect(source);
        let heap = &engine.realm().vm.heap;
        let header = heap.header(id);
        assert_eq!(header.kind, ObjectKind::Array, "{source}");
        assert_eq!(header.elements, None, "{source}");
        assert_ne!(header.flags & FLAG_INLINE_ELEMENTS, 0, "{source}");
        assert_eq!(header.aux_u32, len, "{source}");
        assert_eq!(header.inline_cap, cap, "{source}");
        assert_eq!(heap.class_of_granule(id.raw()), Some(class), "{source}");
    }
    let mut engine = Engine::new().expect("engine");
    let value = engine.eval_value("[]").expect("empty");
    let id = value.as_object().expect("empty");
    let header = engine.realm().vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::Array);
    assert_eq!(header.elements, None);
    assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(header.inline_cap, 0);
    assert_eq!(
        engine.realm().vm.heap.class_of_granule(id.raw()),
        Some(SlabClass::Class0)
    );
    for (source, len, cap, class) in [
        ("[1, 2]", 2u32, 2u8, SlabClass::Class1),
        ("[1, 2, 3]", 3, 4, SlabClass::Class2),
        ("((v) => [1, 2, 3, v])(4)", 4, 4, SlabClass::Class2),
    ] {
        assert_inline(&mut engine, source, len, cap, class);
        let script = alloc::format!("var __inline_value = {source}; __inline_value");
        let value = engine.eval_value(&script).expect(source);
        let id = value.as_object().expect(source);
        let heap = &engine.realm().vm.heap;
        for i in 0..len {
            assert_eq!(
                heap.inline_value(id, i as u8).as_i32(),
                Some((i + 1) as i32),
                "{source}"
            );
        }
        if len < u32::from(cap) {
            assert!(heap.inline_value(id, len as u8).is_empty(), "{source}");
        }
        let elements = engine
            .realm_mut()
            .vm
            .heap
            .own_elements(id)
            .expect("materialize");
        let heap = &engine.realm().vm.heap;
        let header = heap.header(id);
        assert_eq!(header.elements, Some(elements), "{source}");
        assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0, "{source}");
        assert_eq!(header.aux_u32, 0, "{source}");
        for slot in 0..cap {
            assert!(heap.inline_value(id, slot).is_undefined(), "{source}");
        }
    }
    let value = engine.eval_value("[1, 2, 3, 4, 5]").expect("five");
    let id = value.as_object().expect("five");
    let header = engine.realm().vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::Array);
    assert!(header.elements.is_some());
    assert_eq!(header.flags & FLAG_INLINE_ELEMENTS, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(
        engine.realm().vm.heap.class_of_granule(id.raw()),
        Some(SlabClass::Class0)
    );
    let i32_cases = [
        ("var __one = [1]; __one", 1u8, [1, 0, 0]),
        (
            "var b = []; b.push(1); b.push(2); b.push(3); b",
            3u8,
            [1, 2, 3],
        ),
    ];
    for (source, len, data) in i32_cases {
        let kind = kind_of(&mut engine, source);
        let bytes = kind.buffer_bytes();
        assert!(
            matches!(kind, ElementsKind::InlineI32 { len: l, data: d } if l == len && d == data),
            "{source}: {kind:?}"
        );
        assert_eq!(bytes, 0, "{source}");
    }
    for source in [
        "var __s = ['a']; __s",
        "/x/.exec('x')",
        "var a = []; a.push('x'); a",
    ] {
        let kind = kind_of(&mut engine, source);
        let bytes = kind.buffer_bytes();
        assert!(
            matches!(kind, ElementsKind::InlineValue(_)),
            "{source}: {kind:?}"
        );
        assert_eq!(bytes, 0, "{source}");
    }
    assert!(matches!(
        kind_of(&mut engine, "var b = [1, 2, 3]; b.push(4); b"),
        ElementsKind::PackedI32(data) if data == [1, 2, 3, 4]
    ));
    assert!(matches!(
        kind_of(&mut engine, "var f = []; f.push(1.5); f.push(2); f"),
        ElementsKind::PackedF64(data) if data == [1.5, 2.0]
    ));
    assert!(matches!(
        kind_of(&mut engine, "var c = [1, 2, 3]; c[1] = 2.5; c"),
        ElementsKind::PackedF64(data) if data == [1.0, 2.5, 3.0]
    ));
    assert!(matches!(
        kind_of(&mut engine, "var d = ['a']; delete d[0]; d"),
        ElementsKind::PackedValues(data) if data.len() == 1 && data[0].is_empty()
    ));
}

#[test]
fn inline_elements_preserve_all_array_ops_and_gc_barriers() {
    let mut engine = Engine::new().expect("engine");
    let script = r#"(() => {
        const log = [];
        const a = [10, 20, 30];
        a[1] = 25;
        log.push(a[0] + ',' + a[1] + ',' + a[2]);
        log.push([1, 2, 3].slice(3).join(','));
        const r = [1, 2, 3];
        r.reverse();
        log.push(r.join(','));
        const cw = [1, 2, 3];
        cw.copyWithin(0, 1);
        log.push(cw.join(','));
        const s = [7, 8, 9];
        log.push(s.shift(), s.shift(), s.shift(), s.length);
        const p = [4, 5];
        log.push(p.pop(), p.pop(), p.length);
        const d = ['a', 'z'];
        delete d[0];
        log.push(d[1], d[0] === undefined ? 'a' : d[0], d.length - 2, d.length - 1, 0 in d);
        const pv = ['p'];
        pv.push('q');
        log.push(pv.join(','));
        const fv = [];
        fv.push(1.5);
        fv.push(2);
        log.push(fv.join(','));
        log.push([1, 2, 3].concat(['b']).join(','));
        log.push(['b'].concat([1, 2]).join(','));
        log.push([1, 2, 3].slice(1).join(','));
        log.push([1, 2, 3].indexOf(1), ['q'].includes('q'), [1, 2, 3].lastIndexOf(2));
        const so = [3, 1, 2];
        so.sort();
        log.push(so.join(','));
        log.push(['m'].toSorted().join(','));
        function fmt(...args) { return args.join(':'); }
        log.push(fmt(...[1, 2, 3]), fmt(...['v']));
        log.push(fmt.apply(null, [1, 2, 3]), fmt.apply(null, ['v']));
        log.push(JSON.stringify([1, 2, 3]));
        log.push(JSON.stringify(['v']));
        log.push(new Set([1, 2, 3]).size, new Set(['v']).size);
        const m = /foo/.exec('xxfooyy');
        log.push(m[0], m.length);
        const sh = 'only'.split(',');
        const sh2 = 'only'.split(',');
        sh[0] = 'mut';
        log.push(sh[0], sh2[0]);
        let sum = 0;
        for (const v of [1, 2, 3]) sum += v;
        log.push(sum);
        return log.join('|');
    })()"#;
    let output = engine.eval_script(script).expect("script");
    assert_eq!(
        output,
        r#"10,25,30||3,2,1|2,3,3|7|8|9|0|5|4|0|z|a|0|1|false|p,q|1.5,2|1,2,3,b|b,1,2|2,3|0|true|1|1,2,3|m|1:2:3|v|1:2:3|v|[1,2,3]|["v"]|3|1|foo|1|mut|only|6"#
    );
    engine
        .eval_script("var oldV = ['init']; var oldV2 = [{ k: 11 }]; 0")
        .expect("init");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine
        .eval_script("oldV[0] = { k: 99 }; oldV2.push({ k: 22 }); 0")
        .expect("write");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("oldV[0].k + ',' + oldV2[0].k + ',' + oldV2[1].k")
            .expect("read"),
        "99,11,22"
    );
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn drop_raw_and_dense_array_alloc_keep_accounting_and_reuse_exact() {
    let mut arena = crate::heap::Arena::<ElementsKind>::new();
    let inline_i = arena.alloc_raw(ElementsKind::InlineI32 {
        len: 3,
        data: [1, 2, 3],
    });
    let inline_v = arena.alloc_raw(ElementsKind::InlineValue(crate::value::Value::from_i32(7)));
    let packed_i = arena.alloc_raw(ElementsKind::PackedI32(vec![1, 2, 3, 4]));
    let packed_v = arena.alloc_raw(ElementsKind::PackedValues(vec![
        crate::value::Value::from_i32(1),
        crate::value::Value::from_i32(2),
    ]));
    let empty = arena.alloc_raw(ElementsKind::Empty);
    assert_eq!(arena.live_len(), 5);
    assert!(arena.buffer_bytes() > 0);
    arena.drop_raw(packed_i);
    arena.drop_raw(packed_i); // double-drop is a no-op
    arena.drop_raw(9999); // out-of-bounds drop is a no-op
    arena.drop_raw(inline_i);
    arena.drop_raw(inline_v);
    arena.drop_raw(packed_v);
    arena.drop_raw(empty);
    assert_eq!(arena.live_len(), 0);
    assert_eq!(arena.buffer_bytes(), 0);
    let reused = arena.alloc_raw(ElementsKind::InlineI32 {
        len: 2,
        data: [9, 8, 0],
    });
    assert_eq!(reused, empty);
    assert_eq!(arena.live_len(), 1);
    assert_eq!(arena.buffer_bytes(), 0);

    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "(function() { \
                 const src = [1, 2, 3, 4]; \
                 const strs = ['a', 'b', 'c', 'd']; \
                 const obj = { a: 1, b: 2, c: 3 }; \
                 let total = 0; \
                 for (let i = 0; i < 20; i++) { \
                     total += src.slice(1).length + src.concat(src).length \
                         + strs.join(',').length + Object.entries(obj).length \
                         + [i, i + 1, i + 2].length + [].slice(0).length; \
                 } \
                 return total; \
             })()",
        )
        .expect("loop");
    assert_eq!(out, "480");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(engine.realm().vm.heap.miscounted(), []);
}

#[test]
fn upvalues_and_elements_growth_at_exact_capacity_preserves_every_slot() {
    let mut heap = Heap::new();
    let mut upvals = Vec::new();
    let mut i = 0i32;
    while !heap.upvalues.at_capacity_for_room() {
        upvals.push((
            i,
            heap.alloc_upvalue(UpvalueCell::closed(Value::from_i32(i))),
        ));
        i += 1;
    }
    let boundary = upvals.len();
    for _ in 0..16 {
        upvals.push((
            i,
            heap.alloc_upvalue(UpvalueCell::closed(Value::from_i32(i))),
        ));
        i += 1;
    }
    for idx in [0, boundary / 2, boundary - 1, boundary, upvals.len() - 1] {
        let (expected, id) = upvals[idx];
        let got = heap
            .upvalues
            .get_raw(id.raw())
            .and_then(|c| c.closed_value());
        assert_eq!(got, Some(Value::from_i32(expected)));
    }

    let mut heap = Heap::new();
    let mut elems = Vec::new();
    let mut j = 0i32;
    while !heap.elements.slots.at_capacity_for_room() {
        let kind = ElementsKind::InlineI32 {
            len: 1,
            data: [j, 0, 0],
        };
        elems.push((j, heap.alloc_elements(kind)));
        j += 1;
    }
    let elem_boundary = elems.len();
    for _ in 0..16 {
        let kind = ElementsKind::InlineI32 {
            len: 1,
            data: [j, 0, 0],
        };
        elems.push((j, heap.alloc_elements(kind)));
        j += 1;
    }
    for idx in [
        0,
        elem_boundary / 2,
        elem_boundary - 1,
        elem_boundary,
        elems.len() - 1,
    ] {
        let (expected, id) = elems[idx];
        assert!(matches!(
            heap.elements.get(id),
            Some(ElementsKind::InlineI32 { len: 1, data }) if data[0] == expected
        ));
    }

    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var fns = [], arrs = []; \
             for (let i = 0; i < 64; i++) { \
                 let x = i, y = i * 2; \
                 let a = [x, y, x + y]; \
                 fns.push(() => { x += 3; a[0] = x; return a[0] + y + a[2]; }); \
                 arrs.push(a); \
             } 0",
        )
        .expect("setup");
    engine.realm_mut().vm.heap.ensure_room_below(256 * 1024);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let out = engine
        .eval_script(
            "var s = 0; for (let i = 0; i < fns.length; i++) s += fns[i](); \
             s + ':' + arrs[63].join(',')",
        )
        .expect("run");
    assert_eq!(out, "12288:66,126,189");
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn room_checks_move_cells_for_microtasks_upvalues_elements_and_begin_collection() {
    room::set_force_move_cells(true);

    let mut heap = Heap::new();
    let b0 = heap.cells.as_ptr();
    heap.ensure_room_below(256 * 1024);
    let b1 = heap.cells.as_ptr();
    assert_ne!(b1, b0);
    heap.ensure_room_below(256 * 1024);
    assert_ne!(heap.cells.as_ptr(), b1);

    let mut heap = Heap::new();
    while !heap.upvalues.at_capacity_for_room() {
        heap.upvalues.alloc_id(UpvalueCell::default());
    }
    let before = heap.cells.as_ptr();
    let _ = heap.alloc_upvalue(UpvalueCell::default());
    assert_ne!(heap.cells.as_ptr(), before);

    let mut heap = Heap::new();
    while !heap.elements.slots.at_capacity_for_room() {
        heap.elements.alloc(ElementsKind::Empty);
    }
    let before = heap.cells.as_ptr();
    let _ = heap.alloc_elements(ElementsKind::Empty);
    assert_ne!(heap.cells.as_ptr(), before);

    let mut heap = Heap::new();
    while heap.weak_maps.imminent_growth().is_none() {
        heap.weak_maps.alloc_raw(WeakMapData::default());
    }
    let before = heap.cells.as_ptr();
    let mut work = crate::gc::Work::default();
    let _ = heap.begin_collection(&mut work);
    assert_ne!(heap.cells.as_ptr(), before);

    room::set_force_move_cells(false);
}

#[test]
fn large_new_array_and_set_length_preserve_holes_and_entries() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "const a = new Array(20000); \
             a[0] = 7; \
             a[19999] = 42; \
             const b = []; \
             b.length = 20000; \
             b[19999] = 99; \
             const c = [1, 2, 3]; \
             c.length = 20000; \
             const cGrow = [c.length, c[2], 3 in c].join(','); \
             c.length = 17000; \
             const cShrink = [c.length, c[0] + c[1] + c[2], 16999 in c].join(','); \
             const parts = []; \
             for (let i = 0; i < 100; i++) parts.push('\"k' + i + '\":' + i); \
             parts.push('\"k5\":555'); \
             const o = JSON.parse('{' + parts.join(',') + '}'); \
             const keys = Object.keys(o); \
             [a.length, 0 in a, 1 in a, 19999 in a, a[0] + a[19999], \
              b.length, 0 in b, 19999 in b, b[19999], \
              cGrow, cShrink, \
              keys.length, keys[5], o.k5, keys[99], o.k99].join('|')",
        )
        .expect("eval");
    assert_eq!(
        out,
        "20000|true|false|true|49|20000|false|true|99|20000,3,false|17000,6,false|100|k5|555|k99|99"
    );
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn room_checks_move_cells_for_large_arrays_and_json_dicts() {
    use core::fmt::Write;

    room::set_force_move_cells(true);

    let mut heap = Heap::new();
    let b0 = heap.cells.as_ptr();
    heap.ensure_growth_room_below(0x1000, 64 * 1024, 128 * 1024);
    let b1 = heap.cells.as_ptr();
    assert_ne!(b1, b0);
    heap.ensure_growth_room_below(0x1000, 64 * 1024, 128 * 1024);
    assert_ne!(heap.cells.as_ptr(), b1);

    let mut engine = Engine::new().expect("engine");
    engine.eval_script("var b = [], c = [1]; 0").expect("init");
    let before = engine.realm().vm.heap.cells.as_ptr();
    let vm = &mut engine.realm_mut().vm;
    let _ = crate::builtins::array_with_len_proto(vm, 100, None).expect("array");
    assert_eq!(engine.realm().vm.heap.cells.as_ptr(), before);

    let before = engine.realm().vm.heap.cells.as_ptr();
    let vm = &mut engine.realm_mut().vm;
    let _ = crate::builtins::array_with_len_proto(vm, 20_000, None).expect("array");
    assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before);

    let before = engine.realm().vm.heap.cells.as_ptr();
    engine.eval_script("b.length = 20000; 0").expect("attach");
    assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before);

    let before = engine.realm().vm.heap.cells.as_ptr();
    engine.eval_script("c.length = 20000; 0").expect("grow");
    assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before);

    let before = engine.realm().vm.heap.cells.as_ptr();
    engine.eval_script("c.length = 17000; 0").expect("shrink");
    assert_eq!(engine.realm().vm.heap.cells.as_ptr(), before);

    let mut heap = Heap::new();
    let mut atoms = crate::atom::AtomTable::new();
    let mut json = String::from("{");
    for i in 0..8500 {
        if i > 0 {
            json.push(',');
        }
        let _ = write!(json, "\"k{i}\":{i}");
    }
    json.push_str(",\"k7\":777}");
    let before = heap.cells.as_ptr();
    let val =
        crate::builtins::json_codec::json_parse_into_heap(&json, &mut heap, &mut atoms, None, None)
            .expect("parse large dict");
    assert_ne!(heap.cells.as_ptr(), before);
    let obj = val.as_object().expect("object");
    let header = heap.header(obj);
    assert_eq!(header.shape, crate::value::ShapeId::DICT);
    let dict = heap.dicts.get_raw(header.aux).expect("dict");
    assert_eq!(dict.len(), 8500);
    let k0 = atoms.intern("k0");
    let k7 = atoms.intern("k7");
    let klast = atoms.intern("k8499");
    assert_eq!(dict.get(k0).map(|e| e.value), Some(Value::from_i32(0)));
    assert_eq!(dict.get(k7).map(|e| e.value), Some(Value::from_i32(777)));
    assert_eq!(
        dict.get(klast).map(|e| e.value),
        Some(Value::from_i32(8499))
    );

    room::set_force_move_cells(false);
}

#[test]
fn large_json_regex_and_eval_preserve_results_with_room_checks() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            r#"
            let s = "abcdefghij";
            for (let i = 0; i < 14; i++) s = s + s;
            const parsed = JSON.parse('{"k":"' + s + '","n":7}');
            const wide = "a".repeat(35000) + "\u20AC42" + "b".repeat(35000);
            const re = /\u20AC(\d+)/;
            const m1 = re.exec(wide);
            const m2 = re.exec(wide);
            let r = "x".repeat(35000);
            r = (r + r) + (r + "y".repeat(35000));
            const pad = " ".repeat(135000);
            const ev = eval(pad + "(40 + 2)");
            [parsed.k.length, parsed.k[0], parsed.n, m1[1], m2[1],
             r.charCodeAt(139999), r.codePointAt(0), r[105000], ev].join("|")
            "#,
        )
        .expect("eval");
    assert_eq!(out, "163840|a|7|42|42|121|120|y|42");
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn room_checks_move_cells_for_large_strings_views_parses_and_shapes() {
    use crate::atom::Atom;
    use crate::heap::GRANULE_BYTES;
    use crate::shape::PropertyFlags;
    use crate::string::{JsStringData, TextView, WIDE_PARENT};
    use crate::value::ShapeId;

    room::set_force_move_cells(true);

    let mut heap = Heap::new();
    let flat_ascii = heap.strings.intern_ascii(&vec![b'a'; 140_000]);
    let before = heap.cells.as_ptr();
    heap.ensure_parse_text_room(flat_ascii);
    assert_eq!(heap.cells.as_ptr(), before);

    let a500 = heap.strings.intern_ascii(&vec![b'a'; 500]);
    let short_rope = heap.strings.concat(a500, a500).expect("concat");
    let before = heap.cells.as_ptr();
    heap.ensure_parse_text_room(short_rope);
    assert_eq!(heap.cells.as_ptr(), before);

    let a70k = heap.strings.intern_ascii(&vec![b'a'; 70_000]);
    let large_rope = heap.strings.concat(a70k, a70k).expect("concat");
    let before = heap.cells.as_ptr();
    heap.ensure_parse_text_room(large_rope);
    assert_ne!(heap.cells.as_ptr(), before);

    let latin = heap.strings.intern_latin1(&vec![0xE9u8; 40_000]);
    let before = heap.cells.as_ptr();
    heap.ensure_parse_text_room(latin);
    assert_ne!(heap.cells.as_ptr(), before);

    let mut units = vec![u16::from(b'a'); 70_000];
    units[10] = 0x20AC;
    let wide_id = heap.strings.intern_utf16(&units);
    assert!(matches!(
        heap.strings.get(wide_id),
        Some(JsStringData::Slice { parent, .. }) if *parent == WIDE_PARENT
    ));
    let before = heap.cells.as_ptr();
    let first = heap.with_string_view(wide_id, false, |text| match text {
        TextView::Ascii(_) => 0,
        TextView::Wide(units) => units[10],
    });
    assert_eq!(first, 0x20AC);
    assert_ne!(heap.cells.as_ptr(), before);
    let before = heap.cells.as_ptr();
    let second = heap.with_string_view(wide_id, false, |text| match text {
        TextView::Ascii(_) => 0,
        TextView::Wide(units) => units[10],
    });
    assert_eq!(second, 0x20AC);
    assert_eq!(heap.cells.as_ptr(), before);

    let before = heap.cells.as_ptr();
    let byte = heap.with_string_view(flat_ascii, false, |text| match text {
        TextView::Ascii(ascii) => ascii.as_bytes()[0],
        TextView::Wide(_) => 0,
    });
    assert_eq!(byte, b'a');
    assert_eq!(heap.cells.as_ptr(), before);

    let before = heap.cells.as_ptr();
    let first = heap.with_string_view(flat_ascii, true, |text| match text {
        TextView::Ascii(_) => 0,
        TextView::Wide(units) => units[0],
    });
    assert_eq!(first, u16::from(b'a'));
    assert_ne!(heap.cells.as_ptr(), before);
    let before = heap.cells.as_ptr();
    let second = heap.with_string_view(flat_ascii, true, |text| match text {
        TextView::Ascii(_) => 0,
        TextView::Wide(units) => units[0],
    });
    assert_eq!(second, u16::from(b'a'));
    assert_eq!(heap.cells.as_ptr(), before);

    let q = heap.strings.intern_ascii(&vec![b'x'; 35_000]);
    let h = heap.strings.concat(q, q).expect("concat");
    let deep = heap.strings.concat(h, h).expect("concat");
    let before = heap.cells.as_ptr();
    assert_eq!(heap.string_unit_at(deep, 139_999), Some(u16::from(b'x')));
    assert_ne!(heap.cells.as_ptr(), before);
    let before = heap.cells.as_ptr();
    assert_eq!(heap.string_unit_at(deep, 0), Some(u16::from(b'x')));
    assert_eq!(heap.cells.as_ptr(), before);

    let mut heap = Heap::new();
    let before = heap.cells.as_ptr();
    heap.ensure_parse_room(200_000);
    assert_eq!(heap.cells.as_ptr(), before);
    heap.cells.reserve_exact(512 * 1024 / GRANULE_BYTES);
    let before = heap.cells.as_ptr();
    heap.ensure_parse_room(64 * 1024);
    assert_eq!(heap.cells.as_ptr(), before);
    heap.ensure_parse_room(200_000);
    assert_ne!(heap.cells.as_ptr(), before);

    let mut heap = Heap::new();
    let mut atom = 1u32;
    while !heap.shapes.at_capacity_for_room() {
        heap.shapes
            .transition(ShapeId::EMPTY, Atom(atom), PropertyFlags::DEFAULT);
        atom += 1;
    }
    assert!(heap.shapes.imminent_growth().is_some());
    let before = heap.cells.as_ptr();
    heap.ensure_shapes_room();
    assert_ne!(heap.cells.as_ptr(), before);
    let before = heap.cells.as_ptr();
    heap.reset_room_request();
    heap.ensure_arena_room();
    assert_ne!(heap.cells.as_ptr(), before);

    let mut heap = Heap::new();
    while !heap.strings.dynamic.at_capacity_for_room() {
        heap.strings.alloc_short_ascii([b'a'; 12], 12);
    }
    let before = heap.cells.as_ptr();
    heap.ensure_strings_slot_room();
    assert_ne!(heap.cells.as_ptr(), before);

    room::set_force_move_cells(false);
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn room_checks_move_cells_for_large_rope_regexp_view() {
    struct ResetForceMove;
    impl Drop for ResetForceMove {
        fn drop(&mut self) {
            room::set_force_move_cells(false);
        }
    }
    let _reset = ResetForceMove;
    room::set_force_move_cells(true);
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("const s = 'a'.repeat(70000); globalThis.rope = s + s;")
        .expect("build rope");
    let before = engine.realm().vm.heap.cells.as_ptr();
    engine
        .eval_script("globalThis.first = /b/.test(globalThis.rope);")
        .expect("first regexp");
    assert_ne!(engine.realm().vm.heap.cells.as_ptr(), before);
    let before = engine.realm().vm.heap.cells.as_ptr();
    engine
        .eval_script("globalThis.second = /b/.test(globalThis.rope);")
        .expect("second regexp");
    assert_eq!(engine.realm().vm.heap.cells.as_ptr(), before);
}

#[test]
fn dense_array_push_and_append_preserve_values_across_large_growth() {
    let mut engine = Engine::new().expect("engine");
    let out = engine
        .eval_script(
            "const vals = []; \
             for (let i = 0; i < 16400; i++) { \
                 vals.push(i === 0 || i === 16399 ? { a: i } : null); \
             } \
             const nums = []; \
             for (let i = 0; i < 16400; i++) nums.push(i); \
             nums.push(1.5, 'x'); \
             const flts = []; \
             for (let i = 0; i < 8200; i++) flts[i] = i + 0.5; \
             flts[0] = 'y'; \
             const filtered = nums.filter((v, i) => i >= 16398); \
             const mapped = Array.from(new Set([1, 2, 3]), (x) => x * 10); \
             Reflect.set(mapped, mapped.length, 40); \
             [vals.length, vals[0].a, vals[16399].a, nums.length, nums[16399], \
              nums[16400], nums[16401], flts.length, flts[0], flts[8199], \
              filtered.join(','), mapped.join(',')].join('|')",
        )
        .expect("eval");
    assert_eq!(
        out,
        "16400|0|16399|16402|16399|1.5|x|8200|y|8199.5|16398,16399,1.5,x|10,20,30,40"
    );
}

#[cfg(not(feature = "gc_zeal"))]
#[test]
fn parse_room_bytes_covers_ast_init_without_oversliding_large_bundles() {
    assert_eq!(room::parse_room_bytes(64 * 1024, 4 * 1024 * 1024), 0);
    assert_eq!(room::parse_room_bytes(200_000, 300_000), 0);
    assert_eq!(room::parse_room_bytes(200_000, 512 * 1024), 512 * 1024);
    assert_eq!(
        room::parse_room_bytes(195_104, 3 * 1024 * 1024),
        195_104 * 6
    );
    assert_eq!(
        room::parse_room_bytes(280_507, 3 * 1024 * 1024),
        1280 * 1024
    );
    assert_eq!(
        room::parse_room_bytes(755_683, 4 * 1024 * 1024),
        755_683 * 2
    );
}
