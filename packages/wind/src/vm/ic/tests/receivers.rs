// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Exotic objects can share a shape with ordinary ones, so a shape match alone proves nothing
//! about names that only the object's kind can answer.

use alloc::format;
use alloc::string::String;

use crate::atom::Atom;
use crate::error::JsError;
use crate::host::{HostHandle, HostHooks, PropDesc};
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn array_and_typed_array_lengths_ignore_an_inherited_length() {
    assert_eq!(
        eval(
            "(() => { const len = (o) => o.length; const like = Object.create(Array.prototype); \
             const own = Object.create({ length: 9 }); len(like); len(like); len(own); len(own); \
             const typed = new Uint8Array(3); \
             const list = Object.setPrototypeOf([1, 2], Object.getPrototypeOf(own)); \
             return [len([1, 2, 3]), len(new Array(4)), len([]), len(typed), len(list), len(own), \
                 len('ab'), len(like)].join() })()"
        ),
        "3,4,0,3,2,9,2,0"
    );
}

#[test]
fn typed_array_lengths_stay_fast() {
    let mut engine = crate::Engine::new().expect("engine");
    let paths = super::slow_paths(
        &mut engine,
        "var bytes = new Uint8Array(4), mixed = [bytes, [1], new Float64Array(2)];",
        "bytes.length; for (let j = 0; j < mixed.length; j++) mixed[j].length",
    );
    assert_eq!(
        super::run(
            &mut engine,
            "[bytes.length, mixed[0].length, mixed[1].length, mixed[2].length].join()"
        ),
        "4,4,1,2"
    );
    assert_eq!(paths.writes, 0);
    assert_eq!(paths.calls, 0);
    if cfg!(feature = "gc_zeal") {
        assert!(paths.reads <= 4, "reads: {}", paths.reads);
    } else {
        assert_eq!(paths.reads, 0);
    }
}

#[test]
fn typed_array_lengths_are_current_and_can_be_hidden() {
    assert_eq!(
        eval(
            "(() => { const len = (o) => o.length, bytes = new Uint8Array(3); len(bytes); len(bytes); \
             const own = Object.defineProperty(new Uint8Array(2), 'length', { value: 'own' }); \
             const buffer = new ArrayBuffer(8, { maxByteLength: 16 }), view = new Uint8Array(buffer); \
             class Sub extends Int16Array {} const out = [len(bytes), len(own), len(new Sub(5)), \
                 len(new DataView(buffer)), len({}), len(view)]; \
             buffer.resize(12); out.push(len(view), len(bytes)); return out.join() })()"
        ),
        "3,own,5,,,8,12,3"
    );
}

#[test]
fn prototypes_of_one_shape_are_read_by_their_own_inline_capacity() {
    let source = "(() => { 'use strict'; const make = [() => ({ p: 1, q: 2 }), \
            () => ({ ...{ p: 1, q: 2 } }), () => { const o = {}; o.p = 1; o.q = 2; return o }, \
            () => Object.assign({}, { p: 1, q: 2 }), () => JSON.parse('{\"p\":1,\"q\":2}'), \
            () => new (class { p = 1; q = 2 })]; const bad = []; \
        for (const warm of [[], [{ z: 0, p: 0, q: 0 }]]) \
        make.forEach((a, i) => make.forEach((b, j) => { \
            const get = eval('(o) => o.p * 10 + o.q'); warm.forEach(get); \
            const x = Object.create(a()), y = Object.create(b()); \
            const got = [get(x), get(x), get(y), get(y), get(x)].join(); \
            if (got !== '12,12,12,12,12') bad.push([i, j, got]) })); \
        return bad.join(';') })()";
    assert_eq!(eval(source), "");
}

#[test]
fn numeric_names_reach_the_elements_of_each_kind() {
    assert_eq!(
        eval(
            "(() => { const at = (o) => o['1'], half = (o) => o['1.5']; \
             const proto = { '1.5': 'half' }; \
             Object.defineProperty(proto, '1', { value: 'one', writable: true, configurable: true }); \
             const plain = Object.create(proto); at(plain); at(plain); half(plain); half(plain); \
             const typed = Object.setPrototypeOf(new Uint8Array([5, 6]), proto); \
             const list = Object.setPrototypeOf([7, 8], proto), hole = Object.create(proto); \
             hole[1] = 'element'; \
             return [at(typed), half(typed), at(list), half(list), at(hole), at(plain)].join() })()"
        ),
        "6,,8,half,element,one"
    );
}

