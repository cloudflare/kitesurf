// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Traps that run as frames of the current loop have to do the same as those called from Rust,
//! which `Reflect` and all other built-ins still do.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::Engine;
use crate::counters::{Event, total};
use crate::error::ErrorKind;

/// Runs a function body that returns true. It gets a function that turns errors into their name,
/// because most of the cases here compare several of them.
fn check(source: &str) {
    const NAMES: &str = "const name = (f) => {
        try { return String(f()) } catch (e) { return e.name } };";
    let source = format!("(() => {{ {NAMES} {source} }})()");
    let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

/// Only the script that calls `f` may start a loop of its own. Everything it calls has to run
/// in that one.
fn check_single_loop(setup: &str, expected: &str) {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(setup).expect(setup);
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("f(50)").expect(setup), expected);
    assert_eq!(total(Event::NestedRun) - before, 1, "{setup}");
}

#[test]
fn traps_run_in_the_same_loop() {
    check_single_loop(
        "const p = new Proxy({ a: 1 }, {
             get: (t, k) => t[k],
             set(t, k, v) { t[k] = v; return true },
             has: (t, k) => k in t });
         function f(n) { let s = 0; for (let i = 0; i < n; i++) {
             p.a = i; p['b'] = 1; p[3] = 2;
             s += p.a + p['b'] + p[3] + ('a' in p) + ('z' in p) } return s }",
        "1425",
    );
    check_single_loop(
        "class H {
             get(t, k, r) { return Reflect.get(t, k, r) }
             set(t, k, v, r) { return Reflect.set(t, k, v, r) }
             has(t, k) { return Reflect.has(t, k) } }
         const p = new Proxy({ a: 1 }, new H), q = new Proxy([5], new H);
         function f(n) { let s = 0; for (let i = 0; i < n; i++) {
             p.a = i; s += p.a + q[0] + q.length + ('a' in p) } return s }",
        "1575",
    );
    check_single_loop(
        "const add = (a, b) => a + b, plain = new Proxy(add, {});
         const p = new Proxy(add, { apply: (t, self, args) => t(...args) * 2 }), o = { p, plain };
         function f(n) { let s = 0; for (let i = 0; i < n; i++)
             s += p(i, 1) + plain(i, 1) + o.p(1, 1) + o.plain.call(null, 1, 1); return s }",
        "4125",
    );
    check_single_loop(
        "const p = new Proxy({ a: 1 }, { set: null });
         function f(n) { let s = 0; for (let i = 0; i < n; i++)
             s += p.a + ('a' in p) + ('b' in p); return s }",
        "100",
    );
}

/// Numeric code computes an index in the instruction that uses it. Such an instruction is longer
/// than others, and the trap has to return behind it.
#[test]
fn elements_with_a_computed_index_run_their_traps_in_the_same_loop() {
    check_single_loop(
        "const t = { sum: 0 };
         const p = new Proxy(t, { get: (t, k) => +k, set(t, k, v) { t.sum += v; return true } });
         function f(n) { let s = 0, j = 0; for (let i = 0; i < n; i++) {
             s += p[i + 1]; p[j++] = i; p[i - 1] = 1 } return s + t.sum + j }",
        "2600",
    );
    check(
        "const log = [], p = new Proxy([1, 2.5, 3], {
             get(t, k) { log.push(k); return t[k] },
             set(t, k, v) { log.push(k + '=' + v); t[k] = v; return true } });
         let i = 0; const r = [p[i + 1], p[i++], p[i] | 0, p[--i] | 0, i];
         p[i++] = 7; p[i + 1] = 8; p[i] |= 0; p[i--] += 1; r.push(i);
         return r.join() === '2.5,1,2,1,0,0' && log.join() === '1,0,1,0,0=7,2=8,1,1=2,1,1=3'",
    );
}

const ELEMENT_FORMS: &str = "[...[]]; (() => {
    const id = (x) => x, bad = []; let log = [];
    const show = (v) => typeof v + ' ' + String(v), note = (...all) => { log.push(all.map(show).join(' ')) };
    const list = () => [3.5, '7', , 5, null], accessor = (k) => ({
        get() { note('get', k); return k + 0.5 }, set(v) { note('set', k, v) } });
    const makers = [
        () => new Proxy(list(), {
            get(t, k) { note('get', k); return t[k] },
            set(t, k, v) { note('set', k, v); t[k] = v; return true },
            has(t, k) { note('has', k); return k in t } }),
        () => new Proxy(list(), {
            get(t, k) { note('get', k); t = k = 0; const a = 1, b = 2, c = 3; return a + b + c + 0.5 },
            set(t, k, v) { note('set', k, v); t = k = v = null; const a = 1, b = 2, c = 3; return a + b + c } }),
        () => new Proxy({}, {
            get(t, k) { note('get', k); if (k == 1) throw new RangeError(k);
                return { valueOf() { note('value'); return 4.5 } } },
            set(t, k, v) { note('set', k, v); if (k == 1) throw new RangeError(k); return k > 1 } }),
        () => new Proxy(list(), {}),
        () => Object.create(new Proxy({}, {
            get(t, k) { note('get', k); return k }, set(t, k, v) { note('set', k, v); return true } })),
        () => new Proxy(Object.freeze([1, 2]), { get: () => 2, set: () => true, has: () => false }),
        () => Object.defineProperties({}, { 0: accessor(0), 1: accessor(1), 2: accessor(2), 3: accessor(3) }),
        () => new Int8Array([3, -4, 5]), () => new Float64Array([1.5, -2.5, 3]),
        () => new Uint32Array(4).fill(-1), () => new Proxy(new Int16Array([6, 7]), { get: (t, k) => t[k] }),
        list, () => 'text', () => null];
    const run = (f, make, i) => {
        log = []; let end;
        try { end = f(make(), i, 9).map(show).join() } catch (e) { end = e.name }
        return log.join() + ' -> ' + end };
    for (const [form, fused, single] of [FORMS]) for (const at in makers) for (const i of [VALUES]) {
        const [x, y] = [run(fused, makers[at], i), run(single, makers[at], i)];
        if (x !== y) bad.push([form, at, show(i), x, y].join(' : ')) }
    return bad.slice(0, 5).join(' | ') })()";

