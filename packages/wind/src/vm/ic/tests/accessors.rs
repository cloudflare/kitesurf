// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Two equal worlds see the same changes. A cached site reads or writes one of them, and
//! `Reflect` the other, because it never consults an inline cache.

use alloc::format;

use crate::Engine;
use crate::counters::{Event, total};
use crate::heap::ElementsKind;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::ic::{GETTER_SLOTS, accessor_target_at};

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

/// A collection empties the getter cache, and the gc_zeal build collects between warm-up and
/// count, so the number of misses means nothing there.
#[cfg(not(feature = "gc_zeal"))]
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

#[test]
fn getter_cache_stops_answering_after_the_code_epoch_passes_the_mask() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var o = Object.defineProperty({}, 'p', { get() { return 7 }, configurable: true });
             function read() { return o.p }",
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let mask = super::super::proto_cache::CODE_EPOCH_MASK;
    vm.chunks.set_evictions(mask);
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    let misses = vm.proto_cache.getter_misses();
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert_eq!(
        vm.proto_cache.getter_misses(),
        misses,
        "cache stopped answering below the mask"
    );
    vm.chunks.set_evictions((1 << 25) - 1);
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert!(
        vm.proto_cache.getter_misses() > misses,
        "cache answered after the low 24 bits repeated"
    );
    let misses = vm.proto_cache.getter_misses();
    vm.chunks.set_evictions(mask + 1);
    assert_eq!(call_global(vm, "read", &[]), Value::from_i32(7));
    assert!(
        vm.proto_cache.getter_misses() > misses,
        "cache recorded a target past the mask"
    );
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn call_global(vm: &mut Vm, name: &str, args: &[Value]) -> Value {
    let callee = global_value(vm, name);
    vm.call_value(callee, Value::UNDEFINED, args, &mut crate::DefaultHost)
        .expect(name)
}

fn find_in_array(vm: &Vm, array: ObjectId, needle: ObjectId) -> Option<Value> {
    let elements = vm.heap.elements_of(array)?;
    match vm.heap.elements.get(elements)? {
        ElementsKind::PackedValues(data) => data
            .iter()
            .copied()
            .find(|value| value.as_object() == Some(needle)),
        _ => None,
    }
}

fn find_index_in_array(vm: &Vm, array: ObjectId, needle: ObjectId) -> Option<usize> {
    let elements = vm.heap.elements_of(array)?;
    match vm.heap.elements.get(elements)? {
        ElementsKind::PackedValues(data) => data
            .iter()
            .position(|value| value.as_object() == Some(needle)),
        _ => None,
    }
}

