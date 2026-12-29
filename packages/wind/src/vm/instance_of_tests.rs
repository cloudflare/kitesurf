// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `instanceof` in the interpreter loop has to notice whatever can change the answer, even
//! after the same site has seen the same function many times.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};

use crate::counters::{Event, total};
use crate::value::Value;
use crate::{Engine, eval_fresh};

const SITE: &str = "
    const is = (value, right) => {
        try { return value instanceof right } catch (error) { return error.name }
    };
    const warm = (value, right) => {
        for (let i = 0; i < 5; i++) is(value, right);
        return is(value, right);
    };
";

fn check(source: &str, expected: &str) {
    let source = format!("{SITE}{source}");
    let result = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, expected, "{source}");
}

#[test]
fn a_changed_prototype_counts_from_then_on() {
    check(
        "function F() {}
         const old = new F, seen = [warm(old, F)];
         F.prototype = {};
         seen.push(is(old, F), is(new F, F));
         F.prototype = 5;
         seen.push(is(old, F), is(1, F));
         F.prototype = old;
         seen.push(is(Object.create(old), F), is(old, F));
         seen.join()",
        "true,false,true,TypeError,false,true,false",
    );
    check(
        "function F() {}
         const value = {}, seen = [warm(value, F)];
         Object.setPrototypeOf(value, F.prototype);
         seen.push(is(value, F));
         Object.setPrototypeOf(value, null);
         seen.push(is(value, F));
         seen.join()",
        "false,true,false",
    );
}

#[test]
fn a_handler_added_later_is_called() {
    check(
        "function F() {}
         class A {}
         class B extends A {}
         const f = new F, b = new B, seen = [warm(f, F), warm(b, B), warm(b, A)];
         Object.defineProperty(F, Symbol.hasInstance, { value: () => false });
         Object.defineProperty(A, Symbol.hasInstance, { value: (value) => value === 1 });
         seen.push(is(f, F), is(b, B), is(1, B), is(b, A), is(1, A));
         seen.join()",
        "true,true,true,false,false,true,false,true",
    );
    check(
        "function F() {}
         const f = new F, seen = [warm(f, F), warm(1, F)];
         Object.setPrototypeOf(F, { [Symbol.hasInstance]: () => true });
         seen.push(is(1, F));
         Object.setPrototypeOf(F, null);
         seen.push(is(f, F), is(1, F));
         seen.join()",
        "true,false,true,true,false",
    );
}

#[test]
fn bound_functions_stand_for_their_target() {
    check(
        "function F() {}
         const f = new F, bound = F.bind(null), prototype = {};
         const seen = [warm(f, F), warm(f, bound)];
         Object.defineProperty(bound, 'prototype', { value: prototype, writable: true });
         seen.push(warm(f, bound), is(Object.create(prototype), bound));
         seen.join()",
        "true,true,true,false",
    );
}

#[test]
fn proxies_answer_for_themselves() {
    check(
        "function F() {}
         const f = new F, seen = [warm(f, F)];
         let traps = 0;
         const proxy = new Proxy({}, { getPrototypeOf() { traps++; return F.prototype } });
         const broken = new Proxy({}, { getPrototypeOf() { throw new RangeError } });
         seen.push(is(f, new Proxy(F, {})), is(proxy, F), is(Object.create(proxy), F), traps);
         seen.push(is(Object.create(broken), F));
         seen.join()",
        "true,true,true,true,2,RangeError",
    );
}

#[test]
fn a_right_side_without_a_prototype_throws_only_for_objects() {
    check(
        "let reads = 0;
         const getter = Object.defineProperty(() => 0, 'prototype', {
             get() { reads++; return Array.prototype },
         });
         [warm({}, () => 0), warm(1, () => 0), warm({}, {}), warm(1, 1), warm([], getter), reads,
             warm({}, function () {}), warm(null, Object), warm(Object.create(null), Object)].join()",
        "TypeError,false,TypeError,TypeError,true,6,false,false,false",
    );
}

