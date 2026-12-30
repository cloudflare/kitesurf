// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A for-in loop can end in many ways, and none of them may keep its state alive.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::Engine;
use crate::counters::{Event, total};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn live_after(engine: &mut Engine, source: &str) -> usize {
    let result = engine.eval_script(source);
    result.unwrap_or_else(|error| panic!("{source}: {error}"));
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    vm.heap.live_bytes()
}

#[test]
fn leaving_a_for_in_loop_early_releases_its_state() {
    for body in [
        "for (var k in o) return k",
        "for (var k in o) throw k",
        "for (var k in o) break",
        "outer: for (var i of [1]) for (var k in o) continue outer",
        "for (var k in o) for (var j in o) return j",
        "try { for (var k in o) return k } finally { o.b }",
    ] {
        let mut engine = Engine::new().expect("engine");
        let setup = format!(
            "var o = {{ a: 1, b: 2, c: 3 }}; function f() {{ {body} }} \
             function run(n) {{ for (var i = 0; i < n; i++) try {{ f() }} catch (e) {{}} }} \
             run(20); 0"
        );
        let before = live_after(&mut engine, &setup);
        let after = live_after(&mut engine, "run(300); 0");
        assert!(after <= before, "{body}: {before} then {after}");
    }
}

#[test]
fn an_abandoned_generator_releases_its_for_in_loop() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var o = { a: 1, b: 2 }; function* g() { for (var k in o) yield k } \
        function run(n) { for (var i = 0; i < n; i++) g().next() } run(20); 0";
    let before = live_after(&mut engine, setup);
    let after = live_after(&mut engine, "run(300); 0");
    assert!(after <= before, "{before} then {after}");
}

