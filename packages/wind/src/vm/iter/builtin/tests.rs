// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Loops over arrays remember that nothing has changed how arrays iterate. Whatever a page changes
//! after that has to take effect in the very next loop.

use super::{ARRAY_INTACT, GENERATOR_INTACT, GENERATOR_RETURN_INTACT, MAP_INTACT};
use crate::{DefaultHost, Engine, eval_fresh};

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

#[test]
fn packed_array_steps_cover_all_representations_and_empty() {
    let script = r#"
(() => {
  const out = [];
  for (const x of [1, 2, 3]) out.push(x);
  for (const x of [1.5, -0, 2.5]) out.push(Object.is(x, -0) ? "-0" : x);
  for (const x of ["a", null, undefined, true]) out.push(String(x));
  let emptyCount = 0;
  for (const x of []) emptyCount++;
  const [e0, e1] = [];
  const [s0, s1, s2] = [7];
  const tagged = [10, 20];
  tagged.extra = 99;
  const tagOut = [];
  for (const x of tagged) tagOut.push(x);
  return [
    out.join(","),
    emptyCount,
    `${e0},${e1}`,
    `${s0},${s1},${s2}`,
    tagOut.join(","),
  ].join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("packed representations"),
        "1,2,3,1.5,-0,2.5,a,null,undefined,true|0|undefined,undefined|7,undefined,undefined|10,20"
    );
}

#[test]
fn array_for_of_follows_mutations_holes_and_getters() {
    let script = r#"
(() => {
  const grow = [1, 2];
  const growOut = [];
  for (const x of grow) {
    growOut.push(x);
    if (x === 1) grow.push(3);
  }
  const shrink = [1, 2, 3, 4];
  const shrinkOut = [];
  for (const x of shrink) {
    shrinkOut.push(x);
    if (x === 2) shrink.length = 2;
  }
  const promote = [1, 2, 3];
  const promoteOut = [];
  for (const x of promote) {
    promoteOut.push(x);
    if (x === 1) promote[1] = 2.5;
    if (x === 2.5) promote[2] = "z";
  }
  const hole = [1, 2, 3];
  const holeOut = [];
  Array.prototype[1] = "fromProto";
  try {
    for (const x of hole) {
      holeOut.push(x);
      if (x === 1) delete hole[1];
    }
  } finally {
    delete Array.prototype[1];
  }
  const sparse = [1];
  sparse[1500] = 2;
  let sparseCount = 0;
  let sparseDefined = 0;
  for (const x of sparse) {
    sparseCount++;
    if (x !== undefined) sparseDefined += x;
  }
  const getterArr = [1, 2, 3];
  let getterHits = 0;
  const getterOut = [];
  for (const x of getterArr) {
    getterOut.push(x);
    if (x === 1) {
      Object.defineProperty(getterArr, 1, {
        get() { getterHits++; return 20; },
        configurable: true,
      });
    }
  }
  const dictArr = [4, 5];
  Object.defineProperty(dictArr, "length", { writable: false });
  const dictOut = [];
  for (const x of dictArr) dictOut.push(x);
  return [
    growOut.join(","),
    shrinkOut.join(","),
    promoteOut.join(","),
    holeOut.join(","),
    `${sparseCount}:${sparseDefined}`,
    `${getterOut.join(",")}:${getterHits}`,
    dictOut.join(","),
  ].join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("mutations holes getters"),
        "1,2,3|1,2|1,2.5,z|1,fromProto,3|1501:3|1,20,3:1|4,5"
    );
}

#[test]
fn array_for_of_mid_loop_prototype_changes_and_close() {
    let script = r#"
(() => {
  const proto = Object.getPrototypeOf([][Symbol.iterator]());
  const origNext = proto.next;
  const log = [];
  try {
    for (const x of [1, 2, 3]) {
      log.push(x);
      if (x === 1) {
        proto.next = () => ({ value: 99, done: true });
        proto.return = () => { log.push("ret-break"); return { done: true }; };
      }
      if (x === 2) break;
    }
  } finally {
    proto.next = origNext;
    delete proto.return;
  }
  let throwClosed = 0;
  let caught = "";
  try {
    for (const x of [1, 2, 3]) {
      if (x === 1) {
        proto.return = () => { throwClosed++; return { done: true }; };
        throw new Error("body");
      }
    }
  } catch (e) {
    caught = e.message;
  } finally {
    delete proto.return;
  }
  let getterThrowClosed = 0;
  let getterCaught = "";
  const bad = [1, 2];
  Object.defineProperty(bad, 1, {
    get() { throw new Error("step"); },
    configurable: true,
  });
  proto.return = () => { getterThrowClosed++; return { done: true }; };
  try {
    for (const x of bad) {}
  } catch (e) {
    getterCaught = e.message;
  } finally {
    delete proto.return;
  }
  function* gen() { yield 10; yield 20; }
  const mixed = [];
  for (const src of [
    [1, 2],
    gen(),
    new Uint8Array([3, 4]),
    new Map([["k", 5]]),
    {
      [Symbol.iterator]() {
        let i = 0;
        return {
          next: () => (i < 2 ? { value: 6 + i++, done: false } : { done: true }),
        };
      },
    },
  ]) {
    for (const v of src) mixed.push(Array.isArray(v) ? v.join(":") : v);
  }
  let nullErr = "";
  try { for (const x of null) {} } catch (e) { nullErr = e.name; }
  return [
    log.join(","),
    `${caught}:${throwClosed}`,
    `${getterCaught}:${getterThrowClosed}`,
    mixed.join(","),
    nullErr,
  ].join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("mid-loop prototype changes"),
        "1,2,ret-break|body:1|step:0|1,2,10,20,3,4,k:5,6,7|TypeError"
    );
}

#[test]
fn plain_array_for_of_creates_no_objects() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const list = Array(1000).fill(1); let s = 0; \
             function add() { for (const v of list) s += v }",
        )
        .expect("setup");
    engine.eval_script("add()").expect("warm up");
    let live = engine.realm().vm.heap.live_bytes();
    engine.eval_script("add()").expect("loop");
    let grown = engine.realm().vm.heap.live_bytes().saturating_sub(live);
    assert!(grown < 1000 * 16, "{grown} bytes for 1000 steps");
    assert_eq!(engine.eval_script("s").expect("sum"), "2000");
    let known = engine.realm().vm.array_iteration;
    assert_eq!(
        known.map(|(.., flags)| flags & ARRAY_INTACT != 0),
        Some(true)
    );
}

#[test]
fn generator_for_of_and_yield_star_track_prototype_integrity() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script(
                "function* inner() { yield 1; yield 2; } \
                 function* outer() { yield* inner(); } \
                 let s = 0; for (const v of outer()) s += v; s",
            )
            .expect("warm generator loop"),
        "3"
    );
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & GENERATOR_INTACT != 0),
        Some(true)
    );
    let mutations = r#"
