// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A for-in loop can end in many ways, and none of them may keep its state alive.

use crate::Engine;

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
