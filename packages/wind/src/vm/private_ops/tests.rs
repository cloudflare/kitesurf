// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A private member must be as fast as a public one and still belong to one class only. The
//! counts show the first, and objects of other classes with equal names the second.

use std::cell::RefCell;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::Engine;
use crate::atom::Atom;
use crate::compiler::bytecode::{IcKind, InlineCache};
use crate::compiler::{evict_chunk, restore_chunk};
use crate::counters::{Event, total};
use crate::host::CodeStore;
use crate::value::ChunkId;

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let source = format!("(() => {{ {source} }})()");
        let got = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(got, *expected, "{source}");
    }
}

/// Counts the reads, writes and calls that leave the fast path in ten rounds of `body`. Earlier
/// rounds fill the caches and find out how much room an instance needs.
fn slow_paths(setup: &str, body: &str) -> [u32; 3] {
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, setup);
    let spin = format!("function spin(n) {{ for (let i = 0; i < n; i++) {{ {body} }} }} spin(20)");
    run(&mut engine, &spin);
    let events = || [Event::ReadMiss, Event::WriteMiss, Event::SlowCall].map(total);
    let before = events();
    run(&mut engine, "spin(10)");
    let after = events();
    [0, 1, 2].map(|event| after[event] - before[event])
}

/// Whether the object that `source` makes describes its members with a shape.
/// Without one, its public properties are slow as well.
fn has_shape(engine: &mut Engine, source: &str) -> bool {
    run(engine, &format!("globalThis.probe = {source}; 0"));
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.atoms.intern("probe");
    let probe = vm.global_binding(atom).expect("probe").value;
    vm.heap
        .shape_of(probe.as_object().expect("object"))
        .is_dynamic()
}

const COUNTER: &str = "class P { #x = 1; #y = 2; #sum() { return this.#x + this.#y }
    step() { this.#x = this.#y; this.#y += 1; this.#y++; return this.#sum() }
    has(o) { return #x in o } }";

#[test]
fn reads_writes_and_calls_stay_fast() {
    let setup = format!("{COUNTER} var p = new P();");
    assert_eq!(slow_paths(&setup, "p.step(); p.has(p)"), [0; 3]);
    let setup = "class C { static #n = 0; static next() { return ++C.#n } }";
    assert_eq!(slow_paths(setup, "C.next()"), [0; 3]);
    let setup = "function* list(C = class { #x = 1; read(o) { return o.#x } }) { yield new C }
        var [a] = list();";
    assert_eq!(slow_paths(setup, "a.read(a)"), [0; 3]);
}

#[test]
fn objects_of_several_shapes_stay_fast() {
    let setup = format!(
        "{COUNTER} var all = []; for (let i = 0; i < 6; i++) {{ const o = new P();
             for (let j = 0; j < i; j++) o['k' + j] = j; all.push(o) }}"
    );
    let body = "for (let j = 0; j < 6; j++) all[j].step()";
    assert_eq!(slow_paths(&setup, body), [0; 3]);
}

#[test]
fn new_instances_find_their_shapes() {
    let setup = "class B { #a = 1; #m() {} b = 2 } class D extends B { #a = 3 }";
    let [_, writes, _] = slow_paths(setup, "new B; new D");
    assert_eq!(writes, 0);
}

/// An object has room for eight members in its cell, whether they are private or not.
/// The others need a cache of another kind for each use.
#[test]
fn members_outside_the_cell_stay_fast() {
    let fields: String = (0..12).map(|i| format!("#f{i} = {i}; ")).collect();
    let setup = format!(
        "class Big {{ {fields} step() {{ this.#f11 += this.#f10; return this.#f11 + this.#f0 }} }}"
    );
    let [reads, writes, _] = slow_paths(&setup, "new Big().step()");
    assert_eq!((reads, writes), (0, 0));
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, &setup);
    let source =
        "const all = [1, 2, 3, 4].map(() => new Big); all.map((o) => o.step() + o.step()).join()";
    assert_eq!(run(&mut engine, source), "52,52,52,52");
}

