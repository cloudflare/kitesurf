// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A loop that runs in the interpreter must do what the built-in does. `Reflect.apply` always
//! calls the built-in, so most tests compare the two in everything that a page can see.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::counters::{Event, total};
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{FUEL_EXHAUSTED_MESSAGE, NativeFnPtr, Vm};
use crate::{ElementsKind, Engine, eval_fresh};

/// The gc_zeal build collects at every allocation, where all combinations would take minutes. A
/// prime number of steps still reaches every part of each combination.
const STRIDE: u32 = if cfg!(feature = "gc_zeal") { 37 } else { 1 };

/// `follow` runs a method both ways and logs each call. The function under test always gets the
/// list, the key and the value, whatever the method passes to it.
const COMPARE: &str = r#"
    const bad = [];
    let turn = 0;
    const skip = () => turn++ % stride !== 0;
    const methods = ['forEach', 'map', 'filter', 'find', 'findIndex', 'some', 'every', 'reduce'];
    const show = (value) => {
        if (typeof value !== 'object' || !value) return typeof value + ' ' + String(value);
        return Object.keys(value).join('.') + JSON.stringify(value);
    };
    const attempt = (run) => {
        try { return show(run()) } catch (e) { return 'threw ' + (e instanceof Error ? String(e) : show(e)) }
    };
    const direct = (list, name, f, rest) => rest.length ? list[name](f, rest[0]) : list[name](f);
    const called = (list, name, f, rest) => Reflect.apply(list[name], list, [f, ...rest]);
    const same = (name, f, one, two) => {
        if (one !== two) bad.push(name + ' with ' + String(f) + ' gives ' + one + ', not ' + two);
    };
    const follow = (make, name, f, ...rest) => {
        if (skip()) return;
        const [one, two] = [direct, called].map((run) => {
            const list = make(), log = [];
            const logged = function (...args) {
                log.push(args.map((value) => value === list ? 'list' : show(value)).join());
                return f(list, args[args.length - 2], args[args.length - 3]);
            };
            const result = attempt(() => run(list, name, logged, rest));
            return [result, attempt(() => list), ...log].join(' | ');
        });
        same(name, f, one, two);
    };
"#;

fn compare(source: &str) {
    let source = format!(
        "(() => {{ const stride = {STRIDE}; {COMPARE} {source}; return bad.join('\\n') }})()"
    );
    let differences = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(differences, "");
}

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, *expected, "{source}");
    }
}

fn run(engine: &mut Engine, source: &str) -> String {
    engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn engine_with(functions: &[(&str, NativeFnPtr)]) -> Engine {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    for &(name, function) in functions {
        let atom = vm.intern(name);
        let value = vm.register_native(atom, function);
        vm.declare_global(atom, value, true);
    }
    engine
}

#[test]
fn the_usual_loops_never_call_the_built_in() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var list = [1, 2, 3], holes = [1, , 3], texts = ['a', 'b'], sum = 0, self = { k: 1 },
             map = new Map([[1, 2], [3, 4]]), set = new Set([5, 6]), { forEach } = [], inc = (v) => v + 1;",
    );
    for body in [
        "list.forEach((v) => { sum += v })",
        "list.map((v) => v + 1)",
        "list.filter((v) => v > 1)",
        "list.find((v) => v > 1)",
        "list.findIndex((v) => v > 5)",
        "list.some((v) => v > 5)",
        "list.every((v) => v < 5)",
        "list.reduce((a, v) => a + v)",
        "texts.reduce((a, v) => a + v, '')",
        "map.forEach((v, k) => { sum += v + k })",
        "set.forEach((v) => { sum += v })",
        "[].map((v) => v)",
        "holes.map((v) => v)",
        "list.map(function () { return this.k }, self)",
        "list.map(function () { 'use strict'; return this }, 5)",
        "list.map(function () { return this })",
        "list.map((v) => { try { return v } finally { sum += arguments.length } })",
        "forEach.call(list, (v) => v)",
        "forEach.apply(list, [(v) => v])",
        "list.map(...[(v) => v])",
        "list.map(inc).filter(inc).reduce((a, v) => a + [v].map(inc)[0], 0)",
    ] {
        run(
            &mut engine,
            &format!("function spin(n) {{ for (let i = 0; i < n; i++) {{ {body} }} }} spin(3)"),
        );
        let (calls, runs) = (total(Event::BuiltinCall), total(Event::NestedRun));
        run(&mut engine, "spin(10)");
        assert_eq!(total(Event::BuiltinCall) - calls, 0, "{body}");
        assert_eq!(total(Event::NestedRun) - runs, 1, "{body}");
    }
}

/// Includes exceptions at the first, a middle and the last element, and most of what a function
/// can do to the elements that are still to come.
#[test]
fn calls_and_results_are_those_of_the_built_in() {
    compare(
        "const makers = [() => [], () => [1], () => [1, 2, 3, 4], () => [1.5, 2, NaN], () => ['a', '', 'c'],
             () => [1, , 3, , ], () => [, 1], () => [, , ], () => [undefined, null, 0, { a: 1 }],
             () => Object.freeze([1, 2, 3]), () => Object.assign([1, 2], { extra: 1 }),
             () => new (class extends Array {})(1, 2, 3),
             () => Object.defineProperty([1, 2, 3], 1, { get() { return 'got' }, configurable: true }),
             () => Object.setPrototypeOf([1, , 3], { __proto__: Array.prototype, 1: 'inherited' }),
             () => Object.assign([1, 2], { constructor: { [Symbol.species]: function (n) { this.made = n } } })];
         const functions = [() => 1, () => 0, () => 'x', () => {}, (list, i, v) => v, (list, i) => i === 1,
             (list, i) => i !== 1, (list, i) => ({ i })];
         for (const make of makers) for (const name of methods) {
             for (const f of functions) { follow(make, name, f); follow(make, name, f, 7) }
             for (const at of [0, 1, 2, 3]) for (const answer of [false, true])
                 follow(make, name, (list, i) => { if (i === at) throw { at }; return answer });
         }",
    );
}

#[test]
fn a_function_can_change_the_array_at_any_time() {
    compare(
        "const makers = [() => [1, 2, 3, 4], () => ['a', 'b', 'c', 'd'], () => [1.5, 2.5, 3.5, 4.5], () => [1, , 3, 4]];
         const define = (list, i, property) => Object.defineProperty(list, i, { configurable: true, ...property });
         const changes = [
             (list) => { list.length = 2 }, (list) => { list.length = 0 }, (list, i) => { list.push(i) },
             (list, i) => { delete list[i + 1] }, (list, i) => { list[i + 1] = 'new' + i }, (list) => { list.shift() },
             (list) => { list.unshift(0) }, (list) => { list.reverse() }, (list) => { list.splice(1, 1) },
             (list) => { list.sort((a, b) => a < b ? 1 : -1) }, (list) => { Object.freeze(list) },
             (list) => { list.length = 5000 }, (list) => { list[2000000] = 1; list.length = 3 },
             (list, i) => { define(list, i + 1, { get: () => 'got' + i }) },
             (list, i) => { define(list, i + 1, { get() { throw 'getter' + i } }) },
             (list, i) => { define(list, i + 1, { get() { this.length = i; return 'cut' } }) },
             (list, i) => { define(list, i + 1, { value: 'fixed', writable: false }) },
             (list) => { delete list[2]; Object.setPrototypeOf(list, { __proto__: Array.prototype, 2: 'up' }) },
             (list) => { delete list[2]; Object.setPrototypeOf(list, new Proxy([], { get: (t, k) => k + '!', has: () => true })) },
         ];
         for (const make of makers) for (const name of methods) for (const change of changes)
             for (const at of [0, 1, 3]) for (const answer of [false, true])
                 follow(make, name, (list, i) => { if (i === at) change(list, i); return answer });",
    );
}

