// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shortcuts on the way into built-ins: methods of strings, `typeof`, appending to arrays and
//! property keys. Each case first warms its site, and then changes what the site relied on.

use alloc::format;
use alloc::string::ToString;

use crate::Engine;
use crate::counters::{Event, total};

fn check(source: &str) {
    let result = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

#[test]
fn string_methods_follow_changes_to_the_prototypes() {
    for source in [
        "const f = (s) => s.at(0), out = []; for (let i = 0; i < 3; i++) out.push(f('ab'));
            const old = String.prototype.at; String.prototype.at = function (i) { return 'new' + i };
            out.push(f('ab')); String.prototype.at = old; out.push(f('ab')); return out.join() === 'a,a,a,new0,a'",
        "const f = (s) => s.extra; const out = [f('a'), f('a')]; Object.prototype.extra = 1; out.push(f('a'));
            String.prototype.extra = 2; out.push(f('a')); delete String.prototype.extra; out.push(f('a'));
            delete Object.prototype.extra; out.push(f('a')); return out.join() === ',,1,2,1,'",
        "const f = (s) => s.self; Object.defineProperty(String.prototype, 'self', { get() { 'use strict'; return typeof this + this.length }, configurable: true });
            const out = [f('a'), f('ab'), f('abc')]; delete String.prototype.self; return out.join() === 'string1,string2,string3' && f('a') === undefined",
        "const f = (x) => x.toString(), out = []; for (const x of ['s', 5, 's', { toString() { return 'o' } }, 's', true, 't', [1, 2], 's'])
            out.push(f(x)); return out.join('|') === 's|5|s|o|s|true|t|1,2|s'",
        "const f = (x) => x.length, out = []; for (const x of [{ length: 7 }, 'abc', [1], 'abcd', { a: 1, length: 8 }, 'a', '', new String('xy')])
            out.push(f(x)); return out.join() === '7,3,1,4,8,1,0,2'",
        "const f = (x) => x.at, out = []; for (const x of ['a', { at: 1 }, 'b', Object.create({ at: 2 }), 'c', [], 'd'])
            out.push(f(x) === String.prototype.at ? 's' : typeof f(x)); return out.join() === 's,number,s,number,s,function,s'",
        "const f = (s) => s.trim(); f(' a'); f(' a'); let error; String.prototype.trim = 1;
            try { f(' a') } catch (e) { error = e } return error instanceof TypeError",
    ] {
        check(&format!("(() => {{ {source} }})()"));
    }
}

#[test]
fn a_string_method_is_looked_up_once() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("function f(n) { let s = 0; for (let i = 0; i < n; i++) s += 'abc'.charCodeAt(1); return s }")
        .expect("setup");
    let before = total(Event::ReadMiss);
    assert_eq!(engine.eval_script("f(50)").expect("run"), "4900");
    assert!(total(Event::ReadMiss) - before <= 2);
}

#[test]
fn typeof_results_survive_collections() {
    check(
        "(() => { const values = [undefined, null, true, 1, 1.5, 'a', Symbol(), 1n, {}, [], () => 1, Math.max, class {}];
            const names = () => values.map((v) => typeof v).join();
            const first = names(); let garbage;
            for (let i = 0; i < 3000; i++) garbage = { i, text: 'x' + i };
            return names() === first && typeof missing === 'undefined'
                && first === 'undefined,object,boolean,number,number,string,symbol,bigint,object,object,function,function,function' })()",
    );
}

#[test]
fn appends_meet_indices_that_prototypes_gain_later() {
    for add in [
        "a.push(v)",
        "a[a.length] = v",
        "a.push(v, v)",
        "a.splice(a.length, 0, v)",
        "Reflect.set(a, a.length, v)",
    ] {
        check(&format!(
            "(() => {{ const add = (a, v) => {{ {add} }}, warm = []; let log = '';
                for (let i = 0; i < 20; i++) add(warm, i);
                const step = (target, attributes) => {{
                    Object.defineProperty(target, 3, {{ configurable: true, ...attributes }});
                    const list = [0, 1, 2]; add(list, 9);
                    delete target[3];
                    const after = [0, 1, 2]; add(after, 9);
                    log += Object.hasOwn(list, 3) + ',' + (after[3] === 9) + ';';
                }};
                const set = {{ get() {{ return 5 }}, set(v) {{ log += 'set' + v + ',' }} }};
                step(Array.prototype, set); step(Object.prototype, set);
                return log === 'set9,false,true;set9,false,true;' || log }})()"
        ));
    }
}