#[test]
fn proxies_run_their_traps_on_every_read() {
    assert_eq!(
        eval(
            "(() => { const read = (o) => o.p; let count = 0; \
             const proxy = new Proxy({}, { get: (t, k, r) => ++count }); \
             const child = Object.create(proxy), grandchild = Object.create(child); \
             const plain = Object.create({ p: 'plain' }), bare = new Proxy({ p: 'bare' }, {}); \
             const out = []; for (let i = 0; i < 3; i++) \
                 out.push(read(plain), read(proxy), read(child), read(grandchild), read(bare)); \
             return out.join() })()"
        ),
        "plain,1,2,3,bare,plain,4,5,6,bare,plain,7,8,9,bare"
    );
}

#[test]
fn getters_run_on_every_read_with_the_receiver() {
    assert_eq!(
        eval(
            "(() => { const read = (o) => o.p; let runs = 0; \
             class A { get p() { runs++; return this.id } } class B extends A {} \
             const own = { id: 'own', get p() { runs++; return this.id } }; const out = []; \
             for (let i = 0; i < 3; i++) for (const o of [new A(), new B(), own]) { \
                 o.id = o.id ?? i; out.push(read(o)) } \
             return out.join() + '|' + runs })()"
        ),
        "0,0,own,1,1,own,2,2,own|9"
    );
}

#[test]
fn the_global_object_serves_current_bindings() {
    let mut engine = crate::Engine::new().expect("engine");
    let mut run = |source: &str| engine.eval_script(source).expect("script");
    run("var shared = 1; function read(o) { return o.shared } \
         var child = Object.create(globalThis), deep = Object.create(child);");
    let all = "[read(globalThis), read(child), read(deep)].join()";
    assert_eq!(run(all), "1,1,1");
    assert_eq!(run(all), "1,1,1");
    run("shared = 2");
    assert_eq!(run(all), "2,2,2");
    run("globalThis.shared = 3");
    assert_eq!([run(all), run("shared")].join("|"), "3,3,3|3");
    run("this['shared'] = 4; shared++");
    assert_eq!(run(all), "5,5,5");
    run("Object.prototype.late = 1; function readLate(o) { return o.late }");
    assert_eq!(
        run("[readLate(child), readLate(child), readLate(globalThis)].join()"),
        "1,1,1"
    );
    run("late = 2");
    assert_eq!(run("readLate(child)"), "2");
}

#[test]
fn a_private_name_is_not_an_inherited_property() {
    assert_eq!(
        eval(
            "(() => { class A { #x = 1; static read(o) { return o.#x } } \
             const a = new A(); A.read(a); A.read(a); const child = Object.create(a); \
             let error = ''; try { A.read({}) } catch (e) { error = e.name } \
             return [A.read(a), error, typeof child].join() })()"
        ),
        "1,TypeError,object"
    );
}

#[derive(Default)]
struct CountingHost {
    reads: i32,
}

impl HostHooks<Vm> for CountingHost {
    fn host_get_prop(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _receiver: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        self.reads += 1;
        Ok(Value::from_i32(self.reads))
    }

    fn host_get_own_prop_desc(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
        _key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        Ok(None)
    }

    fn host_get_proto(
        &mut self,
        _vm: &mut Vm,
        _handle: HostHandle,
    ) -> Result<Option<ObjectId>, JsError> {
        Ok(None)
    }
}

#[test]
fn host_objects_answer_every_read_through_a_chain() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let mut host = CountingHost::default();
    let node = vm.alloc_host_object(HostHandle::new(5), false);
    let name = vm.intern("node");
    vm.declare_global(name, node, true);
    let source = "var proto = { __proto__: node, near: 'near' }; var child = { __proto__: proto }; \
        function far(o) { return o.far } function near(o) { return o.near } \
        [far(node), far(child), far(child), far(proto), near(child), near(child)].join()";
    let mut run = |source: &str| {
        let value = vm.eval_source(source, &mut host).expect("script");
        crate::builtins::to_text(vm, &mut host, value).expect("text")
    };
    assert_eq!(run(source), "1,2,3,4,near,near");
    assert_eq!(
        run("proto.far = 'own'; [far(child), far(node)].join()"),
        "own,5"
    );
}