#[test]
fn every_kind_of_function_gets_the_same_calls() {
    compare(
        "class A {} const log = [];
         const functions = [
             function () { return this === globalThis ? 'global' : typeof this + String(this) },
             function () { 'use strict'; return typeof this + String(this) }, () => typeof this,
             String, Math.max, parseInt, A, async function (v) { return v }, async () => 1,
             function* (v) { yield v }, async function* () {}, new Proxy((v) => v, {}),
             (function (a, v) { return [this.k, a, v].join() }).bind({ k: 1 }, 2), ((v) => v).bind().bind(),
             function (v) { try { return 1 } finally { return arguments[0] } },
             (v) => { try { return v } finally { v = 0 } },
             (v) => { try { throw v } catch (e) { return e } finally { log.push(v) } },
             function () { return arguments.length + typeof arguments[2] },
             (a, b, c, d, missing) => { const was = missing; missing = 1; d = 2; return String(was) },
             function (a, b) { a = 9; const { length } = arguments; b = arguments[0]; return b + length },
             (v, ...rest) => rest.length, (v, i = 5, l, m = 6) => i + m,
             (v) => { let local; const was = local; local = v; return String(was) },
             undefined, null, 5, 'text', {},
         ];
         const makers = [() => [1, 0, 2], () => ['a', 'b'], () => new Map([[1, 2], ['k', 'v']]), () => new Set([1, 'x'])];
         const receivers = [[], [undefined], [null], [5], ['s'], [{ toString: () => 'object' }], [Symbol.iterator]];
         for (const make of makers) for (const name of Array.isArray(make()) ? methods : ['forEach'])
             for (const f of functions) for (const rest of receivers) {
                 if (skip()) continue;
                 const [one, two] = [direct, called].map((run) => attempt(() => run(make(), name, f, rest)));
                 same(name, f, one, two);
             }",
    );
}

#[test]
fn maps_and_sets_visit_what_the_function_adds() {
    compare(
        "const makers = [() => new Map([[1, 'a'], [2, 'b'], [3, 'c']]), () => new Set([1, 2, 3]), () => new Map, () => new Set];
         const add = (list, key) => list.add ? list.add(key) : list.set(key, 'added');
         const changes = [() => {}, (list, key) => { list.delete(key) }, (list, key) => { list.delete(key + 1) },
             (list) => { list.clear() }, (list, key) => { if (key < 9) add(list, key + 3) },
             (list, key) => { if (key < 9) { list.delete(key); add(list, key + 3) } },
             (list, key) => { list.clear(); if (key < 5) add(list, key + 1) }, (list, key) => { if (key === 2) throw 'two' }];
         for (const make of makers) for (const change of changes) {
             const [one, two] = [direct, called].map((run) => {
                 const list = make(), log = [];
                 const f = (value, key, all) => { log.push([show(value), key, all === list].join()); change(list, key) };
                 return [attempt(() => run(list, 'forEach', f, [])), JSON.stringify([...list]), ...log].join(' | ');
             });
             same('forEach', change, one, two);
         }
         const { forEach } = Map.prototype;
         for (const self of [new Set([1]), [], {}, null, new Proxy(new Map, {})])
             same('forEach', self, attempt(() => forEach.call(self, () => 1)), attempt(() => Reflect.apply(forEach, self, [() => 1])));",
    );
}

#[test]
fn an_exception_leaves_the_caller_as_it_was() {
    check(&[
        (
            "const f = (at) => {
                 const before = 'kept', list = [1, 2, 3]; let seen = 0;
                 try { return [before, list.map((v, i) => { seen++; if (i === at) throw at; return v }).join('-'), seen].join() }
                 catch (e) { return [before, 'caught' + e, seen].join() }
             };
             [0, 1, 2, 3].map(f).join(' ')",
            "kept,caught0,1 kept,caught1,2 kept,caught2,3 kept,1-2-3,3",
        ),
        (
            "const thrown = {}, log = [], fail = () => { throw thrown };
             const inner = () => [1].forEach(() => { try { [1].map(fail) } finally { log.push('finally') } });
             for (let i = 0; i < 3; i++) try { [1, 2].some(inner) } catch (e) { log.push(e === thrown) }
             log.join()",
            "finally,true,finally,true,finally,true",
        ),
        (
            "let reads = 0;
             class Odd extends Error { get name() { reads++; return 'Odd' } get message() { reads++; return 'm' } }
             let same; const odd = new Odd; reads = 0; try { [1].map(() => { throw odd }) } catch (e) { same = e === odd }
             [same, reads].join()",
            "true,0",
        ),
    ]);
}

#[test]
fn loops_nest_ten_levels_deep() {
    let depth = 10;
    let names: Vec<String> = (0..depth).map(|level| format!("v{level}")).collect();
    let open: String = names
        .iter()
        .map(|name| format!("[1, 2].forEach(({name}) => {{ rounds++; "))
        .collect();
    let source = format!(
        "let sum = 0, rounds = 0; {open} sum += {}; {} [sum, rounds].join()",
        names.join(" + "),
        "}); ".repeat(depth)
    );
    let level = "const level = (n) => n
            ? [1, 2].map(() => level(n - 1)).filter(() => [3].some((v) => v > 2)).reduce((a, b) => a + b)
            : [0, 1].find((v) => v);
         level(10)";
    check(&[(&source, "15360,2046"), (level, "1024")]);
}

#[test]
fn any_function_can_run_a_loop() {
    let wide: Vec<String> = (0..300).map(|n| format!("v{n} = {n}")).collect();
    let nearly_wide: Vec<String> = (0..245).map(|n| format!("v{n} = {n}")).collect();
    let sums = |locals: &[String], last: usize| {
        format!(
            "function f(list) {{ let {}; const r = list.map((v) => v + v{last});
                 return [r.reduce((a, v) => a + v), Math.max(v1, v2), v0, v{last}].join() }}
             let r; for (let i = 0; i < 3; i++) r = f([1, 2]); r",
            locals.join(", ")
        )
    };
    check(&[
        (
            "function* g(n) { for (const k of [1, 2]) yield [n, k].map((v) => v * k).join('+') } [...g(3)].join()",
            "3+1,6+4",
        ),
        (
            "class A { constructor(v) { this.v = v } }
             class B extends A { constructor() { [7].forEach((v) => super(v)); this.w = [1, 2].map((v) => v + this.v).join() } }
             const b = new B; [b.v, b.w].join('|')",
            "7|8,9",
        ),
        (
            "const o = { get g() { return [1, 2].reduce((a, v) => a + v) }, set s(v) { this.t = v.filter((x) => x) } };
             o.s = [0, 5]; [o.g + o.g, o.t].join()",
            "6,5",
        ),
        (
            "const later = () => { throw new Error('unused') }; let calls = 0;
             function lazy(v) { calls++; if (v > 5) later(); return v + 1 } [1, 2, 3].map(lazy).join() + calls",
            "2,3,43",
        ),
        (
            "const make = [1, 2, 3].map((v) => () => v++); make.map((f) => [f(), f()].join('')).join()",
            "12,23,34",
        ),
        (
            "Array.prototype.map.call({ length: 2, 0: 'a', 1: 'b' }, (v) => v + 1).join() + [].map.call('xy', (v) => v).join()",
            "a1,b1x,y",
        ),
        (&sums(&wide, 299), "601,2,0,299"),
        (&sums(&nearly_wide, 244), "491,2,0,244"),
    ]);
}

#[test]
fn an_async_function_waits_before_and_after_a_loop() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var out = []; (async () => {
             const list = await [1, 2].map((v) => v + 1);
             const all = await Promise.all(list.map(async (v) => { await 0; return v * 2 }));
             out.push(all.reduce((a, v) => a + v), list.some((v) => v === 3));
         })(); 0",
    );
    assert_eq!(run(&mut engine, "out.join()"), "10,true");
}