#[test]
fn appends_respect_the_array_itself() {
    for source in [
        "'use strict'; const f = (a) => { a[a.length] = 1 }; f([]); f([1]); f([1]); const out = [];
            for (const lock of [Object.freeze, Object.seal, Object.preventExtensions, (a) => Object.defineProperty(a, 'length', { writable: false })])
                { const a = [1, 2]; lock(a); try { f(a); out.push('added') } catch (e) { out.push(e.name + a.length) } }
            return out.join() === 'TypeError2,TypeError2,TypeError2,TypeError2' || out.join()",
        "const a = []; for (let i = 0; i < 9; i++) a[i] = i; a[9] = 1.5; a[10] = 'x'; a[12] = 1;
            return a.length === 13 && !(11 in a) && a.slice(0, 11).join() === '0,1,2,3,4,5,6,7,8,1.5,x'",
        "class L extends Array {} const l = new L; for (let i = 0; i < 9; i++) { l[i] = i; l.push(i) }
            return l.length === 10 && l instanceof L && l[8] === 8 && l[9] === 8",
        "const p = [1, 2, 3]; const a = Object.setPrototypeOf([], p); a[0] = 7; a.push(8); p.push(4); a.push(9);
            return a.join() === '7,8,9' && p.join() === '1,2,3,4'",
        "const a = Object.setPrototypeOf([], new Proxy([], { set(t, k, v, r) { return Reflect.defineProperty(r, k, { value: v + 1, configurable: true, writable: true }) } }));
            a[0] = 1; a[1] = 2; return a[0] === 2 && a[1] === 3",
    ] {
        check(&format!("(() => {{ {source} }})()"));
    }
}

#[test]
fn filling_a_hole_asks_the_prototypes() {
    for source in [
        "const f = (a) => { for (let i = 0; i < 4; i++) a[i] = i * 2; return a.join() };
            return f(new Array(4)) === '0,2,4,6' && f(new Array(5000)).startsWith('0,2,4,6,,') && f([, , 1, , 2]) === '0,2,4,6,2'",
        "const log = [], fill = (a) => { a[1] = 7; return Object.hasOwn(a, 1) }; fill([0, , 2]);
            Object.defineProperty(Array.prototype, 1, { configurable: true, set(v) { log.push(v) }, get() { return 5 } });
            const own = fill([0, , 2]); delete Array.prototype[1];
            return !own && log.join() === '7' && fill([0, , 2])",
        "const a = new Array(3); Object.preventExtensions(a); a[1] = 1;
            const b = Object.setPrototypeOf(new Array(3), [9, 9]); b[0] = 1; b[2] = 1;
            return !(1 in a) && b.join() === '1,9,1'",
    ] {
        check(&format!("(() => {{ {source} }})()"));
    }
}

#[test]
fn own_property_checks_accept_every_kind_of_key() {
    check(
        "(() => { const o = { a: 1, 'é': 2, '取': 3, 7: 4, '07': 5, ab: 6, [Symbol.iterator]: 7 };
            const rope = (x, y) => x + y, cut = 'xaby'.slice(1, 3);
            const own = ['a', 'é', '取', '7', 7, '07', rope('a', 'b'), cut, Symbol.iterator, { toString: () => 'a' }];
            const missing = ['b', 'É', 'Ã©', '8', 8, '007', '-7', rope('b', 'a'), Symbol.asyncIterator, 'toString', null];
            return own.every((k) => o.hasOwnProperty(k) && Object.hasOwn(o, k))
                && !missing.some((k) => o.hasOwnProperty(k) || Object.hasOwn(o, k)) })()",
    );
}
