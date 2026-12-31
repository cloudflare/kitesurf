// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code asks for properties that only some objects have. The answer is `undefined` until the
//! property appears, which can happen on any object of the chain.

use alloc::format;
use alloc::string::String;

use crate::Engine;

use super::{assert_fast, run};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn missing_properties_stay_fast() {
    assert_fast(
        "function A() { this.v = 1 } class B { constructor() { this.v = 1 } } class C extends B {} \
         var a = new A(), c = new C(), o = { x: 1 }, gone = { a: 1, b: 2 }; delete gone.a;",
        "if (a.parent || c.parent) throw 1; o.parent; gone.parent; 'text'.parent",
    );
    assert_fast(
        "var objects = []; for (let i = 0; i < 12; i++) { const o = {}; \
             for (let j = 0; j <= i; j++) o['k' + i + '_' + j] = j; objects.push(o) }",
        "for (let j = 0; j < objects.length; j++) objects[j].parent",
    );
}

const APPEARANCES: &str = r#"
    const add = {
        assigned: (o) => { o.p = 1 },
        computed: (o) => { o[['p'].join('')] = 1 },
        copied: (o) => { Object.assign(o, { p: 1 }) },
        reflected: (o) => { Reflect.set(o, 'p', 1) },
        defined: (o) => { Object.defineProperty(o, 'p', { value: 1, configurable: true }) },
        getter: (o) => { Object.defineProperty(o, 'p', { get: () => 1, configurable: true }) },
        legacy: (o) => { o.__defineGetter__('p', () => 1) },
        inherited: (o) => { Object.setPrototypeOf(o, { p: 1 }) },
        inheritedToo: (o) => { o.__proto__ = { p: 1 } },
    };
    const build = (depth) => {
        const chain = [{ spare: 0, base: 1 }];
        for (let i = 0; i < depth; i++) {
            const o = Object.create(chain[0]); o.spare = 0; o['level' + i] = i; chain.unshift(o) }
        return chain;
    };
    const failures = [];
    let cases = 0;
    for (const depth of [0, 1, 3]) for (let level = 0; level <= depth; level++)
    for (const shapes of [0, 3, 12]) for (const dictionary of [false, true]) for (const name in add) {
        if (cases++ % STRIDE !== 0) continue;
        const read = eval('(o) => o.p'), chain = build(depth), o = chain[0];
        if (dictionary) delete o.spare;
        for (let i = 0; i < shapes; i++) { const other = Object.create(o); other['x' + i] = i; read(other) }
        const seen = [read(o), read(o), read(o)];
        add[name](chain[level]); seen.push(read(o), read(o));
        if (Object.hasOwn(chain[level], 'p')) { delete chain[level].p; seen.push(read(o), read(o)) }
        else seen.push(undefined, undefined);
        const got = seen.join();
        if (got !== ',,,1,1,,') failures.push([depth, level, shapes, dictionary, name, got].join());
    }
    return failures.slice(0, 20).join('\n') + '|' + cases;
"#;

#[test]
fn a_property_is_found_wherever_it_appears() {
    let stride = if cfg!(feature = "gc_zeal") { "17" } else { "1" };
    let source = format!("(() => {{ {} }})()", APPEARANCES.replace("STRIDE", stride));
    assert_eq!(eval(&source), "|378");
}

#[test]
fn a_property_can_appear_on_a_built_in_prototype() {
    let source = "(() => { const read = (o) => o.extra, text = (s) => s.extra; const out = []; \
        const all = [{}, [], () => 1, new Uint8Array(1), new Map()]; \
        const show = () => out.push(all.map(read).join('') + (text('a') ?? '')); \
        show(); show(); Object.prototype.extra = 1; show(); Array.prototype.extra = 2; \
        String.prototype.extra = 3; show(); delete Object.prototype.extra; show(); \
        delete Array.prototype.extra; delete String.prototype.extra; show(); return out.join() })()";
    assert_eq!(eval(source), ",,111111,121113,23,");
}

#[test]
fn a_function_still_has_the_names_that_it_creates_later() {
    let source = "(() => { const name = (o) => o.name, made = (o) => o.prototype; \
        const named = Object.create({ name: 'inherited', prototype: 'inherited' }); \
        for (let i = 0; i < 3; i++) { name({}); made({}); name(named); made(named) } \
        return [name(function foo() {}), typeof made(function () {}), name(class Bar {}), \
            name({}), name(named), made(named), made(() => 1)].join() })()";
    assert_eq!(eval(source), "foo,object,Bar,,inherited,inherited,");
}

#[test]
fn calling_a_missing_method_keeps_throwing() {
    let source = "(() => { const call = (o) => { try { return o.run() } catch (e) { return e.message } }; \
        class A {} const a = new A(), out = [call(a), call(a), call(a)]; \
        A.prototype.run = () => 'ran'; out.push(call(a)); \
        return [new Set(out.slice(0, 3)).size, out[0], out[3]].join('|') })()";
    assert_eq!(eval(source), "1|o.run is not a function|ran");
}

#[test]
fn a_missing_global_is_found_once_it_is_declared() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "function read(o) { return o.late } var child = Object.create(globalThis);",
    );
    let all = "[read(globalThis), read(child)].join()";
    assert_eq!(run(&mut engine, all), ",");
    assert_eq!(run(&mut engine, all), ",");
    run(&mut engine, "var late = 1");
    assert_eq!(run(&mut engine, all), "1,1");
    run(&mut engine, "late = 2");
    assert_eq!(run(&mut engine, all), "2,2");
}

#[test]
fn objects_that_decide_for_themselves_are_asked_every_time() {
    let source = "(() => { const read = (o) => o.p; let asked = 0; \
        const proxy = new Proxy({}, { get: () => { asked++; return undefined } }); \
        const child = Object.create(proxy), bare = Object.create(null); \
        for (let i = 0; i < 4; i++) { read({}); read(proxy); read(child); read(bare) } \
        bare.p = 'own'; return asked + read(bare) })()";
    assert_eq!(eval(source), "8own");
}