#[test]
fn the_stack_shows_the_functions_and_not_the_loop() {
    check(&[
        (
            "function each() { return new Error('x').stack + each.caller.name }
             function direct() { return [1].map(each)[0] }
             function called() { return Reflect.apply([].map, [1], [each])[0] }
             const places = /:\\d+:\\d+/g;
             const one = direct().replaceAll('direct', 'outer').replace(places, '');
             const two = called().replaceAll('called', 'outer').replace(places, '');
             [one === two, one.includes('each') && one.endsWith('outer')].join()",
            "true,true",
        ),
        // An array with a constructor of its own is left to the built-in.
        (
            "function each() { return new Error('x').stack }
             function outer(list) { return list.map(each)[0] }
             const own = Object.assign([1], { constructor: Array });
             const [one, two] = [[1], own].map((list) => outer(list));
             [one === two, /outer \\(.*:2:49\\)/.test(one)].join()",
            "true,true",
        ),
        (
            "let callers = '';
             function probe() { callers += ' ' + probe.caller.name; return 'up' }
             function each(v) { callers += ' ' + each.caller.name; return v }
             function outer(list) { return list.map(each).join() }
             Object.defineProperty(Array.prototype, 1, { get: probe, configurable: true });
             const joined = outer([1, , 3]); delete Array.prototype[1];
             joined + callers",
            "1,up,3 outer outer outer outer",
        ),
    ]);
}

/// The registers of a loop belong to its caller only once. If each call added some, a function
/// with many loops would run out of registers.
#[test]
fn repeated_loops_use_the_same_registers() {
    fn top(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(Value::from_i32(vm.register_top() as i32))
    }
    let mut engine = engine_with(&[("top", top)]);
    let source = "const inside = new Set, after = new Set, list = [1, 2, , 3];
         for (let i = 0; i < 50; i++) { list.forEach(() => { inside.add(top()) }); after.add(top()) }
         [inside.size, after.size].join()";
    assert_eq!(run(&mut engine, source), "1,1");
}

fn full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn young(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_young(host);
    Ok(Value::UNDEFINED)
}

/// The first collection makes the unfinished list old. What it gets afterwards is young, and a
/// collection of only the young values has to find it there.
#[test]
fn collections_between_the_calls_keep_what_is_in_use() {
    let mut engine = engine_with(&[("full", full), ("young", young)]);
    run(
        &mut engine,
        "function churn() { let last; for (let i = 0; i < 30; i++) last = { i, text: 't' + i }; return last }
         function step(i) { if (i === 1) full(); if (i > 2) young(); churn() } 0",
    );
    for (source, expected) in [
        (
            "[0, 1, 2, 3, 4].map((v, i) => { const made = { v: 'v' + v }; step(i); return made }).map((o) => o.v).join()",
            "v0,v1,v2,v3,v4",
        ),
        (
            "(() => { const list = [0, 1, 2, 3, 4].map((v) => ({ v: 'v' + v }));
                 return list.filter((o, i) => { o = list[i] = null; step(i); return i !== 2 }).map((o) => o.v).join() })()",
            "v0,v1,v3,v4",
        ),
        (
            "[0, 1, 2, 3, 4].reduce((a, v, i) => { const next = { sum: a.sum + v }; a = null; step(i); return next }, { sum: 5 }).sum",
            "15",
        ),
        (
            "(() => { const list = [0, 1, 2, 3].map((v) => ({ v: 'v' + v }));
                 return list.find((o, i) => { o = list[i] = null; step(i); return i === 3 }).v })()",
            "v3",
        ),
        (
            "(() => { let out = ''; new Map([0, 1, 2, 3].map((v) => [{ k: v }, { v }])).forEach((v, k, map) => {
                 map.delete(k); step(k.k); out += k.k + '' + v.v }); return out })()",
            "00112233",
        ),
        (
            "(() => { const get = function () { step(3); return { v: 'got' } };
                 Object.defineProperty(Array.prototype, 1, { get, configurable: true });
                 const seen = [{ v: 'a' }, , { v: 'c' }].map((o) => { churn(); return { v: o.v } });
                 delete Array.prototype[1]; return seen.map((o) => o.v).join() })()",
            "a,got,c",
        ),
    ] {
        assert_eq!(run(&mut engine, source), expected, "{source}");
    }
}

/// Only the length of the stack limits these now. A loop that cannot start leaves its call to the
/// built-in, whose error a page can catch.
#[test]
fn recursion_through_a_loop_ends_with_an_error() {
    for (setup, call) in [
        ("const list = [1]", "list.forEach(f)"),
        ("const list = [1]", "list.find(f)"),
        ("const list = [1, 1]", "list.reduce(f)"),
        ("const list = new Map([[1, 1]])", "list.forEach(f)"),
    ] {
        let source = format!(
            "{setup}; let depth = 0; const f = () => {{ depth++; {call} }};
             let name; try {{ {call} }} catch (e) {{ name = e.name }}
             [name, depth > 4000, [1, 2].map((v) => v * 2).join()].join()"
        );
        check(&[(&source, "RangeError,true,2,4")]);
    }
}

/// A bound function is called by the built-in, so that both ways of going through the array can
/// be compared under every budget.
#[test]
fn a_loop_ends_at_the_same_step_of_its_budget() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var calls = 0, list = [1, 2, 3, 4, 5, 6, 7, 8], holes = [1, , 3, , 5, , 7, 8];
         var yes = () => { calls++; return true }, no = () => { calls++; return false };
         var boundYes = yes.bind(), boundNo = no.bind(); 0",
    );
    for (name, answer) in [
        ("forEach", "Yes"),
        ("map", "Yes"),
        ("filter", "Yes"),
        ("find", "No"),
        ("findIndex", "No"),
        ("some", "No"),
        ("every", "Yes"),
        ("reduce", "Yes"),
    ] {
        for list in ["list", "holes"] {
            let mut spend = |function: &str, fuel: u64| {
                run(&mut engine, "calls = 0");
                engine.realm_mut().vm.reset_fuel(fuel);
                let source = format!("{list}.{name}({function}); 0");
                let result = engine
                    .eval_script(&source)
                    .map_err(|error| error.into_message());
                let left = engine.realm().vm.fuel;
                engine.realm_mut().vm.reset_fuel(u64::MAX);
                (result, left, run(&mut engine, "calls"))
            };
            for fuel in 1..=14 {
                let plain = spend(&answer.to_lowercase(), fuel);
                let bound = spend(&format!("bound{answer}"), fuel);
                assert_eq!(plain, bound, "{list}.{name} with {fuel}");
            }
        }
    }
}

/// Each call adds what the next one is for. A function that catches every error must not be able
/// to go on forever either, and neither must the built-in that calls a bound function itself.
#[test]
fn a_loop_that_feeds_itself_ends_with_its_budget() {
    const FUEL: u64 = 200;
    for (collection, add) in [
        ("new Set([0])", "all.add(v + 1)"),
        ("new Map([[0, 0]])", "all.set(v + 1, v + 1)"),
    ] {
        for body in [add.to_owned(), format!("try {{ {add} }} catch {{ }}")] {
            for bind in ["", ".bind()"] {
                let mut engine = Engine::new().expect("engine");
                let setup = format!("var all = {collection}, f = ((v) => {{ {body} }}){bind}; 0");
                run(&mut engine, &setup);
                engine.realm_mut().vm.reset_fuel(FUEL);
                let error = engine.eval_script("all.forEach(f)").expect_err(&setup);
                assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{setup}");
                engine.realm_mut().vm.reset_fuel(u64::MAX);
                assert_eq!(run(&mut engine, "all.size"), FUEL.to_string(), "{setup}");
            }
        }
    }
}

#[test]
fn functions_without_a_loop_collect_their_garbage() {
    // The gc_zeal build collects at every allocation anyway, which takes minutes here.
    let count = if cfg!(feature = "gc_zeal") { 4 } else { 50_000 };
    for (name, bind) in [
        ("forEach", ""),
        ("map", ""),
        ("filter", ""),
        ("every", ""),
        ("reduce", ""),
        ("forEach", ".bind()"),
        ("map", ".bind()"),
    ] {
        let mut engine = Engine::new().expect("engine");
        let source = format!(
            "let n = 0; const data = Array(256).fill(1.5);
             const f = (() => {{ const own = [...data]; n += own.length / 256; return 1 }}){bind};
             Array({count}).fill(0).{name}(f, 0); n"
        );
        assert_eq!(run(&mut engine, &source), count.to_string(), "{name}{bind}");
        let heap = &engine.realm().vm.heap;
        let live = heap.live_bytes();
        assert!(live < 16 << 20, "{name}{bind}: {live} bytes");
        assert!(heap.gc_count() >= count / 2048, "{name}{bind}");
    }
}