fn check_getter_cache_after_gc(own_dict: bool, full: bool) {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var state = { stale: 0, cur: null, proto: null, anchor: null, kept: [] };
             function read(o) { return o.a }
             function newGetter() { return 2 }
             var newDesc = { get: newGetter, set(v) {}, configurable: true };
             function makeOld() {
                 const o = Object.defineProperty({}, 'a', {
                     get() { state.stale++; return 1 },
                     set(v) {},
                     configurable: true,
                 });
                 Object.defineProperty(o, '0', { value: 1, writable: false, configurable: true });
                 return o;
             }
             function makeNew() {
                 const o = Object.defineProperty({}, 'a', newDesc);
                 Object.defineProperty(o, '0', { value: 1, writable: false, configurable: true });
                 return o;
             }
             function createOwn() { state.cur = makeOld(); state.anchor = makeOld() }
             function createInherited() {
                 state.proto = makeOld();
                 state.cur = Object.create(state.proto);
                 state.anchor = makeOld();
             }
             function warmRead() {
                 state.stale = 0;
                 let sum = 0;
                 for (let i = 0; i < 4; i++) sum += read(state.cur);
                 return sum;
             }
             function dropTarget() { state.cur = null; state.proto = null; state.stale = 0 }
             function allocIntoKept(n) { for (let i = 0; i < n; i++) state.kept.push(makeNew()) }
             function wrapProto(p) { return Object.create(p) }
             function getCur() { return state.cur }
             function getProto() { return state.proto }
             function getKept() { return state.kept }
             function getStale() { return state.stale }
             newGetter(); makeNew(); dropTarget(); allocIntoKept(0); wrapProto(null);
             getCur(); getProto(); getKept(); getStale();",
        )
        .expect("setup");

    let vm = &mut engine.realm_mut().vm;
    // Sweep the setup script chunk now so the later full collection frees zero chunks
    // and only `bump_all_proto_epochs` invalidates `ProtoCache::getters`.
    vm.collect_garbage(&mut crate::DefaultHost);

    let create = if own_dict {
        "createOwn"
    } else {
        "createInherited"
    };
    call_global(vm, create, &[]);
    let cur_id = call_global(vm, "getCur", &[])
        .as_object()
        .expect("cur object");
    let target_id = if own_dict {
        cur_id
    } else {
        call_global(vm, "getProto", &[])
            .as_object()
            .expect("proto object")
    };
    if full {
        vm.collect_young(&mut crate::DefaultHost);
        assert!(vm.heap.is_live(target_id));
    }

    assert_eq!(call_global(vm, "warmRead", &[]), Value::from_i32(4));
    assert_eq!(call_global(vm, "getStale", &[]), Value::from_i32(4));
    if own_dict {
        assert_eq!(vm.heap.shape_of(target_id), ShapeId::DICT);
    } else {
        assert_eq!(vm.heap.shape_of(cur_id), ShapeId::EMPTY);
        assert_eq!(vm.heap.header(cur_id).proto, Some(target_id));
    }
    let atom_a = vm.atoms.intern("a");
    let cur_header = vm.heap.header(cur_id);
    let cached = (0..GETTER_SLOTS)
        .any(|slot| accessor_target_at(vm, cur_header, cur_id, atom_a, slot, false).is_some());
    if !cfg!(feature = "gc_zeal") {
        assert!(cached, "expected getter entry in ProtoCache::getters");
    }

    let evictions_before = vm.chunks.evictions();
    let misses_before = vm.proto_cache.getter_misses();
    call_global(vm, "dropTarget", &[]);
    let stats = if full {
        vm.collect_garbage(&mut crate::DefaultHost)
    } else {
        vm.collect_young(&mut crate::DefaultHost)
    };
    assert_eq!(stats.full, full);
    assert_eq!(stats.chunks_freed, 0);
    assert_eq!(vm.chunks.evictions(), evictions_before);
    assert!(!vm.heap.is_live(target_id));
    if !cfg!(feature = "gc_zeal") {
        assert!(stats.objects_freed > 0);
    }

    let kept_id = call_global(vm, "getKept", &[])
        .as_object()
        .expect("kept array");
    let mut reused = None;
    for _ in 0..256 {
        call_global(vm, "allocIntoKept", &[Value::from_i32(16)]);
        reused = find_in_array(vm, kept_id, target_id);
        if reused.is_some() {
            break;
        }
    }
    let reused = reused.expect("expected new object with getter to reuse freed ObjectId");
    assert_eq!(vm.chunks.evictions(), evictions_before);

    let base = vm.enter_roots();
    vm.root_temp(reused);
    let receiver = if own_dict {
        reused
    } else {
        let child = call_global(vm, "wrapProto", &[reused]);
        vm.root_temp(child);
        child
    };
    let got = call_global(vm, "read", &[receiver]);
    vm.exit_roots(base);

    assert_eq!(got, Value::from_i32(2));
    assert_eq!(call_global(vm, "getStale", &[]), Value::from_i32(0));
    if !cfg!(feature = "gc_zeal") {
        assert!(vm.proto_cache.getter_misses() > misses_before);
    }
}

