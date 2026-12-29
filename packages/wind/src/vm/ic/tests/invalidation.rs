// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Every cached read is compared with `Reflect.get`, which never consults an inline cache.
//! The matrix crosses each kind of cached site with each way a prototype can change.

use alloc::format;

/// Compiles a fresh site per case, because a site that already went megamorphic hides bugs
/// in the earlier states.
const HARNESS: &str = r#"
    const tag = (name) => function () { return name + ':' + this.id };
    const got = tag('getter');
    const kept = [];
    const build = (depth, dict) => {
        const owner = { spare: 0, p: tag('owner'), extra: 1 };
        if (dict) delete owner.spare;
        let first = owner;
        for (let i = 1; i < depth; i++) { first = Object.create(first); first['level' + i] = i }
        const make = () => { const o = Object.create(first); o.id = 7; return o };
        return { owner, first, make, o: make() };
    };
    const shapes = (f, c, count) => {
        for (let i = 0; i < count; i++) { const o = c.make(); o['x' + i] = i; f(o) }
    };
    const warm = {
        single: () => {},
        several: (f, c) => shapes(f, c, 3),
        many: (f, c) => shapes(f, c, 12),
        otherPrototype: (f, c) => f(build(2, false).o),
        ownFirst: (f, c) => { const o = c.make(); o.p = tag('own'); f(o) },
    };
    const define = (o, desc) => Object.defineProperty(o, 'p', { configurable: true, ...desc });
    const change = {
        value: (c) => { c.owner.p = tag('value') },
        assign: (c) => { Object.assign(c.owner, { p: tag('assign') }) },
        reflectSet: (c) => { Reflect.set(c.owner, 'p', tag('reflectSet')) },
        nearer: (c) => { c.first.p = tag('nearer') },
        nearerDefined: (c) => { define(c.first, { value: tag('nearer') }) },
        lost: (c) => { delete c.owner.p },
        lostAndBack: (c) => { delete c.owner.p; c.owner.p = tag('back') },
        readOnly: (c) => { define(c.owner, { value: tag('readOnly'), writable: false }) },
        accessor: (c) => { define(c.owner, { get() { return got } }) },
        nearerAccessor: (c) => { define(c.first, { get() { return got } }) },
        legacyAccessor: (c) => { c.owner.__defineGetter__('p', () => got) },
        accessorAndBack: (c) => {
            define(c.owner, { get() { return got } }); define(c.owner, { value: tag('data') }) },
        dictionary: (c) => {
            for (let i = 0; i < 70; i++) c.owner['f' + i] = i; c.owner.p = tag('dictionary') },
        frozen: (c) => { Object.freeze(c.owner); c.owner.p = tag('ignored') },
        replaced: (c) => { Object.setPrototypeOf(c.o, { p: tag('replaced') }) },
        replacedByAssignment: (c) => { c.o.__proto__ = { p: tag('replaced') } },
        removed: (c) => { Reflect.setPrototypeOf(c.o, null) },
        replacedAbove: (c) => {
            Object.setPrototypeOf(c.first, { p: tag('above') }); delete c.first.p },
        replacedAboveByReflect: (c) => {
            Reflect.setPrototypeOf(c.first, { p: tag('above') }); delete c.first.p },
        constructedOver: (c) => {
            function Target() {} Target.prototype = { p: tag('constructed') };
            Reflect.construct(Object, [c.first], Target) },
        proxied: (c) => {
            const target = { p: tag('proxied') };
            Object.setPrototypeOf(c.o, new Proxy(target, { get: (t, k) => t[k] })) },
        own: (c) => { c.o.p = tag('own') },
        ownAndGone: (c) => { c.o.p = tag('own'); delete c.o.p },
        reused: (c) => {
            for (let i = 0; i < 40; i++) kept[i % 5] = build(2, false);
            c.owner.p = tag('reused') },
    };
    const show = (run) => { try { return String(run()) } catch (error) { return error.name } };
    const sites = {
        read: [() => eval('(o) => o.p'), (o) => Reflect.get(o, 'p')],
        call: [() => eval('(o) => o.p()'), (o) => Reflect.get(o, 'p').call(o)],
    };
    const failures = [];
    let index = 0;
    for (const depth of [1, 2, 4]) for (const ownerDict of [false, true])
    for (const receiverDict of [false, true]) for (const state in warm)
    for (const kind in sites) for (const name in change) {
        if (index++ % STRIDE !== 0) continue;
        const [makeSite, expected] = sites[kind];
        const site = makeSite(), c = build(depth, ownerDict);
        if (receiverDict) { c.o.tail = 1; delete c.o.id; c.o.id = 7 }
        const label = [depth, ownerDict, receiverDict, state, kind, name].join();
        const check = (step) => {
            const value = kind === 'read' ? site(c.o) === expected(c.o) : null;
            const same = value ?? show(() => site(c.o)) === show(() => expected(c.o));
            if (!same) failures.push(label + ' ' + step);
        };
        warm[state](site, c);
        for (let i = 0; i < 3; i++) check('warm');
        change[name](c); check('changed'); check('refilled');
        c.owner.p = tag('later'); check('later'); check('settled');
    }
    failures.slice(0, 20).join('\n') + '|' + index;
