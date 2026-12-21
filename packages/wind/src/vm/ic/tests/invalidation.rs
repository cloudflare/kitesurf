// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Every cached read is compared with `Reflect.get`, which never consults an inline cache.
//! The matrix crosses each kind of cached site with each way a prototype can change.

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
