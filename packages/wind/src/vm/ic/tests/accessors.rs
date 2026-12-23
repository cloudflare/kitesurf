// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Two equal worlds see the same changes. A cached site reads or writes one of them, and
//! `Reflect` the other, because it never consults an inline cache.

use crate::Engine;

use super::{NONE, assert_fast, slow_paths};

const HARNESS: &str = r#"
    const kept = [];
    const make = (proto, log, kind) => Object.defineProperty(Object.create(proto), 'p', {
        configurable: true, enumerable: true, ...accessor(log, kind) });
    const accessor = (log, name) => ({
        get() { log.push('get ' + name + this.id); return name },
        set(v) { log.push('set ' + name + this.id + v) } });
    const define = (o, desc) => Object.defineProperty(o, 'p', { configurable: true, ...desc });
    const build = (depth) => {
        const log = [], c = { log };
        if (depth === 0) {
            c.make = () => { const o = make(Object.prototype, log, 'own'); o.id = 7; return o };
            c.owner = c.first = c.o = c.make();
            return c;
        }
        c.owner = c.first = make(Object.prototype, log, 'owner');
        for (let i = 1; i < depth; i++) {
            c.first = Object.create(c.first); c.first['level' + i] = i }
        c.make = () => { const o = Object.create(c.first); o.id = 7; return o };
        c.o = c.make();
        return c;
    };
    const shapes = (f, c, count) => {
        for (let i = 0; i < count; i++) { const o = c.make(); o['x' + i] = i; f(o, i) }
    };
    const warm = {
        single: () => {},
        several: (f, c) => shapes(f, c, 3),
        many: (f, c) => shapes(f, c, 12),
        otherPrototype: (f) => f(build(2).o, 0),
        dataFirst: (f, c) => { const o = c.make(); define(o, { value: 1, writable: true }); f(o, 0) },
    };
    const change = {
        getter: (c) => { define(c.owner, { get() { c.log.push('new get'); return 'new' } }) },
        setter: (c) => { define(c.owner, { set(v) { c.log.push('new set ' + v) } }) },
        noGetter: (c) => { define(c.owner, { get: undefined }) },
        noSetter: (c) => { define(c.owner, { set: undefined }) },
        value: (c) => { define(c.owner, { value: 'value', writable: true }) },
        readOnly: (c) => { define(c.owner, { value: 'value', writable: false }) },
        lost: (c) => { delete c.owner.p },
        lostAndBack: (c) => { delete c.owner.p; define(c.owner, accessor(c.log, 'back')) },
        nearer: (c) => { define(c.first, accessor(c.log, 'nearer')) },
        nearerValue: (c) => { define(c.first, { value: 'nearer', writable: true }) },
        legacy: (c) => { c.owner.__defineGetter__('p', () => 'legacy') },
        frozen: (c) => { Object.freeze(c.owner) },
        closed: (c) => { Object.preventExtensions(c.o) },
        replaced: (c) => { Object.setPrototypeOf(c.o, make(null, c.log, 'replaced')) },
        assigned: (c) => { c.o.__proto__ = make(null, c.log, 'assigned') },
        removed: (c) => { Reflect.setPrototypeOf(c.o, null) },
        above: (c) => {
            Object.setPrototypeOf(c.first, make(null, c.log, 'above')); delete c.first.p },
        own: (c) => { define(c.o, { value: 'own', writable: true }) },
        ownAndGone: (c) => { define(c.o, { value: 'own' }); delete c.o.p },
        reused: (c) => {
            for (let i = 0; i < 40; i++) kept[i % 5] = build(2);
            define(c.owner, accessor(c.log, 'reused')) },
    };
    const sites = {
        read: ['(o) => o.p', (o) => Reflect.get(o, 'p')],
        write: ['(o, v) => { o.p = v }', (o, v) => { Reflect.set(o, 'p', v) }],
        strict: ['(o, v) => { "use strict"; o.p = v }',
            (o, v) => { if (!Reflect.set(o, 'p', v)) throw new TypeError() }],
        update: ['(o) => { o.p += 1 }', (o) => { Reflect.set(o, 'p', Reflect.get(o, 'p') + 1) }],
    };
    const show = (run) => { try { return String(run()) } catch (error) { return error.name } };
    const observe = (c, f, v) => {
        c.log.length = 0;
        const result = show(() => f(c.o, v)), own = Object.getOwnPropertyDescriptor(c.o, 'p');
        const value = own && ('value' in own ? own.value : 'accessor');
        return [result, value, Object.keys(c.o), ...c.log].join();
    };
    const failures = [];
    let index = 0;
    for (const depth of [0, 1, 3]) for (const dictionary of [false, true]) for (const state in warm)
    for (const kind in sites) for (const name in change) {
        if (index++ % STRIDE !== 0) continue;
        const [source, reference] = sites[kind];
        const site = eval(source), cached = build(depth), plain = build(depth);
        const both = (run) => { run(cached); run(plain) };
        if (dictionary) both((c) => { c.o.tail = 1; delete c.o.id; c.o.id = 7 });
        const label = [depth, dictionary, state, kind, name].join();
        const check = (step) => {
            const got = observe(cached, site, step), expected = observe(plain, reference, step);
            if (got !== expected) failures.push([label, step, got, expected].join(' '));
        };
        warm[state](site, cached);
        for (let i = 0; i < 3; i++) check('warm');
        both(change[name]); check('changed'); check('again');
        both((c) => show(() => define(c.owner, accessor(c.log, 'later')))); check('later'); check('settled');
    }
    return failures.slice(0, 20).join('\n') + '|' + index;
