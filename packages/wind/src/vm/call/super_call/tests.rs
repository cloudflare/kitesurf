// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::Engine;
use crate::counters::{Event, total};

fn check(source: &str) {
    let source = format!("(() => {{ {source} }})()");
    let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

#[test]
fn parents_run_in_the_same_loop() {
    let mut engine = Engine::new().expect("engine");
    engine
            .eval_script(
                "class A { constructor(a) { this.a = a } }
                 class B extends A { constructor(a) { super(a); this.b = 1 } }
                 class C extends B {} class D extends C { constructor(...a) { super(a[0]) } }
                 class E extends D {}
                 function f(n) { let s = 0; for (let i = 0; i < n; i++) s += new E(i).a + new C(1).b; return s }",
            )
            .expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("f(50)").expect("run"), "1275");
    assert_eq!(total(Event::NestedRun) - before, 1);
}

#[test]
fn instances_come_out_as_before() {
    for source in [
            "class A { constructor(x) { this.x = x; this.t = new.target } } class B extends A { constructor(x) { const r = super(x + 1); this.same = r === this } }
                class C extends B {} const c = new C(1); return c.x === 2 && c.t === C && c.same && Object.getPrototypeOf(c) === C.prototype",
            "class A { constructor() { this.args = [...arguments].join() } } class B extends A {} class C extends B { constructor(...a) { super(...a, 'end') } }
                return new B(1, 2, 3).args === '1,2,3' && new C(1, 2).args === '1,2,end' && new B().args === ''",
            "class A { constructor(...a) { this.args = a.join() } } class B extends A { x = 1 } class C extends B { y = 2 } const list = [...Array(20).keys()];
                return new B(...list).args === list.join() && new C(...list).args === list.join() && new C(1, 2, 3, 4, 5, 6).args === '1,2,3,4,5,6'",
            "class A { constructor(o) { return o } } class B extends A { constructor(o) { super(o); this.mark = 1 } } const o = {};
                return new B(o) === o && o.mark === 1 && new B(5) instanceof B && new B(5).mark === 1",
            "class A { x = this.name(); name() { return 'A' } } class B extends A { y = this.x + 1; name() { return 'B' } } class C extends B { z = this.y + 1; constructor() { super(); this.w = this.z } }
                const c = new C; return c.w === 'B11' && Object.keys(c).join() === 'x,y,z,w'",
            "function A(x) { this.x = x } A.prototype.get = function () { return this.x }; class B extends A { constructor(x) { super(x) } } return new B(4).get() === 4",
            "class A { constructor() { this.a = 1 } } const B = function () {}; B.prototype = null; class C extends A {} const c = Reflect.construct(C, [], B);
                return c.a === 1 && Object.getPrototypeOf(c) === Object.prototype",
            "class A { constructor(f) { f() } } let early = ''; class B extends A { constructor() { try { super(() => this) } catch (e) { early = e.name } } }
                try { new B } catch (e) { early += e.name } return early === 'ReferenceErrorReferenceError'",
            "class A { constructor(n) { this.n = n } } class B extends A { constructor(n) { const init = () => super(n); init(); this.m = n } } const b = new B(3); return b.n === 3 && b.m === 3",
        ] {
            check(source);
        }
}

#[test]
fn errors_reach_the_right_handler() {
    for source in [
            "class A { constructor() { throw new Error('parent') } } let seen = ''; class B extends A { constructor() { try { super() } catch (e) { seen += e.message; throw e } finally { seen += '!' } } }
                try { new B } catch (e) { seen += e.message } return seen === 'parent!parent'",
            "class A {} class B extends A { constructor() { super(); super() } } class C extends A { constructor() { return 1 } } class D extends A { constructor() {} } class E extends D { constructor() { super() } }
                return [B, C, D, E].map((c) => { try { new c; return 'none' } catch (e) { return e.name } }).join() === 'ReferenceError,TypeError,ReferenceError,ReferenceError'",
            "class A {} class B extends A { constructor() { super() } } Object.setPrototypeOf(B, Math.max); class C extends A {} Object.setPrototypeOf(C, null); class N extends null { constructor() { super() } }
                return [B, C, N].map((c) => { try { new c; return 'none' } catch (e) { return e.name } }).join() === 'TypeError,TypeError,TypeError'",
            "class A { constructor(n) { if (n) new B(n - 1) } } class B extends A { constructor(n) { super(n) } } new B(500);
                let error; class L extends A { constructor() { super(0); new L } } try { new L } catch (e) { error = e.name } return error === 'RangeError'",
        ] {
            check(source);
        }
}