"#;

#[test]
fn every_change_to_a_prototype_reaches_every_cached_site() {
    // Zeal collects on each allocation, so it samples the matrix. The stride shares no factor
    // with the matrix, which keeps every site kind and change represented.
    let stride = if cfg!(feature = "gc_zeal") { "37" } else { "1" };
    let source = format!("(() => {{ {} }})()", HARNESS.replace("STRIDE", stride));
    let source = source.replace("failures.slice", "return failures.slice");
    let result = crate::eval_fresh(&source).expect("matrix");
    let (failures, cases) = result.rsplit_once('|').expect("summary");
    assert_eq!(failures, "");
    assert_eq!(cases, "2880");
}

#[test]
fn collected_prototypes_do_not_leave_values_for_their_successors() {
    let rounds = if cfg!(feature = "gc_zeal") { 12 } else { 4000 };
    let source = format!(
        "(() => {{ const call = (o) => o.m(), deep = (o) => o.n(); let wrong = 0; \
         for (let i = 0; i < {rounds}; i++) {{ \
             const base = {{ n() {{ return i }} }}, proto = Object.create(base); \
             proto.m = () => i; const o = Object.create(proto); \
             if (call(o) !== i || deep(o) !== i || call(o) !== i || deep(o) !== i) wrong++ }} \
         return wrong }})()"
    );
    assert_eq!(crate::eval_fresh(&source).expect("rounds"), "0");
}

#[test]
fn inherited_attributes_still_decide_what_an_assignment_does() {
    let source = "(() => { 'use strict'; const read = (o) => o.p; const out = []; \
        const base = { p: 1 }, first = Object.create(base), o = Object.create(first); \
        const set = (v) => { try { o.p = v; return 'stored' } catch (e) { return e.name } }; \
        const define = (d) => Object.defineProperty(base, 'p', { configurable: true, ...d }); \
        read(o); read(o); define({ value: 2, writable: false }); \
        out.push(set(3), read(o), Object.hasOwn(o, 'p')); \
        let stored = 0; define({ get: () => 4, set(v) { stored = v } }); \
        out.push(set(5), read(o), stored, Object.hasOwn(o, 'p')); \
        define({ value: 6, writable: true }); \
        out.push(set(7), read(o), Object.hasOwn(o, 'p'), read(first)); return out.join() })()";
    assert_eq!(
        crate::eval_fresh(source).expect("attributes"),
        "TypeError,2,false,stored,4,5,false,stored,7,true,6"
    );
}

#[test]
fn a_prototype_stays_an_ordinary_object() {
    // The cache marks objects it has read through. The mark must not change how they behave.
    let source = "(() => { const read = (o) => o.a.b; const base = { a: { b: 1 } }; \
        const o = Object.create(Object.create(base)); read(o); read(o); \
        base.c = 3; base['d'] = 4; Object.assign(base, { e: 5 }); \
        for (let i = 0; i < 3; i++) base.count = (base.count ?? 0) + 1; \
        return [Object.keys(base).join(), JSON.stringify({ ...base }), o.count].join('|') })()";
    assert_eq!(
        crate::eval_fresh(source).expect("ordinary"),
        "a,c,d,e,count|{\"a\":{\"b\":1},\"c\":3,\"d\":4,\"e\":5,\"count\":3}|3"
    );
}