/// Classes and built-in constructors are stored differently from ordinary functions, and a
/// page checks against all three.
#[test]
fn ordinary_right_sides_stay_in_the_loop() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var F = function () {}, A = class {}, B = class extends A {};
        var f = new F, b = new B, bound = F.bind(null), fresh = function () {}; 0";
    engine.eval_script(setup).expect("setup");
    let mut slow = |right: &str| {
        let source = format!(
            "var found = 0;
             for (let i = 0; i < 40; i++) {{
                 found += f instanceof {right};
                 found += b instanceof {right};
                 found += 1 instanceof {right};
             }}
             found"
        );
        let before = total(Event::SlowInstanceOf);
        let found = engine.eval_script(&source).expect("script");
        (found, total(Event::SlowInstanceOf) - before)
    };
    for (right, found) in [
        ("F", "40"),
        ("A", "40"),
        ("B", "40"),
        ("Object", "80"),
        ("Array", "0"),
    ] {
        assert_eq!(slow(right), (found.to_owned(), 0), "{right}");
    }
    assert_eq!(slow("bound"), ("40".to_owned(), 120));
    let (found, misses) = slow("fresh");
    assert_eq!(found, "0");
    assert!(misses <= 1, "{misses}");
}

#[test]
fn constructor_prototype_cache_handles_many_shapes_and_non_objects() {
    let actual = eval_fresh(
        r#"(() => {
             let ok = true;
             const ctors = [];
             for (let i = 0; i < 24; i++) {
                 const f = function (x) { this.x = x; };
                 for (let j = 0; j < i; j++) f["s" + j] = j;
                 f.prototype.tag = i;
                 ctors.push(f);
             }
             for (let r = 0; r < 4; r++) {
                 for (let i = 0; i < 24; i++) {
                     const o = new ctors[i](r);
                     ok = ok && Object.getPrototypeOf(o) === ctors[i].prototype
                         && o.tag === i && o.x === r;
                 }
             }
             const Prim = function (x) { this.x = x; };
             for (let j = 0; j < 10; j++) Prim["p" + j] = j;
             Prim.prototype = 7;
             const p = new Prim(9);
             ok = ok && Object.getPrototypeOf(p) === Object.prototype && p.x === 9;
             return ok;
         })()"#,
    )
    .expect("constructor prototypes");
    assert_eq!(actual, "true");
}

fn is_instance_of_cached(vm: &super::Vm, constructor: super::Value) -> bool {
    let key = constructor.0 ^ crate::value::TAG_OBJECT;
    let entry = vm.constructor_shapes.instance_of[super::instance_of_slot(key)];
    let epoch = vm.heap.shapes.global_proto_epoch() as u32;
    if entry.key != key || (entry.epoch_aux >> 32) as u32 != epoch {
        return false;
    }
    if vm.heap.get_word(key as u32, 0) != entry.word0 {
        return false;
    }
    let aux = entry.epoch_aux as u32;
    if aux & super::ENTRY_DICT_BIT == 0 {
        return true;
    }
    let dict_id = (vm.heap.get_word(key as u32, 1) >> 32) as u32;
    vm.heap
        .dicts
        .get_raw(dict_id)
        .is_some_and(|dict| dict.layout_epoch() == entry.dict_layout)
}

fn cache_slot(constructor: Value) -> usize {
    super::instance_of_slot(constructor.0 ^ crate::value::TAG_OBJECT)
}

#[test]
fn zero_rhs_and_empty_slots_never_false_hit() {
    check(
        "function F() {}
         const f = new F;
         const bad = [0, 1.5 - 1.5, -0, NaN, null, undefined, -1];
         const seen = bad.map((r) => is(f, r));
         seen.push(is(1, 0), is(1, 1.5 - 1.5));
         seen.push(warm(f, F));
         for (const r of bad) is(f, r);
         seen.push(is(f, 0), is(f, -1));
         seen.join()",
        "TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,TypeError,true,TypeError,TypeError",
    );
}