#[test]
fn new_target_and_inheritance_guards() {
    for source in [
        r#"let ok = true;
               class B { constructor() { this.t = new.target } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
        r#"let ok = true;
               class B { constructor() { this.t = (() => new.target)() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
        r#"let ok = true;
               class B { constructor() { this.t = (() => () => new.target)()() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
        r#"let ok = true;
               class B { constructor(f = () => new.target) { this.t = f() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B().t === B && new C().t === C;
               return ok"#,
        r#"let ok = true;
               class B { constructor() { this.t = eval('new.target') } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
        r#"let ok = true;
               class B { constructor() { this.t = (() => eval('new.target'))() } }
               class C extends B {}
               for (let i = 0; i < 12; i++) ok = ok && new B(i).t === B && new C(i).t === C;
               return ok"#,
        r#"let ok = true;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               function Custom() {}
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 && r.i === i &&
                   Object.getPrototypeOf(r) === Custom.prototype;
               }
               return ok"#,
        r#"let ok = true;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               function Custom() {}
               Custom.prototype = { tag: 7 };
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 && r.tag === 7 &&
                   Object.getPrototypeOf(r) === Custom.prototype;
               }
               Custom.prototype = { tag: 9 };
               const last = Reflect.construct(B, [1], Custom);
               ok = ok && last.tag === 9 && Object.getPrototypeOf(last) === Custom.prototype;
               return ok"#,
        r#"let ok = true;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               function Custom() {}
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 &&
                   Object.getPrototypeOf(r) === Custom.prototype;
               }
               Custom.prototype = 5;
               const last = Reflect.construct(B, [1], Custom);
               ok = ok && last.t === Custom && last.y === 1 &&
                 Object.getPrototypeOf(last) === Object.prototype;
               return ok"#,
        r#"let ok = true;
               const p = { tag: 7 };
               let calls = 0;
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               const Custom = (function () {}).bind(null);
               Object.defineProperty(Custom, 'prototype', { get() { calls++; return p } });
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 && Object.getPrototypeOf(r) === p;
               }
               return ok && calls > 0"#,
        r#"let ok = true;
               let gets = 0;
               const target = function Custom() {};
               const Custom = new Proxy(target, {
                 get(t, k, r) { if (k === 'prototype') gets++; return t[k] }
               });
               class A { constructor() { this.t = new.target } }
               class B extends A { y = 1; constructor(i) { super(); this.i = i } }
               for (let i = 0; i < 12; i++) {
                 const r = Reflect.construct(B, [i], Custom);
                 ok = ok && r.t === Custom && r.y === 1 &&
                   Object.getPrototypeOf(r) === target.prototype;
               }
               return ok && gets > 0"#,
        r#"let ok = true;
               class A { constructor(x) { this.x = x; this.t = new.target } }
               const Bound = A.bind(null, 10);
               Bound.prototype = A.prototype;
               class Sub extends Bound { y = 2 }
               for (let i = 0; i < 12; i++) {
                 const a = new Bound(i);
                 ok = ok && a.x === 10 && a.t === A;
                 const s = new Sub(i);
                 ok = ok && s.x === 10 && s.y === 2 && s.t === Sub && s instanceof Sub;
               }
               return ok"#,
        r#"let ok = true;
               class N extends null { constructor() { return {} } }
               class M extends null {}
               for (let i = 0; i < 12; i++) {
                 ok = ok && typeof new N() === 'object';
                 let name = '';
                 try { new M() } catch (e) { name = e.name }
                 ok = ok && name === 'TypeError';
               }
               return ok"#,
        r#"let ok = true;
               class MyArray extends Array { tag = 1 }
               for (let i = 0; i < 12; i++) {
                 const a = new MyArray(i);
                 ok = ok && Array.isArray(a) && a.length === i && a.tag === 1 &&
                   a instanceof MyArray;
               }
               return ok"#,
        r#"let ok = true;
               class MyError extends Error { code = 7 }
               for (let i = 0; i < 12; i++) {
                 const e = new MyError('m' + i);
                 ok = ok && e instanceof Error && e instanceof MyError &&
                   e.message === 'm' + i && e.code === 7;
               }
               return ok"#,
        r#"let ok = true;
               class MyMap extends Map { tag = 3 }
               for (let i = 0; i < 12; i++) {
                 const m = new MyMap([[i, i + 1]]);
                 ok = ok && m instanceof Map && m instanceof MyMap && m.get(i) === i + 1 &&
                   m.tag === 3;
               }
               return ok"#,
        r#"let ok = true;
               let calls = 0;
               class A { constructor(x) { this.x = x } }
               const P = new Proxy(A, {
                 construct(t, a, n) { calls++; return Reflect.construct(t, a, n) }
               });
               class B extends P { y = 2 }
               for (let i = 0; i < 12; i++) {
                 const b = new B(i);
                 ok = ok && b.x === i && b.y === 2 && b instanceof B;
               }
               return ok && calls === 12"#,
        r#"let ok = true;
               let calls = 0;
               class A { constructor() { calls++; this.a = 1 } }
               class Default extends A {}
               class Empty extends A { constructor() {} }
               class Twice extends A { constructor() { super(); super() } }
               class Custom extends A { constructor(o) { super(); return o } }
               class Primitive extends A { constructor() { super(); return 5 } }
               for (let i = 0; i < 12; i++) {
                 ok = ok && new Default().a === 1;
                 let name = '';
                 try { new Empty() } catch (e) { name = e.name }
                 ok = ok && name === 'ReferenceError';
                 const before = calls;
                 name = '';
                 try { new Twice() } catch (e) { name = e.name }
                 ok = ok && name === 'ReferenceError' && calls === before + 2;
                 const o = {};
                 ok = ok && new Custom(o) === o;
                 name = '';
                 try { new Primitive() } catch (e) { name = e.name }
                 ok = ok && name === 'TypeError';
               }
               return ok"#,
        r#"let ok = true;
               class A { constructor() { return { a: 1 } } }
               class B extends A { y = 2 }
               for (let i = 0; i < 12; i++) {
                 const b = new B();
                 ok = ok && b.a === 1 && b.y === 2;
               }
               return ok"#,
    ] {
        check(source);
    }
}

#[test]
fn lazy_parents_first_called_through_super_keep_new_target() {
    for (source, expected) in [
        (
            "function P(...a) { this.a = a.join(''); this.t = new.target }
                 class B extends P { constructor(a, b) { super(a, b, 3, 4, 5, 6) } }
                 const b = new B(1, 2); b.a === '123456' && b.t === B",
            "true",
        ),
        (
            "function P(...a) { this.a = a.join(''); this.t = (() => new.target)() }
                 class B extends P { constructor(a, b) { super(a, b, 3, 4, 5, 6) } }
                 const b = new B(1, 2); b.a === '123456' && b.t === B",
            "true",
        ),
        (
            "function P(a) { this.a = a; this.t = new.target }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
            "true",
        ),
        (
            "function P(a) { this.a = a; this.t = (() => new.target)() }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
            "true",
        ),
        (
            "class P { constructor(a) { this.a = a; this.t = new.target } }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
            "true",
        ),
        (
            "class P { constructor(a) { this.a = a; this.t = (() => new.target)() } }
                 class B extends P { constructor(a) { super(a) } }
                 const b = new B(1); b.a === 1 && b.t === B",
            "true",
        ),
    ] {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.enable_lazy_compilation_forced();
        let actual = engine
            .eval_script(source)
            .unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, expected, "{source}");
    }
}

#[test]
fn native_and_unusual_parents_keep_their_own_path() {
    for source in [
            "class L extends Array { constructor(...a) { super(...a); this.tag = 1 } } class M extends Map { constructor(e) { super(e) } } const l = new L(1, 2, 3), m = new M([[1, 2]]);
                return l.length === 3 && l.tag === 1 && l instanceof L && m.get(1) === 2 && m instanceof M",
            "class A { constructor(x) { this.x = x } } const Bound = A.bind(null, 7); Bound.prototype = A.prototype; class B extends Bound { constructor() { super() } }
                class C extends Bound {} return new C().x === 7 && new B().x === 7",
            "const log = []; class A { constructor(x) { this.x = x } } const P = new Proxy(A, { construct(t, a, n) { log.push(a.length); return Reflect.construct(t, a, n) } });
                class B extends P { constructor(x) { super(x) } } class C extends P {} return new B(1).x === 1 && new C(2, 3).x === 2 && log.join() === '1,2'",
            "class E extends Error { constructor(m) { super(m); this.code = 1 } } const e = new E('text'); return e.message === 'text' && e.code === 1 && e instanceof E && e.stack.includes('text')",
        ] {
            check(source);
        }
}

#[test]
fn construct_and_super_cached_paths_survive_eviction_and_lazy() {
    let setup = "
            function P(a) { this.a = a }
            class Base { x = 1; constructor(v) { this.v = v } }
            class Sub extends Base { y = this.v + 1 }
            class Mid extends Base { constructor(v) { super(v); this.m = v * 2 } }
            class Hop extends Mid {}
            class Leaf extends Hop { z = 9 }
            class Spread extends Base { y = 4; constructor(a) { super(...a) } }
            function runFast() {
                let s = 0;
                for (let i = 0; i < 10; i++) {
                    const p = new P(i);
                    const b = new Base(i);
                    const u = new Sub(i);
                    const m = new Mid(i);
                    const l = new Leaf(i);
                    s += p.a + b.x + b.v + u.x + u.y + m.m + l.x + l.m + l.z;
                }
                return s;
            }
            function runSpread() {
                let s = 0;
                for (let i = 0; i < 10; i++) {
                    const sp = new Spread([i]);
                    s += sp.x + sp.v + sp.y;
                }
                return s;
            }
        ";
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(setup).expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("runFast()").expect("warm"), "445");
    assert_eq!(total(Event::NestedRun) - before, 1);
    assert_eq!(engine.eval_script("runSpread()").expect("spread"), "95");

    engine.realm_mut().vm.chunks.note_eviction();
    let before = total(Event::NestedRun);
    assert_eq!(
        engine.eval_script("runFast()").expect("after eviction"),
        "445"
    );
    assert_eq!(total(Event::NestedRun) - before, 1);

    let mut lazy = Engine::new().expect("lazy");
    lazy.realm_mut().vm.enable_lazy_compilation_forced();
    lazy.eval_script(setup).expect("lazy setup");
    assert_eq!(lazy.eval_script("runFast()").expect("lazy fast"), "445");
    assert_eq!(lazy.eval_script("runSpread()").expect("lazy spread"), "95");
}

#[test]
fn construct_and_super_bailouts_after_warmup() {
    let actual = crate::eval_fresh(
        "(() => {
                class Base { x = 1; constructor(v) { this.v = v } }
                const errs = [];
                const attempt = (f) => { try { f(); return 'ok' } catch (e) { return e.name } };
                const arrow = () => 1;
                const method = { m() {} }.m;
                async function af() {}
                function* gf() {}
                for (const fn of [arrow, method, af, gf]) errs.push(attempt(() => new fn()));
                function Prim(v) { this.v = v }
                for (let i = 0; i < 3; i++) new Prim(i);
                Prim.prototype = 5;
                const p1 = new Prim(4);
                function Swapped(v) { this.v = v }
                for (let i = 0; i < 3; i++) new Swapped(i);
                Swapped.prototype = { tag: 7 };
                const s1 = new Swapped(3);
                class Bad extends Base { constructor() {} }
                errs.push(attempt(() => new Bad()));
                class Dyn extends Base { constructor(v) { super(v); this.d = 1 } }
                for (let i = 0; i < 3; i++) new Dyn(i);
                Object.setPrototypeOf(Dyn, arrow);
                errs.push(attempt(() => new Dyn(1)));
                Object.setPrototypeOf(Dyn, null);
                errs.push(attempt(() => new Dyn(1)));
                let parentCalls = 0;
                class Count { constructor() { parentCalls++ } }
                class Twice extends Count { constructor() { super(); super() } }
                errs.push(attempt(() => new Twice()));
                return [
                    errs.join(','),
                    s1.tag,
                    s1.v,
                    Object.getPrototypeOf(p1) === Object.prototype,
                    p1.v,
                    parentCalls,
                ].join('|');
            })()",
    )
    .expect("bailouts");
    assert_eq!(
        actual,
        "TypeError,TypeError,TypeError,TypeError,ReferenceError,TypeError,TypeError,ReferenceError|7|3|true|4|2"
    );
}