(() => {
  function* inner() { yield 1; yield 2; }
  function* outer() { yield* inner(); }
  const collect = (gen) => {
    const out = [];
    for (const v of gen) out.push(v);
    return out.join(",");
  };
  const baseline = collect(outer());
  const g = inner();
  const ownNext = g.next;
  const innerProto = inner.prototype;
  const genProto = Object.getPrototypeOf(innerProto);
  const generatorNext = genProto.next;
  const iteratorProto = Object.getPrototypeOf(genProto);
  const iteratorSelf = iteratorProto[Symbol.iterator];
  innerProto.next = function () { return { value: 0, done: true }; };
  const mutatedProto = collect(outer());
  delete innerProto.next;
  g.next = function () { return { value: 0, done: true }; };
  const mutatedOwn = collect(g);
  g.next = ownNext;
  const afterOwn = collect(g);
  const ownCheck = g.next === ownNext;
  let wrapped = "";
  genProto.next = function () { return generatorNext.call(this); };
  iteratorProto[Symbol.iterator] = function () { return iteratorSelf.call(this); };
  try {
    wrapped = collect(outer());
  } finally {
    genProto.next = generatorNext;
    iteratorProto[Symbol.iterator] = iteratorSelf;
  }
  const restored = genProto.next === generatorNext
    && iteratorProto[Symbol.iterator] === iteratorSelf;
  return [baseline, mutatedProto, mutatedOwn, afterOwn, ownCheck, wrapped, restored].join("|");
})()
"#;
    assert_eq!(
        eval_fresh(mutations).expect("generator mutations"),
        "1,2|||1,2|true|1,2|true"
    );
    engine
        .eval_script(
            "Object.getPrototypeOf(inner.prototype).next = () => ({ value: 0, done: true })",
        )
        .expect("mutate generator prototype");
    assert_eq!(
        engine
            .eval_script("for (const v of inner()) s += v; s")
            .expect("mutated generator loop"),
        "3"
    );
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & GENERATOR_INTACT != 0),
        Some(false)
    );
}