#[test]
fn cached_plain_function_notices_every_mutation_path() {
    check(
        "function F() {}
         const p0 = F.prototype, f = new F;
         const p1 = {}, p2 = {}, p3 = {};
         const seen = [warm(f, F)];
         F.prototype = p1;
         seen.push(is(f, F));
         F['prototype'] = p2;
         seen.push(is(f, F), is(new F, F));
         Object.defineProperty(F, 'prototype', { value: p3 });
         seen.push(is(f, F), is(new F, F));
         F.prototype = p3;
         seen.push(is(f, F), is(new F, F));
         F.prototype = p0;
         seen.push(is(f, F));
         F.prototype = 5;
         seen.push(is({}, F), is(1, F));
         F.prototype = p0;
         seen.push(is(f, F));
         Object.defineProperty(F, Symbol.hasInstance, { value: () => false });
         seen.push(is(f, F));
         seen.join()",
        "true,false,false,true,false,true,false,true,true,TypeError,false,true,false",
    );
}

#[test]
fn cached_class_hierarchy_notices_inherited_handler_and_proto_changes() {
    check(
        "class A {}
         class B extends A {}
         class C extends B {}
         const c = new C;
         const seen = [warm(c, A), warm(c, B), warm(c, C), warm(7, A), warm(7, C)];
         Object.defineProperty(A, Symbol.hasInstance, { value: (v) => v === 7 });
         seen.push(is(c, A), is(7, A), is(c, B), is(7, B), is(c, C), is(7, C));
         class D {}
         class E extends D {}
         const e = new E;
         seen.push(warm(e, E), warm(1, E));
         Object.setPrototypeOf(E, { [Symbol.hasInstance]: () => true });
         seen.push(is(1, E), is(e, E));
         seen.join()",
        "true,true,true,false,false,false,true,false,true,false,true,true,false,true,true",
    );
}

#[test]
fn cached_instance_of_handles_slot_collisions_and_gc_id_reuse() {
    let collisions = eval_fresh(
        r#"(() => {
             const ctors = [];
             for (let i = 0; i < 48; i++) ctors.push(function () {});
             const objects = ctors.map((Ctor) => new Ctor());
             let ok = true;
             for (let round = 0; round < 3; round++) {
                 for (let i = 0; i < ctors.length; i++) {
                     ok = ok && objects[i] instanceof ctors[i];
                     if (i % 3 === 0) {
                         ctors[i].prototype = {};
                         ok = ok && !(objects[i] instanceof ctors[i]);
                         ok = ok && new ctors[i] instanceof ctors[i];
                         objects[i] = new ctors[i];
                     }
                 }
             }
             return ok;
         })()"#,
    )
    .expect("collisions");
    assert_eq!(collisions, "true");

    let mut engine = Engine::new().expect("engine");
    let mut result = String::new();
    for _ in 0..60 {
        result = engine
            .eval_script(
                "var Temp = function () {}, t = new Temp;
                 var ok = t instanceof Temp && t instanceof Temp;
                 var junk = [];
                 for (let i = 0; i < 200; i++) junk.push({ n: i });
                 junk = null;
                 Temp = null; t = null;
                 ok",
            )
            .expect("reuse");
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        vm.collect_garbage(&mut crate::DefaultHost);
    }
    assert_eq!(result, "true");
}

