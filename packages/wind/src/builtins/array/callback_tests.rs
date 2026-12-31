// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Functions that arrays, maps and sets call once per element. Most calls take a shortcut, so
//! the cases cover what the function may be and what it may do to the loop that calls it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;

use crate::Engine;
use crate::compiler::evict_chunk;
use crate::counters::{Event, total};
use crate::error::JsError;
use crate::eval_fresh;
use crate::host::{CodeStore, HostHooks};
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

fn check(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, *expected, "{source}");
    }
}

fn engine_with(name: &str, function: NativeFnPtr) -> Engine {
    let mut engine = Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern(name);
    let value = vm.register_native(atom, function);
    vm.declare_global(atom, value, true);
    engine
}

/// A script is one run of the interpreter, and each function called with `call_value` adds
/// another. The shortcut has to serve every method, or the slow part comes back unnoticed.
#[test]
fn no_method_starts_a_nested_run() {
    for call in [
        "list.forEach((v) => { sum += v })",
        "list.map((v) => v + 1)",
        "list.filter((v) => v > 5)",
        "list.some((v) => v < 0)",
        "list.every((v) => v >= 0)",
        "list.find((v) => v < 0)",
        "list.findIndex((v) => v < 0)",
        "list.findLast((v) => v < 0)",
        "list.findLastIndex((v) => v < 0)",
        "list.flatMap((v) => v)",
        "list.reduce((a, v) => a + v)",
        "list.reduceRight((a, v) => a + v, 0)",
        "list.sort((a, b) => b - a)",
        "list.toSorted((a, b) => b - a)",
        "Array.from(list, (v) => v + 1)",
        "Array.from({ length: 50 }, (_, i) => i)",
        "new Map([[1, 2], [3, 4]]).forEach((v) => { sum += v })",
        "new Set(list).forEach((v) => { sum += v })",
        "list.map(function () { return this })",
        "list.map(function (v) { return this.k + v }.bind({ k: 1 }))",
    ] {
        let mut engine = Engine::new().expect("engine");
        let setup = "var sum = 0; var list = [5, 3, 8, 1, 9, 2, 7]; 0";
        engine.eval_script(setup).expect("setup");
        let before = total(Event::NestedRun);
        engine.eval_script(&format!("{call}; 0")).expect(call);
        assert_eq!(total(Event::NestedRun) - before, 1, "{call}");
    }
}

#[test]
fn functions_that_need_more_than_a_frame_still_work() {
    check(&[
        ("[['7'], ['8']].map(String).join()", "7,8"),
        ("['1', '2', '3'].map(parseInt).join()", "1,NaN,NaN"),
        ("[1, 2].map(new Proxy((v) => v + 1, {})).join()", "2,3"),
        (
            "const apply = (f, self, args) => args.length + ':' + self;
             [1, 2].map(new Proxy(() => 0, { apply })).join()",
            "3:undefined,3:undefined",
        ),
        (
            "new Map([[1, 2]]).forEach(new Proxy((v, k) => { globalThis.seen = k + ':' + v }, {}));
             seen",
            "1:2",
        ),
        (
            "[1, 2].map(function* (v, i) { yield v + i }).map((g) => g.next().value).join()",
            "1,3",
        ),
        (
            "[1].map(async (v) => v)[0] instanceof Promise ? 'promise' : 'value'",
            "promise",
        ),
        (
            "const log = [];
             [1, 2].forEach(async function (v) { log.push(v); await 0; log.push(-v) });
             log.join()",
            "1,2",
        ),
        (
            "class A {} const names = [];
             for (const run of [() => [1].map(A), () => [].map(A), () => [2, 1].sort(A),
                 () => new Set([1]).forEach(A.bind(null))]) {
                 try { run(); names.push('ok') } catch (error) { names.push(error.name) }
             }
             names.join()",
            "TypeError,ok,TypeError,TypeError",
        ),
    ]);
}