#[test]
fn a_long_loop_lets_faster_code_take_over() {
    let mut engine = Engine::new().expect("engine");
    run(&mut engine, "var list = Array(10000).fill(1); 0");
    let before = engine.realm().vm.tier_up_yields;
    let source = "let n = 0; list.forEach((v) => { n += v }); n + list.map((v) => v).length";
    assert_eq!(run(&mut engine, source), "20000");
    assert!(engine.realm().vm.tier_up_yields - before >= 4);
}

#[test]
fn results_are_stored_like_those_of_the_built_in() {
    let mut engine = Engine::new().expect("engine");
    let mut kind_of = |source: &str| {
        let list = engine.eval_value(source).expect(source).as_object();
        let heap = &engine.realm().vm.heap;
        list.and_then(|id| heap.elements_of(id))
            .and_then(|elements| heap.elements.get(elements))
            .cloned()
    };
    let integers = kind_of("[1, 2, 3].map((v) => v * 2)");
    assert!(matches!(
        integers,
        Some(ElementsKind::InlineI32 {
            len: 3,
            data: [2, 4, 6]
        })
    ));
    let doubles = kind_of("[1, 2, 3].filter((v) => v > 1).map((v) => v / 2)");
    assert!(matches!(doubles, Some(ElementsKind::PackedF64(data)) if data == [1.0, 1.5]));
    let empty = kind_of("[1, 2, 3].filter(() => false)");
    assert!(empty.is_none());
    let holes = kind_of("[1, , 3].map((v) => v)");
    assert!(matches!(holes, Some(ElementsKind::PackedValues(data)) if data.len() == 3));
}

/// The caller keeps running after a loop, so whatever the registers of the loop still held would
/// live as long as the caller does.
#[test]
fn a_finished_loop_keeps_nothing_alive() {
    fn live(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(Value::from_f64(vm.heap.live_bytes() as f64))
    }
    let mut engine = engine_with(&[("full", full), ("live", live)]);
    let source = "(() => {
        full(); const before = live();
        [{ text: 'x'.repeat(1 << 20) }].forEach(() => {});
        [0].reduce(() => 1, { text: 'y'.repeat(1 << 20) });
        full(); return live() - before < 1 << 18;
    })()";
    assert_eq!(run(&mut engine, source), "true");
}

#[test]
fn missing_parameters_reset_on_every_round_including_lazy_callbacks() {
    use crate::compiler::lazy_store::LazyPolicy;
    use crate::realm::RealmOptions;

    let source = r#"(() => {
        const list = [1, 2, 3, 4], bad = [];
        const show = (value) => typeof value === 'object' && value !== null
            ? JSON.stringify(value) : typeof value + ' ' + String(value);
        let rounds = 0;
        const names = ['find', 'findIndex', 'some', 'every', 'forEach', 'map', 'filter'];
        for (const name of names) {
            const f = (a, b, c, d, e) => {
                if (d !== undefined || e !== undefined) bad.push(name + ' saw ' + String(d) + ',' + String(e));
                const seen = [d, e]; d = a; e = b;
                if (seen[0] !== undefined || seen[1] !== undefined) bad.push(name + ' seen');
                rounds++;
                return name === 'every';
            };
            rounds = 0;
            const direct = list[name](f);
            const directRounds = rounds;
            rounds = 0;
            const called = Reflect.apply(list[name], list, [f]);
            if (show(direct) !== show(called) || directRounds !== rounds) bad.push(name + ' differs');
            if (directRounds !== 4) bad.push(name + ' rounds ' + directRounds);
        }
        const reduce = (acc, v, i, arr, d, e) => {
            if (d !== undefined || e !== undefined) bad.push('reduce saw ' + String(d) + ',' + String(e));
            const seen = [d, e]; d = acc; e = v;
            if (seen[0] !== undefined || seen[1] !== undefined) bad.push('reduce seen');
            rounds++;
            return acc + v;
        };
        rounds = 0;
        const direct = list.reduce(reduce, 0);
        const directRounds = rounds;
        rounds = 0;
        const called = Reflect.apply(list.reduce, list, [reduce, 0]);
        if (show(direct) !== show(called) || directRounds !== rounds) bad.push('reduce differs');
        if (directRounds !== 4) bad.push('reduce rounds ' + directRounds);
        return bad.length ? bad.join(';') : 'ok';
    })()"#;
    let lazy = LazyPolicy {
        min_bytes: 0,
        force: true,
    };
    for lazy in [LazyPolicy::default(), lazy] {
        let options = RealmOptions {
            lazy,
            ..RealmOptions::default()
        };
        let actual = crate::eval_fresh_with_options(source, options)
            .unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, "ok", "{lazy:?}");
    }
}

#[test]
fn non_boolean_truthy_and_falsy_predicate_returns_stay_exact() {
    let source = r#"(() => {
        const list = [0, '', null, undefined, NaN, false, 1, 'a', {}], bad = [];
        const names = ['find', 'findIndex', 'filter', 'some', 'every'];
        const expected = {
            find: 'number 1',
            findIndex: 'number 6',
            filter: '[number 1,string a,{}]',
            some: 'boolean true',
            every: 'boolean false',
        };
        const show = (value) => {
            if (typeof value !== 'object' || value === null) return typeof value + ' ' + String(value);
            return Array.isArray(value) ? '[' + value.map(show).join(',') + ']' : '{}';
        };
        for (const name of names) {
            const logs = [[], []];
            const make = (at) => (v, i) => { logs[at].push(i + ':' + show(v)); return v };
            const one = show(list[name](make(0)));
            const two = show(Reflect.apply(list[name], list, [make(1)]));
            if (one !== two || logs[0].join() !== logs[1].join()) bad.push(name + ' ' + one + ' / ' + two);
            if (one !== expected[name]) bad.push(name + ' result ' + one);
        }
        return bad.length ? bad.join(';') : 'ok';
    })()"#;
    let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, "ok");
}

#[test]
fn cold_frame_callbacks_do_not_corrupt_the_stack() {
    let source = r#"(() => {
        const bad = [];
        const show = (value) => {
            if (typeof value !== 'object' || value === null) return typeof value + ' ' + String(value);
            return Array.isArray(value) ? '[' + value.map(show).join(',') + ']' : '{}';
        };
        const attempt = (run) => {
            try { return show(run()) } catch (e) { return 'threw ' + (e instanceof Error ? String(e) : show(e)) }
        };
        for (const name of ['find', 'findIndex', 'map', 'filter', 'reduce']) {
            const logs = [[], []];
            const run = (at, useApply) => {
                const list = [1, 2, 3, 4], kept = 'kept';
                const f = function (a, b, c) {
                    logs[at].push([a, b, c, arguments.length].join(':'));
                    try {
                        if (name === 'reduce') return a + b;
                        return b === 2;
                    } finally {
                        if (b === 1) return name === 'reduce' ? a + 100 : true;
                    }
                };
                const result = useApply
                    ? Reflect.apply(list[name], list, name === 'reduce' ? [f, 0] : [f])
                    : (name === 'reduce' ? list.reduce(f, 0) : list[name](f));
                return [kept, show(result), show(list)].join('|');
            };
            const one = attempt(() => run(0, false));
            const two = attempt(() => run(1, true));
            if (one !== two) bad.push(name + ' ' + one + ' / ' + two);
            if (logs[0].join() !== logs[1].join()) bad.push(name + ' logs ' + logs[0].join() + ' / ' + logs[1].join());
        }
        {
            const logs = [[], []];
            const run = (at, useApply) => {
                const map = new Map([[1, 'a'], [2, 'b'], [3, 'c']]), kept = 'map-kept';
                const f = function (v, k) {
                    logs[at].push([v, k, arguments.length].join(':'));
                    try {
                        return v;
                    } finally {
                        if (k === 2) return 'override';
                    }
                };
                const result = useApply
                    ? Reflect.apply(map.forEach, map, [f])
                    : map.forEach(f);
                return [kept, show(result)].join('|');
            };
            const one = attempt(() => run(0, false));
            const two = attempt(() => run(1, true));
            if (one !== two) bad.push('Map.forEach ' + one + ' / ' + two);
            if (logs[0].join() !== logs[1].join()) bad.push('Map.forEach logs ' + logs[0].join() + ' / ' + logs[1].join());
        }
        return bad.length ? bad.join(';') : 'ok';
    })()"#;
    let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, "ok");
}