#[test]
fn cached_instance_of_invalidates_on_clone_mutation_and_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("var F = function () {}, f = new F; 0")
        .expect("setup");
    let f_val = {
        let vm = &mut engine.realm_mut().vm;
        vm.eval_source("F", &mut crate::DefaultHost).expect("F")
    };
    let c_val = (0..64)
        .find_map(|_| {
            engine
                .eval_script("var C = class {}; var c = new C; f instanceof F; c instanceof C; 0")
                .expect("setup");
            let c_val = {
                let vm = &mut engine.realm_mut().vm;
                vm.eval_source("C", &mut crate::DefaultHost).expect("C")
            };
            (cache_slot(f_val) != cache_slot(c_val)).then_some(c_val)
        })
        .expect("a class with a distinct instanceof cache slot");
    {
        let vm = &mut engine.realm_mut().vm;
        if !cfg!(feature = "gc_zeal") {
            assert!(is_instance_of_cached(vm, f_val));
            assert!(is_instance_of_cached(vm, c_val));
        }
        let mut cloned = (*vm).clone();
        assert!(!is_instance_of_cached(&cloned, f_val));
        assert!(!is_instance_of_cached(&cloned, c_val));
        assert_eq!(
            cloned
                .eval_source("f instanceof F && c instanceof C", &mut crate::DefaultHost)
                .expect("cloned"),
            Value::TRUE
        );
    }
    assert_eq!(
        engine
            .eval_script("F.prototype = {}; f instanceof F")
            .expect("mutated"),
        "false"
    );
    assert_eq!(
        engine.eval_script("new F instanceof F").expect("fresh"),
        "true"
    );
    engine
        .eval_script(
            "Object.defineProperty(F, Symbol.hasInstance, { value: () => false });
             Object.defineProperty(C, Symbol.hasInstance, { value: () => false }); 0",
        )
        .expect("handlers");
    {
        let vm = &mut engine.realm_mut().vm;
        assert!(!is_instance_of_cached(vm, f_val));
        assert!(!is_instance_of_cached(vm, c_val));
    }
    assert_eq!(
        engine.eval_script("f instanceof F").expect("F false"),
        "false"
    );
    assert_eq!(
        engine.eval_script("c instanceof C").expect("C false"),
        "false"
    );
    engine
        .eval_script(
            "var Temp = function () {}, t = new Temp;
             t instanceof Temp; t instanceof Temp; 0",
        )
        .expect("temp warm");
    let temp_val = {
        let vm = &mut engine.realm_mut().vm;
        vm.eval_source("Temp", &mut crate::DefaultHost)
            .expect("Temp")
    };
    engine
        .eval_script("Temp = null; t = null; 0")
        .expect("drop");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        vm.collect_garbage(&mut crate::DefaultHost);
        assert!(!is_instance_of_cached(vm, temp_val));
    }
    assert_eq!(
        engine
            .eval_script("var G = function () {}; new G instanceof G")
            .expect("G"),
        "true"
    );
}

#[test]
fn cached_instance_of_does_not_watch_constructor_or_bump_proto_epoch() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "function F() {} F.n = 0;
             class O { m(x) { return x + 1; } }
             var f = new F(), obj = new O(); 0",
        )
        .expect("setup");
    let f_val = {
        let vm = &mut engine.realm_mut().vm;
        vm.eval_source("F", &mut crate::DefaultHost).expect("F")
    };
    let c_val = (0..64)
        .find_map(|_| {
            engine
                .eval_script("var C = class { static n = 0; }; var c = new C; 0")
                .expect("C");
            let c_val = {
                let vm = &mut engine.realm_mut().vm;
                vm.eval_source("C", &mut crate::DefaultHost).expect("C")
            };
            (cache_slot(f_val) != cache_slot(c_val)).then_some(c_val)
        })
        .expect("a class with a distinct instanceof cache slot");
    assert_eq!(
        engine
            .eval_script(
                "(() => {
                     let total = 0;
                     for (let i = 0; i < 6; i++) {
                         if (f instanceof F) total += obj.m(1);
                         if (c instanceof C) total += obj.m(2);
                     }
                     return total;
                 })()",
            )
            .expect("warm"),
        "30"
    );
    let epoch_before = {
        let vm = &mut engine.realm_mut().vm;
        let f_id = f_val.as_object().expect("F object");
        let c_id = c_val.as_object().expect("C object");
        assert_eq!(vm.heap.header(f_id).flags & crate::heap::FLAG_IS_PROTO, 0);
        assert_eq!(vm.heap.header(c_id).flags & crate::heap::FLAG_IS_PROTO, 0);
        vm.heap.shapes.global_proto_epoch()
    };
    assert_eq!(
        engine
            .eval_script(
                "(() => {
                     let total = 0;
                     for (let i = 0; i < 200; i++) {
                         F.n++;
                         C.n++;
                         if (f instanceof F) total += obj.m(1);
                         if (c instanceof C) total += obj.m(2);
                     }
                     return [total, F.n, C.n].join(',');
                 })()",
            )
            .expect("counter"),
        "1000,200,200"
    );
    let vm = &mut engine.realm_mut().vm;
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(vm.heap.shapes.global_proto_epoch(), epoch_before);
        assert!(is_instance_of_cached(vm, f_val));
        assert!(is_instance_of_cached(vm, c_val));
    }
}