#[test]
fn for_in_visits_enumerable_keys_in_order() {
    for (source, expected) in [
        (
            "var r = []; for (var k in { b: 1, 2: 1, a: 1, 1: 1 }) r.push(k); r.join()",
            "1,2,b,a",
        ),
        (
            "var r = []; for (var k in 'hey') r.push(k); r.join()",
            "0,1,2",
        ),
        (
            "String.prototype.extra = 1; var r = []; for (var k in 'a') r.push(k); r.join()",
            "0,extra",
        ),
        ("var r = []; for (var k in 5) r.push(k); r.length", "0"),
        (
            "var r = []; for (var k in null) r.push(k); for (k in undefined) r.push(k); r.length",
            "0",
        ),
        (
            "var r = [], o = { a: 1, b: 2, c: 3 }; \
            for (var k in o) { r.push(k); delete o.b; o.d = 4 } r.join()",
            "a,c",
        ),
        (
            "var p = { x: 1, y: 2 }, o = Object.create(p); o.y = 3; o.z = 4; \
            Object.defineProperty(o, 'x', { value: 0, enumerable: false }); \
            var r = []; for (var k in o) r.push(k); r.join()",
            "y,z",
        ),
        (
            "function* g(o) { for (var k in o) yield k } var a = g({ a: 1, b: 2 }), b = g({ c: 1 }); \
            [a.next().value, b.next().value, a.next().value, a.next().done].join()",
            "a,c,b,true",
        ),
        (
            "var r = []; for (var i in { a: 1, b: 1 }) for (var j in { c: 1, d: 1 }) r.push(i + j); \
            r.join()",
            "ac,ad,bc,bd",
        ),
        (
            "var r = [], p = new Proxy({ a: 1, b: 2 }, { has(t, k) { r.push('has ' + String(k)); \
            return k in t } }); for (var k in p) r.push(k); r.filter(x => x.length === 1).join()",
            "a,b",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn for_in_follows_names_through_prototypes_and_changes() {
    for (source, expected) in [
        (
            "function Old() { this.own = 1 } Old.prototype.method = function () {}; \
            class New extends Old { field = 2; #hidden = 3; other() {} } \
            var r = []; for (var k in new New()) r.push(k); r.join()",
            "own,field,method",
        ),
        (
            "var p = { a: 1, b: 1 }, o = Object.create(p, { b: { value: 1 } }); o.c = 1; \
            var r = []; for (var k in o) r.push(k); r.join()",
            "c,a",
        ),
        (
            "var p = { a: 1, b: 1 }, o = Object.create(p); o.c = 1; \
            var r = []; for (var k in o) { r.push(k); delete p.b } r.join()",
            "c,a",
        ),
        (
            "var r = [], o = { a: 1, b: 2, c: 3 }; for (var k in o) { r.push(k); o.b = 9; o['d' + k] = 1 } \
            r.join()",
            "a,b,c",
        ),
        (
            "var r = [], o = { x: 0, a: 1, b: 2 }; delete o.x; \
            for (var k in o) { r.push(k); delete o.b } r.join()",
            "a",
        ),
        (
            "Object.prototype.late = 1; var r = []; for (var k in { a: 1 }) r.push(k); r.join()",
            "a,late",
        ),
        (
            "var o = Object.create(null); o.z = 1; o['1.5'] = 1; o['01'] = 1; o[7] = 1; o[Symbol()] = 1; \
            var r = []; for (var k in o) r.push(k); r.join()",
            "7,z,1.5,01",
        ),
        (
            "var o = Object.defineProperty({ z: 1 }, '3', { value: 1, enumerable: true }); o.y = 1; \
            var r = []; for (var k in o) r.push(k); r.join() + Object.keys(o)",
            "3,z,y3,z,y",
        ),
        (
            "var r = [], o = { a: 1, b: 1 }; for (var k in o) { r.push(k); o = null } r.join()",
            "a,b",
        ),
        (
            "globalThis.zz1 = 1; var r = []; for (var k in globalThis) if (k == 'zz1') r.push(k); r.join()",
            "zz1",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

/// Returns the result of `script` and the number of lists it needed. The count is exact, so it
/// also shows when a single loop has made one of its own.
fn lists_needed(setup: &str, script: &str) -> (String, u32) {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(setup).expect(setup);
    // A collection during the script would end the life of every list.
    // This one also moves the threshold for the next further away.
    let vm = &mut engine.realm_mut().vm;
    vm.collect_garbage(&mut crate::DefaultHost);
    let before = total(Event::NameList);
    let result = engine.eval_script(script).expect(script);
    (result, total(Event::NameList) - before)
}

/// The other build collects before every allocation, so there no list lives until the next loop.
/// Everything else in this file also runs there.
#[test]
fn loops_over_objects_of_one_shape_share_their_list() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    let setup = "class P { constructor(n) { this.n = n; this.m = n } get g() { return 1 } } \
        class Fields { a = 1; b = 2 } \
        function Old() { this.own = 1 } Old.prototype.method = function () {}; \
        function names(o) { var s = ''; for (var k in o) s += k; return s } \
        function times(n, make) { var s = ''; for (var i = 0; i < n; i++) s = names(make(i)); \
        return s }";
    for (script, expected) in [
        ("times(50, (i) => ({ a: i, b: 1 }))", "ab"),
        ("times(50, (i) => new P(i))", "nm"),
        ("times(50, () => new Old())", "ownmethod"),
        ("times(50, () => new Fields())", "ab"),
        ("times(50, (i) => [i, i, i])", "012"),
        ("times(50, (i) => ({ x: 1, 7: i, y: 2, 3: i }))", "37xy"),
        (
            "times(50, (i) => { var o = { x: 1 }; o[i] = i; o.y = 2; return o })",
            "49xy",
        ),
    ] {
        let (result, lists) = lists_needed(setup, script);
        assert_eq!((result.as_str(), lists), (expected, 1), "{script}");
    }
    let (result, lists) = lists_needed(setup, "times(50, () => ({}))");
    assert_eq!((result.as_str(), lists), ("", 0));
    let changing = "times(3, (i) => { P.prototype['p' + i] = i; return new P(1) })";
    let (result, lists) = lists_needed(setup, changing);
    assert_eq!((result.as_str(), lists), ("nmp0p1p2", 3));
}

/// Nothing keeps a list alive between two loops, and each kind of collection frees another part of
/// them. What takes the place of a list or its names must never show up in a loop.
#[test]
fn a_shared_list_is_never_used_after_a_collection_freed_it() {
    let mut engine = Engine::new().expect("engine");
    let setup = "function names(o) { var r = []; for (var k in o) r.push(k); return r.join() } \
        function* walk(o) { for (var k in o) yield k } var walks = [], filler; 0";
    engine.eval_script(setup).expect(setup);
    let make = "({ first_name: 1, second_name: 2 })";
    let wait = format!("walks.push(walk({make})); walks.at(-1).next().value");
    let resume = "walks.map((walk) => walk.next().value).join()";
    let fill =
        "filler = []; for (let i = 0; i < 60; i++) filler.push(['wrong' + i, { ['w' + i]: i }]); 0";
    // Zeal collects before each of the allocations above, so more rounds only repeat the first.
    // The other build needs one kind of collection after each of the two.
    let order = [false, true, false, false, true, true, false];
    let rounds = if cfg!(feature = "gc_zeal") { 2 } else { 7 };
    for full in order.into_iter().take(rounds) {
        let mut run = |source: &str| engine.eval_script(source).expect("script");
        assert_eq!(run(&format!("names({make})")), "first_name,second_name");
        assert_eq!(run(&wait), "first_name");
        let vm = &mut engine.realm_mut().vm;
        if full {
            vm.collect_garbage(&mut crate::DefaultHost);
        } else {
            vm.collect_young(&mut crate::DefaultHost);
        }
        let mut run = |source: &str| engine.eval_script(source).expect("script");
        run(fill);
        assert_eq!(run(&format!("names({make})")), "first_name,second_name");
        assert_eq!(run(resume), "second_name");
        run("walks = []; 0");
    }
}

/// A proxy is asked about every key, so it knows what the short path has to find. Every object is
/// listed twice, as the second loop can use the list of the first.
#[test]
fn arrays_have_the_same_names_as_through_a_proxy() {
    let source = "const names = (o) => { const r = []; for (const k in o) r.push(k); return r.join() };
        class Sub extends Array { x = 1; get y() { return 1 } }
        class Fields { a = 1; #b = 2; c = 3 }
        const define = (o, key, desc) => Object.defineProperty(o, key, desc);
        const makers = [() => [], () => [1, 2, 3], () => [1.5, , 'a', ,], () => new Array(3),
            () => Object.assign([1], { x: 2, '01': 3, '-1': 4, 5: 6 }), () => Object.freeze([1, 2]),
            () => define([1, 2, 3], 1, { enumerable: false }), () => define([1, 2], 1, { get: () => 1 }),
            () => define([1], 'x', { value: 1 }), () => define([1, 2], 'length', { writable: false }),
            () => { const a = [1]; a[5000000] = 1; return a }, () => Sub.of(1, 2),
            () => Object.create([7, 8]), () => Object.setPrototypeOf([1], [2, 3]),
            () => Object.setPrototypeOf([1], { 0: 'a', 1: 'b', z: 1 }), () => Object.setPrototypeOf([1], null),
            () => new Fields(), () => Object.create(new Fields())];
        const bad = [], compare = (step) => makers.forEach((make, at) => {
            for (const round of ROUNDS) {
                const [got, expected] = [names(make()), names(new Proxy(make(), {}))];
                if (got !== expected) bad.push([step, at, round, got, expected].join(' '));
            } });
        compare('plain');
        Array.prototype.late = 1; Fields.prototype.late = 1; compare('late');
        const late = names([1, 2]);
        delete Array.prototype.late; delete Fields.prototype.late; compare('deleted');
        Array.prototype[1] = 9; compare('element'); Array.prototype.length = 0; compare('empty');
        [late, names([1, 2]), names(new Fields()), ...bad].join('|')";
    // Under zeal no list lives until the second round, which then only does the same again.
    // That build is slow enough to notice it.
    let rounds = if cfg!(feature = "gc_zeal") {
        "[1]"
    } else {
        "[1, 2]"
    };
    let source = source.replace("ROUNDS", rounds);
    assert_eq!(eval(&source), "0,1,late|0,1|a,c");
}

/// Every change comes between two loops over objects that would otherwise share a list, or
/// inside the second one.
#[test]
fn a_shared_list_notices_what_changes() {
    let names = "const names = (o) => { const r = []; for (const k in o) r.push(k); \
        return r.join() }; \
        const make = (p) => { const o = Object.create(p); o.a = 1; o.b = 2; return o };";
    for (body, expected) in [
        (
            "const p = {}, r = [names(make(p))]; p.c = 1; r.push(names(make(p))); delete p.c; \
            r.push(names(make(p))); return r.join('|')",
            "a,b|a,b,c|a,b",
        ),
        (
            "const p = { c: 1 }, r = [names(make(p))]; \
            Object.defineProperty(p, 'c', { enumerable: false }); r.push(names(make(p))); \
            Object.setPrototypeOf(p, { d: 1 }); r.push(names(make(p))); return r.join('|')",
            "a,b,c|a,b|a,b,d",
        ),
        (
            "const p = {}, r = [names(make(p))]; p[3] = 1; r.push(names(make(p))); \
            delete p[3]; Array.prototype.push.call(p, 1); r.push(names(make(p))); \
            return r.join('|')",
            "a,b|a,b,3|a,b,0,length",
        ),
        (
            "const q = {}, p = Object.create(q), r = [names(make(p))]; q.deep = 1; \
            r.push(names(make(p)), names(make({})), names(make(null))); return r.join('|')",
            "a,b|a,b,deep|a,b|a,b",
        ),
        (
            "const r = [names({ a: 1, b: 2 })]; Object.prototype.late = 1; \
            r.push(names({ a: 1, b: 2 }), names([5])); delete Object.prototype.late; \
            r.push(names({ a: 1, b: 2 }), names([5])); return r.join('|')",
            "a,b|a,b,late|0,late|a,b|0",
        ),
        (
            "const o = { a: 1, b: 2, c: 3 }, r = [names(o)]; \
            for (const k in o) { r.push(k); delete o.b; o.b = 1 } r.push(names(o)); \
            return r.join('|')",
            "a,b,c|a|b|c|a,c,b",
        ),
        (
            "const o = { a: 1, b: 2 }, r = [names(o)]; Object.freeze(o); r.push(names(o)); \
            Object.defineProperty(r, 'x', { value: 1 }); r.push(names(r)); return r.join('|')",
            "a,b|a,b|0,1",
        ),
        (
            "const p = { a: 1, b: 2 }, o = Object.create(p); let seen = []; \
            for (const k in o) { seen.push(k); Object.setPrototypeOf(o, {}) } return seen.join()",
            "a",
        ),
    ] {
        let source = format!("(() => {{ {names} {body} }})()");
        assert_eq!(eval(&source), expected, "{body}");
    }
}

#[test]
fn for_in_visits_the_indices_an_object_still_has() {
    for (body, expected) in [
        ("var a = [1, , 3]; a.x = 1; for (k in a) r.push(k)", "0,2,x"),
        (
            "var a = [1.5, 2.5]; for (k in a) r.push(typeof k + k)",
            "string0,string1",
        ),
        (
            "var a = []; a[5000] = 1; a[70000] = 2; a[9] = 3; for (k in a) r.push(k)",
            "9,5000,70000",
        ),
        (
            "var a = [1, 2, 3, 4]; for (k in a) { r.push(k); if (k == 1) a.length = 2 }",
            "0,1",
        ),
        (
            "var a = [1, 2, 3]; for (k in a) { r.push(k); delete a[1]; a.push(9) }",
            "0,2",
        ),
        (
            "var a = [1, 2]; for (k in a) { r.push(k); Object.freeze(a) }",
            "0,1",
        ),
        (
            "var a = [1, 2, 3]; for (k in a) { r.push(k); \
            Object.defineProperty(a, 2, { get() { return 1 }, enumerable: true }) }",
            "0,1,2",
        ),
        (
            "var o = { 7: 1, 3: 1, b: 1, a: 1 }; for (k in o) { r.push(k); delete o[7]; \
            delete o.b }",
            "3,a",
        ),
        (
            "var o = { 7: 1, b: 1, 3: 1 }; o[5] = 1; o[1] = 1; for (k in o) r.push(k)",
            "1,3,5,7,b",
        ),
        (
            "var o = Object.create({ 1: 1, z: 1 }); o.a = 1; o[2] = 1; for (k in o) r.push(k)",
            "2,a,1,z",
        ),
        (
            "var a = [1, 2]; Object.prototype[1] = 0; for (k in a) r.push(k); \
            delete Object.prototype[1]",
            "0,1",
        ),
        (
            "var a = [1]; Object.prototype[4] = 0; for (k in a) r.push(k); \
            delete Object.prototype[4]",
            "0,4",
        ),
        (
            "Object.prototype.length = 1; for (k in [1]) r.push(k); delete Object.prototype.length",
            "0",
        ),
        (
            "for (k in new Uint8Array(2)) r.push(k); (function () { \
            for (k in arguments) r.push(k) })(5)",
            "0,1,0",
        ),
        (
            "function f() {} f.x = 1; for (k in f) r.push(k); for (k in /a/) r.push(k)",
            "x",
        ),
        (
            "var s = new String('ab'); s.x = 1; for (k in s) { r.push(k); delete s.x }",
            "0,1",
        ),
        (
            "var o = Object.create(new String('ab')); o.z = 1; for (k in o) r.push(k)",
            "z,0,1",
        ),
        (
            "var a = [1, 2, 3]; for (k in a) for (j in a) if (k == j) r.push(k + j)",
            "00,11,22",
        ),
    ] {
        let source = format!("var r = [], k, j; {body}; r.join()");
        assert_eq!(eval(&source), expected, "{body}");
    }
}

#[test]
fn listing_plain_objects_matches_the_general_case() {
    let describe = "const show = (o) => [Object.keys(o), Object.values(o), Object.entries(o)] \
        .map((list) => JSON.stringify(list)).join();";
    for (object, expected) in [
        (
            "{ b: 1, a: 'x' }",
            "[\"b\",\"a\"],[1,\"x\"],[[\"b\",1],[\"a\",\"x\"]]",
        ),
        ("{}", "[],[],[]"),
        (
            "{ 2: 'two', b: 1, 1: 'one' }",
            "[\"1\",\"2\",\"b\"],[\"one\",\"two\",1],\
            [[\"1\",\"one\"],[\"2\",\"two\"],[\"b\",1]]",
        ),
        (
            "Object.defineProperty({ a: 1, c: 2 }, 'c', { enumerable: false })",
            "[\"a\"],[1],[[\"a\",1]]",
        ),
        ("{ get a() { delete this.b; return 1 }, b: 2, c: 3 }", ""),
        (
            "Object.assign([7], { x: 8 })",
            "[\"0\",\"x\"],[7,8],[[\"0\",7],[\"x\",8]]",
        ),
        ("new (class { a = 1; #b = 2 })()", "[\"a\"],[1],[[\"a\",1]]"),
        (
            "new String('hi')",
            "[\"0\",\"1\"],[\"h\",\"i\"],[[\"0\",\"h\"],[\"1\",\"i\"]]",
        ),
    ] {
        let shown = eval(&format!("{describe} show({object})"));
        if !expected.is_empty() {
            assert_eq!(shown, expected, "{object}");
        }
        assert_eq!(
            eval(&format!(
                "{describe} show({object}) === show(new Proxy({object}, {{}}))"
            )),
            "true",
            "{object}"
        );
    }
    let getter = "const o = { get a() { delete this.b; return 1 }, b: 2, c: 3 }; \
        [Object.values(o).join(), Object.keys(o).join()].join(';')";
    assert_eq!(eval(getter), "1,3;a,c");
}

#[test]
fn key_strings_survive_a_collection_only_while_something_uses_them() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var o = { first: 1, second: 2 }, kept = Object.keys(o); 0";
    let before = live_after(&mut engine, setup);
    let again = "Object.keys(o); for (var k in o); [kept.join(), Object.keys(o).join()].join()";
    assert_eq!(
        engine.eval_script(again).expect("keys"),
        "first,second,first,second"
    );
    let after = live_after(&mut engine, "k = null; 0");
    assert!(after <= before + 512, "{before} then {after}");
}

/// Fast `for-in` stepping and slot hints must preserve semantics across mutations, other objects,
/// non-enumerable and inherited keys, integer indices, exotic targets, and nested loops.
#[test]
fn for_in_slot_hint_handles_mutations_other_objects_and_nested_loops() {
    let source = "(() => {
        const o = { a: 1, b: 2, c: 3 };
        let sum = 0;
        for (let i = 0; i < 4; i++) for (const k in o) sum += o[k];

        const a = { x: 10, y: 20 }, diff = { y: 2, x: 1 }, same = { x: 100, y: 200 };
        const other = [];
        for (const k in a) other.push(a[k], diff[k], same[k]);

        const m = { a: 1, b: 2, c: 3 }, del = [];
        for (const k in m) {
            del.push(k + ':' + m[k]);
            if (k === 'a') { delete m.b; m.d = 4; }
        }

        const g = { a: 1, b: 2 }, got = [];
        for (const k in g) {
            if (k === 'a') {
                Object.defineProperty(g, 'b', {
                    get() { return 99 }, enumerable: true, configurable: true,
                });
            }
            got.push(k + ':' + g[k]);
        }

        const proto = { a: 100, inh: 5 };
        Object.defineProperty(proto, 'hid', { value: 7, enumerable: false });
        const child = Object.create(proto);
        child.a = 1;
        Object.defineProperty(child, 'ownHid', { value: 8, enumerable: false });
        child.b = 2;
        const inh = [];
        for (const k in child) inh.push(k + ':' + child[k]);

        const ne = { a: 1 };
        Object.defineProperty(ne, 'skip', { value: 9, enumerable: false });
        ne.b = 2;
        const neOut = [];
        for (let i = 0; i < 3; i++) for (const k in ne) neOut.push(k + ':' + ne[k]);

        const mix = { b: 2, 1: 10, a: 1, 0: 20 }, mo = [];
        for (let i = 0; i < 2; i++) for (const k in mix) mo.push(k + ':' + mix[k]);

        const px = new Proxy({ a: 1, b: 2 }, { get: (t, k) => t[k] * 10 }), po = [];
        for (const k in px) po.push(k + ':' + px[k]);
        const arr = ['x', 'y']; arr.z = 'w';
        const ao = [];
        for (const k in arr) ao.push(k + ':' + arr[k]);
        const so = [];
        for (const k in 'hi') so.push(k + ':' + 'hi'[k]);

        const o1 = { a: 1, b: 2, c: 3 }, o2 = { x: 10, y: 20 }, no = [];
        for (const k1 in o1) {
            for (const k2 in o2) {
                if (k1 === 'a' && k2 === 'x') delete o1.b;
                no.push(k1 + '=' + o1[k1] + '/' + k2 + '=' + o2[k2]);
            }
        }

        return [
            sum,
            other.join(),
            del.join(),
            got.join(),
            inh.join(),
            neOut.join(),
            mo.join(),
            po.join(),
            ao.join(),
            so.join(),
            no.join(),
        ].join('|');
    })()";
    assert_eq!(
        eval(source),
        "24|10,1,100,20,2,200|a:1,c:3|a:1,b:99|a:1,b:2,inh:5|\
         a:1,b:2,a:1,b:2,a:1,b:2|0:20,1:10,b:2,a:1,0:20,1:10,b:2,a:1|\
         a:10,b:20|0:x,1:y,z:w|0:h,1:i|\
         a=1/x=10,a=1/y=20,c=3/x=10,c=3/y=20"
    );
}

/// Young and full collections between `ForInNext` and `o[k]` bump `gc_count`, so a stale
/// `StringId` in `ForInHint` can never match a newly allocated string.
#[test]
fn for_in_hint_is_invalidated_across_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var o = { first: 11, second: 22 };
             for (var w in o) o[w];
             function* g() { for (const k in o) { yield k; yield o[k]; } }
             var it = g();",
        )
        .expect("setup");
    assert_eq!(engine.eval_script("it.next().value").expect("k1"), "first");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                "var out = [it.next().value, it.next().value, it.next().value, it.next().done];
                 out.push(o['first'], o['second']);
                 out.join()"
            )
            .expect("after gc"),
        "11,second,22,true,11,22"
    );
}

