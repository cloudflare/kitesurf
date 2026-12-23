// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops over arrays remember that nothing has changed how arrays iterate. Whatever a page changes
//! after that has to take effect in the very next loop.

use super::{ARRAY_INTACT, MAP_INTACT};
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
    assert_eq!(
        known.map(|(.., flags)| flags & ARRAY_INTACT != 0),
        Some(true)
    );
}

const MAP_SETUP: &str = "
    let closed = 0;
    const m = new Map([[1, 2], [3, 4]]);
    const first = () => { const [a, b] = m.entries().next().value; return '' + a + b };
    const loop = () => { let s = ''; for (const [a, b] of m) s += a + b + ';'; return s };
    const entries = () => { let s = ''; for (const [a, b] of m.entries()) s += a + b + ';'; return s };
    const leave = () => { for (const pair of m) return pair.length };
    const mapIter = Object.getPrototypeOf(m.entries());
    const mapNext = mapIter.next;
    const mapSymbol = Map.prototype[Symbol.iterator];
    const arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
    const arrayNext = arrayIter.next;
    const close = () => { closed++; return {} };
    const attempt = (run) => { try { return run() } catch (e) { return e.name } };
    const all = () => [first, loop, entries, leave].map(attempt).join();
    all(); all();";

const MAP_USUAL: &str = "12,3;7;,3;7;,2";

fn check_map(change: &str, expected: &str) {
    let source =
        format!("(() => {{ {MAP_SETUP} {change}; return [all(), all(), closed].join('|') }})()");
    let actual = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, expected, "{change}");
}

const RETURN_SETUP: &str = "
    let closed = 0;
    const m = new Map([[1, 2], [3, 4]]);
    const close = () => { closed++; return {} };
    const brk = () => { let s = ''; for (const [a, b] of m) { s += a + b; break } return s };
    const ret = () => { for (const [a, b] of m) return a + b };
    const thr = () => { try { for (const [a, b] of m) throw new Error('x') } catch (e) { return e.message } };
    const full = () => { let s = ''; for (const [a, b] of m) s += a + b; return s };
    const pattern = () => { const [a, b] = [1, 2]; return a + b };
    const mapIter = Object.getPrototypeOf(m.entries());
    const arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
    const iteratorProto = Object.getPrototypeOf(mapIter);
    const attempt = (run) => { try { return run() } catch (e) { return e.name } };
    const all = () => [brk, ret, thr, full, pattern].map(attempt).join();
    all(); all();";

const RETURN_VALUES: &str = "3,3,x,37,3";

fn check_return(change: &str, closed: u32) {
    let expected = format!("{RETURN_VALUES}|{RETURN_VALUES}|{closed}");
    let source =
        format!("(() => {{ {RETURN_SETUP} {change}; return [all(), all(), closed].join('|') }})()");
    let actual = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, expected, "{change}");
}

#[test]
fn a_map_loop_notices_every_change_of_what_it_uses() {
    let usual = format!("{MAP_USUAL}|{MAP_USUAL}|0");
    check_map("0", &usual);
    check_map(
        "Map.prototype[Symbol.iterator] = function* () { yield ['x', 9] }",
        "12,x9;,3;7;,2|12,x9;,3;7;,2|0",
    );
    check_map(
        "mapIter.next = function () { const r = mapNext.call(this); if (r.value) r.value[1] *= 2; return r }",
        "14,5;11;,5;11;,2|14,5;11;,5;11;,2|0",
    );
    check_map(
        "delete mapIter.next",
        "TypeError,TypeError,TypeError,TypeError|TypeError,TypeError,TypeError,TypeError|0",
    );
    check_map(
        "Object.defineProperty(mapIter, 'next', { get() { closed++; return mapNext } })",
        &format!("{MAP_USUAL}|{MAP_USUAL}|8"),
    );
    check_map(
        "Array.prototype[Symbol.iterator] = function* () { yield 'xy'; yield 'zw' }",
        "xyzw,xyzw;xyzw;,xyzw;xyzw;,2|xyzw,xyzw;xyzw;,xyzw;xyzw;,2|0",
    );
    check_map(
        "arrayIter.next = function () { const r = arrayNext.call(this); if (typeof r.value === 'number') r.value *= 2; return r }",
        "24,6;14;,6;14;,2|24,6;14;,6;14;,2|0",
    );
    check_map(
        "Map.prototype[Symbol.iterator] = 5; all(); Map.prototype[Symbol.iterator] = mapSymbol",
        &usual,
    );
    check_map("mapIter.next = 5; all(); mapIter.next = mapNext", &usual);
    let mid_array = r#"
(() => {
  const m = new Map([[1, 2], [3, 4]]);
  const out = [];
  let first = true;
  for (const [k, v] of m) {
    out.push(k + ':' + v);
    if (first) {
      first = false;
      Array.prototype[Symbol.iterator] = function* () { yield 'xy'; yield 'zw' };
    }
  }
  return out.join();
})()
"#;
    assert_eq!(eval_fresh(mid_array).expect("mid array"), "1:2,xy:zw");
    let mid_next = r#"
(() => {
  const arrayIter = Object.getPrototypeOf([][Symbol.iterator]());
  const arrayNext = arrayIter.next;
  const m = new Map([[1, 2], [3, 4]]);
  const out = [];
  let first = true;
  for (const [k, v] of m) {
    out.push(k + ':' + v);
    if (first) {
      first = false;
      arrayIter.next = function () {
        const r = arrayNext.call(this);
        if (typeof r.value === 'number') r.value *= 2;
        return r;
      };
    }
  }
  return out.join();
})()
"#;
    assert_eq!(eval_fresh(mid_next).expect("mid next"), "1:2,6:8");
    check_return("mapIter.return = close", 6);
    check_return(
        "Object.defineProperty(mapIter, 'return', { value: close, configurable: true })",
        6,
    );
    check_return("Object.setPrototypeOf(mapIter, { return: close })", 6);
    check_return(
        "mapIter.return = close; all(); delete mapIter.return; closed = 0",
        0,
    );
    check_return("arrayIter.return = close", 12);
    check_return(
        "Object.defineProperty(arrayIter, 'return', { value: close, configurable: true })",
        12,
    );
    check_return("Object.setPrototypeOf(arrayIter, { return: close })", 12);
    check_return(
        "arrayIter.return = close; all(); delete arrayIter.return; closed = 0",
        0,
    );
    check_return("iteratorProto.return = close", 18);
    check_return(
        "Object.defineProperty(iteratorProto, 'return', { value: close, configurable: true })",
        18,
    );
    check_return(
        "iteratorProto.return = close; all(); delete iteratorProto.return; closed = 0",
        0,
    );
    check_return("Object.prototype.return = close", 18);
    check_return(
        "Object.defineProperty(Object.prototype, 'return', { value: close, configurable: true })",
        18,
    );
    check_return(
        "Object.prototype.return = close; all(); delete Object.prototype.return; closed = 0",
        0,
    );
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const mapIter = Object.getPrototypeOf(new Map().entries()); \
             const savedMap = Map.prototype[Symbol.iterator]; \
             const savedNext = mapIter.next; const m = new Map([[1, 2]]); \
             const run = () => { try { for (const [k, v] of m) k + v } catch (e) {} };",
        )
        .expect("setup");
    engine
        .eval_script(
            "Map.prototype[Symbol.iterator] = 5; run(); \
             Map.prototype[Symbol.iterator] = savedMap; run()",
        )
        .expect("map iterator restore");
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & MAP_INTACT != 0),
        Some(true)
    );
    engine
        .eval_script("mapIter.next = 5; run(); mapIter.next = savedNext; run()")
        .expect("map next restore");
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & MAP_INTACT != 0),
        Some(true)
    );
}

