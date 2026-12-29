// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::index_cache::Names;
use crate::eval_fresh;

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn adding_respects_an_inherited_setter() {
    let source = r#"(() => {
        let log = 0;
        class A {}
        class B { set p(v) { log++ } }
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(new A);
        const b = new B;
        w(b);
        return log + "," + Object.hasOwn(b, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn adding_after_a_setter_is_defined_on_a_constructor_prototype() {
    let source = r#"(() => {
        function A() { this.x = 1 }
        for (let i = 0; i < 5; i++) new A;
        let n = 0;
        Object.defineProperty(A.prototype, "x", { set(v) { n++ } });
        let a = new A;
        return n + "," + Object.hasOwn(a, "x");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn warmed_addition_respects_a_frozen_prototype() {
    let source = r#"(() => {
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w({});
        let q = Object.create(Object.freeze({ p: 0 }));
        w(q);
        return Object.hasOwn(q, "p");
    })()"#;
    assert_eq!(eval(source), "false");
}

#[test]
fn direct_assignment_to_a_frozen_prototype() {
    let source = r#"(() => {
        const q = Object.create(Object.freeze({ p: 0 }));
        q.p = 1;
        return Object.hasOwn(q, "p");
    })()"#;
    assert_eq!(eval(source), "false");
}

#[test]
fn strict_assignment_to_a_frozen_prototype_throws() {
    let source = r#"(() => {
        function w(o) { "use strict"; o.p = 1 }
        for (let i = 0; i < 5; i++) w({});
        let q = Object.create(Object.freeze({ p: 0 }));
        try { w(q); return "no throw" } catch (e) { return e.name }
    })()"#;
    assert_eq!(eval(source), "TypeError");
}

#[test]
fn warmed_addition_respects_a_proxy_prototype() {
    let source = r#"(() => {
        let n = 0;
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w({});
        const proto = new Proxy({}, { set() { n++; return true } });
        const o = Object.create(proto);
        w(o);
        return n + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn object_literals_define_own_properties_despite_an_inherited_setter() {
    let source = r#"(() => {
        let calls = 0;
        function make() { return { p: 1 } }
        for (let i = 0; i < 5; i++) make();
        Object.defineProperty(Object.prototype, "p", {
            set() { calls++ }, configurable: true,
        });
        const o = make();
        return calls + "," + Object.hasOwn(o, "p") + "," + o.p;
    })()"#;
    assert_eq!(eval(source), "0,true,1");
}

#[test]
fn polymorphic_addition_respects_an_inherited_setter() {
    let source = r#"(() => {
        let log = 0;
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) { w({}); w({ a: 1 }); w({ b: 1 }) }
        class A {}
        class B { set p(v) { log++ } }
        for (let i = 0; i < 5; i++) w(new A);
        const b = new B;
        w(b);
        return log + "," + Object.hasOwn(b, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn adding_respects_a_setter_further_up_the_chain() {
    let source = r#"(() => {
        let log = 0;
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w({});
        const base = { set p(v) { log++ } };
        const mid = Object.create(base);
        const o = Object.create(mid);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn null_prototype_objects_accept_additions() {
    let source = r#"(() => {
        function A() { this.x = 1 }
        for (let i = 0; i < 5; i++) new A;
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) { w({}); w(new A) }
        const o = Object.create(null);
        w(o);
        return Object.hasOwn(o, "p") + "," + o.p;
    })()"#;
    assert_eq!(eval(source), "true,1");
}

#[test]
fn define_property_adding_a_setter_invalidates_additions() {
    let source = r#"(() => {
        let log = 0;
        const proto = {};
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        Object.defineProperty(proto, "p", { set(v) { log++ }, configurable: true });
        const o = Object.create(proto);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn define_property_turning_data_into_an_accessor_invalidates_additions() {
    let source = r#"(() => {
        let log = 0;
        const proto = { p: 0 };
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        Object.defineProperty(proto, "p", { set(v) { log++ } });
        const o = Object.create(proto);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn define_property_making_a_property_read_only_invalidates_additions() {
    let source = r#"(() => {
        const proto = { p: 0 };
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        Object.defineProperty(proto, "p", { writable: false });
        const o = Object.create(proto);
        w(o);
        return Object.hasOwn(o, "p") + "," + o.p + "," + proto.p;
    })()"#;
    assert_eq!(eval(source), "false,0,0");
}

#[test]
fn freezing_a_prototype_invalidates_additions() {
    let source = r#"(() => {
        const proto = { p: 0 };
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        Object.freeze(proto);
        const o = Object.create(proto);
        w(o);
        return Object.hasOwn(o, "p") + "," + o.p;
    })()"#;
    assert_eq!(eval(source), "false,0");
}