#[test]
fn receivers_follow_the_mode_of_the_function() {
    check(&[
        (
            "[1].map(function () { return this === globalThis }).join()",
            "true",
        ),
        (
            "[1].map(function () { return this === globalThis }, null).join()",
            "true",
        ),
        (
            "[1].map(function () { 'use strict'; return this === undefined }).join()",
            "true",
        ),
        (
            "[1].map(function () { 'use strict'; return this }, 5)[0]",
            "5",
        ),
        (
            "const seen = [1, 2].map(function () { return this }, 's');
             [typeof seen[0], seen[0] == 's', seen[0] === seen[1]].join()",
            "object,true,false",
        ),
        (
            "(function () { return [1].map(() => this.k) }).call({ k: 3 })[0]",
            "3",
        ),
        ("[1].map(() => typeof this, 5)[0]", "object"),
        (
            "const self = {}; [1].map(function () { return this === self }, self)[0] + ''",
            "true",
        ),
        (
            "let global; new Set([1]).forEach(function () { global = this === globalThis });
             global + ''",
            "true",
        ),
        (
            "let self = 1; [2, 1].sort(function (a, b) { 'use strict'; self = this; return a - b });
             self + ''",
            "undefined",
        ),
        (
            "[1, 2].reduce(function () { return this === globalThis }, 0) + ''",
            "true",
        ),
    ]);
}

#[test]
fn bound_functions_keep_their_receiver_and_arguments() {
    check(&[
        (
            "[1, 2].map(function (a, v, i) {
                 return [this.k, a, v, i, arguments.length].join('')
             }.bind({ k: 9 }, 'p')).join()",
            "9p104,9p214",
        ),
        (
            "[5].map(((a, b, c) => [a, b, c].join('')).bind(null, 1).bind(null, 2)).join()",
            "125",
        ),
        ("[4, 9].map(Math.sqrt.bind(null)).join()", "2,3"),
        (
            "[1].map(function () { return typeof this }.bind('s')).join()",
            "object",
        ),
        (
            "[3, 1, 2].sort(function (sign, a, b) { return sign * (a - b) }.bind(null, -1)).join()",
            "3,2,1",
        ),
    ]);
}

#[test]
fn errors_leave_the_loop_with_their_identity() {
    check(&[
        (
            "const thrown = {}, log = [], fail = () => { throw thrown };
             for (const run of [() => [1].forEach(fail), () => [1].map(fail),
                 () => [1].filter(fail), () => [1, 2].reduce(fail),
                 () => [1, 2].reduceRight(fail), () => [2, 1].sort(fail),
                 () => [1].find(fail), () => [1].some(fail), () => [1].every(fail),
                 () => [1].flatMap(fail), () => Array.from([1], fail),
                 () => Array.from({ length: 1 }, fail), () => new Map([[1, 1]]).forEach(fail),
                 () => new Set([1]).forEach(fail)]) {
                 try { run() } catch (error) { log.push(error === thrown) }
             }
             log.length + ':' + log.every(Boolean)",
            "14:true",
        ),
        (
            "let last;
             const caught = [1, 2, 3].map((v) => {
                 try { if (v === 2) throw 'x'; return v } catch (error) { return error }
                 finally { last = v }
             });
             caught.join() + last",
            "1,x,33",
        ),
        (
            "let seen = 0;
             try { [1, 2, 3].forEach((v) => { seen = v; if (v === 2) null.x }) }
             catch (error) { seen += error.name }
             seen",
            "2TypeError",
        ),
        (
            "[1, 2].map(() => { try { JSON.parse('{') } catch {} return 1 }).join()",
            "1,1",
        ),
    ]);
}