/// A call around the index keeps the instruction for it apart. Both ways have to do the same in
/// the same order, for every kind of object that runs code or converts what it stores.
#[test]
fn elements_with_a_computed_index_agree_with_single_steps() {
    const KEYS: [&str; 10] = [
        "i + 1",
        "i++",
        "i",
        "i - 1",
        "i >> 1",
        "(i + 1) >> 1",
        "i | 0",
        "++i",
        "--i",
        "i--",
    ];
    const USES: [&str; 8] = [
        "o[KEY]",
        "ID(o[KEY]) | 0",
        "o[KEY] = v",
        "o[KEY] |= 0",
        "o[KEY] += v",
        "o[KEY]++",
        "--o[KEY]",
        "(KEY) in o",
    ];
    // Zeal collects before every allocation and is too slow for all of them.
    // The first two keys have an offset and a step, and numbers and text take turns below.
    let zeal = cfg!(feature = "gc_zeal");
    let (keys, values) = if zeal {
        (&KEYS[..2], "1")
    } else {
        let values = "0, 1, 2, -1, 1.5, '1', 2147483647, null, 1n, { valueOf: () => 1 }";
        (&KEYS[..], values)
    };
    let function = |form: &str| {
        format!("(o, i, v) => {{ const old = [i, v], r = {form}; return [r, i, v, ...old] }}")
    };
    for (at, form) in USES.into_iter().enumerate() {
        let values = if zeal && at % 2 == 1 { "'1'" } else { values };
        let forms: Vec<String> = keys
            .iter()
            .map(|key| {
                let fused = form.replace("KEY", key).replace("ID", "");
                let single = form
                    .replace("KEY", &format!("id({key})"))
                    .replace("ID", "id");
                format!("['{fused}', {}, {}]", function(&fused), function(&single))
            })
            .collect();
        let source = ELEMENT_FORMS
            .replace("[FORMS]", &format!("[{}]", forms.join(", ")))
            .replace("[VALUES]", &format!("[{values}]"));
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "", "{form}");
    }
}

#[test]
fn traps_get_their_arguments() {
    for source in [
        "const log = [], t = {}, h = {
             get() { log.push(this === h, arguments.length, arguments[0] === t, arguments[1],
                 arguments[2] === p); return 7 },
             set() { log.push(this === h, arguments.length, arguments[1], arguments[2],
                 arguments[3] === p); return 1 },
             has() { log.push(this === h, arguments.length, arguments[1]); return 1 } };
         const p = new Proxy(t, h), r = [p.a, p.b = 3, 'c' in p];
         return r.join() === '7,3,true'
             && log.join() === 'true,3,true,a,true,true,4,b,3,true,true,2,c'",
        "const s = Symbol('s'), keys = [], note = (t, k) => keys.push(typeof k + ':' + String(k));
         const p = new Proxy({}, { get: note, set: note, has: note });
         p[1]; p[-1]; p[1.5]; p['x']; p[s]; p[{ toString: () => 'o' }]; p[null];
         p[2] = 0; p[s] = 0; 3 in p; s in p;
         return keys.join() === 'string:1,string:-1,string:1.5,string:x,symbol:Symbol(s),string:o,'
             + 'string:null,string:2,symbol:Symbol(s),string:3,symbol:Symbol(s)'",
        "const t = function (a) { return a }, h = { apply(target, self, args) {
             return [this === h, target === t, self === o, Array.isArray(args), args].join() } };
         const o = { m: new Proxy(t, h) };
         return o.m(1, 2, 3) === 'true,true,true,true,1,2,3' && o.m() === 'true,true,true,true,'",
        "const t = { v: 2, m(a) { return this === p ? a * this.v : 'other' } }, log = [];
         const p = new Proxy(t, { get(t, k) { log.push(k); return t[k] } }), plain = new Proxy(t, {});
         return p.m(3) === 6 && p.m(4) === 8 && plain.m(3) === 'other' && log.join() === 'm,v,m,v'
             && name(() => p.missing()) === 'TypeError' && name(() => plain.missing()) === 'TypeError'",
        "const p = new Proxy(function () { 'use strict'; return this }, {}), o = { p };
         return p() === undefined && o.p() === o && p.call(5) === 5",
        "const p = new Proxy({ v: 1 }, { get(target, key, self) {
             target = null; key = 'other'; self = 0;
             const a = 1, b = 2, c = 3; return a + b + c } });
         const f = (x, y) => { const before = x + y;
             return [before, p.v, before * p.v, Math.max(x, p.v, y)].join() };
         return f(1, 2) === '3,6,18,6'",
        "const child = Object.create(new Proxy({}, {
             get: (t, k, r) => r === child ? k : 'other', has: () => true }));
         return child.x === 'x' && 'y' in child",
    ] {
        check(source);
    }
}