#[test]
fn for_in_state_survives_young_gc_and_updates_cursor_cleanly() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var warm = { a: 1, b: 2, c: 3 };
             for (var k in warm) { }
             var o1 = { a: 10, b: 20, c: 30 };
             function* g(o) { for (const k in o) yield k + ':' + o[k]; }
             var o2 = { a: 1, b: 2 };
             o2[0] = 99;
             var it1 = g(o1), it2 = g(o2);",
        )
        .expect("setup");
    assert_eq!(engine.eval_script("it1.next().value").expect("it1"), "a:10");
    assert_eq!(engine.eval_script("it2.next().value").expect("it2"), "0:99");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(engine.eval_script("it1.next().value").expect("it1"), "b:20");
    assert_eq!(engine.eval_script("it2.next().value").expect("it2"), "a:1");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    assert_eq!(engine.eval_script("it1.next().value").expect("it1"), "c:30");
    assert_eq!(engine.eval_script("it1.next().done").expect("it1"), "true");
    assert_eq!(engine.eval_script("it2.next().value").expect("it2"), "b:2");
    assert_eq!(engine.eval_script("it2.next().done").expect("it2"), "true");
}

#[test]
fn for_in_cached_list_respects_proto_elements_and_releases_state_on_exit() {
    let source = r#"
        (() => {
          const o = { a: 1, b: 2, c: 3 };
          function run(x) {
            const r = [];
            for (const k in x) r.push(k + ":" + x[k]);
            return r.join(",");
          }
          const r1 = run(o);
          const r2 = run(o);
          Object.prototype[0] = "z";
          const r3 = run(o);
          delete Object.prototype[0];
          const r4 = run(o);
          let stopped = "";
          for (const k in o) { stopped += k; if (k === "b") break; }
          return [r1, r2, r3, r4, stopped].join("|");
        })()
    "#;
    assert_eq!(
        eval(source),
        "a:1,b:2,c:3|a:1,b:2,c:3|a:1,b:2,c:3,0:z|a:1,b:2,c:3|ab"
    );
    let mut engine = Engine::new().expect("engine");
    let setup = "var o = { a: 1, b: 2, c: 3 };
        function run(n) {
            var s = 0;
            for (var i = 0; i < n; i++) {
                for (var k in o) s += o[k];
                for (var k in o) { if (k === 'b') break }
            }
            return s;
        }
        run(20); 0";
    let before = live_after(&mut engine, setup);
    let after = live_after(&mut engine, "run(300); 0");
    assert!(after <= before, "{before} then {after}");
}