#[test]
fn a_loop_sees_what_its_function_does_to_the_array() {
    check(&[
        (
            "const a = [1, 2, 3, 4], seen = [];
             a.forEach((v) => { seen.push(v); if (v === 2) a.length = 3 }); seen.join()",
            "1,2,3",
        ),
        (
            "const a = [1, 2, 3], seen = [];
             a.forEach((v) => { seen.push(v); a.push(v + 10) }); seen.join() + '|' + a.length",
            "1,2,3|6",
        ),
        (
            "const a = [1, 2, 3], seen = [];
             a.forEach((v, i) => { seen.push(v); delete a[i + 1] }); seen.join()",
            "1,3",
        ),
        (
            "const a = [1, 2, 3]; a.map((v, i) => { a[i + 1] = 'x' + i; return v }).join()",
            "1,x0,x1",
        ),
        (
            "const a = [1, 2, 3]; a.map((v) => { Object.freeze(a); return v * 2 }).join()",
            "2,4,6",
        ),
        (
            "const a = [1, 2, 3], seen = [];
             a.forEach((v, i) => {
                 seen.push(v);
                 if (!i) Object.defineProperty(a, 2, { get: () => 'got' });
             });
             seen.join()",
            "1,2,got",
        ),
        (
            "const a = [1, 2]; a.find((v, i) => { a[0] = 'changed'; return i === 0 })",
            "1",
        ),
        (
            "const a = [1, , 3];
             const r = a.map((v, i) => { if (!i) Array.prototype[1] = 'p'; return v });
             delete Array.prototype[1]; r.join()",
            "1,p,3",
        ),
        (
            "const a = [1, , 3], seen = [];
             a.forEach((v, i) => {
                 seen.push(v);
                 if (!i) Object.setPrototypeOf(a, { __proto__: Array.prototype, 1: 'q' });
             });
             seen.join()",
            "1,q,3",
        ),
    ]);
}

#[test]
fn holes_are_skipped_or_read_as_undefined() {
    check(&[
        (
            "const r = [1, , 3].map((v) => v); [r.length, 1 in r].join()",
            "3,false",
        ),
        ("[1, , 2].filter(() => true).length", "2"),
        ("[, , 3].reduce((a, b) => a + b)", "3"),
        ("[3, , ].reduceRight((a, b) => a + b)", "3"),
        ("[1, , 2].some((v) => v === undefined) + ''", "false"),
        ("[1, , 2].every((v) => v !== undefined) + ''", "true"),
        ("[, 1].find(() => true) + ''", "undefined"),
        ("[, 1].findIndex((v) => v === undefined)", "0"),
        (
            "[3, 1, 2].findLast((v) => v < 3) + ',' + [3, 1, 2].findLastIndex((v) => v > 2)",
            "2,0",
        ),
    ]);
}

#[test]
fn calls_nest_and_keep_their_variables_apart() {
    check(&[
        (
            "const f = (n) => n ? [n - 1].map(f)[0] + 1 : 0; f(40)",
            "40",
        ),
        (
            "[[1, 2], [3]].map((row) => row.map((v) => v * 2).join('+')).join()",
            "2+4,6",
        ),
        (
            "let calls = 0;
             const compare = (a, b) => { if (!calls++) [9, 8].sort(compare); return a - b };
             [3, 1, 2].sort(compare).join()",
            "1,2,3",
        ),
        (
            "[1, 2, 3].map((v) => () => v++).map((f) => [f(), f()].join('')).join()",
            "12,23,34",
        ),
        (
            "[1, 2].map(function (v) {
                 v = 9; return arguments[0] + ':' + arguments.length;
             }).join()",
            "9:3,9:3",
        ),
        ("[1, 2].map((v, ...rest) => rest.length).join()", "2,2"),
        (
            "[1, 2].map((a, b, c, d, e) => d === undefined && e === undefined).join()",
            "true,true",
        ),
        (
            "[1, 2].map(function () { let x; const y = x; x = 1; return y }).join('|')",
            "|",
        ),
        (
            "[1].map(() => { let s = 0; for (let i = 0; i < 10000; i++) s += i; return s })[0]",
            "49995000",
        ),
    ]);
}