#[test]
fn map_early_exit_calls_return_when_added_mid_loop() {
    let script = r#"
(() => {
  const m = new Map([[1, 10], [2, 20], [3, 30]]);
  let sum = 0;
  for (const [k, v] of m) {
    sum += v;
    if (k === 1) break;
  }
  let second = 0;
  let closed = 0;
  const mapIterProto = Object.getPrototypeOf(m.entries());
  try {
    for (const [k, v] of m) {
      second += v;
      if (k === 2) {
        mapIterProto.return = () => { closed++; return { done: true }; };
        break;
      }
    }
  } finally {
    delete mapIterProto.return;
  }
  return [sum, second, closed].join(",");
})()
"#;
    assert_eq!(eval_fresh(script).expect("map early exit"), "10,30,1");
}

#[test]
fn pure_literal_generator_defaults_skip_prologue_and_match_v8() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "function* range(a, b, step = 1) {\n\
             for (let i = a; i < b; i += step) yield i;\n\
             }",
        )
        .expect("define range");
    // The defining script's chunk is dead once it returns; collect first so GC-zeal
    // variants cannot sweep it during the measured eval.
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let chunks_before = engine.realm().vm.chunks.len();
    assert_eq!(
        engine
            .eval_script("let s = 0; for (const v of range(0, 5)) s += v; s")
            .expect("loop"),
        "10"
    );
    assert_eq!(engine.realm().vm.chunks.len(), chunks_before + 1);
    let script = r#"
(() => {
  function* range(a, b, step = 1) {
    for (let i = a; i < b; i += step) yield i;
  }
  function* down(a, b = 4, step = -1) {
    for (let i = a; i >= b; i += step) yield i;
  }
  function* vals(a = "hi", b = false, c = null, d = 2n) {
    yield a; yield b; yield c; yield d;
  }
  function* shad(a = 1) { var a = a + 10; yield a; }
  const g1 = range(0, 5);
  const r1 = g1.return(99);
  const preReturn = `${r1.value}:${r1.done}:${g1.next().done}`;
  const g2 = range(0, 5);
  let thrown = "";
  try { g2.throw("e1"); } catch (e) { thrown = e; }
  const log = [];
  function* side(x = (log.push("def"), 1)) {
    log.push("body");
    yield x;
  }
  const g3 = side();
  log.push("after");
  g3.next();
  let shadowed;
  {
    let undefined = 7;
    function* sh(a = undefined) { yield a; }
    const g4 = sh();
    undefined = 8;
    shadowed = g4.next().value;
  }
  function* refParam(a, b = a + 1) { yield b; }
  function* destr({ a } = { a: 5 }) { yield a; }
  return [
    range.length,
    [...range(0, 5)].join(),
    [...range(0, 5, undefined)].join(),
    [...range(0, 5, 2)].join(),
    [...range(0, 5, 2, 99)].join(),
    [...down(5)].join(),
    [...vals()].map(String).join(":"),
    [...shad()].join(),
    preReturn,
    thrown,
    log.join(","),
    shadowed,
    [...refParam(4)].join(),
    [...destr()].join(),
  ].join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("pure defaults"),
        "2|0,1,2,3,4|0,1,2,3,4|0,2,4|0,2,4|5,4|hi:false:null:2|11|99:true:true|e1|def,after,body|7|5|5"
    );
}

