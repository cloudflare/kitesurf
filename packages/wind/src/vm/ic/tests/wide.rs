// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Objects with up to forty properties. What a cached site reads and writes is compared with
//! `Reflect.get`, which never consults a cache, while the object grows, shrinks and changes.

use alloc::{format, vec};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::{NONE, assert_fast, pic_tables, run, slow_paths};
use crate::Engine;
use crate::counters::{Event, total};

fn list(range: core::ops::Range<usize>, item: impl Fn(usize) -> String, between: &str) -> String {
    range.map(item).collect::<Vec<_>>().join(between)
}

fn check(source: &str, expected: &str) {
    let result = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, expected, "{source}");
}

/// Every step runs with sites that only see this kind of object, and with sites that all kinds
/// share. The kinds differ in the size of their cells and in how they got their properties.
const STEPS: &str = r#"
    const names = Array.from({ length: N + 1 }, (_, i) => 'p' + i), bad = [], last = names[N - 1];
    const sites = () => ({ write: eval(WRITE), read: eval(READ) }), shared = sites();
    const filled = (v, changes) =>
        Object.assign(names.map((_, i) => i < N ? v + i : undefined), changes);
    for (let i = 0; i < 12; i++) new Small();
    const makers = {
        added: () => shared.write({}, 0),
        small: () => shared.write(new Small(), 0),
        fields: () => new Fields(),
        spread: () => ({ ...new Fields() }),
        assigned: () => Object.assign({}, new Fields()),
        parsed: () => JSON.parse(JSON.stringify(new Fields())),
        array: () => Object.assign([], new Fields()),
        bare: () => Object.assign(Object.create(null), new Fields()),
    };
    const run = (kind, make, { write, read }) => {
        const check = (step, o, expected) => {
            for (const got of [read(o), read(o), names.map((name) => Reflect.get(o, name))])
                if (String(got) !== String(expected)) bad.push(kind + ' ' + step + ': ' + got) };
        const o = make();
        check('new', o, filled(0));
        write(o, 100); write(o, 200);
        check('written', o, filled(200));
        if (N === 0) return;
        delete o[last];
        check('shorter', o, filled(200, { [N - 1]: undefined }));
        write(o, 300);
        check('longer', o, filled(300));
        for (const copy of [{ ...o }, Object.assign({}, o)]) {
            write(copy, 400); check('copy', copy, filled(400)) }
        check('original', o, filled(300));
        const frozen = Object.freeze(make());
        write(frozen, 500);
        check('frozen', frozen, filled(0));
        const child = Object.create(o);
        check('inherited', child, filled(300));
        write(o, 600);
        check('changed above', child, filled(600));
        write(child, 700);
        check('shadowed', child, filled(700));
        check('not changed below', o, filled(600));
        let seen;
        Object.defineProperty(o, last, { get: () => 'got', set: (v) => { seen = v } });
        write(o, 800);
        check('accessor', o, filled(800, { [N - 1]: 'got' }));
        if (seen !== 800 + N - 1) bad.push(kind + ' setter: ' + seen);
        const middle = N >> 1, rest = middle < N - 1 ? { [N - 1]: 'got' } : {};
        delete o[names[middle]];
        check('hole', o, filled(800, { ...rest, [middle]: undefined }));
        write(o, 900);
        check('filled hole', o, filled(900, rest));
    };
    for (const [kind, make] of Object.entries(makers))
        for (const pair of [sites(), shared]) run(kind, make, pair);
    return bad.slice(0, 5).join('; ');
"#;

#[test]
fn objects_of_every_size_behave_like_uncached_ones() {
    // The gc_zeal build collects before every allocation, so all sizes take minutes there. Its
    // sizes are one in the cell, one just outside, and one that needs a second buffer.
    let counts: Vec<usize> = if cfg!(feature = "gc_zeal") {
        vec![3, 9, 13]
    } else {
        (0..=40).collect()
    };
    for count in counts {
        let writes = list(0..count, |i| format!("o.p{i} = v + {i}"), "; ");
        let reads = list(0..count + 1, |i| format!("o.p{i}"), ", ");
        let fields = list(0..count, |i| format!("p{i} = {i}"), "; ");
        let source = format!(
            "(() => {{ const N = {count}, WRITE = '(o, v) => {{ {writes}; return o }}', \
                 READ = '(o) => [{reads}]'; \
             class Fields {{ {fields} }} function Small() {{}} {STEPS} }})()"
        );
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "", "{count} properties");
    }
}