#[test]
fn a_read_does_not_let_a_later_write_change_a_read_only_property() {
    // A compound assignment reads and writes through one cache slot.
    // Separate statements would each get their own, and hide the problem.
    let source = "(() => { 'use strict'; const grow = eval('(o) => { try { o.name += 1 } \
            catch (e) { return e.name } return o.name }'); \
        function named() {} \
        const objects = [{ name: 1 }, { a: 0, name: 2 }, named, { b: 0, name: 3 }]; \
        const out = []; for (let i = 0; i < 3; i++) for (const o of objects) out.push(grow(o)); \
        return out.join() + '|' + objects.map((o) => o.name).join() })()";
    assert_eq!(
        crate::eval_fresh(source).expect("read-only"),
        "2,3,TypeError,4,3,4,TypeError,5,4,5,TypeError,6|4,5,named,6"
    );
}

#[test]
fn changed_prototype_values_reach_every_cache_kind() {
    let source = r#"(() => {
        const out = [];
        for (const dict of [false, true]) {
            const base = { spare: 0, m() { return 'a:' + this.v } };
            if (dict) delete base.spare;
            const mid = Object.create(base);
            const o = Object.create(mid); o.v = 1;
            const call = (x) => x.m();
            const same = base.m;
            for (let i = 0; i < 4; i++) call(o);
            base.m = same;
            const r1 = call(o);
            base.m = function () { return 'b:' + this.v };
            out.push(r1 + '/' + call(o));
        }
        {
            let calls = 0;
            const proto = {};
            Object.defineProperty(proto, 'g', {
                configurable: true,
                get() { calls++; return 'get:' + calls },
            });
            const o = Object.create(proto);
            const read = (x) => x.g;
            const g1 = read(o), g2 = read(o);
            Object.defineProperty(proto, 'g', {
                configurable: true, writable: true, value: 'data1',
            });
            const d1 = read(o);
            proto.g = 'data1';
            const d2 = read(o);
            proto.g = 'data2';
            out.push([g1, g2, d1, d2, read(o), calls].join(','));
        }
        {
            const proto = { toString() { return 'first' } };
            const o = Object.create(proto);
            const fmt = (x) => `[${x}]`;
            const same = proto.toString;
            for (let i = 0; i < 4; i++) fmt(o);
            proto.toString = same;
            const t1 = fmt(o);
            proto.toString = () => 'second';
            out.push(t1 + '/' + fmt(o));
        }
        {
            const orig = Array.prototype[Symbol.iterator];
            try {
                const a = [1, 2];
                const collect = (x) => {
                    const r = []; for (const v of x) r.push(v); return r.join('');
                };
                for (let i = 0; i < 4; i++) collect(a);
                Array.prototype[Symbol.iterator] = orig;
                const i1 = collect(a);
                Array.prototype[Symbol.iterator] = function* () { yield 9; yield 8; };
                out.push(i1 + '/' + collect(a));
            } finally {
                Array.prototype[Symbol.iterator] = orig;
            }
        }
        {
            function C() {}
            const o = new C();
            const check = (x) => x instanceof C;
            for (let i = 0; i < 4; i++) check(o);
            const p = C.prototype;
            C.prototype = p;
            const c1 = check(o);
            C.prototype = {};
            const c2 = check(o);
            Object.defineProperty(C, Symbol.hasInstance, {
                configurable: true, value: () => true,
            });
            out.push([c1, c2, check(o)].join(','));
        }
        return out.join('|');
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("cache kinds"),
        "a:1/b:1|a:1/b:1|get:1,get:2,data1,data1,data2,2|[first]/[second]|12/98|true,false,true"
    );
}