#[test]
fn comparators_may_answer_anything() {
    check(&[
        ("[3, 1, 2].sort((a, b) => a > b).join()", "3,1,2"),
        ("[3, 1, 2].sort((a, b) => String(a - b)).join()", "1,2,3"),
        (
            "[3, 1, 2].sort((a, b) => ({ valueOf: () => a - b })).join()",
            "1,2,3",
        ),
        ("[3, 1, 2].sort((a, b) => (a - b) / 10).join()", "1,2,3"),
        ("[3, 1, 2].sort(() => NaN).join()", "3,1,2"),
        ("[3, 1, 2].sort(() => {}).join()", "3,1,2"),
        (
            "let name; try { [2, 1].sort(() => 1n) } catch (error) { name = error.name } name",
            "TypeError",
        ),
        (
            "const a = [3, undefined, 1, , 2].sort((x, y) => y - x); a.join() + '|' + (4 in a)",
            "3,2,1,,|false",
        ),
        (
            "const a = Array.from({ length: 300 }, (_, i) => (i * 7919) % 1000);
             a.sort((x, y) => x - y);
             a.length + ':' + a.every((v, i) => !i || a[i - 1] <= v)",
            "300:true",
        ),
    ]);
}

#[test]
fn array_from_reads_and_writes_like_the_generic_steps() {
    check(&[
        (
            "const source = { length: 3 };
             Array.from(source, (v, i) => { if (!i) source[1] = 'late'; return String(v) }).join()",
            "undefined,late,undefined",
        ),
        (
            "Array.from({ length: 3 }, (v, i) => {
                 if (!i) Object.prototype[1] = 'up';
                 return String(v);
             }).join()",
            "undefined,up,undefined",
        ),
        (
            "Array.from({ length: 2, get 1() { return 'g' } }, String).join()",
            "undefined,g",
        ),
        (
            "const a = Array.from({ length: 2 }); [a.length, 0 in a].join()",
            "2,true",
        ),
        ("Array.from([1, 2], (v, i) => v * 10 + i).join()", "10,21"),
        (
            "Array.from(new Map([[1, 2]]), ([k, v]) => k + v).join()",
            "3",
        ),
        (
            "Array.from(new Set([1, 2]).values(), (v) => v + 1).join()",
            "2,3",
        ),
        (
            "const a = [1, 2];
             Array.from(a, (v) => { if (a.length < 4) a.push(v + 10); return v }).join()",
            "1,2,11,12",
        ),
        (
            "const proto = Object.getPrototypeOf([][Symbol.iterator]()), old = proto.next;
             let calls = 0;
             proto.next = function () { calls++; return old.call(this) };
             Array.from([1, 2], (v) => v).join() + '|' + calls",
            "1,2|3",
        ),
        (
            "const log = [], iterator = {
                 next: () => ({ value: 1, done: false }),
                 return() { log.push('closed'); return {} },
             };
             try { Array.from({ [Symbol.iterator]: () => iterator }, () => { throw 'stop' }) }
             catch (error) { log.push(error) }
             log.join()",
            "closed,stop",
        ),
        (
            "let name;
             try { Array.from.call(function () { return Object.freeze([]) }, { length: 1 }) }
             catch (error) { name = error.name }
             name",
            "TypeError",
        ),
        (
            "const make = function () { const a = []; a.extra = 1; return a };
             const r = Array.from.call(make, { length: 2 }, (_, i) => i); r.join() + '|' + r.extra",
            "0,1|1",
        ),
    ]);
}

