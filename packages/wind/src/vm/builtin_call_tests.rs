// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shortcuts on the way into built-ins: methods of strings, `typeof`, appending to arrays and
//! property keys. Each case first warms its site, and then changes what the site relied on.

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