#[cfg(feature = "local-number-formatters")]
#[test]
fn number_prototype_methods_stay_fast_and_track_changes() {
    if !cfg!(feature = "gc_zeal") {
        super::assert_fast("var x = 1.5, n = 42;", "x.toFixed(2); n.toString(16)");
    }
    let source = "(() => {
        const original = Number.prototype.toFixed, out = [];
        const mixed = [1, 1.5, NaN, Infinity, -0];
        out.push(mixed.map((v) => v.toFixed(2)).join(','));
        const site = (v, d) => v.toFixed(d);
        site(1.5, 2);
        Number.prototype.toFixed = function (d) { return 'c' + d };
        out.push(site(1.5, 2));
        delete Number.prototype.toFixed;
        out.push(String((1).toFixed));
        Number.prototype.toFixed = original;
        let reads = 0;
        Object.defineProperty(Number.prototype, 'tag', { get() { 'use strict'; reads++; return typeof this + ':' + this } });
        const tag = (v) => v.tag;
        tag(3);
        const got = [tag(3), tag(3)];
        out.push(reads === 3 && got[0] === 'number:3' && got[1] === 'number:3' ? 'number:3' : 'bad');
        const f = (o) => o.toFixed(2);
        const obj = { toFixed() { return 'obj' } }, obj2 = { toFixed() { return 'obj2' } };
        out.push([f(obj), f(1.25), f(obj2)].join(','));
        return out.join('|');
    })()";
    assert_eq!(
        eval(source),
        "1.00,1.50,NaN,Infinity,0.00|c2|undefined|number:3|obj,1.25,obj2"
    );
}

#[test]
fn typed_array_length_cache_checks_the_prototype_and_bounds() {
    let cases = [
        (
            "return Object.setPrototypeOf(new Uint8Array(4), { length: 7 })",
            "7|7|4",
        ),
        (
            "Object.defineProperty(Uint8Array.prototype, 'length', { value: 9 }); \
             return new Uint8Array(4)",
            "9|9|9",
        ),
        (
            "Object.defineProperty(Uint8Array.prototype, 'length', { get() { return 9 } }); \
             return new Uint8Array(4)",
            "9|9|9",
        ),
        (
            "const t = new Uint8Array(4); \
             Object.defineProperty(t, 'length', { value: 'own' }); return t",
            "own|own|4",
        ),
        (
            "const t = new Uint8Array(4); \
             Object.defineProperty(t, 'length', { get() { return 9 } }); return t",
            "9|9|4",
        ),
        (
            "const p = Object.getPrototypeOf(Uint8Array.prototype); \
             Object.defineProperty(p, 'length', { get() { return 9 } }); return new Uint8Array(4)",
            "9|9|9",
        ),
        (
            "const p = Object.getPrototypeOf(Uint8Array.prototype); delete p.length; \
             return new Uint8Array(4)",
            "undefined|undefined|undefined",
        ),
        (
            "class Sub extends Uint8Array { get length() { return 11 } } return new Sub(4)",
            "11|11|4",
        ),
        (
            "return new DataView(new ArrayBuffer(8))",
            "undefined|undefined|4",
        ),
        (
            "const b = new ArrayBuffer(8); const t = new Uint8Array(b); b.transfer(); return t",
            "0|0|4",
        ),
        (
            "const b = new ArrayBuffer(8, { maxByteLength: 16 }); \
             const t = new Uint8Array(b, 0, 8); b.resize(4); return t",
            "0|0|4",
        ),
    ];
    for (setup, expected) in cases {
        let source = format!(
            "(() => {{ const read = (o) => o.length; const normal = new Uint8Array(4); \
             const odd = (() => {{ {setup} }})(); const before = String(read(odd)); \
             for (let i = 0; i < 5; i++) read(normal); const after = String(read(odd)); \
             const still = String(read(normal)); return [before, after, still].join('|') }})()"
        );
        assert_eq!(eval(&source), expected, "{setup}");
    }
    let mut engine = crate::Engine::new().expect("engine");
    let paths = super::slow_paths(
        &mut engine,
        "var bytes = new Uint8Array(4);",
        "bytes.length",
    );
    assert_eq!(super::run(&mut engine, "bytes.length"), "4");
    assert_eq!(paths.writes, 0);
    assert_eq!(paths.calls, 0);
    if cfg!(feature = "gc_zeal") {
        assert!(paths.reads <= 1, "reads: {}", paths.reads);
    } else {
        assert_eq!(paths.reads, 0);
    }
}