#[test]
fn prototype_write_edges_handle_zeros_nan_readonly_frozen_and_setters() {
    let source = r#"(() => {
        const out = [];
        for (const dict of [false, true]) {
            const p = { spare: 0, z: 0, n: NaN };
            if (dict) delete p.spare;
            const o = Object.create(Object.create(p));
            const readZ = (x) => x.z, readN = (x) => x.n;
            const setZ = (x, v) => { x.z = v }, setN = (x, v) => { x.n = v };
            for (let i = 0; i < 4; i++) { readZ(o); readN(o); }
            setZ(p, 0); const a = Object.is(readZ(o), 0);
            setZ(p, -0); const b = Object.is(readZ(o), -0);
            setZ(p, -0); const c = Object.is(readZ(o), -0);
            setZ(p, 0); const d = Object.is(readZ(o), 0);
            setN(p, NaN); setN(p, 0 / 0); const e = Number.isNaN(readN(o));
            setN(p, 42);
            out.push([a, b, c, d, e, readN(o)].join(','));
        }
        {
            const base = {};
            Object.defineProperty(base, 'ro', {
                value: 1, writable: false, configurable: true,
            });
            let setCalls = 0, backed = 5;
            Object.defineProperty(base, 'acc', {
                get() { return backed },
                set(v) { setCalls++; backed = v + setCalls },
                configurable: true,
            });
            Object.defineProperty(base, 'getOnly', {
                get() { return 9 }, configurable: true,
            });
            const child = Object.create(Object.create(base));
            const strictKey = (o, k, v) => {
                'use strict'; try { o[k] = v; return 'ok' } catch (e) { return e.name }
            };
            const sloppyKey = (o, k, v) => { o[k] = v; return Object.hasOwn(o, k) };
            const strictRo = (o, v) => {
                'use strict'; try { o.ro = v; return 'ok' } catch (e) { return e.name }
            };
            const sloppyRo = (o, v) => { o.ro = v; return Object.hasOwn(o, 'ro') };
            const w = { ro: 1 };
            for (let i = 0; i < 3; i++) { strictRo(w, 1); sloppyRo(w, 1); }
            const r1 = strictRo(base, 1), r2 = strictRo(child, 1);
            const r3 = sloppyRo(child, 1);
            const r4 = strictKey(child, 'getOnly', 9), r5 = sloppyKey(child, 'getOnly', 9);
            const setAcc = (o, v) => { o.acc = v };
            for (let i = 0; i < 3; i++) { base.acc; child.acc; }
            setAcc(base, 5); setAcc(child, backed); setAcc(child, backed);
            out.push(
                [r1, r2, r3, r4, r5, setCalls, backed, child.acc, Object.hasOwn(child, 'acc')]
                    .join(','),
            );
        }
        for (const dict of [false, true]) {
            const p = { spare: 0, p: true };
            if (dict) delete p.spare;
            const child = Object.create(p);
            const strictSet = (o, v) => {
                'use strict'; try { o.p = v; return 'ok' } catch (e) { return e.name }
            };
            const sloppySet = (o, v) => { o.p = v; return o.p };
            for (let i = 0; i < 4; i++) { strictSet(p, true); sloppySet(p, true); }
            Object.freeze(p);
            const sSame = strictSet(p, true), sDiff = strictSet(p, false);
            const lSame = sloppySet(p, true), lDiff = sloppySet(p, false);
            const rSame = Reflect.set(p, 'p', true);
            const cStrict = strictSet(child, true);
            const cSloppy = (() => { child.p = true; return Object.hasOwn(child, 'p') })();
            out.push([sSame, sDiff, lSame, lDiff, rSame, cStrict, cSloppy].join(','));
        }
        return out.join('|');
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).expect("edge cases"),
        concat!(
            "true,true,true,true,true,42|true,true,true,true,true,42|",
            "TypeError,TypeError,false,TypeError,false,3,11,11,false|",
            "TypeError,TypeError,true,true,false,TypeError,false|",
            "TypeError,TypeError,true,true,false,TypeError,false",
        )
    );
}