#[test]
fn large_objects_stay_on_the_fast_path() {
    let writes = list(0..40, |i| format!("this.p{i} = {i}"), "; ");
    let setup = format!(
        "function Big() {{ {writes}; this.run = function () {{ return this.p39 }} }} \
         Big.prototype.sum = function () {{ return this.p7 + this.p8 + this.p39 }}; \
         var big = new Big(), other = new Big(); other.late = 1; var all = [big, other];"
    );
    assert_fast(
        &setup,
        "big.p39 = big.p8 + 1; big.p20 += big.p21; big.p7++; big.sum(); big.run(); \
         for (let j = 0; j < 2; j++) { const o = all[j]; o.p30 = o.p31 + o.p2; o.sum(); o.run() }",
    );
}

/// All of these have the same shape. A site must not need an entry for each size of cell, since
/// that would make it slower for every object it meets.
#[test]
fn one_entry_serves_cells_of_different_sizes() {
    let adds = list(0..12, |i| format!("o.p{i} = {i}"), "; ");
    let setup = format!(
        "function Small() {{}} for (let i = 0; i < 12; i++) new Small(); \
         var fill = (o) => {{ {adds}; return o }}; \
         var all = [fill(new Small()), fill({{}}), fill(Object.create(null)), fill(new Small())];"
    );
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, &setup);
    let tables = pic_tables(&engine);
    let body = "for (let j = 0; j < all.length; j++) { \
         const o = all[j]; o.p3 += o.p11; o.p9 = o.p2; o.p1 = o.p0 }";
    assert_eq!(slow_paths(&mut engine, "0", body), NONE);
    assert_eq!(pic_tables(&engine), tables);
}

fn misses(engine: &mut Engine, call: &str) -> (u32, u32) {
    let before = [Event::ReadMiss, Event::WriteMiss].map(total);
    run(engine, call);
    let after = [Event::ReadMiss, Event::WriteMiss].map(total);
    (after[0] - before[0], after[1] - before[1])
}

const DICTIONARY: &str = "var d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.a = 1;";

/// A dictionary reads and writes at a cached site, including an inherited name.
#[test]
fn dictionaries_read_and_write_on_the_fast_path() {
    let setup =
        format!("{DICTIONARY} var proto = {{ inherited: 2 }}; Object.setPrototypeOf(d, proto);");
    assert_fast(&setup, "d.a = d.a + 1; d.a; d.missing; d.k19; d.inherited");
    let got = crate::eval_fresh(
        "(() => { const d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.a = 1; \
         const read = (o) => [o.a, o.missing, o.k19].join(); \
         const out = [read(d)]; for (let i = 0; i < 3; i++) { d.a += 1; out.push(read(d)) } \
         delete d.a; out.push(read(d)); d.a = 5; out.push(read(d)); return out.join('|') })()",
    )
    .expect("eval");
    assert_eq!(got, "1,,19|2,,19|3,,19|4,,19|,,19|5,,19");
}

/// A frozen or read-only dictionary write still misses and keeps the old value.
#[test]
fn frozen_and_read_only_dictionaries_keep_their_value() {
    for freeze in [
        "Object.freeze(d)",
        "Object.defineProperty(d, 'a', { writable: false })",
    ] {
        let mut engine = Engine::new().expect("engine");
        run(
            &mut engine,
            &format!(
                "{DICTIONARY} function spin(n) {{ for (let i = 0; i < n; i++) {{ \
                 d.a = d.a + 1; d.a }} }} spin(3); {freeze}"
            ),
        );
        let (reads, writes) = misses(&mut engine, "spin(10)");
        assert_eq!(reads, 0, "{freeze}");
        assert!(writes > 0, "{freeze}");
        assert_eq!(run(&mut engine, "d.a"), "4", "{freeze}");
    }
}