/// A comparison leaves its frame for the next one. That may not see anything of the last, and
/// what runs in between or afterwards may not see the frame.
#[test]
fn comparisons_do_not_notice_each_other() {
    check(&[
        (
            "let bad = 0;
             const sorted = [5, 3, 1, 4, 2].sort((a, b, missing) => {
                 let local; if (missing !== undefined || local !== undefined) bad++;
                 missing = local = 1; return a - b;
             });
             sorted.join() + bad",
            "1,2,3,4,50",
        ),
        (
            "const seen = new Set;
             function probe() { seen.add(probe.caller.name); return this.order }
             function compare(a, b) { return { order: a - b, valueOf: probe } }
             function outer() { return [3, 1, 2].sort(compare).join() }
             outer() + [...seen].join()",
            "1,2,3outer",
        ),
        (
            "const kept = [];
             const a = [3, 1, 2].sort((a, b) => { kept.push(() => a * 10 + b); return a - b });
             a.join() + ' ' + kept.map((f) => f()).join()",
            "1,2,3 13,23,21",
        ),
        (
            "[4, 2, 3, 1].sort((a, b) => { try { return b } finally { return a - b } }).join()",
            "1,2,3,4",
        ),
        (
            "[4, 2, 3, 1].sort(function () { return arguments[0] - arguments[1] }).join()",
            "1,2,3,4",
        ),
        (
            "[[3, 1], [2, 5]].sort((a, b) => a.sort((x, y) => x - y)[0] - b.sort((x, y) => x - y)[0])
                 .map((l) => l.join('')).join()",
            "13,25",
        ),
        (
            "const log = [];
             for (const at of [1, 2, 5]) {
                 let calls = 0;
                 try { [5, 4, 3, 2, 1].sort((a, b) => { if (++calls === at) throw at; return a - b }) }
                 catch (e) { log.push(e, calls) }
             }
             log.join() + [2, 1].map((v) => v).sort((a, b) => a - b).join()",
            "1,1,2,2,5,51,2",
        ),
        (
            "let calls = 0;
             const a = [3, 1, 2].sort((a, b) => ++calls === 1 ? '-1' : a - b); a.join() + calls",
            "1,2,33",
        ),
    ]);
}

fn collect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

/// Every function drops its references, collects, and allocates over what was freed. What the
/// loop still needs then has to come from its own roots.
#[test]
fn values_in_use_survive_collections() {
    let setup = "function trash() {
            collect(); let last; for (let i = 0; i < 20; i++) last = { i }; return last;
        } 0";
    for (source, expected) in [
        (
            "['a', 'b', 'c'].map((v, i) => { trash(); return { v: v + i } })
                 .map((o) => o.v).join()",
            "a0,b1,c2",
        ),
        (
            "(() => {
                 const a = [{ n: 1 }, { n: 2 }, { n: 3 }];
                 return a.filter((v, i) => {
                     const n = v.n; v = a[i] = null; trash(); return n !== 2;
                 }).map((o) => o.n).join();
             })()",
            "1,3",
        ),
        (
            "(() => {
                 const a = [{ n: 1 }];
                 return a.find((v) => { v = a[0] = null; trash(); return true }).n;
             })()",
            "1",
        ),
        (
            "(() => {
                 const get = () => { trash(); return 10 };
                 Object.defineProperty(Array.prototype, 1, { get, configurable: true });
                 const add = (acc, v) => {
                     const next = { sum: acc.sum + v }; acc = null; trash(); return next;
                 };
                 const { sum } = [1, , 3].reduce(add, { sum: 0 });
                 delete Array.prototype[1];
                 return sum;
             })()",
            "14",
        ),
        (
            "[1, 2].flatMap((v) => { trash(); return [{ v }, { v: v * 10 }] })
                 .map((o) => o.v).join()",
            "1,10,2,20",
        ),
        (
            "Array.from({ length: 3 }, (_, i) => { trash(); return { i } }).map((o) => o.i).join()",
            "0,1,2",
        ),
        (
            "Array.from(new Set(['x', 'y']), (v, i) => { trash(); return { v: v + i } })
                 .map((o) => o.v).join()",
            "x0,y1",
        ),
        (
            "(() => {
                 const m = new Map([[{ k: 1 }, { v: 2 }], [{ k: 3 }, { v: 4 }]]);
                 let out = '';
                 m.forEach((v, k) => { m.delete(k); trash(); out += k.k + ',' + v.v + ';' });
                 return out + m.size;
             })()",
            "1,2;3,4;0",
        ),
        (
            "(() => {
                 const a = [3, 1, 2].map((n) => ({ n }));
                 a.sort((x, y) => { a.length = 0; trash(); return x.n - y.n });
                 return a.map((o) => o.n).join();
             })()",
            "1,2,3",
        ),
        (
            "(() => {
                 const iterator = {
                     next: () => ({ value: 1, done: false }), return() { trash(); return {} },
                 };
                 const fail = () => { throw { tag: 'kept' } };
                 try { Array.from({ [Symbol.iterator]: () => iterator }, fail) }
                 catch (error) { return error.tag }
             })()",
            "kept",
        ),
    ] {
        let mut engine = engine_with("collect", collect);
        engine.eval_script(setup).expect("setup");
        let actual = engine
            .eval_script(source)
            .unwrap_or_else(|error| error.to_string());
        assert_eq!(actual, expected, "{source}");
    }
}