#[test]
fn dict_constructor_prototype_cache_tracks_mutations_compaction_and_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class D {
                 static get [Symbol.species]() { return this; }
                 static count = 0;
                 constructor(v) { this.v = v; }
             }
             Object.defineProperty(D, '5', { value: 1 });
             for (let i = 0; i < 12; i++) new D(i); 0",
        )
        .expect("dict class setup");
    let epoch_before = {
        let vm = &mut engine.realm_mut().vm;
        let d_val = vm.eval_source("D", &mut crate::DefaultHost).expect("D");
        let d_id = d_val.as_object().expect("D object");
        assert_eq!(vm.heap.header(d_id).shape, crate::value::ShapeId::DICT);
        assert_eq!(vm.heap.header(d_id).flags & crate::heap::FLAG_IS_PROTO, 0);
        vm.heap.shapes.global_proto_epoch()
    };
    assert_eq!(
        engine
            .eval_script(
                "(() => {
                     let sum = 0;
                     for (let i = 0; i < 50; i++) {
                         D.count++;
                         const x = new D(i);
                         if (Object.getPrototypeOf(x) === D.prototype) sum += x.v;
                     }
                     return [sum, D.count].join(',');
                 })()",
            )
            .expect("static writes"),
        "1225,50"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        let d_val = vm.eval_source("D", &mut crate::DefaultHost).expect("D");
        let d_id = d_val.as_object().expect("D object");
        assert_eq!(vm.heap.header(d_id).flags & crate::heap::FLAG_IS_PROTO, 0);
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(vm.heap.shapes.global_proto_epoch(), epoch_before);
        }
    }
    assert_eq!(
        engine
            .eval_script(
                "(() => {
                     function F(v) { this.v = v; }
                     for (let i = 0; i < 40; i++) F['k' + i] = i;
                     for (let i = 0; i < 12; i++) new F(i);
                     for (let i = 0; i < 40; i++) delete F['k' + i];
                     const afterCompact = Object.getPrototypeOf(new F(1)) === F.prototype;
                     const alt = { tag: 'alt' };
                     F.prototype = alt;
                     const afterAlt = Object.getPrototypeOf(new F(2)) === alt;
                     F.prototype = null;
                     const afterNull = Object.getPrototypeOf(new F(3)) === Object.prototype;
                     class SubArrB extends Array { constructor(n) { super(n); } }
                     const B = (function () {}).bind();
                     for (let i = 0; i < 40; i++) B['k' + i] = i;
                     B.prototype = alt;
                     const r1 = Reflect.construct(SubArrB, [1], B);
                     const r2 = Reflect.construct(SubArrB, [2], B);
                     let getterCalls = 0;
                     const gProto = { tag: 'g' };
                     Object.defineProperty(B, 'prototype', {
                         configurable: true,
                         get() { getterCalls++; return gProto; },
                     });
                     const r3 = Reflect.construct(SubArrB, [3], B);
                     delete B.prototype;
                     const inherited = { tag: 'inh' };
                     Object.setPrototypeOf(B, { prototype: inherited });
                     const r4 = Reflect.construct(SubArrB, [4], B);
                     return [
                         afterCompact,
                         afterAlt,
                         afterNull,
                         Object.getPrototypeOf(r1) === alt && r1.length === 1,
                         Object.getPrototypeOf(r2) === alt && r2.length === 2,
                         Object.getPrototypeOf(r3) === gProto && r3.length === 3 && \
                         getterCalls === 1,
                         Object.getPrototypeOf(r4) === inherited && r4.length === 4,
                     ].join('|');
                 })()",
            )
            .expect("dict mutations"),
        "true|true|true|true|true|true|true"
    );
    engine
        .eval_script(
            "var Temp = class { static get [Symbol.species]() { return this; } };
             for (let i = 0; i < 4; i++) new Temp();
             Temp = null; 0",
        )
        .expect("drop dict ctor");
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        vm.collect_garbage(&mut crate::DefaultHost);
    }
    assert_eq!(
        engine
            .eval_script(
                "var Fresh = class { static get [Symbol.species]() { return this; } };
                 Object.getPrototypeOf(new Fresh()) === Fresh.prototype",
            )
            .expect("fresh dict ctor"),
        "true"
    );
}