#[test]
fn for_in_empty_nullish_and_proto_mutations() {
    let source = r#"
        (() => {
          function keys(o) { const r = []; for (var k in o) r.push(k); return r.join(","); }
          const out = [keys({}), keys(Object.create(null)), keys(null), keys(undefined)];
          Object.prototype.extra = 1;
          out.push(keys({}), keys(Object.create(null)), keys({ a: 2 }));
          delete Object.prototype.extra;
          out.push(keys({}), keys({ a: 2 }));
          Object.prototype[0] = "z";
          out.push(keys({}), keys({ a: 2 }));
          delete Object.prototype[0];
          out.push(keys({}), keys({ a: 2 }));
          return out.join("|");
        })()
    "#;
    assert_eq!(eval(source), "||||extra||a,extra||a|0|a,0||a");
}

#[test]
fn register_backed_for_in_handles_mutation_break_nesting_and_closures() {
    let source = r#"(() => {
      const out = [];
      const o = { a: 1, b: 2, c: 3 };
      let s = 0;
      for (let r = 0; r < 3; r++) for (const k in o) s += o[k];
      out.push(String(s));
      const brk = [];
      for (const k in o) { brk.push(k); if (k === "b") break; }
      out.push(brk.join(","));
      const mut = { a: 1, b: 2, c: 3 };
      const seen = [];
      for (const k in mut) {
        seen.push(`${k}=${mut[k]}`);
        if (k === "a") { delete mut.c; mut.d = 4; }
      }
      out.push(seen.join(","));
      const pairs = [];
      for (const x in o) for (const y in o) pairs.push(x + y);
      out.push(pairs.join(","));
      let emptyCount = 0;
      for (const k in {}) emptyCount++;
      for (const k in null) emptyCount++;
      for (const k in undefined) emptyCount++;
      out.push(String(emptyCount));
      const fns = [];
      for (const k in o) fns.push(() => k);
      out.push(fns.map(f => f()).join(","));
      return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "18|a,b|a=1,b=2|aa,ab,ac,ba,bb,bc,ca,cb,cc|0|a,b,c"
    );
}