#[test]
fn shape_slot_and_trivial_getters_handle_mutations_tdz_and_special_callables() {
    let source = r#"(() => {
        "use strict";
        const out = [];
        let v1 = 10, v2 = 20;
        const ex1 = {};
        Object.defineProperty(ex1, "val", { enumerable: true, configurable: true, get: () => v1 });
        ex1.add = function(k) { return this.val + k };
        const ex2 = {};
        Object.defineProperty(ex2, "val", { enumerable: true, configurable: true, get: () => v2 });
        ex2.add = function(k) { return this.val + k };
        const m1 = { ex: ex1, set(x) { v1 = x } };
        const m2 = { ex: ex2 };
        const readModules = () => `${m1.ex.val}:${m1.ex.add(5)},${m2.ex.val}:${m2.ex.add(5)}`;
        let modules = "";
        for (let i = 0; i < 4; i++) modules = readModules();
        out.push(modules);
        m1.set(100);
        for (let i = 0; i < 4; i++) modules = readModules();
        out.push(modules);

        {
            const tdzObj = {};
            Object.defineProperty(tdzObj, "x", { configurable: true, get: () => tdz });
            let err = "";
            try { tdzObj.x; } catch (e) { err = e.name; }
            let tdz = 42;
            out.push(`${err}:${tdzObj.x}:${tdzObj.x}`);
        }

        class Box { constructor(v) { this._v = v } }
        Object.defineProperty(Box.prototype, "v", { configurable: true, get() { return this._v } });
        Object.defineProperty(Box.prototype, "self", { configurable: true, get() { return this } });
        Object.defineProperty(Box.prototype, "one", { configurable: true, get() { return 1 } });
        const b1 = new Box(7);
        const b2 = new Box(9); b2.extra = 1;
        const b3 = Object.create(Box.prototype);
        const b4 = new Box(0);
        Object.defineProperty(b4, "_v", { configurable: true, get() { return 33 } });
        const b5 = new Box(56);
        for (let i = 0; i < 20; i++) b5["k" + i] = i;
        delete b5.k0;
        const fnRecv = function() {};
        Object.setPrototypeOf(fnRecv, Box.prototype);
        const readTrivials = () =>
            `${b1.v},${b2.v},${b3.v},${b4.v},${b5.v},${fnRecv.one},${fnRecv.self === fnRecv}`;
        let trivial = "";
        for (let i = 0; i < 4; i++) trivial = readTrivials();
        out.push(trivial);

        const inv = {};
        const setInv = (desc) => Object.defineProperty(inv, "x", desc);
        const readInv = () => String(inv.x);
        const invOut = [];
        setInv({ configurable: true, get() { return 1 } }); invOut.push(readInv());
        setInv({ configurable: true, get() { return 2 } }); invOut.push(readInv());
        setInv({ configurable: true, value: 3, writable: true }); invOut.push(readInv());
        setInv({ configurable: true, get() { return 4 } }); invOut.push(readInv());
        delete inv.x; invOut.push(readInv());
        setInv({ configurable: true, get() { return 5 } }); invOut.push(readInv());
        const frozen = Object.freeze(inv);
        try { (function() { "use strict"; frozen.x = 6; })(); } catch (e) { invOut.push(e.name); }
        const undefGetter = Object.defineProperty({}, "x", { configurable: true, get: undefined });
        invOut.push(String(undefGetter.x));
        out.push(invOut.join());

        const P1 = { get x() { return 10 } };
        const po = Object.create(P1);
        const pOut = [];
        for (let i = 0; i < 3; i++) po.x;
        pOut.push(po.x);
        Object.defineProperty(P1, "x", { configurable: true, get() { return 11 } });
        pOut.push(po.x);
        const P2 = { get x() { return 20 } };
        Object.setPrototypeOf(po, P2);
        pOut.push(po.x);
        Object.defineProperty(P2, "x", { configurable: true, value: 21, writable: true });
        pOut.push(po.x);
        delete P2.x;
        pOut.push(String(po.x));
        const P3 = {};
        Object.defineProperty(P3, "x", { configurable: true, get() { return 30 } });
        Object.freeze(P3);
        Object.setPrototypeOf(po, P3);
        pOut.push(po.x);
        out.push(pOut.join());

        const asyncObj = Object.defineProperty({}, "x", { get: async function() { return 1 } });
        const genObj = Object.defineProperty({}, "x", { get: function*() { yield 2 } });
        const boundObj = Object.defineProperty({}, "x", {
            get: function() { return this.v }.bind({ v: 77 }),
        });
        const proxyGetter = new Proxy(function() { return 99 }, {
            apply(t, thisArg, args) { return t.apply(thisArg, args) },
        });
        const proxyObj = Object.defineProperty({}, "x", { get: proxyGetter });
        out.push([
            typeof asyncObj.x.then,
            genObj.x.next().value,
            boundObj.x,
            proxyObj.x,
        ].join());
        return out.join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("shapes and trivial getters"),
        "10:15,20:25|100:105,20:25|ReferenceError:42:42|7,9,undefined,33,56,1,true|\
         1,2,3,4,undefined,5,TypeError,undefined|10,11,20,21,undefined,30|function,2,77,99",
    );

    let open_source = r#"(() => {
        "use strict";
        let open = 1;
        const o = {};
        Object.defineProperty(o, "x", {
            enumerable: true, configurable: true, get: () => open,
        });
        const read = (x) => x.x;
        let first = 0, second = 0;
        for (let i = 0; i < 3; i++) first = read(o);
        open = 2;
        for (let i = 0; i < 3; i++) second = read(o);
        let sum = 0;
        function* seq(n) { for (let i = 1; i <= n; i++) yield i; }
        for (const v of seq(5)) { open += v; sum += read(o); }
        const strObj = Object.defineProperty({}, "s", {
            enumerable: true, get: () => "const_getter_text_value",
        });
        let text = "";
        for (let i = 0; i < 3; i++) text = strObj.s;
        return [first, second, open, sum].join() + "|" + text;
    })()"#;
    assert_eq!(
        crate::eval_fresh(open_source).expect("open upvalues and string getter"),
        "1,2,17,45|const_getter_text_value",
    );

    if !cfg!(feature = "gc_zeal") {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script(
                "const { m1, m2, box } = (() => {
                     let v1 = 10, v2 = 20;
                     const ex1 = {};
                     Object.defineProperty(ex1, 'val', {
                         enumerable: true, configurable: true, get: () => v1 });
                     ex1.add = function(k) { return this.val + k };
                     const ex2 = {};
                     Object.defineProperty(ex2, 'val', {
                         enumerable: true, configurable: true, get: () => v2 });
                     ex2.add = function(k) { return this.val + k };
                     class Box { constructor(v) { this._v = v } }
                     Object.defineProperty(Box.prototype, 'v', {
                         configurable: true, get() { return this._v } });
                     return { m1: { ex: ex1 }, m2: { ex: ex2 }, box: new Box(7) };
                 })();
                 function warm() {
                     let s = 0;
                     for (let i = 0; i < 20; i++) {
                         s += m1.ex.val + m1.ex.add(1) + m2.ex.val + m2.ex.add(1) + box.v;
                     }
                     return s;
                 }
                 warm();",
            )
            .expect("setup");
        let nested_before = total(Event::NestedRun);
        let misses_before = total(Event::ReadMiss);
        assert_eq!(engine.eval_script("warm()").expect("warm loop"), "1380");
        assert_eq!(total(Event::NestedRun) - nested_before, 1);
        assert_eq!(total(Event::ReadMiss) - misses_before, 0);
    }
}