#[test]
fn answers_are_checked_against_the_target() {
    for source in [
        "const fixed = Object.defineProperty({ free: 1 }, 'a', { value: 1 });
         const p = new Proxy(fixed, { get: () => 2 }), read = () => name(() => p.a);
         return p.free === 2 && read() === 'TypeError' && read() === 'TypeError'",
        "const p = new Proxy({ a: 1 }, { answer: 1, get(t, k) {
             Object.defineProperty(t, k, { value: 1, writable: false, configurable: false });
             return this.answer } });
         const q = new Proxy({ a: 1 }, { get(t) { Object.freeze(t); return 2 } });
         return p.a === 1 && name(() => q.a) === 'TypeError'",
        "const t = Object.defineProperties({}, {
             n: { value: NaN }, z: { value: -0 }, s: { value: 'ab' } });
         const p = new Proxy(t, { get: (t, k) => k === 's' ? 'a' + 'b' : k === 'n' ? NaN : 0 });
         return Number.isNaN(p.n) && p.s === 'ab' && name(() => p.z) === 'TypeError'",
        "const t = Object.freeze([1, 2]);
         const p = new Proxy(t, { get: (t, k) => k === 'length' ? t.length : 5 });
         return name(() => p[0]) === 'TypeError' && p.length === 2 && p[7] === 5",
        "const p = new Proxy(function f() {}, { get: () => 1 });
         return p.prototype === 1 && p.name === 1",
        "const t = Object.defineProperty({ a: 1 }, 'fixed', { value: 1 }), r = [];
         const no = new Proxy(t, { has: () => false }), yes = new Proxy(t, { has: () => 'yes' });
         r.push(name(() => 'a' in no), name(() => 'fixed' in no), name(() => 'b' in yes));
         Object.preventExtensions(t);
         r.push(name(() => 'a' in no), name(() => 'b' in no));
         r.push(name(() => 'b' in yes), name(() => 'a' in yes));
         return r.join() === 'false,TypeError,true,TypeError,false,true,true'",
        "const t = Object.defineProperty({}, 'a', { value: 1 });
         Object.defineProperty(t, 'g', { get: () => 1 });
         const write = (p, k, v) => name(() => { p[k] = v; return 'ok' });
         const yes = new Proxy(t, { set: () => true }), no = new Proxy(t, { set: () => 0 });
         return [write(yes, 'a', 1), write(yes, 'a', 2), write(yes, 'g', 1), write(yes, 'b', 1),
             write(no, 'a', 2)].join() === 'ok,TypeError,TypeError,ok,ok'",
    ] {
        check(source);
    }
}

/// The assignment decides whether a refusal is an error, not the trap. So the two differ in
/// their strictness here.
#[test]
fn a_refused_assignment_is_an_error_in_strict_code_only() {
    let source = "var no = new Proxy({}, { set: () => { 'use strict'; return false } }), r = [];
        var loose = new Proxy({}, { set: () => false });
        no.a = 1; no['b'] = 1; no[0] = 1;
        (function () { 'use strict';
            const all = [
                () => { loose.a = 1 }, () => { loose['b' + 1] = 1 }, () => { loose[0] = 1 }];
            for (const f of all)
                try { f(); r.push('ok') } catch (e) { r.push(e.name + ': ' + e.message) } })();
        r.join()";
    let message = "TypeError: 'set' on proxy: trap returned falsish for property";
    let expected = ["a", "b1", "0"].map(|key| format!("{message} '{key}'"));
    let result = crate::eval_fresh(source).expect("assignments");
    assert_eq!(result, expected.join(","));
}

#[test]
fn traps_can_throw_return_late_and_go_deep() {
    for source in [
        "const p = new Proxy({}, { get(t, k) { if (k === 'bad') throw k; return k } }), seen = [];
         for (const k of ['a', 'bad', 'b'])
             try { seen.push(p[k]) } catch (e) { seen.push('caught ' + e) }
             finally { seen.push('f') }
         return seen.join() === 'a,f,caught bad,f,b,f'",
        "const p = new Proxy({ a: 1 }, { get(t, k) {
             try { return t[k] } finally { t.done = (t.done ?? 0) + 1 } } });
         return p.a === 1 && p.a === 1 && p.done === 2",
        "const p = new Proxy(Object.freeze({ a: 1 }), { get(t, k) {
             try { return { fresh: 1 } } finally { ({}) } } });
         return name(() => p.a) === 'TypeError'",
        "const p = new Proxy({}, { get: (t, k, r) => r[k] });
         return name(() => p.a) === 'RangeError'",
        "const fs = [], p = new Proxy({}, { get(t, k) {
             let n = 0; fs.push(() => ++n + k); return n } });
         p.a; p.b; fs[0](); return fs[0]() === '2a' && fs[1]() === '1b'",
        "const p = new Proxy({ a: 1 }, { get: (t, k) => t[k] });
         function* g() { for (let i = 0; i < 3; i++) yield p.a + i }
         return [...g()].join() === '1,2,3'",
        "const inner = new Proxy({ a: 1 }, { get: (t, k) => t[k] + 1 });
         return new Proxy(inner, { get: (t, k) => t[k] * 10 }).a === 20",
    ] {
        check(source);
    }
}

/// The caller owns the registers for the check only while the trap runs, however it ends. If they
/// stayed, a loop would need more of them in every step.
#[test]
fn traps_leave_the_registers_of_their_caller_as_they_were() {
    // The errors alone take three allocations in every round, and zeal collects before each.
    // The limit leaves room for what a call adds to the registers at once.
    let rounds = if cfg!(feature = "gc_zeal") { 300 } else { 2000 };
    let mut engine = Engine::new().expect("engine");
    let source = "(() => {
        const refuse = () => { throw 'refused' };
        const p = new Proxy({}, { get: (t, k) => k === 'bad' ? refuse() : k, set: () => true, has: () => true });
        const fixed = new Proxy(Object.freeze({ a: 1 }), { get: () => 2 });
        let caught = 0;
        for (let i = 0; i < ROUNDS; i++) {
            p.a = p.b; 'c' in p;
            try { p.bad } catch { caught++ }
            try { fixed.a } catch { caught++ }
        }
        return caught })()";
    let source = source.replace("ROUNDS", &rounds.to_string());
    let caught = engine.eval_script(&source).expect("loop");
    assert_eq!(caught, (2 * rounds).to_string());
    assert!(engine.realm().vm.regs.len() < 1000 + rounds);
}