#[test]
fn super_hop_out_of_fuel_raises_fuel_error_via_fallback() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "class C0 {}
                 let P = C0;
                 for (let i = 0; i < 40; i++) P = class extends P {};
                 class Leaf extends P { constructor() { super(); this.ok = 1 } }",
        )
        .expect("setup");
    assert_eq!(engine.eval_script("new Leaf().ok").expect("unbounded"), "1");
    engine.realm_mut().vm.reset_fuel(1);
    let error = engine.eval_script("new Leaf()").expect_err("out of fuel");
    assert_eq!(error.kind, crate::error::ErrorKind::InternalError);
    assert_eq!(engine.realm().vm.fuel, 0);
    engine.realm_mut().vm.reset_fuel(1);
    let caught = engine
        .eval_script("try { new Leaf(); 'none' } catch (e) { e.name }")
        .expect("caught fuel error");
    assert_eq!(caught, "InternalError");
}

#[test]
fn super_array_and_object_stay_in_loop_and_match_chrome() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const isArray = Array.isArray;
             const getProto = Object.getPrototypeOf;
             function abstractMatrix(superCtor) {
                 if (superCtor === undefined) superCtor = Object;
                 return class extends superCtor {
                     static get [Symbol.species]() { return this; }
                 };
             }
             class Matrix extends abstractMatrix(Array) {
                 tag = 7;
                 constructor(n) { super(n); this.rows = n; }
             }
             class BaseView extends abstractMatrix() {
                 constructor(m) { super(); this.m = m; }
             }
             class SubView extends BaseView {
                 vtag = 9;
                 constructor(m) { super(m); }
             }
             function run(n) {
                 let s = 0;
                 for (let i = 0; i < n; i++) {
                     const m = new Matrix(3);
                     const v = new SubView(m);
                     if (isArray(m) && m.length === 3 && m.tag === 7 && m.rows === 3 &&
                         getProto(m) === Matrix.prototype &&
                         v.m === m && v.vtag === 9 &&
                         getProto(v) === SubView.prototype) {
                         s += 1;
                     }
                 }
                 return s;
             }
             run(20); 0",
        )
        .expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("run(50)").expect("loop"), "50");
    assert_eq!(total(Event::NestedRun) - before, 1);
    assert_eq!(
        engine
            .eval_script(
                "Array = function () { throw new Error('global Array'); };
                 Object = function () { throw new Error('global Object'); };
                 run(5)",
            )
            .expect("intrinsic targets after global overwrite"),
        "5"
    );
}

