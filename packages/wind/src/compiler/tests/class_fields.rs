// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A class field takes the same fast path as a property of an object literal. Unlike a literal,
//! it can also meet an existing object, and then it still has to define and not assign.

use crate::Engine;

fn check(source: &str) {
    let source = format!("(() => {{ {source} }})()");
    let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

#[test]
fn fields_define_and_never_assign() {
    for source in [
        "let set = 0; class A { set x(v) { set++ } } class B extends A { x = 1 }
            const b = new B, c = new B; return set === 0 && b.x === 1 && Object.hasOwn(c, 'x')",
        "class A {} Object.defineProperty(A.prototype, 'x', { value: 0 }); class B extends A { x = 1 }
            return new B().x === 1 && new B().x === 1",
        "class A { constructor() { Object.defineProperty(this, 'x', { get() { return 0 }, configurable: true }) } }
            class B extends A { x = 1 } const d = Object.getOwnPropertyDescriptor(new B, 'x');
            return new B().x === 1 && d.value === 1 && d.writable && d.enumerable && d.configurable",
        "class A { constructor() { Object.defineProperty(this, 'x', { value: 0, configurable: true }) } }
            class B extends A { x = 1 } const d = Object.getOwnPropertyDescriptor(new B, 'x');
            return d.value === 1 && d.writable && d.enumerable",
        "class A { x = 1; x = 2; y = this.x; 'z z' = 3; [`w`] = 4 } const a = new A;
            return Object.keys(a).join() === 'x,y,z z,w' && a.x === 2 && a.y === 2 && a['z z'] === 3 && a.w === 4",
        "class A { b = 1; 1 = 'one'; a = 2; 0 = 'zero'; '2' = 'two' } const a = new A;
            return Object.keys(a).join() === '0,1,2,b,a' && a[1] === 'one' && a[2] === 'two'",
        "class A { __proto__ = 1; constructor2 = 2; toString = 3 } const a = new A;
            return Object.getPrototypeOf(a) === A.prototype && Object.keys(a).join() === '__proto__,constructor2,toString' && a.__proto__ === 1",
        "class A { f = () => {}; g = function () {}; h = class {}; i = (0, () => {}) } const a = new A;
            return [a.f.name, a.g.name, a.h.name, a.i.name].join() === 'f,g,h,'",
        "class A { a; b = undefined } const a = new A; return 'a' in a && a.a === undefined && Object.keys(a).length === 2",
    ] {
        check(source);
    }
}

#[test]
fn fields_follow_the_rules_of_a_returned_object() {
    for source in [
        "const seen = []; const target = {};
            const proxy = new Proxy(target, { defineProperty(t, k, d) { seen.push(k, d.value, d.enumerable); return Reflect.defineProperty(t, k, d) }, set() { seen.push('set') } });
            class A { constructor() { return proxy } } class B extends A { x = 1 } new B; new B;
            return seen.join() === 'x,1,true,x,1,true' && target.x === 1",
        "class A { constructor(o) { return o } } class B extends A { x = 1 } const out = [];
            for (const o of [Object.freeze({}), Object.preventExtensions({}), Object.freeze({ x: 0 }), Object.defineProperty({}, 'x', { value: 0, writable: true }),
                new Proxy({}, { defineProperty: () => false })])
                try { new B(o); out.push('defined') } catch (e) { out.push(e.name) }
            return out.join() === 'TypeError,TypeError,TypeError,TypeError,TypeError'",
        "class A { constructor(o) { return o } } class B extends A { x = 1; length = 5 } const out = [];
            for (const o of [{}, { x: 0 }, Object.create(null), () => 1, new Map, new B({}), { y: 1, x: 2 }]) { new B(o); out.push(o.x === 1 && o.length === 5) }
            return out.every(Boolean)",
        "class A { constructor(o) { return o } } class L extends A { length = 2 } const a = [1, 2, 3], errors = [];
            for (const make of [() => new L(a), () => new (class extends A { length = 'x' })(a)])
                try { make() } catch (e) { errors.push(e.name) }
            return a.length === 3 && errors.join() === 'TypeError,RangeError'",
        "class A { constructor(o) { return o } } class B extends A { lastIndex = 3 } const r = /a/g; let error;
            try { new B(r) } catch (e) { error = e.name } return error === 'TypeError' && r.lastIndex === 0",
        "class L extends Array { count = 1 } const l = new L; l.push(1); const m = new L;
            return l.count === 1 && l.length === 1 && m.length === 0 && Object.keys(m).join() === 'count'",
        "class E extends Error { code = 7; message = 'own' } const e = new E('given');
            return e.code === 7 && e.message === 'own' && e instanceof Error",
    ] {
        check(source);
    }
}

#[test]
fn static_fields_replace_the_properties_that_functions_create_late() {
    for source in [
        "class A { static name = 'own'; static length = 9; static x = 1 } return A.name === 'own' && A.length === 9 && A.x === 1",
        "class A { static x = 1; static y = this.x + 1; static z = () => this } return A.y === 2 && A.z() === A && Object.keys(A).join() === 'x,y,z'",
        "class A { static name() {} } class B { static name = 1 } class C {} return typeof A.name === 'function' && B.name === 1 && C.name === 'C'",
        "const make = () => class { static n = 1; static m = 2 }; const all = Array.from({ length: 5 }, make); return all.every((c) => c.n === 1 && c.m === 2)",
    ] {
        check(source);
    }
}

#[test]
fn instances_with_fields_share_a_shape() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class A { x = 1; y = 'a' } class B extends A { z = this.x + 1 }
             globalThis.first = new B; globalThis.second = new B; 0",
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let [first, second] = ["first", "second"].map(|name| {
        let atom = vm.atoms.intern(name);
        let value = vm.global_binding(atom).expect(name).value;
        vm.heap.shape_of(value.as_object().expect(name))
    });
    assert!(first.is_dynamic());
    assert_eq!(first, second);
}