#[test]
fn a_map_loop_notices_what_is_special_about_one_map() {
    let own = r#"
(() => {
  const m = new Map([[1, 2], [3, 4]]);
  const out = [];
  for (const [k, v] of m) out.push(k + v);
  m[Symbol.iterator] = function* () { yield ['o', 9] };
  for (const [k, v] of m) out.push(k + v);
  return out.join();
})()
"#;
    assert_eq!(eval_fresh(own).expect("own iterator"), "3,7,o9");
    let sub = r#"
(() => {
  const m = new Map([[1, 2], [3, 4]]);
  class SubMap extends Map { *[Symbol.iterator]() { yield ['s', 8] } }
  const sub = new SubMap([[1, 2], [3, 4]]);
  const out = [];
  for (const [k, v] of m) out.push(k + v);
  for (const [k, v] of sub) out.push(k + v);
  return out.join();
})()
"#;
    assert_eq!(eval_fresh(sub).expect("submap"), "3,7,s8");
    let proto = r#"
(() => {
  const m = new Map([[1, 2], [3, 4]]);
  Object.setPrototypeOf(m, {
    __proto__: Map.prototype,
    [Symbol.iterator]: function* () { yield ['p', 7] },
  });
  const out = [];
  for (const [k, v] of m) out.push(k + v);
  return out.join();
})()
"#;
    assert_eq!(eval_fresh(proto).expect("prototype"), "p7");
    let advanced = r#"
(() => {
  const m = new Map([[1, 'a'], [2, 'b'], [3, 'c']]);
  const it = m.entries();
  const first = it.next().value;
  const out = [];
  for (const [k, v] of it) {
    out.push(k + v);
    if (k === 2) break;
  }
  const after = it.next();
  const tail = [];
  for (const [k, v] of it) tail.push(k + v);
  return [first.join(''), out.join(), after.value.join(''), after.done, tail.join()].join('|');
})()
"#;
    assert_eq!(
        eval_fresh(advanced).expect("advanced entries"),
        "1a|2b|3c|false|"
    );
    let own_next = r#"
(() => {
  const m = new Map([[1, 2], [3, 4]]);
  const it = m.entries();
  const original = it.next;
  let calls = 0;
  it.next = function () { calls++; return original.call(this); };
  const out = [];
  for (const [k, v] of it) out.push(k + v);
  return out.join() + ':' + calls;
})()
"#;
    assert_eq!(eval_fresh(own_next).expect("own next"), "3,7:3");
}

#[test]
fn a_map_pair_loop_creates_no_objects() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const m = new Map(); for (let i = 0; i < 1000; i++) m.set(i, i + 1); \
             let s = 0; function add() { for (const [k, v] of m) s += v }",
        )
        .expect("setup");
    engine.eval_script("add()").expect("warm up");
    let live = engine.realm().vm.heap.live_bytes();
    engine.eval_script("add()").expect("loop");
    let grown = engine.realm().vm.heap.live_bytes().saturating_sub(live);
    assert!(grown < 1000 * 16, "{grown} bytes for 1000 steps");
    let known = engine.realm().vm.array_iteration;
    assert_eq!(known.map(|(.., flags)| flags & MAP_INTACT != 0), Some(true));
}