#[test]
fn super_array_and_object_edge_cases_match_chrome() {
    let actual = crate::eval_fresh(
        "(() => {
             const attempt = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
             function makeBase(C) {
                 return class extends C { static get [Symbol.species]() { return this; } };
             }
             class SubArr extends makeBase(Array) {
                 tag = 1;
                 constructor(...a) { super(...a); }
             }
             class SubArr1 extends makeBase(Array) {
                 tag = 2;
                 constructor(n) { super(n); }
             }
             class SubArr0 extends makeBase(Array) {
                 tag = 3;
                 constructor() { super(); }
             }
             class SubArrDup extends Array { constructor() { super(); super(); } }
             class SubArrArrow extends Array {
                 constructor(n) { const go = () => super(n); go(); }
             }
             class SubObj extends makeBase(Object) {
                 tag = 4;
                 constructor(x) { super(x); }
             }
             class SubObjDup extends Object { constructor() { super(); super(); } }
             class SubObjArrow extends Object {
                 constructor() { const go = () => super(); go(); }
             }
             const a0 = new SubArr0();
             const aZero = new SubArr1(0);
             const aFour = new SubArr1(4);
             const aNegZero = new SubArr1(-0);
             const aStr = new SubArr1('a');
             const aTwo = new SubArr(1, 2);
             const aArr = new SubArrArrow(2);
             const existing = { k: 7 };
             const o1 = new SubObj(existing);
             const oRefObj = Reflect.construct(SubObj, [existing], Object);
             const oRefNum = Reflect.construct(SubObj, [42], Object);
             const oArrow = new SubObjArrow();
             function Custom() {}
             const cProto = { c: 1 };
             Custom.prototype = cProto;
             const rcArrObj = Reflect.construct(SubArr1, [3], Custom);
             const rcObjObj = Reflect.construct(SubObj, [], Custom);
             function NonObj() {}
             NonObj.prototype = null;
             const rcArrNull = Reflect.construct(SubArr1, [3], NonObj);
             const rcObjNull = Reflect.construct(SubObj, [], NonObj);
             NonObj.prototype = 42;
             const rcArrPrim = Reflect.construct(SubArr1, [3], NonObj);
             const rcObjPrim = Reflect.construct(SubObj, [], NonObj);
             let getCount = 0;
             const gp = { g: 1 };
             const BoundGetter = (function () {}).bind();
             Object.defineProperty(BoundGetter, 'prototype', {
                 get() { getCount++; return gp; },
             });
             const rcArrGet = Reflect.construct(SubArr1, [2], BoundGetter);
             const rcObjGet = Reflect.construct(SubObj, [], BoundGetter);
             const BoundNoProto = (function () {}).bind();
             const rcArrBoundNo = Reflect.construct(SubArr1, [2], BoundNoProto);
             const rcObjBoundNo = Reflect.construct(SubObj, [], BoundNoProto);
             const BoundWithProto = (function () {}).bind();
             const bp = { b: 1 };
             BoundWithProto.prototype = bp;
             const rcArrBound = Reflect.construct(SubArr1, [2], BoundWithProto);
             const rcObjBound = Reflect.construct(SubObj, [], BoundWithProto);
             let proxyGets = 0;
             const pTarget = function () {};
             const P = new Proxy(pTarget, {
                 get(t, k) { if (k === 'prototype') proxyGets++; return t[k]; },
             });
             const rcArrProxy = Reflect.construct(SubArr1, [2], P);
             const rcObjProxy = Reflect.construct(SubObj, [], P);
             const rev = Proxy.revocable(function () {}, {});
             rev.revoke();
             const rcArrArr = Reflect.construct(SubArr1, [3], Array);
             return [
                 Array.isArray(a0) && a0.length === 0 && a0.tag === 3 && a0 instanceof SubArr0,
                 Array.isArray(aZero) && aZero.length === 0 && aZero.tag === 2,
                 Array.isArray(aFour) && aFour.length === 4 && aFour.tag === 2 && \
                 aFour instanceof SubArr1,
                 Array.isArray(aNegZero) && aNegZero.length === 0,
                 Array.isArray(aStr) && aStr.length === 1 && aStr[0] === 'a',
                 Array.isArray(aTwo) && aTwo.length === 2 && aTwo[0] === 1 && \
                 aTwo[1] === 2 && aTwo.tag === 1,
                 Array.isArray(aArr) && aArr.length === 2 && aArr instanceof SubArrArrow,
                 attempt(() => new SubArr1(-1)),
                 attempt(() => new SubArr1(1.5)),
                 attempt(() => new SubArrDup()),
                 o1 !== existing && o1.tag === 4 && Object.getPrototypeOf(o1) === SubObj.prototype,
                 oRefObj === existing && oRefObj.tag === 4,
                 oRefNum instanceof Number && oRefNum.valueOf() === 42 && oRefNum.tag === 4,
                 oArrow instanceof SubObjArrow,
                 attempt(() => new SubObjDup()),
                 Array.isArray(rcArrObj) && rcArrObj.length === 3 && \
                 Object.getPrototypeOf(rcArrObj) === cProto,
                 Object.getPrototypeOf(rcObjObj) === cProto && rcObjObj.tag === 4,
                 Object.getPrototypeOf(rcArrNull) === Array.prototype && rcArrNull.length === 3,
                 Object.getPrototypeOf(rcObjNull) === Object.prototype && rcObjNull.tag === 4,
                 Object.getPrototypeOf(rcArrPrim) === Array.prototype,
                 Object.getPrototypeOf(rcObjPrim) === Object.prototype,
                 Object.getPrototypeOf(rcArrGet) === gp && \
                 Object.getPrototypeOf(rcObjGet) === gp && getCount === 2,
                 Object.getPrototypeOf(rcArrBoundNo) === Array.prototype && \
                 Object.getPrototypeOf(rcObjBoundNo) === Object.prototype,
                 Object.getPrototypeOf(rcArrBound) === bp && \
                 Object.getPrototypeOf(rcObjBound) === bp,
                 Object.getPrototypeOf(rcArrProxy) === pTarget.prototype && \
                 Object.getPrototypeOf(rcObjProxy) === pTarget.prototype && \
                 proxyGets === 2,
                 attempt(() => Reflect.construct(SubArr1, [1], rev.proxy)),
                 attempt(() => Reflect.construct(SubObj, [], rev.proxy)),
                 Array.isArray(rcArrArr) && rcArrArr.length === 3 && \
                 Object.getPrototypeOf(rcArrArr) === Array.prototype,
             ].join('|');
         })()",
    )
    .expect("super native edge cases");
    assert_eq!(
        actual,
        "true|true|true|true|true|true|true|RangeError|RangeError|ReferenceError|\
        true|true|true|true|ReferenceError|true|true|true|true|true|true|true|true|true|true|\
        TypeError|TypeError|true"
    );
}

#[test]
fn direct_new_array_fast_path_and_fuel() {
    let mut engine = Engine::new().expect("engine");
    let actual = engine
        .eval_script(
            "(() => {
                 const attempt = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
                 const a0 = new Array(), aZero = new Array(0), aFive = new Array(5);
                 const aNegZero = new Array(-0), aStr = new Array('x'), aTwo = new Array(1, 2);
                 return [
                     a0.length === 0, aZero.length === 0, aFive.length === 5,
                     aNegZero.length === 0, aStr.length === 1 && aStr[0] === 'x',
                     aTwo.length === 2 && aTwo[1] === 2,
                     attempt(() => new Array(-1)), attempt(() => new Array(1.5)),
                 ].join('|');
             })()",
        )
        .expect("new Array fast path");
    assert_eq!(
        actual,
        "true|true|true|true|true|true|RangeError|RangeError"
    );
    engine.realm_mut().vm.reset_fuel(100);
    assert_eq!(
        engine
            .eval_script("new Array(3).length")
            .expect("finite fuel"),
        "3"
    );
}