#[test]
fn generator_early_exit_fast_close_and_fallbacks() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "function* range(a, b, step = 1) {\n\
             for (let i = a; i < b; i += step) yield i;\n\
             }\n\
             let s = 0;\n\
             function run() {\n\
               for (let i = 0; i < 1000; i++) {\n\
                 for (const v of range(0, 1000)) {\n\
                   s += v;\n\
                   if (v === 2) break;\n\
                 }\n\
               }\n\
             }",
        )
        .expect("setup");
    assert_eq!(engine.eval_script("run(); s").expect("first"), "3000");
    let known = engine.realm().vm.array_iteration;
    assert_eq!(
        known.map(|(.., flags)| flags & GENERATOR_RETURN_INTACT != 0),
        Some(true)
    );
    assert_eq!(engine.eval_script("run(); s").expect("second"), "6000");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    engine
        .eval_script(
            "Object.getPrototypeOf(range.prototype).return =\n\
             () => ({ value: 0, done: true })",
        )
        .expect("mutate generator return");
    assert_eq!(
        engine
            .eval_script("for (const v of range(0, 5)) { if (v === 1) break; } 0")
            .expect("mutated close"),
        "0"
    );
    let known = engine.realm().vm.array_iteration;
    assert_eq!(
        known.map(|(.., flags)| flags & GENERATOR_RETURN_INTACT != 0),
        Some(false)
    );
    let script = r#"
(() => {
  function* range(a, b, step = 1) {
    for (let i = a; i < b; i += step) yield i;
  }
  const res = [];
  {
    const g = range(1, 5);
    const vals = [];
    for (const v of g) { vals.push(v); if (v === 2) break; }
    res.push(vals.join(",") + ":" + g.next().done);
  }
  {
    const g = range(0, 5);
    let x = 0;
    for (const v of g) {
      const inner = range(10, 11);
      x = inner.next().value;
      break;
    }
    res.push(x + ":" + g.next().done);
  }
  {
    const g = range(1, 2);
    const vals = [];
    for (const v of g) {
      vals.push(v);
      vals.push(g.next().done);
      break;
    }
    res.push(vals.join(",") + ":" + g.next().done);
  }
  {
    let closed = 0;
    function* fin() { try { yield 1; yield 2; } finally { closed++; } }
    for (const v of fin()) break;
    res.push(closed);
  }
  {
    let closed = 0;
    function* inner() { try { yield 1; yield 2; } finally { closed++; } }
    function* outer() { yield* inner(); }
    for (const v of outer()) break;
    res.push(closed);
  }
  {
    const g = range(0, 5);
    let caught = "";
    try { for (const v of g) { if (v === 0) throw "stop"; } } catch (e) { caught = e; }
    res.push(caught + ":" + g.next().done);
  }
  {
    let closed = 0;
    const g = range(0, 5);
    g.return = () => { closed++; return { value: 0, done: true }; };
    for (const v of g) break;
    res.push(closed);
  }
  {
    let closed = 0;
    function* customFn() { yield 1; yield 2; }
    customFn.prototype.return = () => { closed++; return { value: 0, done: true }; };
    for (const v of customFn()) break;
    res.push(closed);
  }
  {
    let closed = 0;
    const genProto = Object.getPrototypeOf(range.prototype);
    const originalReturn = genProto.return;
    genProto.return = function () { closed++; return { value: 0, done: true }; };
    try {
      for (const v of range(0, 5)) break;
    } finally {
      genProto.return = originalReturn;
    }
    res.push(closed);
  }
  {
    const g = range(0, 5);
    const vals = [];
    for (const v of g) { vals.push(v); if (v === 1) break; }
    res.push(vals.join(",") + ":" + [...g].length);
  }
  {
    const order = [];
    function* genInner() {
      try { yield 1; yield 2; } finally { order.push("inner"); }
    }
    function* genOuter() {
      try { yield 10; yield 20; } finally { order.push("outer"); }
    }
    outerLabel:
    for (const x of genOuter()) {
      for (const y of genInner()) {
        if (y === 1) break outerLabel;
      }
    }
    res.push(order.join(","));
  }
  return res.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("early exit fallbacks"),
        "1,2:true|10:true|1,true:true|1|1|stop:true|1|1|1|0,1:0|inner,outer"
    );
}