#[test]
fn inline_round_fuel_and_sparse_fallback_match_builtin() {
    let mut engine = Engine::new().expect("engine");
    run(
        &mut engine,
        "var seen = 0, list = [1, 2, 3, 4, 5, 6];
         var add = (a, v) => { seen++; return a + v };
         var boundAdd = add.bind(); 0",
    );
    let mut spend = |function: &str, fuel: u64| {
        run(&mut engine, "seen = 0");
        engine.realm_mut().vm.reset_fuel(fuel);
        let source = format!("list.reduce({function}, 0)");
        let result = engine
            .eval_script(&source)
            .map_err(|error| error.into_message());
        let left = engine.realm().vm.fuel;
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        (result, left, run(&mut engine, "seen"))
    };
    for fuel in 1..=12 {
        assert_eq!(spend("add", fuel), spend("boundAdd", fuel), "fuel {fuel}");
    }
    check(&[(
        "const log = [];
         const a = [1, 2, 3, 4];
         const sum = a.reduce((acc, v, i) => {
             log.push(i + ':' + v);
             if (i === 1) { a[2000000] = 9; a.length = 4; }
             return acc + v;
         }, 10);
         const b = [1, 2, 3, 4];
         const found = b.find((v, i) => {
             if (i === 0) { b[2000000] = 9; b.length = 4; }
             return v === 3;
         });
         [sum, found, log.join()].join('|')",
        "20|3|0:1,1:2,2:3,3:4",
    )]);
}

#[test]
fn rewound_rounds_stay_exact_across_tier_up_boundary() {
    check(&[(
        "const list = Array.from({ length: 4200 }, (_, i) => i + 1);
         let sum = 0;
         list.forEach((v) => { sum += v });
         const total = list.reduce((a, v) => a + v, 0);
         const found = list.find((v) => v === 4150);
         const evens = list.filter((v) => (v & 1) === 0).length;
         [sum, total, found, evens].join('|')",
        "8822100|8822100|4150|2100",
    )]);
}

#[test]
fn in_loop_round_step_handles_predicates_fallbacks_and_closures() {
    check(&[(
        "(() => {
            const nums = [1, 2, 3, 4, 5];
            const foundIdx = nums.findIndex((v) => v === 4);
            const missIdx = nums.findIndex((v) => v === 9);
            const foundVal = nums.find((v) => v === 3);
            const truthy = nums.findIndex((v) => (v === 2 ? 'yes' : 0));
            const everyOk = nums.every((v) => v > 0);
            const everyStop = nums.every((v) => v < 3);
            const someStop = nums.some((v) => v === 4);
            const filtered = nums.filter((v) => v % 2 === 1).join(',');
            const mapped = nums.map((v) => v * 2).join(',');
            const reduced = nums.reduce((a, v) => a + v, 10);
            const extra = nums.findIndex((a, b, c, d) => d !== undefined || a === 5);
            const fns = [];
            nums.forEach((v) => { let x = v; fns.push(() => x); });
            const closed = fns.map((f) => f()).join(',');
            const holed = [1, , 3];
            const holeSeen = [];
            const holeIdx = holed.findIndex((v) => { holeSeen.push(String(v)); return v === 3; });
            return [
                foundIdx, missIdx, foundVal, truthy, everyOk, everyStop, someStop,
                filtered, mapped, reduced, extra, closed, holeIdx, holeSeen.join(','),
            ].join('|');
        })()",
        "3|-1|3|1|true|false|true|1,3,5|2,4,6,8,10|25|4|1,2,3,4,5|2|1,undefined,3",
    )]);
}

#[test]
fn in_loop_round_step_handles_throws_and_array_mutations() {
    check(&[(
        "(() => {
            const out = [];
            const a = [1, 2, 3, 4];
            let caught = '';
            try {
                a.findIndex((v) => {
                    if (v === 3) throw new RangeError('boom');
                    return false;
                });
            } catch (e) {
                caught = e.name + ':' + e.message;
            }
            out.push(caught);
            const b = [1, 2, 3, 4], bSeen = [];
            const bRes = b.findIndex((v, i) => {
                bSeen.push(v);
                if (i === 1) { b.length = 1; b[2] = 99; }
                return v === 99;
            });
            out.push(bRes + ':' + bSeen.join(','));
            const c = [1, 2, 3, 4], cSeen = [];
            const cRes = c.map((v, i) => {
                cSeen.push(v);
                if (i === 1) { delete c[2]; c[3] = 40; }
                return v * 10;
            });
            out.push((2 in cRes) + ':' + cRes.join(',') + ':' + cSeen.join(','));
            const d = [1, 2, 3, 4];
            const dRes = d.find((v, i) => {
                if (i === 0) d[1] = 2.5;
                if (i === 1) d[2] = 'str';
                return v === 'str';
            });
            out.push(dRes);
            const e = [1, 2, 3, 4];
            const eRes = e.filter((v, i) => {
                if (i === 0) e.push(5);
                if (i === 1) e.pop();
                return v % 2 === 1;
            });
            out.push(eRes.join(','));
            return out.join('|');
        })()",
        "RangeError:boom|2:1,2,99|false:10,20,,400:1,2,40|str|1,3",
    )]);
}

#[test]
fn undeclared_args_and_filter_promotion_match_v8() {
    use crate::compiler::lazy_store::LazyPolicy;
    use crate::realm::RealmOptions;

    let source = r#"(() => {
        const nums = [10, 20, 30, 40]; let c0 = 0;
        nums.forEach(() => { c0++; });
        const f0 = nums.find(() => true);
        const r0 = nums.reduce(() => 7, 1);
        const r1 = nums.reduce((a) => a + 1, 1);
        const r2 = nums.reduce((a, v) => a + v, 0);
        const r3 = nums.reduce((a, v, i) => a + v + i, 0);
        const r4 = nums.reduce((a, v, i, arr) => a + arr[i] + v, 0);
        const reassign = nums.map((v, i, arr) => {
            const s = v + i + arr.length; v = -1; i = -1; arr = null; return s;
        }).join(',');
        const sloppyArgs = nums.map(function () {
            return arguments.length + ':' + arguments[1] + ':' + (arguments[2] === nums);
        }).join(';');
        const strictArgs = nums.map(function () {
            'use strict'; return arguments.length + ':' + arguments[1];
        }).join(';');
        const applyFn = (a, b, c) => a + b + c.length;
        const applied = nums.map(function () {
            return applyFn.apply(null, arguments);
        }).join(',');
        const restLen = nums.map((v, ...r) => v + ':' + r.length + ':' + r[0]).join(';');
        const spreadOut = [];
        const pushAll = (a, b, c) => spreadOut.push(a + b + c.length);
        nums.forEach((...r) => pushAll(...r));
        const evalSeen = nums.map(function (v) {
            return v + eval('arguments[1]');
        }).join(',');
        const mixed = [1, 2, 3.5, 'x', 4];
        const fEmpty = [1, 2, 3].filter(() => false).length;
        const fI32 = [1, 2, 3, 4].filter((v) => v % 2 === 0).join(',');
        const fProm = mixed.filter((v) => v !== 2).join(',');
        const recv = { k: 5 };
        const thisKeep = nums.map(function (v) { return v + this.k; }, recv).join(',');
        const strictPrim = nums.map(function (v) {
            'use strict'; return v + this;
        }, 3).join(',');
        return [c0, f0, r0, r1, r2, r3, r4, reassign, sloppyArgs, strictArgs, applied,
            restLen, spreadOut.join(','), evalSeen, fEmpty, fI32, fProm, thisKeep,
            strictPrim].join('|');
    })()"#;
    let expected = concat!(
        "4|10|7|5|100|106|200|14,25,36,47|3:0:true;3:1:true;3:2:true;3:3:true|",
        "3:0;3:1;3:2;3:3|14,25,36,47|10:2:0;20:2:1;30:2:2;40:2:3|14,25,36,47|",
        "10,21,32,43|0|2,4|1,3.5,x,4|15,25,35,45|13,23,33,43",
    );
    let lazy = LazyPolicy {
        min_bytes: 0,
        force: true,
    };
    for lazy in [LazyPolicy::default(), lazy] {
        let options = RealmOptions {
            lazy,
            ..RealmOptions::default()
        };
        let actual = crate::eval_fresh_with_options(source, options)
            .unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, expected, "{lazy:?}");
    }
}