fn check_shape_getter_cache_after_gc(full: bool) {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var state = { cur: null, curGetter: null, anchor: null, keptObjs: [], keptGetters: [] };
             function read(o) { return o.a }
             function makeOld() {
                 const g = () => 1;
                 state.curGetter = g;
                 const o = {};
                 Object.defineProperty(o, 'a', { get: g, configurable: true });
                 return o;
             }
             function makeNew() {
                 const g = () => 2;
                 const o = {};
                 Object.defineProperty(o, 'a', { get: g, configurable: true });
                 state.keptGetters.push(g);
                 state.keptObjs.push(o);
             }
             function createOld() { state.cur = makeOld(); state.anchor = null; }
             function warmRead() {
                 let sum = 0;
                 for (let i = 0; i < 4; i++) sum += read(state.cur);
                 return sum;
             }
             function dropOld() { state.cur = null; state.curGetter = null; state.anchor = null; }
             function allocNew(n) { for (let i = 0; i < n; i++) makeNew(); }
             function getCur() { return state.cur; }
             function getCurGetter() { return state.curGetter; }
             function getKeptGetters() { return state.keptGetters; }
             function readKept(pos) { return read(state.keptObjs[pos]); }
             const strGetter = () => 'const_getter_text_value';
             var strObj = {};
             Object.defineProperty(strObj, 'a', { get: strGetter, configurable: true });
             function readStr() { return strObj.a; }
             function checkStr() { return readStr() === 'const_getter_text_value'; }
             readStr(); checkStr(); getCur(); getCurGetter(); getKeptGetters();",
        )
        .expect("setup");

    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    call_global(vm, "createOld", &[]);
    let cur_id = call_global(vm, "getCur", &[])
        .as_object()
        .expect("cur object");
    let old_getter_id = call_global(vm, "getCurGetter", &[])
        .as_object()
        .expect("old getter");
    if full {
        vm.collect_young(&mut crate::DefaultHost);
        assert!(vm.heap.is_live(cur_id));
        assert!(vm.heap.is_live(old_getter_id));
    }
    assert_eq!(call_global(vm, "warmRead", &[]), Value::from_i32(4));
    assert!(vm.heap.shape_of(cur_id).is_dynamic());
    let old_getter_val = Value::from_object(old_getter_id);
    if !cfg!(feature = "gc_zeal") {
        assert!(crate::vm::ic::probe_shape_getter(vm, old_getter_val).is_some());
    }

    let evictions_before = vm.chunks.evictions();
    call_global(vm, "dropOld", &[]);
    let stats = if full {
        vm.collect_garbage(&mut crate::DefaultHost)
    } else {
        vm.collect_young(&mut crate::DefaultHost)
    };
    assert_eq!(stats.full, full);
    assert_eq!(stats.chunks_freed, 0);
    assert_eq!(vm.chunks.evictions(), evictions_before);
    assert!(!vm.heap.is_live(old_getter_id));

    let kept_getters_id = call_global(vm, "getKeptGetters", &[])
        .as_object()
        .expect("kept getters");
    let mut pos = None;
    for _ in 0..256 {
        call_global(vm, "allocNew", &[Value::from_i32(16)]);
        pos = find_index_in_array(vm, kept_getters_id, old_getter_id);
        if pos.is_some() {
            break;
        }
    }
    let pos = pos.expect("expected getter id reuse");
    assert_eq!(vm.chunks.evictions(), evictions_before);
    let pos = Value::from_i32(pos as i32);
    assert_eq!(call_global(vm, "readKept", &[pos]), Value::from_i32(2));
    assert_eq!(call_global(vm, "checkStr", &[]), Value::TRUE);
    let misses_before = vm.proto_cache.getter_misses();
    vm.chunks.note_eviction();
    assert_eq!(call_global(vm, "readKept", &[pos]), Value::from_i32(2));
    assert_eq!(call_global(vm, "checkStr", &[]), Value::TRUE);
    if !cfg!(feature = "gc_zeal") {
        assert!(vm.proto_cache.getter_misses() > misses_before);
    }
}