#[test]
fn accessors_start_no_loop_of_their_own() {
    let mut engine = Engine::new().expect("engine");
    let setup = "class A { #n = 0; get #v() { return this.#n } set #v(x) { this.#n = x }
            step(i) { this.#v = i; this.#v += 1; this.#v++; return this.#v } }
        const a = new A;
        function f(n) { let s = 0; for (let i = 0; i < n; i++) s += a.step(i); return s } f(3)";
    run(&mut engine, setup);
    let before = total(Event::NestedRun);
    assert_eq!(run(&mut engine, "f(50)"), "1325");
    assert_eq!(total(Event::NestedRun) - before, 1);
}

#[test]
fn objects_with_private_members_keep_a_shape() {
    let mut engine = Engine::new().expect("engine");
    let many: String = (0..90).map(|i| format!("#f{i} = {i}; ")).collect();
    let setup = format!(
        "{COUNTER} class G {{ get #a() {{ return 1 }} set #a(v) {{}} set #b(v) {{}} p = 1 }}
         class Many {{ {many} p = 1; sum() {{ return this.#f0 + this.#f63 + this.#f64 + this.#f89 }} }} 0"
    );
    run(&mut engine, &setup);
    for source in ["new P", "new G", "new Many", "Object.freeze(new P)"] {
        assert!(has_shape(&mut engine, source), "{source}");
    }
    assert_eq!(run(&mut engine, "new Many().sum()"), "216");
}

#[test]
fn nothing_lists_private_members() {
    let setup = "class A { #f = 1; p = 2; #m() {} get #g() { return 3 } set #g(v) {}
            all() { return [this.#f, typeof this.#m, this.#g].join() } }
        const list = (o) => [Object.keys(o), Object.getOwnPropertyNames(o),
            Object.getOwnPropertySymbols(o).length, Reflect.ownKeys(o), JSON.stringify(o),
            Object.entries(o), Object.keys({ ...o }), Object.keys(Object.assign({}, o)),
            Reflect.ownKeys(Object.getOwnPropertyDescriptors(o)),
            (() => { const names = []; for (const n in o) names.push(n); return names })(),
            (({ ...rest }) => Reflect.ownKeys(rest))(o)].join('|');
        const expected = 'p|p|0|p|{\"p\":2}|p,2|p|p|p|p|p';
        const shorter = () => { const o = new A; o.z = 1; delete o.p; o.p = 2; delete o.z; return o };
        const dictionary = () => { const o = new A; o.__defineGetter__('z', () => 1); delete o.z; return o };";
    for (make, own) in [
        ("new A", "o.all() === '1,function,3'"),
        ("shorter()", "o.all() === '1,function,3'"),
        ("dictionary()", "o.all() === '1,function,3'"),
        ("Object.freeze(new A)", "Object.isFrozen(o)"),
        ("new Proxy(new A, {})", "true"),
    ] {
        let source =
            format!("{setup} const o = {make}; return (list(o) === expected && {own}) || list(o)");
        check(&[(&source, "true")]);
    }
}

#[test]
fn integrity_levels_leave_private_fields_writable() {
    check(&[(
        "class A { #x = 1; p = 1; bump() { return ++this.#x } }
         return ['freeze', 'seal', 'preventExtensions'].map((how) => { const a = new A; a.bump();
             Object[how](a); a.bump(); a.p = 5; return [a.bump(), a.p] }).join('|')",
        "4,1|4,5|4,5",
    )]);
}

/// Every method of the class tries one kind of access on `o`. `use` runs them all.
/// The first evaluation can be cached, and the ones after it cannot.
const TWICE: &str = "const make = () => class { #x = 1; #m() { return 2 } get #g() { return 3 }
        read(o) { return o.#x } call(o) { return o.#m() } get(o) { return o.#g }
        has(o) { return #x in o } write(o) { o.#x = 5; return o.#x } };
    const use = (c, o) => ['read', 'call', 'get', 'has', 'write'].map((name) => {
        try { return c[name](o) } catch (e) { return e.name } }).join();";

#[test]
fn evaluations_of_one_class_stay_apart() {
    let refused = "TypeError,TypeError,TypeError,false,TypeError";
    let source = format!(
        "{TWICE} const a = new (make()); const out = [];
         for (let i = 0; i < 4; i++) out.push(use(a, a));
         const b = new (make()); out.push(use(b, a), use(a, b), use(b, b), use(a, a), use(b, b));
         return out.slice(3).join('|')"
    );
    let expected =
        format!("5,2,3,true,5|{refused}|{refused}|1,2,3,true,5|5,2,3,true,5|5,2,3,true,5");
    check(&[(&source, &expected)]);
}

#[test]
fn names_in_eval_belong_to_their_evaluation() {
    check(&[
        (
            "class A { #x = 1; run(code) { return eval(code) } } const a = new A;
             return [a.run('this.#x'), a.run('this.#x = 7; this.#x'), a.run('#x in this'),
                 a.run('(() => ++this.#x)()'), a.run('#x in {}')].join()",
            "1,7,true,8,false",
        ),
        (
            "const make = () => class { #x = 1; run(code) { return eval(code) } };
             const a = new (make()), read = a.run('(o) => o.#x'); read(a); read(a);
             const b = new (make()); const name = (() => { try { read(b) } catch (e) { return e.name } })();
             return [name, read(a), b.run('(o) => o.#x')(b)].join()",
            "TypeError,1,1",
        ),
        (
            "function* list(C = class { #x = 1; read(o) { return o.#x } }) { yield new C }
             const [a] = list(), [b] = list(); a.read(a); a.read(a);
             try { return b.read(a) } catch (e) { return [e.name, a.read(a), b.read(b)].join() }",
            "TypeError,1,1",
        ),
        (
            "function* list(C = class { #x = 1; read(o) { return o.#x } }) { yield new C }
             const [a] = list(); a.read(a); a.read(a); const [b] = list();
             try { return b.read(a) } catch (e) { return [e.name, a.read(a), b.read(b)].join() }",
            "TypeError,1,1",
        ),
    ]);
}

/// The objects of the second class have the private members of both. All of them were declared
/// by the same source, and the caches were full when the second class appeared.
#[test]
fn a_class_can_extend_another_evaluation_of_itself() {
    check(&[(
        "const make = (P, v) => class extends P { #x = v; #m() { return this.#x + '!' }
             static read(o) { return o.#x + o.#m() } static write(o, v) { o.#x = v }
             static has(o) { return #x in o } };
         const A = make(Object, 'a'); for (let i = 0; i < 3; i++) { const a = new A; A.read(a); A.write(a, i) }
         const B = make(A, 'b'), b = new B, seen = [A.read(b) + B.read(b)];
         for (let i = 0; i < 3; i++) { A.write(b, 'a' + i); B.write(b, 'b' + i); seen.push(A.read(b) + B.read(b)) }
         try { B.read(new A) } catch (e) { seen.push(e.name) }
         return [...seen, A.has(b), B.has(b), A.has(new A), B.has(new A)].join()",
        "aa!bb!,a0a0!b0b0!,a1a1!b1b1!,a2a2!b2b2!,TypeError,true,true,true,false",
    )]);
}

#[test]
fn many_evaluations_make_no_more_shapes() {
    let mut engine = Engine::new().expect("engine");
    let setup = "const make = (i) => class { #x = i; p = i; sum() { return this.#x + this.p }
            static is(o) { return #x in o } };
        function f(n) { let sum = 0, last; for (let i = 0; i < n; i++) { const C = make(i), o = new C;
            sum += o.sum(); if (!C.is(o) || (last && C.is(last))) return 'wrong'; last = o }
            return sum }";
    run(&mut engine, setup);
    assert_eq!(run(&mut engine, "f(50)"), "2450");
    let shapes = engine.realm().vm.heap.shapes.len();
    assert_eq!(run(&mut engine, "f(50)"), "2450");
    assert_eq!(engine.realm().vm.heap.shapes.len(), shapes);
}

#[test]
fn any_object_can_get_private_members_once() {
    let stamp = "class Stamp extends (function (o) { return o }) { #x = 1; #m() { return 2 }
            static read(o) { return o.#x + o.#m() } static write(o, v) { o.#x = v } }";
    for target in [
        "{}",
        "{ a: 1 }",
        "[1, 2]",
        "() => 1",
        "class { static s = 1 }",
        "new Map([[1, 2]])",
        "new Uint8Array(2)",
        "/x/g",
        "new Error('m')",
        "Object.create(null)",
        "(() => { const o = { a: 1, b: 2 }; delete o.a; return o })()",
        "(() => { const o = { get a() { return 1 }, b: 2 }; delete o.a; return o })()",
        "(() => { const o = {}; for (let i = 0; i < 70; i++) o['k' + i] = i; return o })()",
        "(function () { return arguments })(1, 2)",
    ] {
        let source = format!(
            "{stamp} for (let i = 0; i < 3; i++) new Stamp({{}});
             const o = {target}, names = () => Reflect.ownKeys(o).map(String).join(), before = names();
             new Stamp(o); const out = [Stamp.read(o)]; Stamp.write(o, 5); out.push(Stamp.read(o));
             try {{ new Stamp(o) }} catch (e) {{ out.push(e.name) }}
             o.later = 1; delete o.later; out.push(Stamp.read(o), names() === before);
             return out.join()"
        );
        check(&[(&source, "3,7,TypeError,7,true")]);
    }
    let frozen = format!(
        "{stamp} new Stamp({{}}); new Stamp({{}});
         try {{ new Stamp(Object.freeze({{}})) }} catch (e) {{ return e.name }}"
    );
    check(&[(&frozen, "TypeError")]);
}

#[test]
fn members_survive_the_loss_of_the_shape() {
    check(&[(
        "class A { #n = 1; p = 1; q = 2; #m() { return this.#n + 1 }
             get #v() { return this.#n * 2 } set #v(x) { this.#n = x }
             all() { this.#v = this.#v + 1; this.#n++; return [this.#n, this.#m(), this.#v, #v in this].join() } }
         const out = []; for (const o of [new A, new A]) { o.all(); o.all(); delete o.p; out.push(o.all(), o.all()) }
         return out.join('|')",
        "22,23,44,true|46,47,92,true|22,23,44,true|46,47,92,true",
    )]);
}

/// A check asks neither the prototypes nor the handler of a proxy. Every trap of the handler
/// here throws, so any question to it would be noticed.
#[test]
fn brand_checks_look_at_the_object_alone() {
    let setup = "class Same { constructor(o) { return o } }
        class A extends Same { #x = 1; #m() {} get #g() { return 1 } set #s(v) {}
            static has(o) { return [#x in o, #m in o, #g in o, #s in o].map(Number).join('') } }
        const traps = new Proxy({}, { get: (_, name) => () => { throw new Error(name) } });
        const made = (o) => { new A(o); return o }, gone = (o) => { delete o.a; return o };
        for (let i = 0; i < 3; i++) A.has(made({ a: 1, b: 2 }));";
    for (object, expected) in [
        ("made({ a: 1, b: 2 })", "1111"),
        ("gone(made({ a: 1, b: 2 }))", "1111"),
        ("made(gone({ a: 1, b: 2 }))", "1111"),
        ("{ a: 1, b: 2 }", "0000"),
        ("gone({ a: 1, b: 2 })", "0000"),
        ("Object.create(made({ a: 1 }))", "0000"),
        ("made(new Proxy({}, traps))", "1111"),
        ("new Proxy(made({}), traps)", "0000"),
        (
            "(() => { const { proxy, revoke } = Proxy.revocable({}, {}); made(proxy); revoke(); return proxy })()",
            "1111",
        ),
    ] {
        let source =
            format!("{setup} const o = {object}; return [1, 2, 3].map(() => A.has(o)).join()");
        check(&[(&source, &[expected; 3].join(","))]);
    }
}

#[test]
fn proxies_keep_private_members_and_their_traps() {
    check(&[(
        "class Stamp extends (function (o) { return o }) { #x = 1; static read(o) { return o.#x } }
         const get = (o) => o.foo, set = (o) => { o.bar = 1 }, log = [];
         for (let i = 0; i < 4; i++) { const o = new Stamp({}); set(o); o.foo = 2; get(o) }
         const p = new Proxy({}, { get: (_, name) => 'got ' + name,
             set: (_, name) => { log.push('set ' + name); return true } });
         Object.keys(p); new Stamp(p); log.push(log.length); set(p); set(p);
         return [Stamp.read(p), get(p), get(p), ...log].join()",
        "1,got foo,got foo,0,set bar,set bar",
    )]);
}

#[test]
fn classes_with_equal_names_do_not_mix() {
    check(&[
        (
            "class A { #x = 'a'; a() { return this.#x } seta(v) { this.#x = v } static a(o) { return o.#x } }
             class B extends A { #x = 'b'; b() { return this.#x } setb(v) { this.#x = v } }
             class C { #x = 'c' } const b = new B, seen = [];
             for (let i = 0; i < 4; i++) { b.seta('a' + i); b.setb('b' + i); seen.push(b.a() + b.b()) }
             try { A.a(new C) } catch (e) { seen.push(e.name) }
             return seen.join() + A.a(new A) + A.a(b)",
            "a0b0,a1b1,a2b2,a3b3,TypeErroraa3",
        ),
        (
            "class A { static #n = 1; static #m() { return this.#n } static get #g() { return this.#n * 2 }
                 static t() { return [this.#m(), this.#g, #n in this].join() } } class B extends A {}
             A.t(); A.t(); try { B.t() } catch (e) { return A.t() + e.name }",
            "1,2,trueTypeError",
        ),
        (
            "class O { #x = 1; m() { class I { #y = 2; f(o) { return o.#x + this.#y } } return new I().f(this) } }
             const o = new O; return [o.m(), o.m(), o.m()].join()",
            "3,3,3",
        ),
    ]);
}

#[test]
fn static_members_belong_to_the_class_itself() {
    check(&[(
        "class A { static #n = 1; static #m() { return this.#n }
             static get #g() { return this.#n * 10 } static set #g(v) { this.#n = v } static { this.#g = 2 }
             static step() { this.#g += this.#m(); return [this.#n, this.#g, this.#m()].join() }
             static has(o) { return #n in o && #m in o && #g in o } }
         class B extends A {} const seen = [A.step(), A.step(), A.step(), A.has(A), A.has(B), A.has(new A)];
         for (let i = 0; i < 2; i++) try { B.step() } catch (e) { seen.push(e.name) }
         Object.freeze(A); return [...seen, A.step(), Reflect.ownKeys(A).join('')].join('|')",
        "22,220,22|242,2420,242|2662,26620,2662|true|false|false|TypeError|TypeError\
         |29282,292820,29282|lengthnameprototypestephas",
    )]);
}

#[test]
fn accessors_and_methods_can_use_super() {
    check(&[
        (
            "class P { get v() { return this.base } set v(x) { this.base = x } static tag() { return 'P' + this.mark } }
             class C extends P { base = 1; static mark = 1; #m() { return super.v }
                 get #v() { return super.v * 2 } set #v(x) { super.v = x + 1 } static get #t() { return super.tag() }
                 step(n) { this.#v = n; this.#v += 1; return [this.#v, this.base, this.#m()].join() }
                 static t() { return this.#t } }
             const c = new C; return [c.step(0), c.step(1), c.step(2), C.t(), C.t()].join('|')",
            "8,4,4|12,6,6|16,8,8|P1|P1",
        ),
        (
            "class A { #a = this.#m() + this.#g; #m() { return 1 } get #g() { return 2 } read() { return this.#a } }
             class B extends A { #a = super.read() + 10; both() { return [super.read(), this.#a].join() } }
             new B; new B; return new B().both()",
            "3,13",
        ),
        (
            "class A { constructor(v) { this.v = v } get #x() { const a = 1, b = 2, c = 3; return this.v + a + b + c - 6 }
                 static f(a, b) { return [a.#x, a.#x * b.#x, Math.max(a.#x, b.#x), a.#x].join() } }
             const a = new A(2), b = new A(3); A.f(a, b); A.f(a, b); return A.f(a, b)",
            "2,6,3,2",
        ),
    ]);
}

/// The first initializer that throws keeps the members before it. Running them again for the
/// same object then has to fail at the first one.
#[test]
fn an_initializer_that_throws_leaves_the_members_before_it() {
    check(&[(
        "let fail = false; class Same { constructor(o) { return o } }
         class A extends Same { #a = 1; #b = fail ? (() => { throw 'field' })() : 2; #c = 3;
             static has(o) { return [#a in o, #b in o, #c in o].map(Number).join('') } }
         for (let i = 0; i < 3; i++) new A({});
         const o = {}, seen = []; fail = true; try { new A(o) } catch (e) { seen.push(e) }
         seen.push(A.has(o)); fail = false; try { new A(o) } catch (e) { seen.push(e.name) }
         return [...seen, A.has(o), A.has(new A({})), A.has(new A)].join()",
        "field,100,TypeError,100,111,111",
    )]);
}

#[test]
fn every_form_of_assignment_reaches_the_field() {
    check(&[
        (
            "class A { #a; #b; #c; #rest; #n = 2; t() { [this.#a, this.#b = 5] = [1];
                 ({ p: this.#c, ...this.#rest } = { p: 3, q: 4 }); this.#n **= 3; this.#n ||= 9;
                 for (this.#a of [6, 7]); return [this.#a, this.#b, this.#c, this.#rest.q, this.#n--, this.#n].join() } }
             const a = new A; a.t(); return new A().t()",
            "7,5,3,4,8,7",
        ),
        (
            "class A { #m() {} get #r() { return 1 } set #w(v) {} static t(o) { const out = [];
                 for (const f of [() => { o.#m = 1 }, () => { o.#r = 1 }, () => o.#w, () => { o.#w = 1; return 1 }])
                     for (let i = 0; i < 3; i++) try { out.push(f()) } catch (e) { out.push(e.name[0]) }
                 return out.join('') } } return A.t(new A)",
            "TTTTTTTTT111",
        ),
    ]);
}

#[test]
fn errors_come_at_the_same_point_as_before() {
    check(&[
        (
            "class A { #m() {} static t(o) { let n = 0; try { o.#m(n++) } catch (e) { return e.name + n } } }
             A.t(new A); return A.t({})",
            "TypeError0",
        ),
        (
            "class B {} class D extends B { #x = 1; constructor(early) { const read = () => this.#x;
                 if (early) read(); super(); this.x = read() } }
             new D; new D; try { new D(true) } catch (e) { return e.name + new D().x }",
            "ReferenceError1",
        ),
        (
            "class B { constructor() { this.init?.() } } class D extends B { #x = 1; init() { return this.#x } }
             try { new D } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "class A { #x = 1; static t(o) { return o.#x } static has(o) { return #x in o } } A.t(new A); A.t(new A);
             return [undefined, null, 1, 'text', {}, Object.create(new A)].flatMap((o) => [A.t, A.has].map((f) => {
                 try { return f(o) } catch (e) { return e.name[0] } })).join('')",
            "TTTTTTTTTfalseTfalse",
        ),
        (
            "class A { #f = 1; t() { return this.#f() } } const a = new A;
             return [1, 2, 3].map(() => { try { a.t() } catch (e) { return e.name } }).join()",
            "TypeError,TypeError,TypeError",
        ),
    ]);
}

#[test]
fn errors_have_the_names_that_v8_uses() {
    let setup = "class A { #f = 1; #m() {} get #r() { return 1 } set #w(v) {}
            static right = [(o) => o.#f, (o) => o.#m(), (o) => o.#r, (o) => { o.#f = 1 },
                (o) => { o.#w = 1 }, (o) => o.#f++, (o) => { [o.#f] = [1] }];
            static wrong = [(o) => { o.#m = 1 }, (o) => { o.#r = 1 }, (o) => o.#w, (o) => o.#w++, (o) => o.#f()];
            static has = [(o) => #f in o] }
        const names = (list, o) => { const all = list.map((f) => { try { f(o); return 'none' } catch (e) {
            return e.constructor === globalThis[e.name] ? e.name : 'other' } }); return [...new Set(all)].join() };";
    for (source, expected) in [
        ("[1, 2].map(() => names(A.right, new A))", "none,none"),
        (
            "[1, 2].map(() => names(A.wrong, new A))",
            "TypeError,TypeError",
        ),
        (
            "[{}, 1, null, undefined, Object.create(new A)].map((o) => names(A.right, o))",
            "TypeError,TypeError,TypeError,TypeError,TypeError",
        ),
        (
            "[1, 'text', null, undefined].map((o) => names(A.has, o))",
            "TypeError,TypeError,TypeError,TypeError",
        ),
    ] {
        check(&[(&format!("{setup} return {source}.join()"), expected)]);
    }
    for source in [
        "this.#x",
        "class A { t() { this.#x } }",
        "class A { #x; #x }",
        "class A { #x; static set #x(v) {} }",
        "class A { #x; t() { delete this.#x } }",
        "class A { #constructor }",
        "class A extends (o => o.#x) { #x }",
    ] {
        let source = format!("try {{ eval({source:?}) }} catch (e) {{ return e.name }}");
        check(&[(&source, "SyntaxError")]);
    }
    check(&[
        (
            "class D extends Object { #x = 1; constructor() { this.#x; super() } }
             try { new D } catch (e) { return e.name }",
            "ReferenceError",
        ),
        (
            "class A { get #x() { return this.#x } set #x(v) { this.#x = v }
                 static all = [(o) => o.#x, (o) => { o.#x = 1 }] }
             return A.all.map((f) => { try { f(new A) } catch (e) { return e.name } }).join()",
            "RangeError,RangeError",
        ),
        (
            "class A { get #x() { throw 'got' } set #x(v) { throw v }
                 static all = [(o) => o.#x, (o) => { o.#x = 'set' }] }
             return A.all.map((f) => { try { f(new A) } catch (e) { return e } }).join()",
            "got,set",
        ),
    ]);
}

/// Code only keeps the text of a private name where it may still compile something. The names
/// that follow get the numbers of the freed ones, and no key may be taken for one of those.
#[test]
fn members_outlive_the_names_in_the_source() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let setup = "class A { #first = 1; #second() { return 2 } get #third() { return 3 }
            all(o) { return [o.#first, o.#second(), o.#third, #first in o].join() }
            run(code) { return eval(code) }
            later() { return (function () { class B { #first = 5; p = 4 } return new B().p })() } }
        var a = new A, b = new A; b.x = 1; b.y = 2; delete b.x; a.all(a); a.all(b)";
    assert_eq!(run(&mut engine, setup), "1,2,3,true");
    assert!(engine.realm_mut().vm.reclaim_atoms(0) > 0);
    let fill = "var o = {}; for (let i = 0; i < 300; i++) o['fill' + i] = 'wrong'; 0";
    run(&mut engine, fill);
    for object in ["a", "b", "new A"] {
        let source = format!("a.all({object})");
        assert_eq!(run(&mut engine, &source), "1,2,3,true", "{object}");
    }
    let source = "a.run('[this.#first, this.#second(), this.#third, #first in this].join()')";
    assert_eq!(run(&mut engine, source), "1,2,3,true");
    assert_eq!(run(&mut engine, "a.later()"), "4");
}

#[derive(Default)]
struct MemStore(RefCell<Vec<Vec<u8>>>);

impl CodeStore for MemStore {
    fn min_bytes(&self) -> usize {
        0
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        self.0.borrow_mut().push(bytes.to_vec());
        Some(self.0.borrow().len() as u32 - 1)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        out.extend_from_slice(&self.0.borrow()[key as usize][offset..offset + len]);
        true
    }

    fn release(&self, _key: u32, _len: usize) {}
}

/// The code that has read a private member, and not the one that adds it to instances.
/// Making a class needs the latter, so it cannot be in a store at that time.
fn code_that_read(engine: &Engine) -> Vec<ChunkId> {
    let chunks = &engine.realm().vm.chunks;
    let read = |cache: &InlineCache| {
        cache.kind() != IcKind::Uninitialized
            && cache.private_place().is_some_and(|place| place >> 16 == 0)
    };
    (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .map(ChunkId::new)
        .filter(|&id| {
            let body = chunks.get(id).and_then(|entry| entry.as_resident());
            body.is_some_and(|body| body.ics.iter().any(read))
        })
        .collect()
}

#[test]
fn stored_code_forgets_what_a_second_evaluation_changes() {
    let mut engine = Engine::new().expect("engine");
    let setup = "var make = () => class { #x = 1; read(o) { return (() => o.#x)() } };
        var a = new (make()); a.read(a); a.read(a)";
    assert_eq!(run(&mut engine, setup), "1");
    let read = code_that_read(&engine);
    assert_eq!(read.len(), 1);
    let store = MemStore::default();
    let vm = &mut engine.realm_mut().vm;
    assert!(evict_chunk(&mut vm.chunks, &vm.frames, read[0], &store).expect("evict"));
    run(&mut engine, "var B = make(); 0");
    let vm = &mut engine.realm_mut().vm;
    restore_chunk(&mut vm.chunks, read[0], &store).expect("restore");
    let source = "var b = new B; var name; try { b.read(a) } catch (e) { name = e.name }
        [name, a.read(a), b.read(b)].join()";
    assert_eq!(run(&mut engine, source), "TypeError,1,1");
}

#[test]
fn caches_of_private_members_keep_their_place() {
    for place in [0, 0xFFFF, (4 << 16) | 7] {
        let mut cache = InlineCache::private(place);
        assert_eq!(cache.kind(), IcKind::Uninitialized);
        assert_eq!(cache.private_place(), Some(place));
        cache.set_aux(InlineCache::pack_aux(IcKind::OwnInline, 1));
        assert_eq!(cache.private_place(), Some(place));
        cache.forget_private();
        assert_eq!(cache.kind(), IcKind::Uninitialized);
        assert_eq!(cache.private_place(), Some(place));
    }
    let mut public = InlineCache::new(Atom(9));
    public.set_aux(InlineCache::pack_aux(IcKind::OwnInline, 1));
    public.forget_private();
    assert_eq!(public.kind(), IcKind::OwnInline);
    assert_eq!(public.private_place(), None);
}

/// Another class can get the number of freed code. It must not count as the second evaluation of
/// the class that had the number before, or no cache would work for it.
#[test]
fn freed_classes_leave_no_evaluations_behind() {
    let mut engine = Engine::new().expect("engine");
    let before = engine.realm().vm.private_names.declared.len();
    for _ in 0..3 {
        let source =
            "(() => new (eval('(class { #v = 3; read() { return this.#v } })'))().read())()";
        assert_eq!(run(&mut engine, source), "3");
        let vm = &mut engine.realm_mut().vm;
        let declared = &vm.private_names.declared;
        assert_eq!(declared.len(), before + 1);
        assert!(declared.values().all(|class| class.evaluations == 1));
        vm.collect_garbage(&mut crate::DefaultHost);
        assert_eq!(vm.private_names.declared.len(), before);
    }
}