#[test]
fn register_backed_for_in_survives_gc_and_mid_loop_shape_change() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "var warm = { a: 1, b: 2, c: 3 };
             for (var wk in warm) {}
             var o = { a: 1, b: 2, c: 3 };
             function* g() { for (const k in o) { yield k; yield o[k]; } }
             var it = g();",
        )
        .expect("setup");
    assert_eq!(engine.eval_script("it.next().value").expect("a"), "a");
    assert_eq!(engine.eval_script("it.next().value").expect("1"), "1");
    engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
    engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script("delete o.c; [it.next().value, it.next().value, it.next().done].join('|')")
            .expect("after gc"),
        "b|2|true"
    );
}

#[test]
fn dict_for_in_cache_mutations_and_special_keys() {
    for (source, expected) in [
        (
            r#"(() => { const d = {}; for (let i = 0; i < 40; i++) d["k" + i] = i;
    d[Symbol("s")] = 999; Object.defineProperty(d, "hidden", { value: 5, enumerable: false });
    const sum = () => { let s = 0; for (const k in d) s += d[k]; return s; };
    return sum() + ":" + sum(); })()"#,
            "780:780",
        ),
        (
            r#"(() => { const d = {}; for (let i = 0; i < 40; i++) d["k" + i] = i;
    d.k5 = 500; let s = 0; for (const k in d) s += d[k]; return String(s); })()"#,
            "1275",
        ),
        (
            r#"(() => { const d = {}, d2 = {}; for (let i = 0; i < 40; i++) d["r" + i] = i;
    for (let i = 0; i < 20; i++) d2["s" + i] = i; const out = []; for (const k in d) {
    out.push(k); if (k === "r0") { for (let i = 1; i <= 34; i++) delete d["r" + i];
    d2.added = 1; } } return out.join(","); })()"#,
            "r0,r35,r36,r37,r38,r39",
        ),
        (
            r#"(() => { const d = {}; for (let i = 0; i < 20; i++) d["p" + i] = i;
    Object.defineProperty(d, "3", { get() { return 30; }, enumerable: true, configurable: true,
    }); const out = []; for (const k in d) { out.push(k + "=" + d[k]);
    if (out.length === 3) break; } return out.join(","); })()"#,
            "3=30,p0=0,p1=1",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn element_for_in_cache_holes_arrays_and_proto_changes() {
    for (source, expected) in [
        (
            r#"(() => { const byId = {}; for (let i = 0; i < 12; i++) byId[i * 7] = i;
    const sum = () => { let s = 0; for (const k in byId) s += byId[k]; return s; };
    return sum() + ":" + sum(); })()"#,
            "66:66",
        ),
        (
            r#"(() => { const h = []; h[0] = 10; h[7] = 20; const first = [];
    for (const k in h) { first.push(k + "=" + h[k]);
    if (k === "0") { h[3] = 99; h[14] = 30; h.extra = 1; } }
    const second = []; for (const k in h) second.push(k);
    return first.join(",") + "|" + second.join(","); })()"#,
            "0=10,7=20|0,3,7,14,extra",
        ),
        (
            r#"(() => { const a = [10, 20, 30, 40];
    const sum = () => { let s = 0; for (const k in a) s += a[k]; return s; };
    const twice = sum() + ":" + sum(); const arr2 = [10, 20, 30, 40], out = [];
    for (const k in arr2) { out.push(k);
    if (k === "0") { delete arr2[1]; arr2.length = 3; arr2.push(5); } }
    return twice + "|" + out.join(","); })()"#,
            "100:100|0,2,3",
        ),
        (
            r#"(() => { const arr = [10, 20]; for (const k in arr) {}
    Array.prototype.protoProp = 7; const out = []; for (const k in arr) out.push(k);
    delete Array.prototype.protoProp; return out.join(","); })()"#,
            "0,1,protoProp",
        ),
        (
            r#"(() => { const arr3 = [10, 20]; for (const k in arr3) arr3[k];
    return String(arr3[""]); })()"#,
            "undefined",
        ),
        (
            r#"(() => { const big = {}; big[4294967294] = 7; big[2] = 3; const out = [];
    for (const k in big) out.push(k + "=" + big[k]); return out.join(","); })()"#,
            "2=3,4294967294=7",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn for_in_delete_inherited_and_non_enumerable_shadow() {
    for (source, expected) in [
        (
            r#"(() => { const o = { a: 1, b: 2, c: 3 }; let first = "";
    for (let round = 0; round < 6; round++) { const keys = [];
    for (const k in o) { keys.push(k); delete o[k]; } if (round === 0) first = keys.join(); }
    return first + ":" + Object.keys(o).length; })()"#,
            "a,b,c:0",
        ),
        (
            r#"(() => { const o = { a: 1, b: 2, c: 3 }, out = [];
    for (const k in o) { out.push(k); if (k === "a") delete o.b; } return out.join(); })()"#,
            "a,c",
        ),
        (
            r#"(() => { const o = { a: 1, toString: 2, c: 3 }, out = [];
    for (const k in o) { out.push(k); if (k === "a") delete o.toString; } return out.join();
    })()"#,
            "a,toString,c",
        ),
        (
            r#"(() => { const p = { x: 1, y: 2, z: 3 };
    Object.defineProperty(p, "y", { value: 2, enumerable: false });
    const ch = Object.create(p); ch.own = 1; const names = () => {
    const r = []; for (const k in ch) r.push(k); return r.join(); };
    return names() + ":" + names(); })()"#,
            "own,x,z:own,x,z",
        ),
        (
            r#"(() => { const p = { p: 1, q: 2 }, ch = Object.create(p); ch.a = 1;
    const out = []; for (const k in ch) { out.push(k); if (k === "a") delete p.p; }
    return out.join(); })()"#,
            "a,q",
        ),
        (
            r#"(() => { const p = { p: 1, q: 2 }, ch = Object.create(p); ch.a = 1;
    const out = []; for (const k in ch) { out.push(k);
    if (k === "a") Object.setPrototypeOf(ch, { q: 9 }); } return out.join(); })()"#,
            "a,q",
        ),
        (
            r#"(() => { "use strict"; const frozen = Object.freeze({ a: 1 }); let name = "";
    try { for (const k in frozen) delete frozen[k]; } catch (e) { name = e.name; } return name;
    })()"#,
            "TypeError",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn in_operator_fast_path_invalidation_and_exotics() {
    for (source, expected) in [
        (
            r#"(() => { const user = { id: 1, undef: undefined };
    const names = ["id", "nope_key_1", "toString", "undef"], out = [];
    for (let i = 0; i < 8; i++) { const r = names[i & 3] in user; if (i < 4) out.push(r); }
    return out.join(); })()"#,
            "true,false,true,true",
        ),
        (
            r#"(() => { const proto = {}, user = Object.create(proto);
    "nope_key_1" in user; proto["nope_key_1"] = 1; return String("nope_key_1" in user); })()"#,
            "true",
        ),
        (
            r#"(() => { const o = Object.create({ m: undefined });
    return String("m" in o) + ":" + String("m" in {}); })()"#,
            "true:false",
        ),
        (
            r#"(() => { const log = []; const direct = new Proxy({ a: 1 }, {
    has(t, k) { log.push("has:" + String(k)); return false; }, }); const r1 = "a" in direct;
    const child = Object.create(new Proxy({ b: 1 }, {
    has(t, k) { log.push("has:" + String(k)); return true; }, }));
    const r2 = "b" in child, r3 = "b" in child; return [r1, r2, r3, log.join()].join(":"); })()"#,
            "false:true:true:has:a,has:b,has:b",
        ),
        (
            r#"(() => { let name = ""; try { "a" in null; } catch (e) { name = e.name; }
    return name; })()"#,
            "TypeError",
        ),
        (
            r#"(() => { const u = new Uint8Array([1, 2]), det = new Uint8Array([1, 2]);
    det.buffer.transfer(); const s = new String("hi");
    const args = (function () { return arguments; })(5); return [
    Symbol.iterator in [], Symbol.iterator in u, 2 in u, 0 in det,
    0 in s, 2 in s, 0 in args, 2 in args, ].join(); })()"#,
            "true,true,false,false,true,false,true,false",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn for_in_exotics_proxy_typed_array_string_arguments_and_gc() {
    for (source, expected) in [
        (
            r#"(() => { const log = [], sym = Symbol("s"); const p = new Proxy({ b: 1 }, {
    ownKeys() { log.push("ownKeys"); return ["b", "a", sym]; }, getOwnPropertyDescriptor(t, k) {
    log.push("desc:" + String(k));
    return { value: 1, enumerable: k === "b", configurable: true }; }, });
    const out = []; for (const k in p) out.push(k); return out.join() + ":" + log.join(); })()"#,
            "b:ownKeys,desc:b,desc:a",
        ),
        (
            r#"(() => { const names = (o) => {
    const r = []; for (const k in o) r.push(k); return r.join(); };
    const u = new Uint8Array([5, 6, 7]), det = new Uint8Array([1, 2]); det.buffer.transfer();
    const args = (function () { return arguments; })(1, 2);
    return [names(u), names(det), names("ab"), names(args)].join(";"); })()"#,
            "0,1,2;;0,1;0,1",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
    let mut engine = Engine::new().expect("engine");
    let setup = r#"var d = {}; for (var i = 0; i < 20; i++) d["k" + i] = i;
    var h = {}; h[0] = 10; h[7] = 20;
    var p = { x: 1, z: 3 }; var ch = Object.create(p); ch.own = 2;
    function* walk(o) { for (var k in o) yield k + "=" + o[k]; }
    var gens = [walk(d), walk(h), walk(ch)];
    gens.map(function (g) { return g.next().value; }).join(",")"#;
    assert_eq!(engine.eval_script(setup).expect("setup"), "k0=0,0=10,own=2");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_young(&mut crate::DefaultHost);
    vm.collect_garbage(&mut crate::DefaultHost);
    let rest = r#"var out = []; for (var i = 0; i < gens.length; i++) {
    var r; while (!(r = gens[i].next()).done) out.push(r.value); } out.join(",")"#;
    let mut expected = Vec::new();
    for i in 1..20 {
        expected.push(format!("k{i}={i}"));
    }
    expected.push("7=20".to_string());
    expected.push("x=1".to_string());
    expected.push("z=3".to_string());
    assert_eq!(engine.eval_script(rest).expect("rest"), expected.join(","));
}