#[test]
fn shape_getter_cache_invalidates_after_young_and_full_gc() {
    // The stress build collects before every allocation, so the getter is old by then.
    // A young collection keeps it, and only a full one can free its id.
    if !cfg!(feature = "gc_zeal") {
        check_shape_getter_cache_after_gc(false);
    }
    check_shape_getter_cache_after_gc(true);
}

#[test]
fn getter_cache_never_reuses_collected_object_ids() {
    for own_dict in [true, false] {
        // The stress build collects before every allocation, so the holder is old by then.
        // A young collection keeps it, and only a full one can free its id.
        if !cfg!(feature = "gc_zeal") {
            check_getter_cache_after_gc(own_dict, false);
        }
        check_getter_cache_after_gc(own_dict, true);
    }
}

#[test]
fn megamorphic_inherited_getters_cache_shadow_mutate_and_collect() {
    let source = r#"(() => {
      const proto = { tag: 10, get val() { return this.x + this.tag; } };
      function make(k) {
        const o = Object.create(proto);
        if (k === 0) { o.a = 1; }
        else if (k === 1) { o.b = 1; }
        else if (k === 2) { o.c = 1; }
        else if (k === 3) { o.d = 1; }
        else if (k === 4) { o.e = 1; }
        else if (k === 5) { o.f = 1; }
        o.x = k + 1;
        return o;
      }
      const objs = [0, 1, 2, 3, 4, 5].map(make);
      const emptyObj = Object.create(proto);
      function read(o) { return o.val; }
      let sum = 0;
      for (let r = 0; r < 5; r++) {
        for (const o of objs) sum += read(o);
      }
      const emptyVal = String(read(emptyObj));
      objs[2].val = 99;
      const afterAssign = read(objs[2]);
      Object.defineProperty(objs[2], 'val', { value: 777, configurable: true });
      const shadowed = read(objs[2]);
      delete objs[2].val;
      const restored = read(objs[2]);
      Object.defineProperty(proto, 'val', {
        get() { return this.x * 100; }, configurable: true });
      const mutated = read(objs[3]);
      function readLen(o) { return o.byteLength; }
      const taLens = [
        new Uint8Array(2), new Uint16Array(3), new Int32Array(2),
        new Float32Array(2), new Float64Array(1), new Uint8Array(6),
      ].map(readLen);
      return [sum, emptyVal, afterAssign, shadowed, restored, mutated,
        taLens.join(',')].join('|');
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("megamorphic getters"),
        "405|NaN|13|777|13|400|2,6,8,8,8,6"
    );

    let mut engine = Engine::new().expect("engine");
    let setup = "var gcProto = { get v() { return this.n + 1 } };
        var gcObjs = [1, 2, 3, 4, 5, 6].map(function (n, i) {
            var o = Object.create(gcProto);
            o['k' + i] = i;
            o.n = n;
            return o;
        });
        function readV(o) { return o.v }
        function readAll() {
            var s = 0;
            for (var i = 0; i < gcObjs.length; i++) s += readV(gcObjs[i]);
            return s;
        }
        readAll()";
    assert_eq!(engine.eval_script(setup).expect("setup"), "27");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(engine.eval_script("readAll()").expect("after gc"), "27");
}