/// An accessor in a dictionary still runs through the general path.
#[test]
fn dictionary_accessors_still_run() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            "{DICTIONARY} var seen = 0; function spin(n) {{ for (let i = 0; i < n; i++) {{ \
             d.a = d.a + 1; d.a }} }} spin(3); Object.defineProperty(d, 'a', \
             {{ get() {{ return 42 }}, set(v) {{ seen = v }} }})"
        ),
    );
    let (reads, _) = misses(&mut engine, "spin(10)");
    assert!(reads > 0, "accessor read missed before");
    assert_eq!(run(&mut engine, "[d.a, seen].join()"), "42,43");
}

/// A deleted dictionary property answers through the prototype and can be added back.
#[test]
fn deleted_dictionary_properties_come_back() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            "{DICTIONARY} function setA(v, n) {{ for (let i = 0; i < n; i++) d.a = v }} \
             setA(1, 3);"
        ),
    );
    run(&mut engine, "delete d.a");
    assert_eq!(run(&mut engine, "String(d.a)"), "undefined");
    let (reads, writes) = misses(&mut engine, "setA(5, 10)");
    assert_eq!(reads, 0);
    assert!(writes > 0);
    assert_eq!(run(&mut engine, "d.a"), "5");
    let (reads, writes) = misses(&mut engine, "setA(6, 10)");
    assert_eq!((reads, writes), (0, 0));
    assert_eq!(run(&mut engine, "d.a"), "6");
}

/// A prototype changed after caching answers from the new chain, and a proxy keeps its trap.
#[test]
fn dictionary_prototypes_are_asked_again() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        &format!(
            "{DICTIONARY} var proto = {{ x: 9 }}; function read() {{ return d.x }} \
             for (let i = 0; i < 3; i++) read()"
        ),
    );
    assert_eq!(run(&mut engine, "String(read())"), "undefined");
    run(&mut engine, "Object.setPrototypeOf(d, proto)");
    assert_eq!(run(&mut engine, "read()"), "9");
    run(&mut engine, "proto.x = 10");
    assert_eq!(run(&mut engine, "read()"), "10");
    run(&mut engine, "Object.setPrototypeOf(d, { x: 11 })");
    assert_eq!(run(&mut engine, "read()"), "11");
    run(
        &mut engine,
        "Object.setPrototypeOf(d, new Proxy({}, { get(t, k) { return k === 'x' ? 7 : undefined } })); 0",
    );
    let (reads, _) = misses(&mut engine, "for (let i = 0; i < 10; i++) read(); 0");
    assert!(reads > 0);
    assert_eq!(run(&mut engine, "read()"), "7");
}

/// A literal that follows many other literal properties in one chunk still keeps a shape.
#[test]
fn a_large_literal_after_many_others_keeps_a_shape() {
    let pad = list(0..300, |i| format!("a{i}: 0"), ", ");
    let keys = list(0..100, |i| format!("k{i}: {i}"), ", ");
    let setup = format!("var pad = {{ {pad} }}; var big = {{ {keys} }};");
    assert_fast(&setup, "big.k0; big.k50; big.k99");
}

/// The first property outside a cell needs a buffer, which can move all cells. A write to the
/// cell right after that would get lost if the loop still pointed at the old place.
#[test]
fn a_site_finds_the_cells_after_a_buffer_has_moved_them() {
    let count = if cfg!(feature = "gc_zeal") {
        300
    } else {
        20_000
    };
    for warm in ["", "fill({ z: 0 }, 0);"] {
        let source = format!(
            "(() => {{ const fill = (o, v) => {{ o.a = v; o.b = 0; o.c = 0; o.d = 0; o.e = 0; \
                 o.f = 0; o.g = 0; o.h = v; o.i = v; o.b = v + 1; o.j = v; o.k = v; o.l = v; o.m = v; \
                 o.c = o.a + o.b; o.n = o.c }}; {warm} \
             const all = Array.from({{ length: {count} }}, () => ({{}})); \
             for (let i = 0; i < all.length; i++) fill(all[i], i); \
             return all.every((o, i) => o.b === i + 1 && o.c === 2 * i + 1 && o.n === o.c \
                 && o.i === i && o.m === i && Object.keys(o).join('') === 'abcdefghijklmn') }})()"
        );
        check(&source, "true");
    }
}