#[test]
fn bit_identical_prototype_writes_and_array_subclass_keep_proto_epoch() {
    let mut engine = crate::Engine::new().expect("engine");
    let setup = r#"
        var sp = { tag: true, z: 0, n: NaN };
        var dp = { spare: 0, tag: true, z: 0, n: NaN };
        delete dp.spare;
        var sc = Object.create(Object.create(sp));
        var dc = Object.create(Object.create(dp));
        var other = { a: 1, tag: true };
        function polyWrite(o, v) { o.tag = v }
        for (const _ of [1]) {}
        function readAll() {
            return sc.tag && dc.tag && Object.is(sc.z, 0) && Object.is(dc.z, 0)
                && Number.isNaN(sc.n) && Number.isNaN(dc.n);
        }
        function sameWrites() {
            sp.tag = true; sp.z = 0; sp.n = NaN;
            dp.tag = true; dp.z = 0; dp.n = NaN;
            polyWrite(sp, true);
            Reflect.set(sp, 'tag', true);
            Reflect.set(dp, 'tag', true);
            Object.defineProperty(sp, 'tag', { value: true });
            return readAll();
        }
        class Sub extends Array { constructor(n) { super(n); } }
        function makeSubs() {
            let s = 0;
            for (let i = 0; i < 10; i++) s += new Sub(2).length;
            return s;
        }
        polyWrite(other, true); polyWrite(sp, true);
        polyWrite(other, true); polyWrite(sp, true);
        readAll(); sameWrites(); sameWrites(); makeSubs();
    "#;
    engine.eval_script(setup).expect("setup");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    let epoch = engine.realm().vm.heap.shapes.global_proto_epoch();
    let gcs = engine.realm().vm.heap.gc_count();
    assert_eq!(engine.eval_script("sameWrites()").expect("same"), "true");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(engine.realm().vm.heap.gc_count(), gcs);
        assert_eq!(engine.realm().vm.heap.shapes.global_proto_epoch(), epoch);
    }
    assert_eq!(engine.eval_script("makeSubs()").expect("subs"), "20");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(engine.realm().vm.heap.gc_count(), gcs);
        assert_eq!(engine.realm().vm.heap.shapes.global_proto_epoch(), epoch);
    }
    for stmt in ["sp.z = -0", "dp.z = -0", "sp.n = 1", "dp.n = 1"] {
        let prev = engine.realm().vm.heap.shapes.global_proto_epoch();
        engine.eval_script(stmt).expect(stmt);
        assert!(
            engine.realm().vm.heap.shapes.global_proto_epoch() > prev,
            "{stmt}"
        );
    }
    let check = "Object.is(sc.z, -0) && Object.is(dc.z, -0) && sc.n === 1 && dc.n === 1";
    assert_eq!(engine.eval_script(check).expect("changed"), "true");
}

#[test]
fn string_member_ic_invalidates_on_proto_mutation_getter_delete_gc_and_poly() {
    let source = r#"(() => {
        const out = [];
        const run = (s) => s.charCodeAt(0);
        const original = String.prototype.charCodeAt;
        out.push(run("abc"), run("xyz"));
        String.prototype.charCodeAt = function () { return 700 };
        out.push(run("abc"));
        Object.defineProperty(String.prototype, "charCodeAt", {
            configurable: true,
            get() { return () => 800 },
        });
        out.push(run("abc"));
        delete String.prototype.charCodeAt;
        try {
            out.push(run("abc"));
        } catch {
            out.push(typeof "abc".charCodeAt);
        }
        String.prototype.charCodeAt = original;
        out.push(run("d"));
        const poly = (v) => v.toString();
        poly("hi");
        poly(42);
        poly({ toString() { return "obj" } });
        out.push(poly("hi"), poly(42), poly({ toString() { return "obj" } }), poly("bye"));
        return JSON.stringify(out);
    })()"#;
    assert_eq!(
        crate::eval_fresh(source).as_deref(),
        Ok(r#"[97,120,700,800,"undefined",100,"hi","42","obj","bye"]"#)
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("function f(s) { return s.charCodeAt(0); }")
        .expect("define f");
    assert_eq!(engine.eval_script("f('abc')").expect("first"), "97");
    assert_eq!(engine.eval_script("f('abc')").expect("second"), "97");
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    engine.realm_mut().vm.heap.shapes.bump_all_proto_epochs();
    assert_eq!(engine.eval_script("f('xyz')").expect("after gc"), "120");
}
