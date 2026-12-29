// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A function creates its `prototype` when something first looks for it. No script may be able
//! to tell, whichever way it looks.

use alloc::format;
use alloc::string::ToString;

use crate::Engine;

fn check(source: &str) {
    let result = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

#[test]
fn every_way_of_looking_finds_the_prototype() {
    for look in [
        "const p = f.prototype; return p.constructor === f && Object.getPrototypeOf(p) === Object.prototype",
        "return 'prototype' in f",
        "return f.hasOwnProperty('prototype')",
        "return Object.hasOwn(f, 'prototype')",
        "return Reflect.has(f, 'prototype') && Reflect.get(f, 'prototype') === f.prototype",
        "const d = Object.getOwnPropertyDescriptor(f, 'prototype'); return d.writable && !d.enumerable && !d.configurable && d.value === f.prototype",
        "return Object.getOwnPropertyNames(f).join() === 'length,name,prototype'",
        "return Reflect.ownKeys(f).join() === 'length,name,prototype'",
        "return !delete f.prototype && f.prototype.constructor === f",
        "const o = new f; return Object.getPrototypeOf(o) === f.prototype && o instanceof f && o.constructor === f",
        "const o = Reflect.construct(Object, [], f); return Object.getPrototypeOf(o) === f.prototype",
        "const key = 'proto' + 'type'; return f[key] === f.prototype && f[key].constructor === f",
        "const { prototype } = f; return prototype === f.prototype",
        "return Object.create(f).prototype === f.prototype",
        "return new Proxy(f, {}).prototype === f.prototype",
        "class C extends f {} return Object.getPrototypeOf(C.prototype) === f.prototype",
        "return !({} instanceof f) && f.prototype.isPrototypeOf(new f)",
        "return Object.keys(f).length === 0 && JSON.stringify({ ...f }) === '{}'",
        "let n = 0; for (const k in f) n++; return n === 0",
    ] {
        check(&format!(
            "(() => {{ const f = function () {{}}; {look} }})()"
        ));
        check(&format!(
            "(() => {{ function f(a, b) {{ return a }} {look} }})()"
        ));
    }
}

#[test]
fn writes_before_the_first_look_behave_as_after_it() {
    for write in [
        "const p = {}; f.prototype = p; return f.prototype === p && Object.getPrototypeOf(new f) === p",
        "f.prototype = 5; return f.prototype === 5 && Object.getPrototypeOf(new f) === Object.prototype",
        "f.prototype.x = 1; return new f().x === 1",
        "Object.defineProperty(f, 'prototype', { value: 7, writable: false }); f.prototype = 8; return f.prototype === 7",
        "try { Object.defineProperty(f, 'prototype', { get() {} }) } catch (e) { return e instanceof TypeError }",
        "Object.freeze(f); f.prototype = 1; return Object.isFrozen(f) && f.prototype.constructor === f",
        "Object.preventExtensions(f); return f.prototype.constructor === f && f.length === 0",
        "f.extra = 1; delete f.extra; return f.prototype.constructor === f",
        "f.extra = 1; return f.prototype.constructor === f && f.extra === 1 && f.name === 'f'",
        "Object.setPrototypeOf(f, { prototype: 1, name: 2 }); return f.prototype.constructor === f && f.name === 'f'",
        "delete f.name; delete f.length; return f.prototype.constructor === f && f.name === ''",
    ] {
        check(&format!(
            "(() => {{ const f = function () {{}}; {write} }})()"
        ));
    }
}

#[test]
fn functions_without_a_prototype_do_not_gain_one() {
    for source in [
        "() => 1",
        "async () => 1",
        "async function () {}",
        "({ m() {} }).m",
        "({ async m() {} }).m",
        "Object.getOwnPropertyDescriptor({ get x() { return 1 } }, 'x').get",
        "(class { m() {} }).prototype.m",
        "(class { static m() {} }).m",
        "(function () {}).bind()",
        "[].map",
        "Promise.resolve",
        "Promise.prototype.then",
    ] {
        check(&format!(
            "(() => {{ const f = {source};
                const names = Object.getOwnPropertyNames(f).sort().join();
                return f.prototype === undefined && !('prototype' in f)
                    && !Object.hasOwn(f, 'prototype') && names === 'length,name' }})()"
        ));
    }
}

// Both functions start with the same shape, and only one of them has a prototype to create.
// An answer remembered for the shape alone would hide it.
#[test]
fn a_site_that_saw_an_arrow_still_finds_the_prototype_of_a_function() {
    check(
        "(() => { Function.prototype.prototype = 'inherited';
            const read = (f) => f.prototype, has = (f) => 'prototype' in f, seen = [];
            for (let i = 0; i < 40; i++) {
                const arrow = () => i, plain = function () { return i };
                seen.push(read(arrow) === 'inherited', has(arrow),
                    read(plain).constructor === plain, has(plain));
            }
            const child = Object.create(function () {});
            for (let i = 0; i < 4; i++) seen.push(typeof read(child) === 'object');
            delete Function.prototype.prototype;
            return seen.every(Boolean) && read(() => 1) === undefined })()",
    );
}

#[test]
fn generator_and_class_prototypes_keep_their_own_rules() {
    check(
        "(() => { const g = function* () { yield 1 }, a = async function* () {};
            const shared = Object.getPrototypeOf(g).prototype;
            const parent = Object.getPrototypeOf(a).prototype;
            const names = [g, a].map((f) => Object.getOwnPropertyNames(f).join());
            const second = function* () {}, it = second();
            return Object.getPrototypeOf(g.prototype) === shared && !Object.hasOwn(g.prototype, 'constructor')
                && Object.getPrototypeOf(a.prototype) === parent && !Object.hasOwn(a.prototype, 'constructor')
                && names.every((n) => n === 'length,name,prototype')
                && Object.getPrototypeOf(it) === second.prototype && g().next().value === 1 })()",
    );
    check(
        "(() => { class A { static s = A.name } class B extends A {}
            const d = Object.getOwnPropertyDescriptor(B, 'prototype');
            return !d.writable && !d.configurable && A.s === 'A' && B.name === 'B'
                && Object.getPrototypeOf(B.prototype) === A.prototype
                && B.prototype.constructor === B && new B instanceof A })()",
    );
}

#[test]
fn creating_a_function_allocates_one_object() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var make = () => function () {}; make(); var kept;")
        .expect("setup");
    let mut objects = |source: &str| {
        let before = engine.realm_mut().vm.heap.alloc_count();
        engine.eval_script(source).expect("script");
        engine.realm_mut().vm.heap.alloc_count() - before
    };
    let base = objects("make; 0");
    assert_eq!(objects("make(); 0") - base, 1);
    assert_eq!(objects("kept = make(); kept.prototype; 0") - base, 2);
}