/// Each call needs an array for its arguments. Collecting before every one of them, with that many
/// frames to visit, would take minutes.
#[test]
fn apply_traps_that_call_each_other_forever_end_in_an_error() {
    if cfg!(feature = "gc_zeal") {
        return;
    }
    check(
        "const p = new Proxy(function () {}, { apply: (t, self, args) => p(...args) });
         return name(() => p(1)) === 'RangeError'",
    );
}

#[test]
fn unusual_handlers_and_traps_keep_the_general_path() {
    for source in [
        "const read = (h, t = { a: 1 }) => name(() => new Proxy(t, h).a);
         return [read({ get: 1 }), read({ get: null }), read({ get get() { return () => 3 } }),
             read(new Proxy({}, { get: () => () => 4 })), read({ get: class {} }),
             read({ get: function () { return this.v }.bind({ v: 5 }) }),
             read({ get: Reflect.get }), read({ get: new Proxy(() => 6, {}) }),
             read({}, new Proxy({ a: 7 }, {})),
             read({ get: () => 8 }, new Uint8Array(1)), read({ get: function* () {} }),
             read(Object.create({ get: () => 9 }))].join()
             === 'TypeError,1,3,4,TypeError,5,1,6,7,8,[object Generator],9'",
        "const { proxy, revoke } = Proxy.revocable({ a: 1 }, {
             get(t, k) { revoke(); return t[k] } });
         return proxy.a === 1 && name(() => proxy.a) === 'TypeError'
             && name(() => { proxy.a = 1 }) === 'TypeError'
             && name(() => 'a' in proxy) === 'TypeError'",
        "const { proxy, revoke } = Proxy.revocable(() => 1, {}), r = [name(proxy)]; revoke();
         r.push(name(proxy), name(new Proxy({}, { apply: () => 1 })), name(new Proxy(class {}, {})),
             name(new Proxy(class {}, { apply: () => 2 })), name(new Proxy(() => 1, { apply: 1 })),
             name(new Proxy(() => 1, { get apply() { return () => 3 } })),
             name(new Proxy(() => 1, { apply: Reflect.apply })), name(new Proxy(Math.abs, {})));
         return r.join() === '1,TypeError,TypeError,TypeError,2,TypeError,3,1,NaN'",
        "class A { #v = 1; static read(o) { return o.#v } }
         const p = new Proxy(new A, { get: () => 5 });
         return name(() => A.read(p)) === 'TypeError' && p.v === 5",
        "const p = new Proxy({}, { get: (t, k) => k });
         return new Function('p', 'with (p) { return typeof x }')(p) === 'undefined'",
    ] {
        check(source);
    }
}

/// `Reflect.set` with a proxy as receiver asks that proxy for the property and then defines it.
/// Only traps can notice, so without them the target is written directly.
#[test]
fn reflect_set_through_a_proxy_still_follows_the_specification() {
    for source in [
        "const log = [], h = { set: (t, k, v, r) => Reflect.set(t, k, v, r) };
         const t = { a: 1 }, p = new Proxy(t, h); p.a = 2; p.b = 3;
         const before = JSON.stringify(t);
         h.defineProperty = (t, k, d) => {
             log.push(k + JSON.stringify(d)); return Reflect.defineProperty(t, k, d) };
         p.a = 4; p.c = 5; delete h.defineProperty;
         h.getOwnPropertyDescriptor = (t, k) => {
             log.push(k); return Reflect.getOwnPropertyDescriptor(t, k) };
         p.a = 6;
         return before === '{\"a\":2,\"b\":3}' && JSON.stringify(t) === '{\"a\":6,\"b\":3,\"c\":5}'
             && log.join('|') === 'a{\"value\":4}|c{\"value\":5,\"writable\":true,'
                 + '\"enumerable\":true,\"configurable\":true}|a'",
        "const r = []; let self = null;
         for (const t of [Object.freeze({ a: 1 }), Object.create({ set a(v) { self = this } }),
             Object.create(Object.freeze({ a: 1 })), [1], Object.preventExtensions({})]) {
             const p = new Proxy(t, { set: Reflect.set });
             p.a = 5; r.push(Object.hasOwn(t, 'a') + ':' + (self === p)); self = null }
         return r.join() === 'true:false,false:true,false:false,true:false,false:false'",
        "const a = {}, b = { x: 1 }, p = new Proxy(a, {});
         return Reflect.set(b, 'x', 2, p) && a.x === 2 && b.x === 1",
        "const t = { a: 1 }, p = new Proxy(t, {}); p.a = 2; p.b = 3; p[0] = 4;
         return Object.keys(t).join() === '0,a,b' && t.a === 2 && t[0] === 4",
    ] {
        check(source);
    }
}