"#;

#[test]
fn every_change_to_an_accessor_reaches_every_cached_site() {
    let stride = if cfg!(feature = "gc_zeal") { "37" } else { "1" };
    let source = format!("(() => {{ {} }})()", HARNESS.replace("STRIDE", stride));
    let result = crate::eval_fresh(&source).expect("matrix");
    let (failures, cases) = result.rsplit_once('|').expect("summary");
    assert_eq!(failures, "");
    assert_eq!(cases, "2400");
}

#[test]
fn the_shared_accessor_of_functions_keeps_its_rules() {
    let source = "(() => {
        const seen = [], strict = new Function(\"'use strict'; return 1\");
        function callee() { return arguments.callee.caller }
        function outer() { return callee() }
        const read = (f) => { try { return f.caller } catch (e) { return e.name } };
        for (let i = 0; i < 4; i++) seen.push(outer() === outer, read(callee), read(strict));
        return seen.join() })()";
    let round = "true,,TypeError";
    let expected = [round; 4].join(",");
    assert_eq!(crate::eval_fresh(source).as_deref(), Ok(expected.as_str()));
}

#[test]
fn accessors_stay_on_the_fast_path() {
    let accessors = "get x() { return this.v } set x(v) { this.v = v }";
    let own = "get x() { return this.v }, set x(v) { this.v = v }";
    assert_fast(
        &format!(
            "class A {{ constructor() {{ this.v = 1 }} {accessors} }} class B extends A {{}} \
             class C extends B {{ m() {{ return this.x }} }} var a = new A(), c = new C();"
        ),
        "a.x; a.x = 1; a.x += 1; a.x++; c.x; c.x = 2; c.x--; c.m()",
    );
    assert_fast(
        &format!("var o = {{ v: 1, {own} }}, d = Object.create(o); d.v = 1;"),
        "d.x; d.x = 1; d.x += 1; o.x",
    );
}

/// A site reads the entry of an own accessor directly. With more than eight names that needs an
/// index, and functions create some of theirs only when somebody asks for them.
#[test]
fn own_accessors_are_found_in_every_kind_of_object() {
    let source = "(() => {
        const bad = [], getter = { get() { return 'got by ' + typeof this }, configurable: true };
        const large = () => { const o = {}; for (let i = 0; i < 20; i++) o['k' + i] = i; return o };
        const makers = [() => ({}), large, () => [1], () => function f() {}, () => () => 1, () => class {},
            () => new Map, () => /r/, () => new Error('e'), () => Object.create({ p: 1, name: 2 })];
        for (const name of ['p', 'name']) for (const make of makers) {
            const o = make(), site = eval('(o) => o.' + name);
            Object.defineProperty(o, name, getter);
            const expected = 'got by ' + typeof o;
            for (let i = 0; i < 4; i++) if (site(o) !== expected) bad.push([name, make, i, site(o)].join(' '));
            delete o[name]; o.other = 1; Object.defineProperty(o, name, { value: 'data' });
            for (let i = 0; i < 2; i++) if (site(o) !== 'data') bad.push([name, make, 'after', site(o)].join(' '));
        }
        return bad.join('; ') })()";
    assert_eq!(crate::eval_fresh(source).expect("own accessors"), "");
}

