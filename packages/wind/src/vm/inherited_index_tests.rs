// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Assignments to an index or a `length` that a prototype has. The specification asks the whole
//! chain first, whatever the engine keeps such properties in.

use alloc::format;
use alloc::string::String;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

/// Runs `body` with an object `o` made by each of the ways to inherit from `p`, first in sloppy
/// and then in strict code. All ways must agree, and the common result is returned.
fn assign(prototype: &str, body: &str) -> String {
    let source = format!(
        "const makers = [(p) => Object.create(p), (p) => {{ const o = Object.create(p); o[2] = 'own'; return o }},
             (p) => {{ const o = Object.create(p); o.name = 'own'; return o }}, (p) => Object.setPrototypeOf([], p),
             (p) => Object.setPrototypeOf(['a', , 'c'], p), (p) => Object.setPrototypeOf(new (class {{}}), p)];
         const loose = (o, i, v, log) => {{ {body} }}, strict = (o, i, v, log) => {{ 'use strict'; {body} }};
         const seen = makers.map((make) => [loose, strict].map((f) => {{ const log = [];
             const p = ((log) => {{ {prototype} }})(log), o = make(p); let end; log.length = 0;
             try {{ end = f(o, 1, 'new', log) }} catch (e) {{ end = e.name }}
             return [end, Object.hasOwn(o, 1), String(o[1]), ...log].join() }}).join(' | '));
         new Set(seen).size === 1 ? seen[0] : seen.join(' differs from ')"
    );
    eval(&source)
}

#[test]
fn an_inherited_element_decides_about_an_assignment() {
    for (prototype, expected) in [
        ("return [0, 1]", "new,true,new | new,true,new"),
        ("return { 1: 1 }", "new,true,new | new,true,new"),
        ("return Object.seal([0, 1])", "new,true,new | new,true,new"),
        (
            "return Object.freeze([0, 1])",
            "1,false,1 | TypeError,false,1",
        ),
        (
            "return Object.freeze({ 1: 1 })",
            "1,false,1 | TypeError,false,1",
        ),
        (
            "return Object.create(Object.freeze([0, 1]))",
            "1,false,1 | TypeError,false,1",
        ),
        (
            "return Object.freeze([0, , 2])",
            "new,true,new | new,true,new",
        ),
        (
            "return Object.defineProperty([], 1, { value: 1 })",
            "1,false,1 | TypeError,false,1",
        ),
        (
            "return Object.defineProperty({}, 1, { get: () => 'got', set: (v) => log.push(v) })",
            "got,false,got,new | got,false,got,new",
        ),
        (
            "return Object.defineProperty([0], 1, { get: () => 'got' })",
            "got,false,got | TypeError,false,got",
        ),
        // The nearer property counts, and it is an element here.
        (
            "return Object.setPrototypeOf([0, 1], Object.defineProperty({}, 1, { set: () => log.push(0) }))",
            "new,true,new | new,true,new",
        ),
        (
            "return Object.freeze(Object.setPrototypeOf([0, 1], Object.defineProperty({}, 1, { set: () => log.push(0) })))",
            "1,false,1 | TypeError,false,1",
        ),
        (
            "return (function () { return arguments })(0, 1)",
            "new,true,new | new,true,new",
        ),
        (
            "return Object.freeze((function (a, b) { return arguments })(0, 1))",
            "1,false,1 | TypeError,false,1",
        ),
        (
            "return new Proxy({}, { set: (t, k, v) => { log.push(k, v); return true } })",
            ",false,undefined,1,new | ,false,undefined,1,new",
        ),
    ] {
        assert_eq!(
            assign(prototype, "o[i] = v; return o[i]"),
            expected,
            "{prototype}"
        );
        assert_eq!(
            assign(prototype, "o['' + i] = v; return o[i]"),
            expected,
            "{prototype}"
        );
    }
}

#[test]
fn reflect_and_array_methods_ask_the_prototypes_too() {
    for (source, expected) in [
        (
            "const o = Object.create(Object.freeze([1])); [Reflect.set(o, 0, 5), Object.hasOwn(o, 0), o[0]].join()",
            "false,false,1",
        ),
        (
            "const o = Object.setPrototypeOf([], Object.freeze([1])), seen = [];
             for (const f of [() => o.push(5), () => o.unshift(5), () => Array.prototype.fill.call({ length: 1, __proto__: Object.freeze([1]) }, 5)])
                 try { seen.push(f()) } catch (e) { seen.push(e.name) } [seen, o.length].join()",
            "TypeError,TypeError,TypeError,0",
        ),
        (
            "Object.defineProperty(Array.prototype, 0, { set() { throw new RangeError }, configurable: true });
             let seen = ''; for (const f of [() => { const a = []; a[0] = 1; return a.length }, () => [].push(1), () => [7].length, () => [1, 2].map((x) => x)[0]])
                 try { seen += f() + ',' } catch (e) { seen += e.name + ',' }
             delete Array.prototype[0]; seen",
            "RangeError,RangeError,1,1,",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

#[test]
fn an_inherited_length_can_be_read_only() {
    for (prototype, expected) in [
        ("[1, 2]", "9,true"),
        ("Object.freeze([1, 2])", "2,false"),
        (
            "Object.defineProperty([1, 2], 'length', { writable: false })",
            "2,false",
        ),
        (
            "Object.defineProperty([1, 2], 'length', { writable: true })",
            "9,true",
        ),
    ] {
        let source = format!(
            "const o = Object.create({prototype}); o.length = 9; [o.length, Object.hasOwn(o, 'length')].join()"
        );
        assert_eq!(eval(&source), expected, "{prototype}");
    }
}

/// The loop writes to an object that has only elements itself, and a new index can still belong to
/// a prototype.
#[test]
fn an_object_with_only_numbered_keys_asks_the_prototypes() {
    let source = "const seen = [], log = [], below = (p) => { const o = Object.create(p); o[2] = 'own'; return o };
        const proto = Object.defineProperties({}, { 30: { get: () => 'got', set(v) { log.push(v) } }, 31: { value: 'fixed' } });
        const trap = new Proxy({}, { set(t, k, v, r) { log.push(k); return Reflect.set(t, k, v, r) } });
        for (const p of [proto, trap, {}]) { const o = below(p);
            for (const i of [30, 31, 2, 3]) { o[i] = i; o[i] = i + 1 }
            seen.push(Object.keys(o).join('+') + ':' + o[30] + o[31] + o[2] + o[3]) }
        const text = new String('ab'); text[5] = 1; text[0] = 'x'; seen.push(text[0] + text[5]);
        seen.join() + '|' + log.join()";
    let expected = "2+3:gotfixed34,2+3+30+31:313234,2+3+30+31:313234,a1|30,31,2,30,31,3";
    assert_eq!(eval(source), expected);
}
