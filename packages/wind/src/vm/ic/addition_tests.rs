// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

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

#[test]
fn index_cache_respects_array_and_subclass_prototype_mutations() {
    let source = r#"(() => {
        const out = [];
        class Sub extends Array {}
        const a = [], s = new Sub();
        for (let i = 0; i < 6; i++) { a.push(i); s.push(i * 10); }
        out.push(a.length + ":" + s.length);

        let subSet = 0;
        Object.defineProperty(Sub.prototype, 0, {
            configurable: true,
            set(v) { subSet += v },
        });
        const s2 = new Sub(), a2 = [];
        s2[0] = 7; a2[0] = 5;
        out.push([subSet, Object.hasOwn(s2, 0), a2[0]].join(","));
        delete Sub.prototype[0];

        const a3 = new Array(2);
        Array.prototype[1] = 99;
        out.push(a3[1]);
        delete Array.prototype[1];
        Array.prototype.length = 0;

        Object.defineProperty(Array.prototype, 2, {
            value: 10, writable: false, configurable: true,
        });
        const a4 = new Array(3);
        const strictRes = (() => {
            "use strict";
            try { a4[2] = 20; return "ok" } catch (e) { return e.name }
        })();
        a4[2] = 20;
        out.push([strictRes, Object.hasOwn(a4, 2), a4[2]].join(","));
        delete Array.prototype[2];

        let objSet = 0;
        Object.defineProperty(Object.prototype, 3, {
            configurable: true,
            set(v) { objSet = v },
        });
        const a5 = [];
        a5[3] = 30;
        out.push([objSet, Object.hasOwn(a5, 3)].join(","));
        delete Object.prototype[3];

        const custom = {};
        Object.defineProperty(custom, 4, { value: 44, writable: false, configurable: true });
        const a6 = [];
        for (let i = 0; i < 4; i++) a6.push(i);
        Object.setPrototypeOf(Array.prototype, custom);
        const a7 = new Array(5);
        a7[4] = 99;
        out.push([Object.hasOwn(a7, 4), a7[4]].join(","));

        return out.join("|");
    })()"#;
    assert_eq!(
        eval(source),
        "6:6|7,false,5|99|TypeError,false,10|30,false|false,44"
    );
}

#[test]
fn plain_array_epoch_survives_alternating_chains() {
    let mut engine = crate::Engine::new().expect("engine");
    let script = r#"
        class Sub extends Array {}
        const chains = [];
        for (let i = 0; i < 20; i++) chains.push(Object.create({ ["p" + i]: i }));
        const arr = [], sub = new Sub();
        for (let i = 0; i < 4; i++) arr.push(i);
        for (let i = 0; i < 4; i++) sub.push(i);
        for (let i = 0; i < chains.length; i++) {
            chains[i][0] = i;
            chains[i][1] = i;
        }
        arr.length + ":" + sub.length
    "#;
    assert_eq!(engine.eval_script(script).expect("chains"), "4:4");
    if !cfg!(feature = "gc_zeal") {
        let vm = &engine.realm().vm;
        let array_proto = vm.intrinsics.array_proto.expect("array proto");
        assert!(vm.heap.shapes.is_plain_array_proto(array_proto));
    }
}

#[test]
fn two_way_pair_alignment_keeps_even_and_odd_hash_neighbors() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.eval_script("var p = {}").expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let p_atom = vm.atoms.intern("p");
    let proto_id = vm
        .global_binding(p_atom)
        .and_then(|b| b.value.as_object())
        .expect("p object");
    let mut seen = [const { None }; 4096];
    let (mut pair, mut i) = (None, 0u32);
    while pair.is_none() {
        let name = format!("k{i}");
        let atom = vm.atoms.intern(&name);
        let idx = super::proto_cache::index_of(proto_id.raw(), atom);
        if let Some((other_name, other_atom)) = seen[idx ^ 1].take() {
            pair = Some((other_name, other_atom, name, atom));
        } else {
            seen[idx] = Some((name, atom));
        }
        i += 1;
    }
    let (n1, a1, n2, a2) = pair.expect("colliding entry pair");
    engine
        .eval_script(&format!("p.{n1} = 11; p.{n2} = 22"))
        .expect("define");
    let vm = &mut engine.realm_mut().vm;
    let v1 = super::inherited(vm, proto_id, a1);
    let v2 = super::inherited(vm, proto_id, a2);
    assert_eq!(
        (v1, v2),
        (
            crate::value::Value::from_i32(11),
            crate::value::Value::from_i32(22)
        )
    );
    let base = super::proto_cache::index_of(proto_id.raw(), a1)
        & (super::proto_cache::PROTO_ENTRIES - 1)
        & !1;
    let entries = vm.proto_cache.proto.as_deref().expect("proto entries");
    let kept = [entries[base].key.subject, entries[base + 1].key.subject];
    let s1 = super::proto_cache::subject(proto_id.raw(), a1);
    let s2 = super::proto_cache::subject(proto_id.raw(), a2);
    assert!(kept.contains(&s1) && kept.contains(&s2));

    let shape = vm.heap.shape_of(proto_id);
    assert!(shape.is_dynamic());
    let mut pseen = [None; 4096];
    let (mut ppair, mut j) = (None, 0u32);
    while ppair.is_none() {
        let atom = vm.atoms.intern(&format!("q{j}"));
        let idx = super::proto_cache::index_of(shape.0, atom);
        if let Some(other) = pseen[idx ^ 1] {
            ppair = Some((other, atom));
        } else {
            pseen[idx] = Some(atom);
        }
        j += 1;
    }
    let (pa1, pa2) = ppair.expect("colliding place pair");
    assert_eq!(super::place(vm, shape, pa1), None);
    assert_eq!(super::place(vm, shape, pa2), None);
    let pbase =
        super::proto_cache::index_of(shape.0, pa1) & (super::proto_cache::SHAPE_ENTRIES - 1) & !1;
    let places = vm.proto_cache.shapes.as_deref().expect("shapes");
    let pkept = [places[pbase].subject, places[pbase + 1].subject];
    let ps1 = super::proto_cache::subject(shape.0, pa1);
    let ps2 = super::proto_cache::subject(shape.0, pa2);
    assert!(pkept.contains(&ps1) && pkept.contains(&ps2));
}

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