#[test]
fn every_way_to_read_an_element_spends_the_same_fuel() {
    const FUEL: u64 = 10_000;
    let spent = |list: &str| {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.fuel = FUEL;
        let source = format!("Array.prototype.forEach.call({list}, () => {{}}); 0");
        engine.eval_script(&source).expect(list);
        FUEL - engine.realm().vm.fuel
    };
    // One step for each of the four calls. Another two are for asking whether the elements exist
    // and for reading them.
    assert_eq!(spent("[1, 2, 3, 4]"), 6);
    assert_eq!(spent("{ length: 4, 0: 1, 1: 2, 2: 3, 3: 4 }"), 6);
}

fn explode(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    panic!("native panic in a callback")
}

#[test]
fn a_panic_in_a_function_leaves_no_frames_behind() {
    for call in [
        "[1, 2].map((v) => explode(v))",
        "[2, 1].sort((a, b) => [a].map(() => explode(b)))",
    ] {
        let mut engine = engine_with("explode", explode);
        let outcome = catch_unwind(AssertUnwindSafe(|| engine.eval_script(call)));
        assert!(outcome.is_err(), "{call}");
        let vm = &engine.realm().vm;
        assert!(vm.frames.is_empty() && vm.regs.is_empty(), "{call}");
        let counts = (vm.native_depth, vm.stack_weight);
        assert_eq!(counts, (0, 0), "{call}");
        let after = engine.eval_script("[1, 2].map((v) => v * 2).join()");
        let err = after.expect_err("panic poisons the vm");
        assert_eq!(err.kind, crate::error::ErrorKind::InternalError, "{call}");
        assert_eq!(err.message, crate::vm::POISONED_VM_MESSAGE, "{call}");
        assert!(engine.realm().vm.is_poisoned(), "{call}");
    }
}

struct LostStore;

impl CodeStore for LostStore {
    fn min_bytes(&self) -> usize {
        0
    }

    fn put(&self, _bytes: &[u8]) -> Option<u32> {
        Some(1)
    }

    fn read(&self, _key: u32, _offset: usize, _len: usize, _out: &mut Vec<u8>) -> bool {
        false
    }

    fn release(&self, _key: u32, _len: usize) {}
}

fn evict(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let closure = args[0].as_object().expect("closure");
    let chunk = crate::vm::upvalue::closure_chunk(vm.heap.header(closure)).expect("chunk");
    let evicted = evict_chunk(&mut vm.chunks, &vm.frames, chunk, &LostStore)?;
    assert!(evicted, "no frame may keep the code between two calls");
    Ok(Value::UNDEFINED)
}

#[test]
fn code_evicted_between_two_calls_is_an_error() {
    let mut engine = engine_with("evict", evict);
    let source = "const f = (v) => v;
        Array.prototype.map.call({ length: 2, 0: 1, get 1() { evict(f); return 2 } }, f)";
    let error = engine.eval_script(source).expect_err("evicted code");
    assert_eq!(error.message, "chunk is not resident");
    assert!(engine.realm().vm.frames.is_empty());
    assert_eq!(engine.eval_script("1 + 1").expect("recovers"), "2");
}