#[test]
fn collections_keep_the_buffers_in_use_and_free_the_others() {
    let first = list(0..9, |i| format!("o.p{i} = [v]"), "; ");
    let rest = list(9..40, |i| format!("o.p{i} = [v]"), "; ");
    let mut engine = Engine::new().expect("engine");
    let setup = format!(
        "var kept = [], first = (o, v) => {{ {first} }}, rest = (o, v) => {{ {rest} }}; \
         var start = (n) => {{ const o = new Object(), lost = new Object(); \
             first(o, n); first(lost, n); \
             delete lost.p8; kept.push(o); if (kept.length > 5) kept.shift() }}; \
         var intact = (count) => {{ const o = kept[kept.length - 1]; \
             return Object.keys(o).length === count && kept.every((o) => \
                 Object.values(o).every((list) => list[0] === o.p0[0])) }}; 0"
    );
    run(&mut engine, &setup);
    let collect = |engine: &mut Engine| {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut crate::DefaultHost);
        assert_eq!(vm.heap.miscounted(), []);
        vm.heap.buffers.bytes
    };
    let before = collect(&mut engine);
    for n in 0..20 {
        run(&mut engine, &format!("start({n})"));
        collect(&mut engine);
        assert_eq!(run(&mut engine, "intact(9)"), "true", "{n}");
        run(&mut engine, &format!("rest(kept[kept.length - 1], {n})"));
        collect(&mut engine);
        assert_eq!(run(&mut engine, "intact(40)"), "true", "{n}");
    }
    // The last five objects are left. Each has six of its forty values in the cell, and the
    // buffer for the others has room for thirty more.
    assert_eq!(collect(&mut engine) - before, 5 * 64 * 8);
    run(&mut engine, "kept = []; 0");
    assert_eq!(collect(&mut engine), before);
}

#[test]
fn prototypes_of_one_shape_answer_with_their_own_methods() {
    let methods = list(0..12, |i| format!("p.m{i} = () => tag + {i}"), "; ");
    let source = format!(
        "(() => {{ const make = (tag) => {{ function F() {{ this.n = 1 }} const p = F.prototype; \
             {methods}; return new F() }}; \
         const call = (o) => o.m2() + o.m11(), x = make('x'), y = make('y'), out = []; \
         const attempt = (o) => {{ try {{ out.push(call(o)) }} catch (e) {{ out.push(e.name) }} }}; \
         const both = () => {{ attempt(x); attempt(y); attempt(x) }}, above = Object.getPrototypeOf(y); \
         both(); above.m11 = () => 'new'; both(); delete above.m11; both(); \
         above.m11 = () => 'back'; both(); y.m2 = () => 'own'; both(); \
         Object.setPrototypeOf(x, above); both(); \
         Object.defineProperty(above, 'm11', {{ get: () => () => 'got' }}); both(); \
         return out.join() }})()"
    );
    check(
        &source,
        "x2x11,y2y11,x2x11,x2x11,y2new,x2x11,x2x11,TypeError,x2x11,x2x11,y2back,x2x11,\
         x2x11,ownback,x2x11,y2back,ownback,y2back,y2got,owngot,y2got",
    );
}

#[test]
fn a_full_site_leaves_the_prototype_of_functions_to_them() {
    check(
        "(() => { const read = (o) => o.prototype, objects = []; \
         for (let i = 0; i < 12; i++) { const o = {}; \
             for (let j = 0; j < i; j++) o['k' + i + '_' + j] = j; o.prototype = i; objects.push(o) } \
         for (let r = 0; r < 2; r++) if (objects.map(read).join() !== '0,1,2,3,4,5,6,7,8,9,10,11') return r; \
         const odd = [function () {}, () => 1, class {}, async () => 1, function* () {}, Math.max, \
             { get prototype() { return 'got' } }, Object.create({ prototype: 'up' }), [], new Map()]; \
         return odd.map((o) => read(o) === Reflect.get(o, 'prototype') && read(o) === o['proto' + 'type']) \
             .join('') })()",
        &"true".repeat(10),
    );
}