#[test]
fn unused_arg_slots_do_not_pin_dead_objects_during_loop() {
    fn live(
        vm: &mut Vm,
        _host: &mut dyn HostHooks<Vm>,
        _this: Value,
        _args: &[Value],
    ) -> Result<Value, JsError> {
        Ok(Value::from_f64(vm.heap.live_bytes() as f64))
    }
    let mut engine = engine_with(&[("full", full), ("live", live)]);
    let source = r#"(() => {
        full(); const before = live();
        let seen = 0, mid = 0;
        const list = [{ text: 'x'.repeat(1 << 20) }, 1, 2];
        list.forEach(() => {
            if (seen === 0) list[0] = null;
            if (seen === 1) { full(); mid = live() - before; }
            seen++;
        });
        return seen === 3 && mid < (1 << 18);
    })()"#;
    assert_eq!(run(&mut engine, source), "true");
}

#[test]
fn typed_map_and_filter_results_handle_promotions_holes_and_sizes() {
    fn kind_of(engine: &mut Engine, source: &str) -> Option<ElementsKind> {
        let list = engine.eval_value(source).expect(source).as_object();
        let heap = &engine.realm().vm.heap;
        list.and_then(|id| heap.elements_of(id))
            .and_then(|elements| heap.elements.get(elements))
            .cloned()
    }

    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 10 }, (_, i) => i + 1).map((v) => v * 3).join(',')"
        ),
        "3,6,9,12,15,18,21,24,27,30"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "Array.from({ length: 10 }, (_, i) => i + 1).map((v) => v * 3)"
        ),
        Some(ElementsKind::PackedI32(data)) if data == [3, 6, 9, 12, 15, 18, 21, 24, 27, 30]
    ));

    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = [1, 0, 2, 3].map((v, i) => (i === 1 ? -v : v)); return Object.is(r[1], -0) + ':' + r.join(','); })()"
        ),
        "true:1,0,2,3"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "[1, 0, 2, 3].map((v, i) => (i === 1 ? -v : v))"
        ),
        Some(ElementsKind::PackedF64(_))
    ));

    assert_eq!(
        run(
            &mut engine,
            "[1, 2, 3, 4].map((v, i) => (i === 2 ? 'two' : v)).join(',')"
        ),
        "1,2,two,4"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "[1, 2, 3, 4].map((v, i) => (i === 2 ? 'two' : v))"
        ),
        Some(ElementsKind::PackedValues(data)) if data.len() == 4
    ));

    for (array, mask) in [
        ("[, 2, 3, 4, 5]", "01111"),
        ("[1, , 3, 4, 5]", "10111"),
        ("[1, 2, 3, , ,]", "11100"),
        ("[, , , , ,]", "00000"),
    ] {
        let source = format!(
            "(() => {{ const r = {array}.map((v) => v); return r.length + ':' + [0,1,2,3,4].map((i) => i in r ? 1 : 0).join(''); }})()"
        );
        assert_eq!(run(&mut engine, &source), format!("5:{mask}"), "{array}");
        let mapped = format!("{array}.map((v) => v)");
        assert!(
            matches!(
                kind_of(&mut engine, &mapped),
                Some(ElementsKind::PackedValues(data)) if data.len() == 5
            ),
            "{array}"
        );
    }

    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = Array.from({ length: 1200 }, (_, i) => i).filter((v) => v >= 100); return r.length + ':' + r[0] + ':' + r[1099]; })()"
        ),
        "1100:100:1199"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "Array.from({ length: 1200 }, (_, i) => i).filter((v) => v >= 100)"
        ),
        Some(ElementsKind::PackedI32(data)) if data.len() == 1100 && data[0] == 100 && data[1099] == 1199
    ));

    assert!(matches!(
        kind_of(
            &mut engine,
            "Array(1000).fill(1).filter((v) => v > 0)"
        ),
        Some(ElementsKind::PackedI32(data)) if data.len() == 1000 && data[0] == 1 && data[999] == 1
    ));

    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 200 }, (_, i) => i).filter((v) => v === 7).join(',')"
        ),
        "7"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "Array.from({ length: 200 }, (_, i) => i).filter((v) => v === 7)"
        ),
        Some(ElementsKind::InlineI32 {
            len: 1,
            data: [7, 0, 0]
        })
    ));

    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 200 }, (_, i) => i).filter(() => false).length"
        ),
        "0"
    );
    let empty = engine
        .eval_value("Array.from({ length: 200 }, (_, i) => i).filter(() => false)")
        .expect("empty filter")
        .as_object();
    assert!(
        empty
            .and_then(|id| engine.realm().vm.heap.elements_of(id))
            .is_none()
    );

    assert_eq!(
        run(
            &mut engine,
            "[1.5, 2.5, 3.5, 4.5].filter((v) => v === 2.5).join(',')"
        ),
        "2.5"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "[1.5, 2.5, 3.5, 4.5].filter((v) => v === 2.5)"
        ),
        Some(ElementsKind::InlineValue(value)) if value.as_f64() == Some(2.5)
    ));

    assert_eq!(
        run(
            &mut engine,
            "(() => { const a = [1, 2, 3, 4, 5]; return a.filter((v, i) => { if (i === 1) a[3] = 'x'; return true; }).join(','); })()"
        ),
        "1,2,3,x,5"
    );

    assert_eq!(
        run(
            &mut engine,
            "[{ k: 1 }, { k: 2 }, { k: 3 }, { k: 4 }].filter((o) => o.k % 2 === 0).map((o) => o.k).join(',')"
        ),
        "2,4"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "[{ k: 1 }, { k: 2 }, { k: 3 }, { k: 4 }].filter((o) => o.k % 2 === 0).map((o) => o.k)"
        ),
        Some(ElementsKind::InlineI32 {
            len: 2,
            data: [2, 4, 0]
        })
    ));

    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn typed_map_and_filter_survive_mid_loop_gc_with_exact_accounting() {
    let mut engine = engine_with(&[("full", full)]);
    let mapped = run(
        &mut engine,
        "Array.from({ length: 12 }, (_, i) => i).map((v, i) => {
             if (i === 2 || i === 6 || i === 10) full();
             return i < 4 ? v : { v: 'o' + i };
         }).map((e) => typeof e === 'object' ? e.v : e).join(',')",
    );
    assert_eq!(mapped, "0,1,2,3,o4,o5,o6,o7,o8,o9,o10,o11");
    let filtered = run(
        &mut engine,
        "Array.from({ length: 12 }, (_, i) => ({ v: 'o' + i })).filter((o, i) => {
             if (i % 2 === 1) full();
             return true;
         }).map((o) => o.v).join(',')",
    );
    assert_eq!(filtered, "o0,o1,o2,o3,o4,o5,o6,o7,o8,o9,o10,o11");
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn array_fill_packs_full_numeric_storage_and_updates_accounting() {
    fn kind_of(engine: &mut Engine, source: &str) -> Option<ElementsKind> {
        let list = engine.eval_value(source).expect(source).as_object();
        let heap = &engine.realm().vm.heap;
        list.and_then(|id| heap.elements_of(id))
            .and_then(|elements| heap.elements.get(elements))
            .cloned()
    }

    let mut engine = Engine::new().expect("engine");
    assert!(matches!(
        kind_of(&mut engine, "Array(1000).fill(1)"),
        Some(ElementsKind::PackedI32(data)) if data.len() == 1000 && data[0] == 1 && data[999] == 1
    ));
    assert_eq!(
        run(
            &mut engine,
            "(() => { const a = Array(128).fill(-0.0); return Object.is(a[0], -0); })()"
        ),
        "true"
    );
    assert!(matches!(
        kind_of(&mut engine, "Array(128).fill(-0.0)"),
        Some(ElementsKind::PackedF64(_))
    ));
    assert_eq!(
        run(
            &mut engine,
            "(() => { const a = Array(10).fill(1, 2, 8); return (0 in a) + ':' + (2 in a); })()"
        ),
        "false:true"
    );
    assert!(matches!(
        kind_of(&mut engine, "Array(10).fill(1, 2, 8)"),
        Some(ElementsKind::PackedValues(data)) if data.len() == 10
    ));
    assert!(matches!(
        kind_of(&mut engine, "new Array(16).fill(0)"),
        Some(ElementsKind::PackedValues(data)) if data.len() == 16
            && data[0] == Value::from_i32(0)
            && data[15] == Value::from_i32(0)
    ));
    assert!(matches!(
        kind_of(&mut engine, "Array(128).fill(7)"),
        Some(ElementsKind::PackedI32(data)) if data.len() == 128 && data[0] == 7 && data[127] == 7
    ));
    assert_eq!(
        run(
            &mut engine,
            "(() => { const a = Array(200).fill(1, 10, 190); return (0 in a) + ':' + (10 in a); })()"
        ),
        "false:true"
    );
    assert!(matches!(
        kind_of(&mut engine, "Array(200).fill(1, 10, 190)"),
        Some(ElementsKind::PackedValues(data)) if data.len() == 200
    ));
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn tiny_map_and_filter_results_use_lazy_minimal_storage() {
    fn kind_of(engine: &mut Engine, source: &str) -> Option<ElementsKind> {
        let list = engine.eval_value(source).expect(source).as_object();
        let heap = &engine.realm().vm.heap;
        list.and_then(|id| heap.elements_of(id))
            .and_then(|elements| heap.elements.get(elements))
            .cloned()
    }

    let mut engine = Engine::new().expect("engine");
    assert_eq!(run(&mut engine, "[].map((v) => v + 1).length"), "0");
    assert!(kind_of(&mut engine, "[].map((v) => v + 1)").is_none());

    assert_eq!(run(&mut engine, "[5].map((n) => String(n)).join('')"), "5");
    assert!(matches!(
        kind_of(&mut engine, "[5].map((n) => String(n))"),
        Some(ElementsKind::InlineValue(_))
    ));

    assert_eq!(run(&mut engine, "[1].map(() => 1.5).join('')"), "1.5");
    assert!(matches!(
        kind_of(&mut engine, "[1].map(() => 1.5)"),
        Some(ElementsKind::InlineValue(_))
    ));

    assert_eq!(run(&mut engine, "[5].map((n) => n + 1).join('')"), "6");
    assert!(matches!(
        kind_of(&mut engine, "[5].map((n) => n + 1)"),
        Some(ElementsKind::InlineI32 {
            len: 1,
            data: [6, 0, 0]
        })
    ));

    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = [,].map((v) => v); return r.length + ':' + (0 in r); })()"
        ),
        "1:false"
    );
    assert!(matches!(
        kind_of(&mut engine, "[,].map((v) => v)"),
        Some(ElementsKind::PackedValues(data)) if data.len() == 1
    ));

    assert_eq!(
        run(
            &mut engine,
            "[3, 9].map((n) => String(n).padStart(2, '0')).join('/')"
        ),
        "03/09"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "[3, 9].map((n) => String(n).padStart(2, '0'))"
        ),
        Some(ElementsKind::PackedValues(data)) if data.len() == 2
    ));

    assert_eq!(
        run(
            &mut engine,
            "'a=1; b=2; c=3'.split('; ').map((s) => s.split('=')).length"
        ),
        "3"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "'a=1; b=2; c=3'.split('; ').map((s) => s.split('='))"
        ),
        Some(ElementsKind::PackedValues(data)) if data.len() == 3
    ));

    assert_eq!(
        run(
            &mut engine,
            "(() => { const f = () => {}; return [f].filter((x) => x !== f).length; })()"
        ),
        "0"
    );
    assert!(
        kind_of(
            &mut engine,
            "(() => { const f = () => {}; return [f].filter((x) => x !== f); })()"
        )
        .is_none()
    );

    for source in [
        "[{ a: 2 }].filter((o) => o.a === 2)",
        "[{ a: 1 }, { a: 2 }].filter((o) => o.a === 2)",
    ] {
        assert_eq!(
            run(
                &mut engine,
                &format!("(() => {{ const r = {source}; return r.length + ':' + r[0].a; }})()")
            ),
            "1:2"
        );
        assert!(
            matches!(
                kind_of(&mut engine, source),
                Some(ElementsKind::InlineValue(_))
            ),
            "{source}"
        );
    }

    assert_eq!(
        run(
            &mut engine,
            "[0, 1, 2, 3].filter((v) => (v & 1) === 0).join(',')"
        ),
        "0,2"
    );
    assert!(matches!(
        kind_of(&mut engine, "[0, 1, 2, 3].filter((v) => (v & 1) === 0)"),
        Some(ElementsKind::InlineI32 {
            len: 2,
            data: [0, 2, 0]
        })
    ));

    assert_eq!(
        run(&mut engine, "[1, 2, 3, 4].filter(() => true).join(',')"),
        "1,2,3,4"
    );
    assert!(matches!(
        kind_of(&mut engine, "[1, 2, 3, 4].filter(() => true)"),
        Some(ElementsKind::PackedI32(data)) if data == [1, 2, 3, 4]
    ));

    assert_eq!(
        run(
            &mut engine,
            "(() => { const r = Array.from({ length: 200 }, (_, i) => ({ i })).filter((o) => o.i === 7); return r.length + ':' + r[0].i; })()"
        ),
        "1:7"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "Array.from({ length: 200 }, (_, i) => ({ i })).filter((o) => o.i === 7)"
        ),
        Some(ElementsKind::InlineValue(_))
    ));

    assert_eq!(
        run(
            &mut engine,
            "Array.from({ length: 200 }, (_, i) => ({ i })).filter((o) => o.i < 2).length"
        ),
        "2"
    );
    assert!(matches!(
        kind_of(
            &mut engine,
            "Array.from({ length: 200 }, (_, i) => ({ i })).filter((o) => o.i < 2)"
        ),
        Some(ElementsKind::PackedValues(data)) if data.len() == 2 && data.capacity() <= 8
    ));

    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn cached_source_elements_survive_unshare_detach_and_external_pushes() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"(() => {
        const methods = ['forEach', 'find', 'findIndex', 'some', 'every', 'reduce', 'map', 'filter'];
        const shared = (name) => {
            const arr = 'a,b,c,d,e'.split(',');
            const seen = [];
            const mutate = (i) => { if (i === 1) arr[3] = 'Z'; };
            if (name === 'forEach') { arr.forEach((v, i) => { mutate(i); seen.push(v); }); return seen.join(''); }
            if (name === 'find') { const r = arr.find((v, i) => { mutate(i); seen.push(v); return v === 'Z'; }); return seen.join('') + ':' + r; }
            if (name === 'findIndex') { const r = arr.findIndex((v, i) => { mutate(i); seen.push(v); return v === 'Z'; }); return seen.join('') + ':' + r; }
            if (name === 'some') { const r = arr.some((v, i) => { mutate(i); seen.push(v); return v === 'Z'; }); return seen.join('') + ':' + r; }
            if (name === 'every') { const r = arr.every((v, i) => { mutate(i); seen.push(v); return v !== 'Z'; }); return seen.join('') + ':' + r; }
            if (name === 'reduce') { return arr.reduce((a, v, i) => { mutate(i); seen.push(v); return a + v; }, ''); }
            if (name === 'map') { return arr.map((v, i) => { mutate(i); seen.push(v); return v; }).join(''); }
            return arr.filter((v, i) => { mutate(i); seen.push(v); return true; }).join('');
        };
        const dict = (name) => {
            const arr = [10, 20, 30, 40, 50];
            const seen = [];
            const mutate = (i) => {
                if (i === 1) Object.defineProperty(arr, 3, { get() { return 99; }, configurable: true });
            };
            if (name === 'forEach') { arr.forEach((v, i) => { mutate(i); seen.push(v); }); return seen.join(','); }
            if (name === 'find') { const r = arr.find((v, i) => { mutate(i); seen.push(v); return v === 99; }); return seen.join(',') + ':' + r; }
            if (name === 'findIndex') { const r = arr.findIndex((v, i) => { mutate(i); seen.push(v); return v === 99; }); return seen.join(',') + ':' + r; }
            if (name === 'some') { const r = arr.some((v, i) => { mutate(i); seen.push(v); return v === 99; }); return seen.join(',') + ':' + r; }
            if (name === 'every') { const r = arr.every((v, i) => { mutate(i); seen.push(v); return v !== 99; }); return seen.join(',') + ':' + r; }
            if (name === 'reduce') { const r = arr.reduce((a, v, i) => { mutate(i); seen.push(v); return a + v; }, 0); return seen.join(',') + ':' + r; }
            if (name === 'map') { return arr.map((v, i) => { mutate(i); seen.push(v); return v; }).join(','); }
            return arr.filter((v, i) => { mutate(i); seen.push(v); return true; }).join(',');
        };
        const resized = (name) => {
            const arr = [10, 20, 30, 40, 50];
            const seen = [];
            const mutate = (i) => {
                if (i === 1) { arr.length = 2; arr.length = 5; arr[4] = 50; }
            };
            if (name === 'forEach') { arr.forEach((v, i) => { mutate(i); seen.push(v); }); return seen.join(','); }
            if (name === 'find') { const r = arr.find((v, i) => { mutate(i); seen.push(v); return v === 50; }); return seen.join(',') + ':' + r; }
            if (name === 'findIndex') { const r = arr.findIndex((v, i) => { mutate(i); seen.push(v); return v === 50; }); return seen.join(',') + ':' + r; }
            if (name === 'some') { const r = arr.some((v, i) => { mutate(i); seen.push(v); return v === 50; }); return seen.join(',') + ':' + r; }
            if (name === 'every') { const r = arr.every((v, i) => { mutate(i); seen.push(v); return v !== 50; }); return seen.join(',') + ':' + r; }
            if (name === 'reduce') { const r = arr.reduce((a, v, i) => { mutate(i); seen.push(v); return a + v; }, 0); return seen.join(',') + ':' + r; }
            if (name === 'map') { const r = arr.map((v, i) => { mutate(i); seen.push(v); return v; }); return r.length + ':' + r.join('-'); }
            return arr.filter((v, i) => { mutate(i); seen.push(v); return true; }).join(',');
        };
        const external = (arr, target) => {
            const run = (name) => {
                const out = [];
                if (name === 'forEach') { arr.forEach((v) => out.push(v)); return out.join(','); }
                if (name === 'find') { const r = arr.find((v) => { out.push(v); return v === target; }); return out.join(',') + ':' + r; }
                if (name === 'findIndex') { const r = arr.findIndex((v) => { out.push(v); return v === target; }); return out.join(',') + ':' + r; }
                if (name === 'some') { const r = arr.some((v) => { out.push(v); return v === target; }); return out.join(',') + ':' + r; }
                if (name === 'every') { const r = arr.every((v) => { out.push(v); return v !== target; }); return out.join(',') + ':' + r; }
                if (name === 'reduce') { arr.reduce((a, v) => { out.push(v); return a; }, 0); return out.join(','); }
                if (name === 'map') { const r = arr.map((v) => { out.push(v); return v; }); return out.join(',') + ':' + r.length; }
                const r = arr.filter((v) => { out.push(v); return true; }); return out.join(',') + ':' + r.length;
            };
            return methods.map(run).join(';');
        };
        const arities = () => {
            const arr = [10, 20, 30];
            const out = [];
            out.push(arr.map(() => 7).join(','));
            out.push(arr.map((v) => v * 2).join(','));
            out.push(arr.map((v, i) => v + i).join(','));
            out.push(arr.map((v, i, a) => v + i + (a === arr ? 100 : 0)).join(','));
            out.push(arr.filter(() => true).length);
            out.push(arr.filter((v) => v > 10).join(','));
            out.push(arr.filter((v, i) => i > 0).join(','));
            out.push(arr.filter((v, i, a) => a === arr && i !== 1).join(','));
            out.push(arr.findIndex(() => true));
            out.push(arr.findIndex((v) => v === 20));
            out.push(arr.findIndex((v, i) => i === 2 && v === 30));
            out.push(arr.findIndex((v, i, a) => a === arr && v === 30 && i === 2));
            out.push(arr.reduce(() => 5, 1));
            out.push(arr.reduce((a) => a + 1, 0));
            out.push(arr.reduce((a, v) => a + v, 0));
            out.push(arr.reduce((a, v, i) => a + v * i, 0));
            out.push(arr.reduce((a, v, i, src) => a + (src === arr ? v * i : 0), 0));
            let count = 0; arr.forEach(() => { count++; }); out.push(count);
            let one = ''; arr.forEach((v) => { one += v + '-'; }); out.push(one);
            let two = ''; arr.forEach((v, i) => { two += v + ':' + i + ';'; }); out.push(two);
            let three = ''; arr.forEach((v, i, a) => { three += v + ':' + i + ':' + (a === arr) + ';'; }); out.push(three);
            return out.join('|');
        };
        const sharedOut = methods.map(shared).join('|');
        const dictOut = methods.map(dict).join('|');
        const resizedOut = methods.map(resized).join('|');
        const extOut = [
            external([1, 2, 3, 4], 3),
            external([1.5, 2.5, 3.5, 4.5], 3.5),
            external(['a', 'b', 'c', 'd'], 'c'),
        ].join('#');
        return [sharedOut, dictOut, resizedOut, extOut, arities()].join('$');
    })()"#;
    let expected = concat!(
        "abcZe|abcZ:Z|abcZ:3|abcZ:true|abcZ:false|abcZe|abcZe|abcZe",
        "$",
        "10,20,30,99,50|10,20,30,99:99|10,20,30,99:3|10,20,30,99:true|10,20,30,99:false|10,20,30,99,50:209|10,20,30,99,50|10,20,30,99,50",
        "$",
        "10,20,50|10,20,,,50:50|10,20,,,50:4|10,20,50:true|10,20,50:false|10,20,50:80|5:10-20---50|10,20,50",
        "$",
        "1,2,3,4;1,2,3:3;1,2,3:2;1,2,3:true;1,2,3:false;1,2,3,4;1,2,3,4:4;1,2,3,4:4",
        "#",
        "1.5,2.5,3.5,4.5;1.5,2.5,3.5:3.5;1.5,2.5,3.5:2;1.5,2.5,3.5:true;1.5,2.5,3.5:false;1.5,2.5,3.5,4.5;1.5,2.5,3.5,4.5:4;1.5,2.5,3.5,4.5:4",
        "#",
        "a,b,c,d;a,b,c:c;a,b,c:2;a,b,c:true;a,b,c:false;a,b,c,d;a,b,c,d:4;a,b,c,d:4",
        "$",
        "7,7,7|20,40,60|10,21,32|110,121,132|3|20,30|20,30|10,30|0|1|2|2|5|3|60|80|80|3|10-20-30-|10:0;20:1;30:2;|10:0:true;20:1:true;30:2:true;"
    );
    assert_eq!(run(&mut engine, source), expected);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}