#[test]
fn native_getters_stay_on_the_fast_path() {
    assert_fast(
        "var ab = new ArrayBuffer(16), dv = new DataView(ab), ta = new Uint16Array(4), \
         map = new Map([[1, 2]]), set = new Set([1]); \
         class SubMap extends Map {} var sub = new SubMap([[1, 2]]);",
        "dv.byteLength; ta.byteLength; ab.byteLength; map.size; set.size; sub.size",
    );
}

#[test]
fn native_getter_cache_tracks_prototype_and_own_changes() {
    let source = "(() => {
        const dv = new DataView(new ArrayBuffer(16)), map = new Map([[1, 2]]);
        const readDv = (o) => o.byteLength, readMap = (o) => o.size, seen = [];
        for (let i = 0; i < 4; i++) seen.push(readDv(dv), readMap(map));
        Object.defineProperty(Map.prototype, 'size', {
            configurable: true, get() { return 99 } });
        seen.push(readMap(map), readMap(map));
        Object.defineProperty(Map.prototype, 'size', { configurable: true, value: 77 });
        seen.push(readMap(map), readMap(map));
        delete Map.prototype.size;
        seen.push(readMap(map), readMap(map));
        Object.defineProperty(dv, 'byteLength', { value: 5 });
        seen.push(readDv(dv), readDv(dv));
        return seen.map(String).join();
    })()";
    assert_eq!(
        crate::eval_fresh(source).expect("native getters"),
        "16,1,16,1,16,1,16,1,99,99,77,77,undefined,undefined,5,5"
    );
}

/// A data site on a dictionary never asks for an accessor, so it reports no miss after warm-up.
#[test]
fn dictionary_data_sites_report_no_misses() {
    assert_fast(
        "var d = {}; for (let i = 0; i < 20; i++) d['k' + i] = i; d.a = 1; \
         var o = { get x() { return 1 }, a: 1 };",
        "d.a = d.a + 1; o.a; d.missing",
    );
}

#[test]
fn one_site_serves_accessors_and_data() {
    let setup = "class A { constructor() { this.v = 1 } get x() { return this.v } } \
         class B extends A { constructor() { super(); this.w = 1 } } \
         var all = [new A(), { x: 1 }, new B(), Object.create({ x: 2 })];";
    assert_fast(setup, "for (let i = 0; i < all.length; i++) all[i].x");
}

#[test]
fn instances_keep_the_shape_that_their_fields_give_them() {
    let mut engine = Engine::new().expect("engine");
    let setup = "class A { constructor() { this.v = 1 } get x() { return this.v } \
         set x(v) { this.v = v } } class P { constructor() { this.v = 1 } } \
         var a = new A(), b = new A(), p = new P();";
    let counts = slow_paths(&mut engine, setup, "a.x = a.x + 1");
    assert_eq!(counts, NONE);
    let vm = &mut engine.realm_mut().vm;
    let shapes = ["a", "b", "p"].map(|name| {
        let atom = vm.atoms.intern(name);
        let value = vm.global_binding(atom).expect(name).value;
        vm.heap.shape_of(value.as_object().expect(name))
    });
    assert!(shapes[0].is_dynamic());
    assert_eq!(shapes, [shapes[0]; 3]);
}

#[test]
fn collected_prototypes_do_not_leave_accessors_for_their_successors() {
    let rounds = if cfg!(feature = "gc_zeal") { 12 } else { 4000 };
    let source = format!(
        "(() => {{ const read = (o) => o.m, write = (o, v) => {{ o.m = v }}; let wrong = 0; \
         for (let i = 0; i < {rounds}; i++) {{ let seen = -1; \
             const base = {{ get m() {{ return i }}, set m(v) {{ seen = v }} }}; \
             const near = Object.create(base), far = Object.create(near); \
             for (const o of [near, far, near, far]) {{ \
                 write(o, i); if (read(o) !== i || seen !== i) wrong++; seen = -1 }} }} \
         return wrong }})()"
    );
    assert_eq!(crate::eval_fresh(&source).expect("rounds"), "0");
}