#[test]
fn setting_a_prototype_invalidates_additions() {
    let source = r#"(() => {
        let log = 0;
        const proto = {};
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        const other = { set p(v) { log++ } };
        Object.setPrototypeOf(proto, other);
        const o = Object.create(proto);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn assigning_the_prototype_invalidates_additions() {
    let source = r#"(() => {
        let log = 0;
        const proto = {};
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        const other = { set p(v) { log++ } };
        proto.__proto__ = other;
        const o = Object.create(proto);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn define_setter_invalidates_additions() {
    let source = r#"(() => {
        let log = 0;
        const proto = {};
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(proto));
        proto.__defineSetter__("p", function (v) { log++ });
        const o = Object.create(proto);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn deleting_a_shadowing_property_invalidates_additions() {
    let source = r#"(() => {
        let log = 0;
        const base = { set p(v) { log++ } };
        const mid = Object.create(base);
        Object.defineProperty(mid, "p", {
            value: 0, writable: true, configurable: true,
        });
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w(Object.create(mid));
        delete mid.p;
        const o = Object.create(mid);
        w(o);
        return log + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,false");
}

#[test]
fn warmed_addition_keeps_lazy_closure_prototype_attributes() {
    let source = r#"(() => {
        const setProp = (o, v) => { o.prototype = v };
        for (let i = 0; i < 5; i++) setProp({}, i);
        function f() {}
        const p = {};
        setProp(f, p);
        const d = Object.getOwnPropertyDescriptor(f, "prototype");
        return [d.writable, d.enumerable, d.configurable, f.prototype === p].join();
    })()"#;
    assert_eq!(eval(source), "true,false,false,true");
}

#[test]
fn adding_shadows_an_inherited_writable_property() {
    let source = r#"(() => {
        function w(o) { o.p = 1 }
        for (let i = 0; i < 5; i++) w({});
        const proto = { p: 0 };
        const o = Object.create(proto);
        w(o);
        return o.p + "," + proto.p + "," + Object.hasOwn(o, "p");
    })()"#;
    assert_eq!(eval(source), "1,0,true");
}
    let base = super::proto_cache::index_of(proto_id.raw(), a1)
        & (super::proto_cache::PROTO_ENTRIES - 1)
        & !1;
    let entries = vm.proto_cache.proto.as_deref().expect("proto entries");
    let pbase =
        super::proto_cache::index_of(shape.0, pa1) & (super::proto_cache::SHAPE_ENTRIES - 1) & !1;
    let places = vm.proto_cache.shapes.as_deref().expect("shapes");

fn proto_names(engine: &mut crate::Engine, name: &str) -> Option<Names> {
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern(name);
    let proto = vm
        .global_binding(atom)
        .and_then(|b| b.value.as_object())
        .expect("global object");
    super::index_cache::cached_names(vm, proto)
}

#[test]
fn names_cache_is_clear_past_the_prototype_hop_limit() {
    let mut engine = crate::Engine::new().expect("engine");
    let script = "class Sub extends Array {} for (let i = 0; i < 100; i++) Sub.prototype['m' + i] = () => i; var proto = Sub.prototype, sub = new Sub(); sub[0] = 1; sub[1] = 2;";
    engine.eval_script(script).expect("stores");
    assert_eq!(proto_names(&mut engine, "proto"), Some(Names::Clear));
}

#[test]
fn names_cache_sees_an_index_setter_past_the_prototype_hop_limit() {
    let mut engine = crate::Engine::new().expect("engine");
    let script = "class Sub extends Array {} for (let i = 0; i < 100; i++) Sub.prototype['m' + i] = () => i; let calls = 0; Object.defineProperty(Sub.prototype, '5', { configurable: true, set(v) { calls += v } }); var proto = Sub.prototype; const sub = new Sub(); sub[0] = 1; sub[5] = 7; calls + ',' + Object.hasOwn(sub, 5)";
    assert_eq!(engine.eval_script(script).expect("eval"), "7,false");
    assert_eq!(proto_names(&mut engine, "proto"), Some(Names::Some));
}

#[test]
fn names_cache_sees_prototype_changes_after_the_first_store() {
    let mut engine = crate::Engine::new().expect("engine");
    let script = "class Sub extends Array {} for (let i = 0; i < 100; i++) Sub.prototype['m' + i] = () => i; const sub = new Sub(); sub[0] = 1; let calls = 0; Object.defineProperty(Sub.prototype, '1', { configurable: true, set(v) { calls += v } }); sub[1] = 2; const base = { set 2(v) { calls += v } }; const other = new Sub(); other[3] = 4; Object.setPrototypeOf(Sub.prototype, base); other[2] = 8; calls + ',' + Object.hasOwn(sub, 1) + ',' + Object.hasOwn(other, 2)";
    assert_eq!(engine.eval_script(script).expect("eval"), "10,false,false");
}