#[test]
fn for_in_hint_inline_read_edge_cases() {
    let source = r#"(() => {
const make = (m) => ({ p0: m, p1: m*2, p2: m*3, p3: m*4, p4: m*5, p5: m*6, p6: m*7, p7: m*8, p8: m*9, p9: m*10 });
const first = String(({})[""]), second = String(({ "": 7 })[""]);
const ek = { "": 7 }; const ekOut = []; for (const k in ek) ekOut.push(JSON.stringify(k) + ":" + ek[k]);
const o = make(1), p = make(10); let sum = 0; for (const k in o) sum += p[k];
const a = { x: 1, y: 2 }, b = { x: 10, y: 20 }; b[0] = 99; const r = [];
for (const k in a) r.push(b[k]);
const s = { a: 1, b: 2 }; const arr = [5]; arr.a = 7; arr.b = 8;
const fn = function() {}; fn.a = 3; fn.b = 4;
const px = new Proxy({ a: 11, b: 22 }, { get(t, k) { return t[k] + 1; } });
const mixed = []; for (const k in s) mixed.push(arr[k], fn[k], px[k], "xy"[k]);
let toStr = 0; const ok = { toString() { toStr++; return "a"; } }; const refVals = [];
for (const k in s) refVals.push(s[ok]);
return [first, second, ekOut.join(","), String(sum), r.join(","), mixed.join(","),
    refVals.join(",") + ":" + toStr].join("|");
})()"#;
    assert_eq!(
        eval(source),
        "undefined|7|\"\":7|550|10,20|7,3,12,,8,4,23,|1,1:2"
    );
}