#[test]
fn trivial_ctor_cache_hits_and_nontrivial_exclusions() {
    let mut engine = Engine::new().expect("engine");
    let setup = r#"
        var shared = { s: 1 };
        function Empty() {}
        class Plain {}
        class Explicit { constructor() {} }
        function Unused(a, b) {}
        function RetNum() { return 42; }
        function RetNull() { return null; }
        function RetThis() { return this; }
        function RetObj() { return { tag: 9 }; }
        function RetShared() { return shared; }
        class Pub { x = 1 }
        class Priv { #x = 2; getX() { return this.#x; } }
        class PrivM { #m() { return 7; } callM() { return this.#m(); } }
        let defCalls = 0;
        function Def(x = ++defCalls) {}
        function Destr({ a }) {}
        function Rest(...a) { this.n = a.length; }
        class Base {}
        class Sub extends Base {}
        var saved = [];
        function checkTrivial() {
            const ctors = [Empty, Plain, Explicit, Unused, RetNum, RetNull, RetThis];
            let ok = true;
            saved = [];
            for (const C of ctors) {
                for (let i = 0; i < 20; i++) {
                    const a = new C(1, 2);
                    const b = new C(3, 4);
                    ok = ok && a !== b
                        && Object.getPrototypeOf(a) === C.prototype
                        && Object.getPrototypeOf(b) === C.prototype
                        && a instanceof C && b instanceof C;
                    a.k = i;
                    ok = ok && a.k === i;
                    saved.push(a);
                }
            }
            return ok;
        }
        function checkSaved() {
            const ctors = [Empty, Plain, Explicit, Unused, RetNum, RetNull, RetThis];
            let ok = saved.length === ctors.length * 20;
            for (let c = 0; c < ctors.length; c++) {
                const C = ctors[c];
                for (let i = 0; i < 20; i++) {
                    const o = saved[c * 20 + i];
                    ok = ok && Object.getPrototypeOf(o) === C.prototype
                        && o instanceof C && o.k === i;
                }
            }
            return ok;
        }
        function checkNontrivial() {
            let ok = true;
            for (let i = 0; i < 20; i++) {
                const r = new RetObj();
                ok = ok && r.tag === 9 && !(r instanceof RetObj);
                ok = ok && new RetShared() === shared;
                ok = ok && new Pub().x === 1;
                ok = ok && new Priv().getX() === 2;
                ok = ok && new PrivM().callM() === 7;
                new Def();
                ok = ok && defCalls === i + 1;
                ok = ok && new Rest(1, 2).n === 2;
            }
            for (let i = 0; i < 20; i++) {
                const d = new Destr({ a: 1 });
                ok = ok && Object.getPrototypeOf(d) === Destr.prototype;
            }
            let err = '';
            try { new Destr(); } catch (e) { err = e.name; }
            ok = ok && err === 'TypeError';
            const sub = new Sub();
            return ok && sub instanceof Sub && sub instanceof Base;
        }
    "#;
    engine.eval_script(setup).expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(
        engine
            .eval_script("checkTrivial() && checkSaved()")
            .expect("warm"),
        "true"
    );
    assert_eq!(total(Event::NestedRun) - before, 1);
    assert_eq!(
        engine.eval_script("checkNontrivial()").expect("nontrivial"),
        "true"
    );
    {
        let vm = &mut engine.realm_mut().vm;
        vm.collect_young(&mut crate::DefaultHost);
        vm.collect_garbage(&mut crate::DefaultHost);
    }
    let before = total(Event::NestedRun);
    assert_eq!(
        engine
            .eval_script("checkSaved() && checkTrivial() && checkSaved()")
            .expect("after gc"),
        "true"
    );
    assert_eq!(total(Event::NestedRun) - before, 1);
    engine.realm_mut().vm.chunks.note_eviction();
    let before = total(Event::NestedRun);
    assert_eq!(
        engine
            .eval_script("checkSaved() && checkTrivial() && checkSaved()")
            .expect("after eviction"),
        "true"
    );
    assert_eq!(total(Event::NestedRun) - before, 1);
}

#[test]
fn trivial_ctor_cache_bailouts_proto_dict_reflect_and_overflow() {
    check(
        r#"
        function Mut() {}
        for (let i = 0; i < 20; i++) new Mut();
        Mut.prototype = { tag: 'p2' };
        let ok = new Mut().tag === 'p2';
        Mut.prototype = null;
        ok = ok && Object.getPrototypeOf(new Mut()) === Object.prototype;
        Mut.prototype = 7;
        ok = ok && Object.getPrototypeOf(new Mut()) === Object.prototype;
        const p3 = { tag: 'p3' };
        Object.defineProperty(Mut, 'prototype', { value: p3, writable: true });
        const m3 = new Mut();
        ok && m3.tag === 'p3' && Object.getPrototypeOf(m3) === p3
    "#,
        "true",
    );
    check(
        r#"
        function DictEmpty() {}
        for (let i = 0; i < 35; i++) DictEmpty['k' + i] = i;
        delete DictEmpty.k0;
        for (let i = 0; i < 20; i++) new DictEmpty();
        DictEmpty.prototype = { d: 2 };
        const a = new DictEmpty();
        let ok = a.d === 2 && Object.getPrototypeOf(a) === DictEmpty.prototype;
        DictEmpty.prototype = null;
        ok && Object.getPrototypeOf(new DictEmpty()) === Object.prototype
    "#,
        "true",
    );
    check(
        r#"
        function Empty() {}
        for (let i = 0; i < 20; i++) new Empty();
        function Other() {}
        Other.prototype.mark = 'o';
        const r = Reflect.construct(Empty, [], Other);
        let ok = r.mark === 'o' && Object.getPrototypeOf(r) === Other.prototype;
        let g = 0;
        const gp = { tag: 'g' };
        const BoundEmpty = Empty.bind(null);
        Object.defineProperty(BoundEmpty, 'prototype', {
            configurable: true,
            get() { g++; return gp; },
        });
        const bg = Reflect.construct(Empty, [], BoundEmpty);
        ok = ok && bg.tag === 'g' && Object.getPrototypeOf(bg) === gp && g === 1;
        ok && Object.getPrototypeOf(new Empty()) === Empty.prototype
    "#,
        "true",
    );
    check(
        r#"
        function Empty() {}
        for (let i = 0; i < 20; i++) new Empty();
        function rec() { new Empty(); rec(); }
        let err = '';
        try { rec(); } catch (e) { err = e.name; }
        err === 'RangeError'
    "#,
        "true",
    );
}