#[test]
fn cached_handler_and_array_targets_follow_mutations() {
    for source in [
        "const log = [];
         class H {
             get(t, k, r) { log.push('get ' + String(k)); return Reflect.get(t, k, r) }
             set(t, k, v, r) { log.push('set ' + String(k)); return Reflect.set(t, k, v, r) }
             has(t, k) { log.push('has ' + String(k)); return Reflect.has(t, k) }
         }
         const target = { a: 1 }, handler = new H(), p = new Proxy(target, handler);
         let sum = 0;
         for (let i = 0; i < 3; i++) {
             sum += p.a;
             if (i === 0) H.prototype.get = function (t, k) { log.push('new get ' + String(k)); return 10 };
         }
         Reflect.set(target, 'a', 2, p);
         const beforeDefine = log.length;
         H.prototype.defineProperty = function (t, k, d) {
             log.push('define ' + String(k)); return Reflect.defineProperty(t, k, d) };
         const defined = Reflect.set(target, 'a', 3, p);
         const afterDefine = log.length;
         delete H.prototype.defineProperty;
         const plain = Reflect.set(target, 'a', 4, p);
         return sum === 21 && target.a === 4 && defined && plain && afterDefine === beforeDefine + 1
             && log[0] === 'get a' && log[1] === 'new get a' && log[2] === 'new get a'
             && log[beforeDefine] === 'define a'",
        "const arr = [1, 2], log = [];
         const p = new Proxy(arr, {
             get(t, k, r) { log.push('get ' + String(k)); return Reflect.get(t, k, r) },
             set(t, k, v, r) { log.push('set ' + String(k)); return Reflect.set(t, k, v, r) },
             has(t, k) { log.push('has ' + String(k)); return Reflect.has(t, k) } });
         const read = p[0] + p[1] + p.length;
         p[0] = 5;
         const updated = arr[0] === 5 && p[0] === 5 && ('1' in p) && !('5' in p);
         const holes = [1, , 3];
         Array.prototype[1] = 'proto';
         const hp = new Proxy(holes, {
             get(t, k, r) { return Reflect.get(t, k, r) },
             has(t, k) { return Reflect.has(t, k) } });
         const inherited = hp[1] === 'proto' && ('1' in hp);
         delete Array.prototype[1];
         return read === 5 && updated && inherited && log.includes('get 0') && log.includes('set 0')
             && log.includes('has 1')",
        "const arr = [1, 2];
         const p = new Proxy(arr, {
             get: (t, k) => k === 'length' ? t.length : 5,
             set: () => true,
             has: () => false });
         Object.freeze(arr);
         const frozenChecks = name(() => p[0]) === 'TypeError'
             && name(() => { p[0] = 7 }) === 'TypeError'
             && name(() => '0' in p) === 'TypeError'
             && p.length === 2;
         const fixed = [1, 2];
         Object.defineProperty(fixed, 0, { configurable: false, writable: false, value: 9 });
         const q = new Proxy(fixed, { get: () => 5, set: () => true, has: () => false });
         const fixedChecks = name(() => q[0]) === 'TypeError'
             && name(() => { q[0] = 7 }) === 'TypeError'
             && name(() => '0' in q) === 'TypeError'
             && fixed[0] === 9 && q[1] === 5;
         return frozenChecks && fixedChecks",
        "const pass = new Proxy(Object.create({ a: undefined }), {});
         return ('a' in pass) === true && ('b' in pass) === false && pass.a === undefined
             && Reflect.has(pass, 'a') === true && Reflect.has(pass, 'b') === false
             && Reflect.get(pass, 'a') === undefined && Reflect.get(pass, 'missing') === undefined",
        "const plain = new Proxy({}, { get() { try { return 'a' } finally {} } });
         const replaced = new Proxy({}, { get() { try { return 'a' } finally { return 'b' } } });
         return plain.x === 'a' && replaced.x === 'b'",
        "const seen = [];
         const p = new Proxy({ a: 1 }, {
             get(t, k) { seen.push(arguments.length, arguments[1]); return t[k] },
             set(t, k, v) { seen.push(arguments.length, arguments[1]); t[k] = v; return true },
             has(t, k) { seen.push(arguments.length, arguments[1]); return k in t } });
         const read = p.a;
         p.b = 2;
         const present = 'a' in p, calls = seen.join();
         return read === 1 && present && p.b === 2 && calls === '3,a,4,b,2,a'",
        "const loose = new Proxy({}, { set: () => false });
         const strict = new Proxy({}, { set: () => false });
         loose.a = 1;
         let message = '';
         try { (function () { 'use strict'; strict.a = 1 })() } catch (e) { message = e.message }
         return Object.hasOwn(loose, 'a') === false && message.includes('trap returned falsish for property')
             && message.includes(\"'a'\")",
    ] {
        check(source);
    }
    check_single_loop(
        "const fin = new Proxy({}, { get() { try { return 1 } finally { return 2 } } });
         const args = new Proxy({ a: 3 }, { get(t, k) { return arguments.length === 3 ? t[k] : 0 } });
         const loose = new Proxy({}, { set: () => false });
         const strict = new Proxy({}, { set: () => false });
         function f(n) { let sum = 0, caught = 0;
             for (let i = 0; i < n; i++) {
                 sum += fin.x + args.a;
                 loose.a = i;
                 try { (function () { 'use strict'; strict.a = i })() } catch (e) { caught++ }
             }
             return sum + ':' + caught }",
        "250:50",
    );
}

/// Cached `handler.get` slots must observe in-place writes, deletion, prototype fallback,
/// accessor redefinition, non-callable traps, revocation, and `Reflect.get` calls.
#[test]
fn cached_get_trap_follows_handler_mutations_and_revocation() {
    check(
        "const t = { a: 1, b: 2 };
         const h = { get: (o, k) => o[k] * 10 };
         const p = new Proxy(t, h);
         const r1 = p.a + p.a;
         h.get = (o, k) => o[k] * 100;
         const r2 = p.a;
         h.get = undefined;
         const r3 = p.a;
         h.get = (o, k) => o[k] + 5;
         const r4 = p.a;
         Object.setPrototypeOf(h, { get: (o, k) => o[k] + 50 });
         const r5 = p.a;
         delete h.get;
         const r6 = p.a;
         let gCalls = 0;
         Object.defineProperty(h, 'get', {
             configurable: true,
             get() { gCalls++; return (o, k) => o[k] + 7; },
         });
         const r7 = p.a;
         Object.defineProperty(h, 'get', { configurable: true, value: 42 });
         const r8 = name(() => p.a);
         const rev = Proxy.revocable({ a: 1 }, { get: (o, k) => o[k] + 1 });
         const r9 = rev.proxy.a;
         rev.revoke();
         const r10 = name(() => rev.proxy.a);
         const rh = { get: (o, k) => o[k] + 3 };
         const rp = new Proxy({ a: 1 }, rh);
         const r11 = Reflect.get(rp, 'a');
         rh.get = (o, k) => o[k] + 4;
         const r12 = Reflect.get(rp, 'a');
         rh.get = null;
         const r13 = Reflect.get(rp, 'a');
         rh.get = 9;
         const r14 = name(() => Reflect.get(rp, 'a'));
         return r1 === 20 && r2 === 100 && r3 === 1 && r4 === 6 && r5 === 6 && r6 === 51
             && r7 === 8 && gCalls === 1 && r8 === 'TypeError' && r9 === 2
             && r10 === 'TypeError' && r11 === 4 && r12 === 5 && r13 === 1
             && r14 === 'TypeError'",
    );
}

/// Targets whose shape tracks `all_configurable` stay in one loop, while fixed properties,
/// frozen targets, and targets mutated during the trap still enforce `get` invariants.
#[test]
fn all_configurable_target_invariants_enforced_before_and_during_trap() {
    check_single_loop(
        "const t = { a: 1, b: 2 };
         const p = new Proxy(t, { get: (o, k) => o[k] + 1 });
         function f(n) { let s = 0; for (let i = 0; i < n; i++) s += p.a + p.b; return s }",
        "250",
    );
    check(
        "const t1 = { a: 1 };
         Object.defineProperty(t1, 'x', { value: 10, writable: false, configurable: false });
         const p1 = new Proxy(t1, { get: (o, k) => k === 'a' ? 99 : 20 });
         const t2 = { a: 1 };
         Object.defineProperty(t2, 'y', { set() {}, configurable: false });
         const p2 = new Proxy(t2, { get: () => 5 });
         const t3 = { a: 1 };
         const p3 = new Proxy(t3, {
             get(o, k) {
                 Object.defineProperty(o, k, { value: 1, writable: false, configurable: false });
                 return 2;
             },
         });
         const t4 = { a: 1 };
         const p4 = new Proxy(t4, { get(o) { Object.freeze(o); return 2; } });
         const p5 = new Proxy(Object.freeze({ a: 1 }), { get: () => 2 });
         const p6 = new Proxy(Object.seal({ a: 1 }), { get: () => 2 });
         const p7 = new Proxy(Object.freeze({ a: 1 }), { get: () => 1 });
         return p1.a === 99 && name(() => p1.x) === 'TypeError'
             && p2.a === 5 && name(() => p2.y) === 'TypeError'
             && name(() => p3.a) === 'TypeError' && name(() => p4.a) === 'TypeError'
             && name(() => p5.a) === 'TypeError' && p6.a === 2 && p7.a === 1",
    );
}

#[test]
fn proxy_set_in_loop_and_defines_on_cache_invalidation() {
    check_single_loop(
        r#"const t = { count: 0 };
        const p = new Proxy(t, {
          get: (o, k, r) => Reflect.get(o, k, r),
          set: (o, k, v, r) => Reflect.set(o, k, v, r),
        });
        function f(n) {
          "use strict";
          let s = 0;
          for (let i = 0; i < n; i++) { p.count = i; s += p.count; }
          return s;
        }"#,
        "1225",
    );
    check(
        r#"
        const pFalse = new Proxy({ x: 1 }, { set() { return false; } });
        const rStrict = name(() => { "use strict"; pFalse.x = 2; });
        const rSloppy = (() => { return (pFalse.x = 2); })();
        const tRo = {};
        Object.defineProperty(tRo, "a", {
          value: 10, writable: false, configurable: false,
        });
        const pRo = new Proxy(tRo, { set: () => true });
        const rRoDiff = name(() => { pRo.a = 99; });
        const rRoSame = name(() => { pRo.a = 10; return "ok"; });
        const tNoSet = {};
        Object.defineProperty(tNoSet, "a", { get() { return 1; }, configurable: false });
        const pNoSet = new Proxy(tNoSet, { set: () => true });
        const rNoSet = name(() => { pNoSet.a = 2; });
        const midT = { a: 1 };
        const pMid = new Proxy(midT, { set(o, k, v) { Object.freeze(o); return true; } });
        const rMid = name(() => { pMid.a = 5; });
        const log = [];
        const t1 = { a: 0 };
        const h1 = { set(o, k, v, r) { return Reflect.set(o, k, v, r); } };
        const p1 = new Proxy(t1, h1);
        for (let i = 0; i < 4; i++) p1.a = i;
        h1.defineProperty = (o, k, d) => {
          log.push("d1:" + k + "=" + d.value);
          return Reflect.defineProperty(o, k, d);
        };
        p1.a = 10;
        h1.getOwnPropertyDescriptor = (o, k) => {
          log.push("g1:" + k);
          return Reflect.getOwnPropertyDescriptor(o, k);
        };
        p1.a = 11;
        const t2 = { a: 0 };
        const h2 = {
          set(o, k, v, r) { return Reflect.set(o, k, v, r); },
          defineProperty: undefined,
        };
        const p2 = new Proxy(t2, h2);
        for (let i = 0; i < 4; i++) p2.a = i;
        h2.defineProperty = (o, k, d) => {
          log.push("d2:" + k + "=" + d.value);
          return Reflect.defineProperty(o, k, d);
        };
        p2.a = 20;
        const t3 = { a: 0 };
        const h3 = { set(o, k, v, r) { return Reflect.set(o, k, v, r); } };
        const p3 = new Proxy(t3, h3);
        for (let i = 0; i < 4; i++) p3.a = i;
        Object.setPrototypeOf(h3, {
          defineProperty(o, k, d) {
            log.push("d3:" + k);
            return Reflect.defineProperty(o, k, d);
          },
        });
        p3.a = 30;
        const t4 = { a: 0 };
        const h4 = { set(o, k, v, r) { return Reflect.set(o, k, v, r); } };
        const p4 = new Proxy(t4, h4);
        for (let i = 0; i < 4; i++) p4.a = i;
        Object.prototype.defineProperty = function (o, k, d) {
          log.push("d4:" + k);
          return Reflect.defineProperty(o, k, d);
        };
        try { p4.a = 40; } finally { delete Object.prototype.defineProperty; }
        const rev = Proxy.revocable({ a: 0 }, {
          set(o, k, v, r) { return Reflect.set(o, k, v, r); },
        });
        for (let i = 0; i < 4; i++) rev.proxy.a = i;
        rev.revoke();
        const rRev = name(() => { rev.proxy.a = 1; });
        const got = [rStrict, rSloppy, rRoDiff, rRoSame, rNoSet, rMid, rRev,
          log.join("|"), t1.a, t2.a, t3.a, t4.a].join(",");
        return got === "TypeError,2,TypeError,ok,TypeError,TypeError,TypeError," +
          "d1:a=10|g1:a|d1:a=11|d2:a=20|d3:a|d4:a,11,20,30,40";
        "#,
    );
}

#[test]
fn symbol_tagged_array_proxy_invariants_and_key_cache() {
    check_single_loop(
        r#"const sym = Symbol("adm");
        const a = [10, 20];
        a[sym] = 1;
        const p = new Proxy(a, {
          get: (o, k, r) => Reflect.get(o, k, r),
          set: (o, k, v, r) => Reflect.set(o, k, v, r),
        });
        function f(n) {
          let s = 0;
          for (let i = 0; i < n; i++) {
            p[0] = i; p[sym] = i + 1; s += p[0] + p[sym] + p.length;
          }
          return s;
        }"#,
        "2600",
    );
    check(
        r#"
        const sym = Symbol("adm");
        const a2 = [1, 2, 3];
        a2[sym] = 7;
        const pLie = new Proxy(a2, {
          get: () => 99, set: () => true, has: () => false,
          deleteProperty: () => true,
        });
        const a3 = [1, 2];
        a3[sym] = 1;
        Object.defineProperty(a3, 0, {
          value: 1, writable: false, configurable: false,
        });
        const pNc = new Proxy(a3, {
          get: () => 99, set: () => true, has: () => false,
          deleteProperty: () => true,
        });
        const a4 = [1, 2];
        a4[sym] = 1;
        Object.defineProperty(a4, "length", { writable: false });
        const pRoLen = new Proxy(a4, { get: () => 99, set: () => true });
        const got = [
          pLie.length, pLie[sym],
          name(() => { pLie.length = 3; return "ok"; }),
          name(() => "length" in pLie), name(() => 0 in pLie),
          name(() => delete pLie.length), name(() => delete pLie[0]),
          name(() => pNc[0]), name(() => { pNc[0] = 9; }),
          name(() => 0 in pNc), name(() => delete pNc[0]),
          name(() => pRoLen.length),
          name(() => { pRoLen.length = 5; }),
        ].join(",");
        return got === "99,99,ok,TypeError,false,TypeError,true,TypeError," +
          "TypeError,TypeError,TypeError,TypeError,TypeError";
        "#,
    );
}

#[test]
fn key_cache_reads_dynamic_keys_after_collection() {
    let mut engine = Engine::new().expect("engine");
    let first = engine
        .eval_script(
            r#"var seen = [];
            var p = new Proxy({}, { get(t, k) { seen.push(k); return k; } });
            for (let i = 0; i < 20; i++) p["k" + i];
            seen.join(",")"#,
        )
        .expect("warm keys");
    let churn = if cfg!(feature = "gc_zeal") { 50 } else { 2000 };
    engine
        .eval_script(&format!(
            r#"seen.length = 0;
            var junk = [];
            for (let i = 0; i < {churn}; i++) junk.push("dead" + i + "-" + (i * 7));
            junk = null; 0"#
        ))
        .expect("churn");
    let mut host = crate::DefaultHost;
    engine.realm_mut().vm.collect_garbage(&mut host);
    engine
        .eval_script(&format!(
            r#"var junk2 = [];
            for (let i = 0; i < {churn}; i++) junk2.push("x" + i);
            for (let i = 0; i < 20; i++) p["k" + i];
            seen.join(",")"#
        ))
        .expect("rebuilt keys");
    let second = engine.eval_script("seen.join(',')").expect("read keys");
    let expected: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
    assert_eq!(first, expected.join(","));
    assert_eq!(second, first);
}

fn assert_range_error(source: &str) {
    let error = crate::eval_fresh(source).expect_err(source);
    assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
    assert_eq!(
        error.message, "Maximum call stack size exceeded",
        "{source}"
    );
}

#[test]
fn cyclic_prototype_proxy_throws_range_error_instead_of_overflow() {
    for source in [
        "const b = {}; Object.setPrototypeOf(b, new Proxy(b, {})); b.x",
        "const b = {}; Object.setPrototypeOf(b, new Proxy(b, {})); b.x = 1",
        "const b = {}; Object.setPrototypeOf(b, new Proxy(b, {})); 'x' in b",
    ] {
        assert_range_error(source);
    }
}

#[test]
fn self_referencing_apply_and_construct_trap_throws_range_error() {
    for source in [
        "const h = {}; const p = new Proxy(() => {}, h); h.apply = p; p()",
        "const h = {}; const p = new Proxy(function () {}, h); h.construct = function () { return new p(); }; new p()",
    ] {
        assert_range_error(source);
    }
}

#[test]
fn recursive_in_loop_get_and_set_traps_throw_range_error() {
    for source in [
        "const p = new Proxy({ a: 1 }, { get(t, k, r) { return r[k]; } }); p.a",
        "const p = new Proxy({ a: 1 }, { set(t, k, v, r) { r[k] = v; return true; } }); p.a = 2",
    ] {
        assert_range_error(source);
    }
}

#[test]
fn reflect_get_has_dense_indices_and_equals_constant_short_long() {
    check(
        r#"
        const a = Array.from({ length: 25 }, (_, i) => i + 1);
        delete a[15];
        const g = (k) => Reflect.get(a, k);
        const h = (k) => Reflect.has(a, k);
        return g('0') === 1 && h('0') === true &&
            g('9') === 10 && h('9') === true &&
            g('10') === 11 && h('10') === true &&
            g('24') === 25 && h('24') === true &&
            g('15') === undefined && h('15') === false &&
            g('00') === undefined && h('00') === false &&
            g('01') === undefined && h('01') === false &&
            g('length') === 25 && h('length') === true &&
            g('25') === undefined && h('25') === false;
        "#,
    );
    check(
        r#"
        const o = { a: 1, b: 2 };
        const first = Reflect.get(o, 'a') === 1 && Reflect.has(o, 'a') === true &&
            Reflect.get(o, 'missing') === undefined && Reflect.has(o, 'missing') === false;
        delete o.b;
        const second = Reflect.get(o, 'b') === undefined && Reflect.has(o, 'b') === false;
        globalThis.__ks_tmp_prop = 42;
        const before = Reflect.get(globalThis, '__ks_tmp_prop') === 42 &&
            Reflect.has(globalThis, '__ks_tmp_prop') === true;
        delete globalThis.__ks_tmp_prop;
        const after = Reflect.get(globalThis, '__ks_tmp_prop') === undefined &&
            Reflect.has(globalThis, '__ks_tmp_prop') === false;
        return first && second && before && after;
        "#,
    );
    check(
        r#"
        const keys = [
            'a',
            'length',
            '__v_raw',
            '__v_' + 'isReactive',
            '__v_isReadonly',
            '__v_isReactive' + '!',
        ];
        const expected = [
            [false, false, false],
            [false, false, false],
            [false, false, true],
            [true, false, false],
            [false, true, false],
            [false, false, false],
        ];
        let ok = true;
        for (let i = 0; i < keys.length; i++) {
            const key = keys[i];
            ok = ok && (key === '__v_isReactive') === expected[i][0] &&
                (key === '__v_isReadonly') === expected[i][1] &&
                (key === '__v_raw') === expected[i][2];
        }
        return ok;
        "#,
    );
}

#[test]
fn reflect_set_inline_overwrite_and_trap_return_slow_checks() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"
            const t = { count: 0, box: null };
            const p = new Proxy(t, {
                set(target, key, val, receiver) {
                    return Reflect.set(target, key, val, receiver);
                },
            });
            function hot(n) {
                let sum = 0;
                for (let i = 0; i < n; i++) {
                    Reflect.set(t, "count", i, p);
                    Reflect.set(t, "box", { v: i + 1 }, p);
                    sum += t.count + t.box.v;
                }
                return sum;
            }
            hot(3);
            "#,
        )
        .expect("setup");
    let before = total(Event::NestedRun);
    assert_eq!(engine.eval_script("hot(20)").expect("loop"), "400");
    if !cfg!(feature = "gc_zeal") {
        assert_eq!(total(Event::NestedRun) - before, 1);
    }
    check(
        r#"
        const out = [];
        const ov = { p0: 0, p1: 1, p2: 2, p3: 3, p4: 4, p5: 5, p6: 6, p7: 7, p8: 8, count: 0 };
        const pov = new Proxy(ov, { set: (t, k, v, r) => Reflect.set(t, k, v, r) });
        out.push(String(Reflect.set(ov, "count", 77, pov)) + ":" + ov.count);

        const proto = { count: 1 };
        const child = Object.create(proto);
        const pproto = new Proxy(proto, { set: (t, k, v, r) => Reflect.set(t, k, v, r) });
        out.push(String(Reflect.set(proto, "count", 555, pproto)) + ":" + child.count);

        const ro = Object.defineProperty({}, "ro", {
            value: 1, writable: false, configurable: true,
        });
        const pro = new Proxy(ro, {});
        out.push(String(Reflect.set(ro, "ro", 2, pro)) + ":" + ro.ro);

        let accVal = 0;
        const acc = Object.defineProperty({}, "a", {
            get() { return accVal; }, set(v) { accVal = v * 2; }, configurable: true,
        });
        const pacc = new Proxy(acc, {});
        out.push(String(Reflect.set(acc, "a", 6, pacc)) + ":" + accVal);

        let defined = 0;
        const dpTarget = { count: 0 };
        const dpHandler = {};
        const dpProxy = new Proxy(dpTarget, dpHandler);
        Reflect.set(dpTarget, "count", 5, dpProxy);
        dpHandler.defineProperty = (t, k, d) => { defined++; return Reflect.defineProperty(t, k, d); };
        Reflect.set(dpTarget, "count", 99, dpProxy);
        out.push(defined + ":" + dpTarget.count);

        const frozen = Object.freeze({ x: 10 });
        const pf = new Proxy(frozen, {
            get: () => 10,
            set: () => true,
            has: () => false,
        });
        out.push(String(pf.x));
        out.push(name(() => {
            const bad = new Proxy(frozen, { get: () => 99 });
            return bad.x;
        }));
        out.push(name(() => { pf.x = 20; return 1; }));
        out.push(name(() => "x" in pf));

        const ext = { x: 1 };
        const pext = new Proxy(ext, { has: () => false });
        out.push(String("x" in pext));

        const falsy = new Proxy({ x: 1 }, { set: () => false });
        falsy.x = 2;
        out.push(String(falsy.x));
        out.push(name(() => { "use strict"; falsy.x = 2; return 1; }));

        return out.join("|") ===
            "true:77|true:555|false:1|true:12|1:99|10|TypeError|TypeError|TypeError|false|1|TypeError";
        "#,
    );
}