#[test]
fn for_in_eager_clear_on_final_key_across_loop_kinds() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"var d1 = { a: 1 }, d2 = { a: 1, b: 2 }, dict = {};
for (var i = 0; i < 20; i++) dict["k" + i] = i;
var dense = [10, 20], hole = []; hole[0] = 1; hole[5] = 2;
var proto = { p: 1 }, child = Object.create(proto); child.own = 2;
var mut = { a: 1, b: 2, c: 3 };
function* walk(x) { for (var k in x) yield k; }
function* walkMut(x) { for (var k in x) { yield k; if (k === "a") delete x.b; } }
function warm(x) { for (var k in x) {} }
warm(d1); warm(d2); warm(dict); warm(dense); warm(hole); warm(child); warm(mut);
var g1 = walk(d1), g2 = walk(d2), gd = walk(dict), gden = walk(dense), ghole = walk(hole),
    gchild = walk(child), gmut = walkMut(mut);
var l1 = g1.next().value;
g2.next().value; var l2 = g2.next().value;
var ld; for (var i = 0; i < 20; i++) ld = gd.next().value;
gden.next().value; var lden = gden.next().value;
ghole.next().value; var lhole = ghole.next().value;
gchild.next().value; var lchild = gchild.next().value;
gmut.next().value; var lmut = gmut.next().value;
[l1, l2, ld, lden, lhole, lchild, lmut].join(",")"#;
    assert_eq!(engine.eval_script(setup).expect("setup"), "a,b,k19,1,5,p,c");
    let vm = &mut engine.realm_mut().vm;
    vm.collect_young(&mut crate::DefaultHost);
    vm.collect_garbage(&mut crate::DefaultHost);
    let rest = r#"d1.z = 9; delete d1.a; d2.z = 9; delete d2.b; dict.z = 9; delete dict.k19;
dense.push(30); delete dense[1]; hole[9] = 9; delete hole[5];
proto.z = 9; delete proto.p; mut.z = 9; delete mut.c;
[g1, g2, gd, gden, ghole, gchild, gmut].map(function (g) { return g.next().done; }).join(",")"#;
    assert_eq!(
        engine.eval_script(rest).expect("rest"),
        "true,true,true,true,true,true,true"
    );
    let final_source = r#"(() => {
