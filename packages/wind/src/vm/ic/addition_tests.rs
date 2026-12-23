// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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

#[test]
fn warmed_addition_refuses_index_atoms_on_arrays_and_objects() {
    let source = r#"(() => {
        function set0(o, v) { o["0"] = v; }
        for (let i = 0; i < 5; i++) set0({}, i);
        const a = [];
        set0(a, 42);
        const o = {};
        o[0] = 1;
        set0(o, 99);
        return [a.length, a[0], o[0], o["0"]].join();
    })()"#;
    assert_eq!(eval(source), "1,42,99,99");
}

#[test]
fn warmed_addition_respects_array_length_and_exotic_objects() {
    let source = r#"(() => {
        const setLen = (o, v) => { o.length = v };
        for (let i = 0; i < 5; i++) setLen({}, i);
        const a = [1, 2, 3];
        setLen(a, 1);
        const setX = (o, v) => { o.x = v };
        for (let i = 0; i < 5; i++) setX({}, i);
        const ta = new Uint8Array(2);
        setX(ta, 7);
        let traps = 0;
        const p = new Proxy({}, { set(t, k, v) { traps++; t[k] = v; return true } });
        setX(p, 9);
        const fn = function g() {};
        setX(fn, 11);
        const setName = (o, v) => { o.name = v };
        for (let i = 0; i < 5; i++) setName({}, i);
        function h() {}
        setName(h, "renamed");
        return [a.length, a[1], ta.x, traps, p.x, fn.x, h.name].join();
    })()"#;
    assert_eq!(eval(source), "1,,7,1,9,11,h");
}

#[test]
fn polymorphic_addition_keeps_lazy_closure_prototype_attributes() {
    let source = r#"(() => {
        const setProto = (o, v) => { o.prototype = v };
        for (let i = 0; i < 5; i++) { setProto({}, i); setProto({ a: 1 }, i); }
        function f() {}
        const p = {};
        setProto(f, p);
        const d = Object.getOwnPropertyDescriptor(f, "prototype");
        return [d.writable, d.enumerable, d.configurable, f.prototype === p].join();
    })()"#;
    assert_eq!(eval(source), "true,false,false,true");
}