#[test]
fn megamorphic_thrower_and_plain_object_proxy_follow_mutations() {
    let source = r#"(() => {
      const fns = [
        function f0() { 'use strict'; },
        function f1() { 'use strict'; },
        function f2() { 'use strict'; },
        function f3() { 'use strict'; },
        function f4() { 'use strict'; },
        function f5() { 'use strict'; },
      ];
      fns.forEach((f, i) => { f['k' + i] = i; });
      function readCaller(x) {
        try { return String(x.caller); } catch (e) { return e.name; }
      }
      const callers = fns.map(readCaller);
      const target = { a: 1, b: 2 };
      const p = new Proxy(target, {});
      const seen = [p.a, p.b, 'a' in p, 'c' in p];
      delete target.b;
      seen.push(p.b, 'b' in p);
      Object.defineProperty(target, 'a', {
        get() { return 42; }, configurable: true });
      seen.push(p.a, 'a' in p);
      return callers.join(',') + '||' + seen.map(String).join(',');
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("megamorphic thrower"),
        concat!(
            "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError||",
            "1,2,true,false,undefined,false,42,true"
        )
    );
}

fn check_shaped_pair_setter_after_gc(full: bool) {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var state = {
                 stale: 0, fresh: 0, cur: null, curSetter: null, anchor: null,
                 keptObjs: [], keptSetters: [],
             };
             function read(o) { return o.a }
             function write(o, v) { o.a = v }
             const getOne = () => 1;
             const getTwo = () => 2;
             function makeOld() {
                 const setter = function (v) { state.stale += v };
                 state.curSetter = setter;
                 const o = {};
                 Object.defineProperty(o, 'a', {
                     get: getOne, set: setter, configurable: true,
                 });
                 return o;
             }
             function makeNew() {
                 const setter = function (v) { state.fresh += v };
                 const o = {};
                 Object.defineProperty(o, 'a', {
                     get: getTwo, set: setter, configurable: true,
                 });
                 state.keptSetters.push(setter);
                 state.keptObjs.push(o);
             }
             function createOld() { state.cur = makeOld(); state.anchor = null }
             function warm() {
                 let sum = 0;
                 for (let i = 0; i < 4; i++) {
                     sum += read(state.cur);
                     write(state.cur, 1);
                 }
                 return sum;
             }
             function dropOld() { state.cur = null; state.curSetter = null; state.anchor = null }
             function allocNew(n) { for (let i = 0; i < n; i++) makeNew() }
             function getCur() { return state.cur }
             function getCurSetter() { return state.curSetter }
             function getKeptSetters() { return state.keptSetters }
             function writeKept(pos, v) { write(state.keptObjs[pos], v) }
             function readKept(pos) { return read(state.keptObjs[pos]) }
             function resetCounts() { state.stale = 0; state.fresh = 0 }
             function getStale() { return state.stale }
             function getFresh() { return state.fresh }
             makeOld(); makeNew(); dropOld(); allocNew(0);
             getCur(); getCurSetter(); getKeptSetters();
             writeKept(0, 0); readKept(0); resetCounts(); getStale(); getFresh();",
        )
        .expect("setup");

    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    call_global(vm, "createOld", &[]);
    let cur_id = call_global(vm, "getCur", &[])
        .as_object()
        .expect("cur object");
    let old_setter_id = call_global(vm, "getCurSetter", &[])
        .as_object()
        .expect("old setter");
    if full {
        vm.collect_young(&mut crate::DefaultHost);
        assert!(vm.heap.is_live(cur_id));
        assert!(vm.heap.is_live(old_setter_id));
    }
    assert_eq!(call_global(vm, "warm", &[]), Value::from_i32(4));
    assert!(vm.heap.shape_of(cur_id).is_dynamic());
    let old_setter_val = Value::from_object(old_setter_id);
    if !cfg!(feature = "gc_zeal") {
        assert!(crate::vm::ic::probe_shape_getter(vm, old_setter_val).is_some());
    }
    let evictions_before = vm.chunks.evictions();
    call_global(vm, "dropOld", &[]);
    let stats = if full {
        vm.collect_garbage(&mut crate::DefaultHost)
    } else {
        vm.collect_young(&mut crate::DefaultHost)
    };
    assert_eq!(stats.full, full);
    assert_eq!(stats.chunks_freed, 0);
    assert_eq!(vm.chunks.evictions(), evictions_before);
    assert!(!vm.heap.is_live(old_setter_id));
    let kept_setters_id = call_global(vm, "getKeptSetters", &[])
        .as_object()
        .expect("kept setters");
    let mut pos = None;
    for _ in 0..256 {
        call_global(vm, "allocNew", &[Value::from_i32(16)]);
        pos = find_index_in_array(vm, kept_setters_id, old_setter_id);
        if pos.is_some() {
            break;
        }
    }
    let pos = pos.expect("expected setter id reuse");
    assert_eq!(vm.chunks.evictions(), evictions_before);
    call_global(vm, "resetCounts", &[]);
    let pos = Value::from_i32(pos as i32);
    call_global(vm, "writeKept", &[pos, Value::from_i32(7)]);
    assert_eq!(call_global(vm, "readKept", &[pos]), Value::from_i32(2));
    assert_eq!(call_global(vm, "getFresh", &[]), Value::from_i32(7));
    assert_eq!(call_global(vm, "getStale", &[]), Value::from_i32(0));
}

#[test]
fn shaped_pair_setter_cache_invalidates_after_gc() {
    if !cfg!(feature = "gc_zeal") {
        check_shaped_pair_setter_after_gc(false);
    }
    check_shaped_pair_setter_after_gc(true);
}

#[test]
fn eval_own_reloads_cells_after_fill_shape_getter_on_lazy_own_field_getter() {
    let source = r#"(() => {
        function make(v, w) {
            const o = {};
            Object.defineProperty(o, 'v', {
                get: function () { return this._v; },
                configurable: true,
            });
            o._v = v;
            Object.defineProperty(o, 'w', {
                get: function () { return this._w; },
                set: function (x) { this._w = x; },
                configurable: true,
            });
            o._w = w;
            return o;
        }
        function read(o) { return o.v; }
        function readPair(o) { return o.w; }
        const a = make(10, 20);
        for (let i = 0; i < 4; i++) {
            read(a);
            readPair(a);
        }
        const b = make(42, 99);
        const first = [read(b), readPair(b)];
        b._v = 77;
        b._w = 88;
        const second = [read(b), readPair(b)];
        return first.concat(second).join();
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("eval own reload"),
        "42,99,77,88"
    );
}