const parts = [];
{ const o = { a: 1, b: 2 }, out = [];
  for (const k in o) { out.push(k); if (k === "b") { delete o.b; o.z = 9; } }
  delete o.z; parts.push(out.join(",") + ":" + Object.keys(o).join(",")); }
{ const d = {}; for (let i = 0; i < 20; i++) d["k" + i] = i; const out = [];
  for (const k in d) { out.push(k); if (k === "k19") { delete d.k19; d.z = 9; } }
  delete d.z; parts.push(out.length + ":" + Object.keys(d).length); }
{ const a = [10, 20], out = [];
  for (const k in a) { out.push(k); if (k === "1") { delete a[1]; a.z = 9; } }
  delete a.z; parts.push(out.join(",") + ":" + Object.keys(a).join(",")); }
{ const p = { p: 1 }, ch = Object.create(p); ch.own = 2; const out = [];
  for (const k in ch) { out.push(k); if (k === "p") { delete p.p; p.z = 9; } }
  delete p.z; parts.push(out.join(",") + ":" + Object.keys(p).join(",")); }
return parts.join("|");
})()"#;
    assert_eq!(eval(final_source), "a,b:a|20:19|0,1:0|own,p:");
}

#[test]
fn for_in_nullish_empty_direct_skip_and_mutations() {
    let source = r#"(() => {
        const out = [];
        let inits = 0, lhs = 0, rhs = 0, bodies = 0;
        const getNull = () => { rhs++; return null; };
        const getUndef = () => { rhs++; return undefined; };
        const bumpInit = () => { inits++; return "init"; };
        const lhsObj = () => { lhs++; return {}; };
        for (var x = bumpInit() in getNull()) { bodies++; }
        for (lhsObj().p in getUndef()) { bodies++; }
        for (const k in undefined) { bodies++; }
        for (const k in null) { bodies++; }
        out.push([x, inits, lhs, rhs, bodies].join(","));

        const runKeys = (o) => {
            const ks = [];
            for (const k in o) ks.push(k);
            return ks.join(",");
        };
        const nonEnum = {};
        Object.defineProperty(nonEnum, "h", { value: 1, enumerable: false });
        const emptyDict = {};
        for (let i = 0; i < 20; i++) emptyDict["k" + i] = i;
        for (let i = 0; i < 20; i++) delete emptyDict["k" + i];
        const emptyProxy = new Proxy({}, { ownKeys: () => [] });
        let emptyRes = [];
        for (let r = 0; r < 3; r++) {
            emptyRes = [
                runKeys({}), runKeys(Object.create(null)), runKeys([]),
                runKeys(nonEnum), runKeys(emptyDict), runKeys(42), runKeys(""),
                runKeys(emptyProxy),
            ];
        }
        out.push(emptyRes.every((s) => s === "") ? "empty_ok" : emptyRes.join(";"));

        const wide = {};
        for (let i = 0; i < 12; i++) wide["k" + i] = i;
        let sum = 0;
        for (let r = 0; r < 4; r++) {
            for (const k in wide) sum += wide[k];
        }
        out.push(String(sum));

        Object.prototype.extra = 7;
        const withExtra = [
            runKeys({}), runKeys(Object.create(null)), runKeys(nonEnum),
            runKeys(wide).split(",").length,
        ];
        delete Object.prototype.extra;
        Object.prototype[0] = "z";
        const withElem = [runKeys({}), runKeys({ a: 1 })];
        delete Object.prototype[0];
        const afterClean = [runKeys({}), runKeys({ a: 1 })];
        out.push([withExtra.join(":"), withElem.join(":"), afterClean.join(":")].join("/"));

        const mut = { a: 1, b: 2, c: 3, d: 4 };
        const seen = [];
        for (const k in mut) {
            seen.push(k + "=" + mut[k]);
            if (k === "a") { delete mut.c; mut.e = 5; }
            if (k === "b") {
                Object.defineProperty(mut, "d", {
                    get() { return 40; }, enumerable: true, configurable: true,
                });
            }
        }
        out.push(seen.join(","));

        const outerSeen = [];
        outer: for (const src of [{ a: 1, b: 2 }, null, {}, { c: 3 }]) {
            for (const k in src) {
                outerSeen.push(k);
                if (k === "a") continue outer;
            }
        }
        out.push(outerSeen.join(","));
        return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "init,1,0,2,0|empty_ok|264|extra::extra:13/0:a,0/:a|a=1,b=2,d=40|a,c"
    );
}

#[test]
fn for_in_pure_nullish_elision_preserves_semantics() {
    for rhs in ["undefined", "null", "void 0", "(undefined)"] {
        let source = format!("let r = 0; for (const k in {rhs}) r = k; String(r)");
        assert_eq!(eval(&source), "0", "{rhs}");
    }
    assert_eq!(eval("1; for (const k in undefined) {}"), "undefined");
    assert_eq!(eval("1; for (const k in null) {}"), "undefined");
    assert_eq!(
        eval("let ran = 0; for (var x = (ran = 1) in undefined) {} [ran, x].join(',')"),
        "1,1"
    );
    assert_eq!(
        eval("(function() { for (const k in undefined) { var y = 1; } return typeof y; })()"),
        "undefined"
    );
    assert_eq!(
        eval("let side = 0; for (const k in void (side = 1)) {} side"),
        "1"
    );
    assert_eq!(
        eval(
            "(function(undefined) { let out = ''; \
             for (const k in undefined) out += k; return out; })({ a: 1, b: 2 })"
        ),
        "ab"
    );
    assert_eq!(
        eval(
            "(function() { let out = ''; with ({ undefined: { a: 1 } }) { \
             for (const k in undefined) out += k; } return out; })()"
        ),
        "a"
    );
    assert_eq!(
        eval(
            "(function() { eval('var undefined = { a: 1 }'); let out = ''; \
             for (const k in undefined) out += k; return out; })()"
        ),
        "a"
    );
    assert_eq!(
        eval(
            "(function() { try { for (const undefined in undefined) {} \
             return 'no'; } catch (e) { return e.name; } })()"
        ),
        "ReferenceError"
    );
}
