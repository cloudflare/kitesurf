// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops over arrays remember that nothing has changed how arrays iterate. Whatever a page changes
//! after that has to take effect in the very next loop.

use crate::{Engine, eval_fresh};

/// Everything runs often enough to be remembered before the page changes something. `closed`
/// counts the calls of a `return` method, which no loop over an array has at first.
const SETUP: &str = "
    let closed = 0;
    const pairs = [[1, 2], [3, 4]];
    const first = () => { const [a, b] = pairs[0]; return '' + a + b };
    const loop = () => { let s = ''; for (const [a, b] of pairs) s += a + b + ';'; return s };
    const leave = () => { for (const pair of pairs) return pair.length };
    const iterator = Object.getPrototypeOf([][Symbol.iterator]());
    const next = iterator.next;
    const close = () => { closed++; return {} };
    const attempt = (run) => { try { return run() } catch (e) { return e.name } };
    const all = () => [first, loop, leave].map(attempt).join();
    all(); all();";

fn check(change: &str, expected: &str) {
    // Twice, because it also remembers that something has changed.
    let source =
        format!("(() => {{ {SETUP} {change}; return [all(), all(), closed].join('|') }})()");
    let actual = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, expected, "{change}");
}

const USUAL: &str = "12,3;7;,2";

#[test]
fn a_loop_notices_every_change_of_what_it_uses() {
    let usual = |closed: u32| format!("{USUAL}|{USUAL}|{closed}");
    check("0", &usual(0));
    check(
        "iterator.next = function () { const r = next.call(this); if (r.value > 0) r.value *= 2; return r }",
        "24,6;14;,2|24,6;14;,2|0",
    );
    check(
        "Array.prototype[Symbol.iterator] = function* () { yield 'xy'; yield 'zw' }",
        "xyzw,xy;zw;,2|xyzw,xy;zw;,2|0",
    );
    check(
        "delete iterator.next",
        "TypeError,TypeError,TypeError|TypeError,TypeError,TypeError|0",
    );
    check(
        "Object.defineProperty(iterator, 'next', { get() { closed++; return next } })",
        &usual(10),
    );
    // One pattern in `first`, two in `loop` and the early end of `leave`, each time.
    for owner in [
        "iterator",
        "Object.getPrototypeOf(iterator)",
        "Object.prototype",
    ] {
        check(&format!("{owner}.return = close"), &usual(8));
        let define = "'return', { value: close, configurable: true }";
        check(
            &format!("Object.defineProperty({owner}, {define})"),
            &usual(8),
        );
        let removed = format!("{owner}.return = close; all(); delete {owner}.return; closed = 0");
        check(&removed, &usual(0));
    }
    check(
        "Object.setPrototypeOf(iterator, { return: close })",
        &usual(8),
    );
}

#[test]
fn a_loop_notices_what_is_special_about_one_array() {
    let changed = "56,11;7;,2";
    let expected = format!("{changed}|{changed}|0");
    check(
        "pairs[0][Symbol.iterator] = function* () { yield 5; yield 6 }",
        &expected,
    );
    check(
        "Object.setPrototypeOf(pairs[0],
            { __proto__: Array.prototype, [Symbol.iterator]: function* () { yield 5; yield 6 } })",
        &expected,
    );
    check(
        "class Pair extends Array { *[Symbol.iterator]() { yield 5; yield 6 } } pairs[0] = Pair.of(1, 2)",
        &expected,
    );
}

#[test]
fn an_original_that_comes_back_is_as_good_as_before() {
    let restored = format!("{USUAL}|{USUAL}|0");
    check(
        "iterator.next = () => ({ done: true }); all(); iterator.next = next",
        &restored,
    );
    check(
        "const values = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = 5;
         all(); Array.prototype[Symbol.iterator] = values",
        &restored,
    );
}

/// The pattern starts while nothing has a `return` method, and must call the one that it finds
/// when it ends.
#[test]
fn a_change_in_the_middle_of_a_pattern_counts() {
    check(
        "{ const [a = (iterator.return = close, 5)] = [undefined, 1]; delete iterator.return;
           if (a !== 5 || closed !== 1) throw 0; closed = 0 }",
        &format!("{USUAL}|{USUAL}|0"),
    );
}

#[test]
fn a_usual_loop_is_remembered_as_such() {
    let mut engine = Engine::new().expect("engine");
    let source = "let s = 0; const pair = [1, 2];
        for (let i = 0; i < 5; i++) { const [a, b] = pair; s += a + b } s";
    assert_eq!(engine.eval_script(source).expect("first"), "15");
    let known = engine.realm().vm.array_iteration;
    assert_eq!(known.map(|(.., intact)| intact), Some(true));
}
