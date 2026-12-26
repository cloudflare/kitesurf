// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{
    ARRAY_ITER_SELF_INTACT, GENERATOR_RETURN_INTACT, MAP_ITER_SELF_INTACT, SET_ITER_SELF_INTACT,
    STRING_INTACT, TYPED_ARRAY_INTACT,
};
use crate::{DefaultHost, Engine, eval_fresh};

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

#[test]
fn plain_typed_array_recognises_untouched_typed_arrays() {
    let mut engine = Engine::new().expect("engine");
    let setup =
        "var bytes = new Uint8Array([1, 2]); var sub = new (class extends Uint8Array {})([1]);";
    engine.eval_script(setup).expect("setup");
    let plain = |engine: &mut Engine, name: &str| {
        let vm = &mut engine.realm_mut().vm;
        let atom = vm.atoms.intern(name);
        let value = vm.global_binding(atom).expect("binding").value;
        super::plain_typed_array(vm, value.as_object().expect("object"))
    };
    assert!(plain(&mut engine, "bytes") && !plain(&mut engine, "sub"));
    let patch = "Object.getPrototypeOf(Uint8Array.prototype)[Symbol.iterator] = () => [9][Symbol.iterator]();";
    engine.eval_script(patch).expect("patch");
    assert!(!plain(&mut engine, "bytes"));
}

#[test]
fn string_flag_follows_prototype_writes() {
    let mut engine = Engine::new().expect("engine");
    let flag = |engine: &mut Engine, change: &str| {
        let source = format!("{change} var s = 0; for (const c of 'ab') s++; s");
        engine.eval_script(&source).expect("loop");
        let known = engine.realm().vm.array_iteration;
        known.map(|(.., flags)| flags & STRING_INTACT != 0)
    };
    assert_eq!(flag(&mut engine, ""), Some(true));
    let patch = "var saved = String.prototype[Symbol.iterator]; \
        String.prototype[Symbol.iterator] = () => ['z'][Symbol.iterator]();";
    assert_eq!(flag(&mut engine, patch), Some(false));
    assert_eq!(
        flag(&mut engine, "String.prototype[Symbol.iterator] = saved;"),
        Some(true)
    );
    let next = "var proto = Object.getPrototypeOf(''[Symbol.iterator]()), savedNext = proto.next;";
    assert_eq!(flag(&mut engine, next), Some(true));
    let patched_next = "proto.next = function () { return savedNext.call(this) };";
    assert_eq!(flag(&mut engine, patched_next), Some(false));
    assert_eq!(flag(&mut engine, "proto.next = savedNext;"), Some(true));
}

#[test]
fn loops_over_arguments_and_string_pairs_walk_in_place() {
    let script = r#"
(() => {
  const out = [];
  const collect = (s) => { let r = ""; for (const c of s) r += c + ","; return r };
  out.push(collect("a😀b"));
  const [first, second] = "a😀b";
  const [pairA, pairB] = "😀b";
  out.push(first + ":" + second + ":" + pairA + ":" + pairB);
  out.push((function () { let s = 0; for (const x of arguments) s += x; return s })(1, 2, 3));
  out.push((function () {
    arguments[Symbol.iterator] = function* () { yield 7; };
    let s = 0; for (const x of arguments) s += x; return s;
  })(1, 2));
  return out.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("arguments and strings"),
        "a,😀,b,|a:😀:😀:b|6|7"
    );
}

#[test]
fn mapped_arguments_keep_their_live_values() {
    let script = r#"
(() => {
  const out = [];
  function walk(a, b) {
    const seen = [];
    for (const x of arguments) {
      seen.push(x);
      if (x === 1) b = 42;
    }
    return seen.join(",");
  }
  out.push(walk(1, 2, 3));
  function read(a, b) {
    a = 7;
    return Array.from(arguments).join(",") + "|" + [...arguments].join(",");
  }
  out.push(read(1, 2));
  function quiet(a, b) {
    return Array.from(arguments).join(",") + "|" + [...arguments].join(",");
  }
  out.push(quiet(4, 5));
  return out.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("mapped arguments"),
        "1,42,3|7,2|7,2|4,5|4,5"
    );
}

#[test]
fn string_loops_walk_code_points_and_notice_changes() {
    let script = r#"
(() => {
  const out = [];
  const collect = (s) => { let r = ""; for (const c of s) r += c + ";"; return r };
  out.push(collect("ab"));
  out.push(collect("a😀b"));
  out.push(collect("he" + "llo"));
  const strIter = Object.getPrototypeOf(""[Symbol.iterator]());
  const next = strIter.next;
  strIter.next = function () { const r = next.call(this); if (r.value) r.value += "!"; return r };
  out.push(collect("ab"));
  strIter.next = next;
  const saved = String.prototype[Symbol.iterator];
  String.prototype[Symbol.iterator] = function () { return ["x"][Symbol.iterator]() };
  out.push(collect("ab"));
  String.prototype[Symbol.iterator] = saved;
  let closed = 0;
  strIter.return = function () { closed++; return {} };
  for (const c of "abc") break;
  out.push(String(closed));
  delete strIter.return;
  out.push([..."ab"].join("+"));
  const [first, second, third] = "😀b";
  out.push(first + "," + second + "," + third);
  return out.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("string loops"),
        "a;b;|a;😀;b;|h;e;l;l;o;|a!;b!;|x;|1|a+b|😀,b,undefined"
    );
}

#[test]
fn loops_over_array_iterators_walk_each_kind_and_holes() {
    let script = r#"
(() => {
  const out = [];
  const list = ["a", "b", "c"];
  const entries = (a) => { let r = ""; for (const [i, v] of a.entries()) r += i + v; return r };
  out.push(entries(list));
  out.push(entries([10, 20]));
  let keys = ""; for (const k of list.keys()) keys += k;
  let vals = ""; for (const v of list.values()) vals += v;
  out.push(keys + ":" + vals);
  out.push(entries([1, , 3]));
  const it = list.entries();
  it.next();
  out.push(it.next().value.join(":"));
  const patched = list.entries();
  const proto = Object.getPrototypeOf(patched);
  const saved = proto.next;
  proto.next = function () { const r = saved.call(this); if (r.value) r.value[1] += "!"; return r };
  out.push(entries(list));
  proto.next = saved;
  return out.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("array iterators"),
        "0a1b2c|1021|012:abc|1NaN5|1:b|0a!1b!2c!"
    );
}

#[test]
fn builtin_iterator_loops_and_flag_invalidation() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "for (const x of [1].values()) {} \
             for (const x of new Map([[1, 2]]).keys()) {} \
             for (const x of new Set([1]).values()) {} \
             for (const x of new Uint8Array([1])) {}",
        )
        .expect("warm iterator flags");
    let all =
        ARRAY_ITER_SELF_INTACT | MAP_ITER_SELF_INTACT | SET_ITER_SELF_INTACT | TYPED_ARRAY_INTACT;
    let flags = |engine: &Engine| {
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags)
            .unwrap_or(0)
    };
    assert_eq!(flags(&engine) & all, all);
    let script = r#"
(() => {
  const out = [];
  const list = ["a", "b", "c"];
  const keys = []; for (const k of list.keys()) keys.push(k);
  const vals = []; for (const v of list.values()) vals.push(v);
  const ents = []; for (const [i, v] of list.entries()) ents.push(i + ":" + v);
  out.push(keys.join(",") + ";" + vals.join(",") + ";" + ents.join(","));
  const hole = new Array(3);
  hole[1] = "mid";
  const hkeys = []; for (const k of hole.keys()) hkeys.push(k);
  const hvals = []; for (const v of hole.values()) hvals.push(String(v));
  out.push(hkeys.join(",") + ";" + hvals.join(","));
  const shrink = [10, 20, 30];
  const shrunk = [];
  for (const v of shrink.values()) {
    shrunk.push(v);
    if (v === 10) shrink.length = 2;
  }
  const ex = [1, 2].values();
  const exFirst = []; for (const v of ex) exFirst.push(v);
  const exSecond = []; for (const v of ex) exSecond.push(v);
  out.push(shrunk.join(",") + ";" + exFirst.join(",") + ";" + exSecond.join(","));
  const map = new Map([["x", 1], ["y", 2], ["z", 3]]);
  const direct = [];
  for (const [k, v] of map) direct.push(k + "=" + v);
  const mkeys = []; for (const k of map.keys()) mkeys.push(k);
  const mvals = []; for (const v of map.values()) mvals.push(v);
  const ments = []; for (const [k, v] of map.entries()) ments.push(k + ":" + v);
  const mid = [];
  for (const [k, v] of map) {
    mid.push(k);
    if (k === "x") { map.delete("y"); map.set("w", 4); }
  }
  const mk = map.keys();
  const mkFirst = []; for (const k of mk) mkFirst.push(k);
  const mkSecond = []; for (const k of mk) mkSecond.push(k);
  out.push([direct.join(","), mkeys.join(","), mvals.join(","), ments.join(","),
    mid.join(","), mkFirst.join(","), mkSecond.join(",")].join(";"));
  const set = new Set(["p", "q", "r"]);
  const svals = []; for (const v of set.values()) svals.push(v);
  const sents = []; for (const [a, b] of set.entries()) sents.push(a + ":" + b);
  const smid = [];
  for (const v of set.values()) {
    smid.push(v);
    if (v === "p") { set.delete("q"); set.add("t"); }
  }
  const sv = set.values();
  const svFirst = []; for (const v of sv) svFirst.push(v);
  const svSecond = []; for (const v of sv) svSecond.push(v);
  out.push([svals.join(","), sents.join(","), smid.join(","),
    svFirst.join(","), svSecond.join(",")].join(";"));
  const ownMap = map.keys();
  let ownMapCalls = 0;
  ownMap.next = () => ownMapCalls++ < 1
    ? { value: "own0", done: false }
    : { value: undefined, done: true };
  const om = []; for (const v of ownMap) om.push(v);
  const ownSet = set.values();
  let ownSetCalls = 0;
  ownSet.next = () => ownSetCalls++ < 1
    ? { value: "sown0", done: false }
    : { value: undefined, done: true };
  const os = []; for (const v of ownSet) os.push(v);
  let mapErr = "";
  try {
    Object.getPrototypeOf(new Map().keys()).next.call([1]);
  } catch (e) { mapErr = e.name; }
  let setErr = "";
  try {
    Object.getPrototypeOf(new Set().values()).next.call([1]);
  } catch (e) { setErr = e.name; }
  out.push([om.join(","), os.join(","), mapErr, setErr].join(";"));
  return out.join(" | ");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("builtin iterator loops"),
        "0,1,2;a,b,c;0:a,1:b,2:c | 0,1,2;undefined,mid,undefined | 10,20;1,2; | \
         x=1,y=2,z=3;x,y,z;1,2,3;x:1,y:2,z:3;x,z,w;x,z,w; | \
         p,q,r;p:p,q:q,r:r;p,r,t;p,r,t; | own0;sown0;TypeError;TypeError"
    );
    engine
        .eval_script(
            "var arrIterProto = Object.getPrototypeOf([].values()); \
             var savedArrIterSelf = arrIterProto[Symbol.iterator]; \
             arrIterProto[Symbol.iterator] = function () { \
               let i = 0; \
               return { next() { return i < 1 \
                 ? { value: 'ai' + i++, done: false } \
                 : { value: undefined, done: true }; } }; \
             };",
        )
        .expect("patch array iterator self");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let r = ''; for (const x of [1, 2].values()) r += x; return r })()",
            )
            .expect("array iterator self loop"),
        "ai0"
    );
    assert_eq!(flags(&engine) & ARRAY_ITER_SELF_INTACT, 0);
    engine
        .eval_script("arrIterProto[Symbol.iterator] = savedArrIterSelf;")
        .expect("restore array iterator self");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let r = ''; for (const x of [1, 2].values()) r += x; return r })()",
            )
            .expect("array iterator restored loop"),
        "12"
    );
    assert_ne!(flags(&engine) & ARRAY_ITER_SELF_INTACT, 0);
    engine
        .eval_script(
            "Uint8Array.prototype[Symbol.iterator] = function () { \
               let i = 0; \
               return { next() { return i++ < 1 \
                 ? { value: 77, done: false } \
                 : { value: undefined, done: true }; } }; \
             };",
        )
        .expect("patch typed array iterator");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let r = ''; for (const x of new Uint8Array([1, 2])) r += x; return r })()",
            )
            .expect("typed array patched loop"),
        "77"
    );
    assert_eq!(flags(&engine) & TYPED_ARRAY_INTACT, 0);
    engine
        .eval_script("delete Uint8Array.prototype[Symbol.iterator];")
        .expect("restore typed array iterator");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let r = ''; for (const x of new Uint8Array([1, 2])) r += x; return r })()",
            )
            .expect("typed array restored loop"),
        "12"
    );
    assert_ne!(flags(&engine) & TYPED_ARRAY_INTACT, 0);
    engine
        .eval_script(
            "var mapIterProto = Object.getPrototypeOf(new Map().keys()); \
             var savedMapNext = mapIterProto.next; \
             mapIterProto.next = function () { return { value: undefined, done: true }; };",
        )
        .expect("patch map iterator next");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let n = 0; for (const x of new Map([[1, 2]]).keys()) n++; return String(n) })()",
            )
            .expect("map iterator next loop"),
        "0"
    );
    assert_eq!(flags(&engine) & MAP_ITER_SELF_INTACT, 0);
    engine
        .eval_script("mapIterProto.next = savedMapNext;")
        .expect("restore map iterator next");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let r = ''; for (const x of new Map([[1, 2]]).keys()) r += x; return r })()",
            )
            .expect("map iterator restored loop"),
        "1"
    );
    assert_ne!(flags(&engine) & MAP_ITER_SELF_INTACT, 0);
    engine
        .eval_script(
            "var setIterProto = Object.getPrototypeOf(new Set().values()); \
             var savedSetNext = setIterProto.next; \
             setIterProto.next = function () { return { value: undefined, done: true }; };",
        )
        .expect("patch set iterator next");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let n = 0; for (const x of new Set([1]).values()) n++; return String(n) })()",
            )
            .expect("set iterator next loop"),
        "0"
    );
    assert_eq!(flags(&engine) & SET_ITER_SELF_INTACT, 0);
    engine
        .eval_script("setIterProto.next = savedSetNext;")
        .expect("restore set iterator next");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let r = ''; for (const x of new Set([1]).values()) r += x; return r })()",
            )
            .expect("set iterator restored loop"),
        "1"
    );
    assert_ne!(flags(&engine) & SET_ITER_SELF_INTACT, 0);
    engine
        .eval_script(
            "var iterProto = Object.getPrototypeOf(Object.getPrototypeOf(new Map().keys())); \
             var savedIterSelf = iterProto[Symbol.iterator]; \
             iterProto[Symbol.iterator] = function () { \
               let i = 0; \
               return { next() { return i < 1 \
                 ? { value: 'it' + i++, done: false } \
                 : { value: undefined, done: true }; } }; \
             };",
        )
        .expect("patch iterator prototype self");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let a = ''; for (const x of new Map([[1, 2]]).keys()) a += x; \
                 let b = ''; for (const x of new Set([1]).values()) b += x; \
                 return a + '|' + b })()",
            )
            .expect("iterator prototype self loops"),
        "it0|it0"
    );
    let both = MAP_ITER_SELF_INTACT | SET_ITER_SELF_INTACT;
    assert_eq!(flags(&engine) & both, 0);
    engine
        .eval_script("iterProto[Symbol.iterator] = savedIterSelf;")
        .expect("restore iterator prototype self");
    assert_eq!(
        engine
            .eval_script(
                "(() => { let a = ''; for (const x of new Map([[1, 2]]).keys()) a += x; \
                 let b = ''; for (const x of new Set([1]).values()) b += x; \
                 return a + '|' + b })()",
            )
            .expect("iterator prototype restored loops"),
        "1|1"
    );
    assert_eq!(flags(&engine) & both, both);
}

#[test]
fn typed_array_cursor_detach_and_early_close() {
    let script = r#"
(() => {
  const out = [];
  const vals = [];
  const arrays = [
    new Uint8Array([3, 7, 11]),
    new Int16Array([-5, 12]),
    new Float64Array([-0, 2.5]),
    new Uint8Array(0),
    new Uint8Array([1, 2, 3, 4]).subarray(1, 3),
  ];
  for (const ta of arrays) {
    for (const v of ta) vals.push(Object.is(v, -0) ? "-0" : String(v));
  }
  let dvErr = "";
  try {
    for (const v of new DataView(new ArrayBuffer(4))) {}
  } catch (e) { dvErr = e.name; }
  out.push(vals.join(",") + ";" + dvErr);
  const buf1 = new ArrayBuffer(4);
  const u1 = new Uint8Array(buf1);
  u1.set([1, 2, 3, 4]);
  buf1.transfer();
  let before = 0;
  let beforeErr = "";
  try {
    for (const x of u1) before++;
  } catch (e) { beforeErr = e.name; }
  if (before !== 0) throw new Error("iterated detached");
  const buf2 = new ArrayBuffer(4);
  const u2 = new Uint8Array(buf2);
  u2.set([10, 20, 30, 40]);
  const last = [];
  let lastErr = "";
  try {
    for (const x of u2) {
      last.push(x);
      if (x === 40) buf2.transfer();
    }
  } catch (e) { lastErr = e.name; }
  out.push(beforeErr + ";" + last.join(",") + "," + lastErr);
  const u3 = new Uint8Array([1, 2]);
  const proto = Object.getPrototypeOf([].values());
  const saved = proto.return;
  let closed = 0;
  const got = [];
  try {
    for (const x of u3) {
      got.push(x);
      if (x === 2) {
        proto.return = function () { closed++; return {}; };
        break;
      }
    }
  } finally {
    if (saved === undefined) delete proto.return;
    else proto.return = saved;
  }
  out.push(got.join(",") + ":" + closed);
  return out.join(" | ");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("typed array cursor"),
        "3,7,11,-5,12,-0,2.5,2,3;TypeError | \
         TypeError;10,20,30,40,TypeError | 1,2:1"
    );
}

#[test]
fn arguments_cursor_mutations_getters_and_fallbacks() {
    let script = r#"
(() => {
  const out = [];
  function sum() {
    let s = 0;
    for (const x of arguments) s += x;
    return s;
  }
  out.push([sum(), sum(1, 2, 3, 4)].join(","));
  function shrink() {
    const r = [];
    for (const x of arguments) {
      r.push(x);
      if (x === 2) arguments.length = 2;
    }
    return r.join(",");
  }
  out.push(shrink(1, 2, 3, 4));
  function del() {
    const r = [];
    for (const x of arguments) {
      r.push(x === undefined ? "undefined" : String(x));
      if (r.length === 2) delete arguments[2];
    }
    return r.join(",");
  }
  out.push(del(1, 2, 3, 4));
  function lenGetter() {
    let gets = 0;
    const r = [];
    for (const x of arguments) {
      r.push(x);
      if (x === 2) {
        Object.defineProperty(arguments, "length", { get() { gets++; return 2; } });
      }
    }
    if (gets < 1) throw new Error("length getter not called");
    return r.join(",") + ":" + arguments.length;
  }
  out.push(lenGetter(1, 2, 3, 4));
  function idxGetter() {
    const r = [];
    for (const x of arguments) {
      r.push(x);
      if (x === 2) {
        Object.defineProperty(arguments, "2", { get() { return 99; } });
      }
    }
    return r.join(",");
  }
  out.push(idxGetter(1, 2, 3, 4));
  function replaceIter() {
    arguments[Symbol.iterator] = function* () { yield 50; yield 51; };
    const r = [];
    for (const x of arguments) r.push(x);
    return r.join(",");
  }
  out.push(replaceIter(1, 2));
  function closeArgs() {
    const proto = Object.getPrototypeOf([].values());
    const saved = proto.return;
    let closed = 0;
    const r = [];
    try {
      for (const x of arguments) {
        r.push(x);
        if (x === 2) {
          proto.return = function () { closed++; return {}; };
          break;
        }
      }
    } finally {
      if (saved === undefined) delete proto.return;
      else proto.return = saved;
    }
    return r.join(",") + ":" + closed;
  }
  out.push(closeArgs(1, 2, 3));
  function mapped(a, b) {
    a = 70;
    const r = [];
    for (const x of arguments) r.push(x);
    return r.join(",");
  }
  out.push(mapped(1, 2));
  function strictArgs(a, b, c) {
    "use strict";
    const r = [];
    for (const x of arguments) r.push(x);
    return r.join(",");
  }
  out.push(strictArgs(5, 6, 7));
  const tricky = {
    length: 2,
    get 0() { return 88; },
    [Symbol.iterator]: Array.prototype.values,
  };
  tricky[1] = 44;
  const tr = [];
  for (const x of tricky) tr.push(x);
  out.push(tr.join(","));
  return out.join(" | ");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("arguments cursor"),
        "0,10 | 1,2 | 1,2,undefined,4 | 1,2:2 | 1,2,99,4 | 50,51 | 1,2:1 | 70,2 | 5,6,7 | 88,44"
    );
}

#[test]
fn for_of_collection_method_cursors_and_guards() {
    let script = r#"
(() => {
  const out = [];
  const list = ["a", "b", "c"];
  const map = new Map([["x", 1], ["y", 2], ["z", 3]]);
  const set = new Set(["p", "q", "r"]);
  let r = [];
  for (const k of list.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const v of list.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const e of list.entries()) r.push(e.join(":"));
  out.push(r.join(","));
  r = [];
  for (const k of map.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const v of map.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const e of map.entries()) r.push(e.join("="));
  out.push(r.join(","));
  r = [];
  for (const v of set.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const k of set.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const e of set.entries()) r.push(e.join(":"));
  out.push(r.join(","));
  const first = out.join(";");
  out.length = 0;
  const holed = [1, , 3];
  Array.prototype[1] = "P";
  r = [];
  for (const k of holed.keys()) r.push(k);
  out.push(r.join(","));
  r = [];
  for (const v of holed.values()) r.push(v);
  out.push(r.join(","));
  r = [];
  for (const e of holed.entries()) r.push(e.join(":"));
  out.push(r.join(","));
  delete Array.prototype[1];
  const grow = [10, 20, 30];
  r = [];
  for (const k of grow.keys()) {
    r.push(k);
    if (k === 1) grow.push(40);
  }
  out.push(r.join(","));
  const mut = new Map([["a", 1], ["b", 2], ["c", 3]]);
  r = [];
  for (const k of mut.keys()) {
    r.push(k);
    if (k === "a") { mut.delete("b"); mut.set("d", 4); }
  }
  out.push(r.join(","));
  const second = out.join(";");
  out.length = 0;
  let gets = 0;
  const getM = () => { gets++; return map; };
  r = [];
  for (const k of getM().keys()) r.push(k);
  const custom = { keys() { return ["c0", "c1"]; } };
  const customKeys = [];
  for (const k of custom.keys()) customKeys.push(k);
  const ownMap = new Map([["orig", 1]]);
  ownMap.keys = function () { return ["own"]; };
  const ownKeys = [];
  for (const k of ownMap.keys()) ownKeys.push(k);
  let nullErr = "";
  try { for (const k of null.keys()) {} } catch (e) { nullErr = e.name; }
  out.push([gets, r.join(","), customKeys.join(","), ownKeys.join(","), nullErr].join(";"));
  const third = out.join(";");
  out.length = 0;
  const closeMap = new Map([["x", 1], ["y", 2]]);
  const mapProto = Object.getPrototypeOf(closeMap.keys());
  let mapClosed = 0;
  r = [];
  try {
    for (const k of closeMap.keys()) {
      r.push(k);
      mapProto.return = function () { mapClosed++; return {}; };
      break;
    }
  } finally { delete mapProto.return; }
  const closeSet = new Set(["p", "q"]);
  const setProto = Object.getPrototypeOf(closeSet.values());
  let setClosed = 0;
  const setKeys = [];
  try {
    for (const v of closeSet.values()) {
      setKeys.push(v);
      setProto.return = function () { setClosed++; return {}; };
      break;
    }
  } finally { delete setProto.return; }
  const closeList = [0, 1];
  const listProto = Object.getPrototypeOf(closeList.keys());
  let listClosed = 0;
  const listKeys = [];
  try {
    for (const k of closeList.keys()) {
      listKeys.push(k);
      listProto.return = function () { listClosed++; return {}; };
      if (listKeys.length === 2) break;
    }
  } finally { delete listProto.return; }
  out.push(r.join(",") + ":" + mapClosed);
  out.push(setKeys.join(",") + ":" + setClosed);
  out.push(listKeys.join(",") + ":" + listClosed);
  const fourth = out.join(";");
  out.length = 0;
  const savedMapKeys = Map.prototype.keys;
  Map.prototype.keys = function () { return ["pm"]; };
  let pm = "";
  try {
    for (const k of map.keys()) pm = k;
  } finally { Map.prototype.keys = savedMapKeys; }
  const savedArrayKeys = Array.prototype.keys;
  Array.prototype.keys = function () { return ["pa"]; };
  let pa = "";
  try {
    for (const k of list.keys()) pa = k;
  } finally { Array.prototype.keys = savedArrayKeys; }
  const savedSetValues = Set.prototype.values;
  Set.prototype.values = function () { return ["ps"]; };
  let ps = "";
  try {
    for (const v of set.values()) ps = v;
  } finally { Set.prototype.values = savedSetValues; }
  const fifth = [pm, pa, ps].join(";");
  return [first, second, third, fourth, fifth].join(" | ");
})()
"#;
    assert_eq!(
        eval_fresh(script).expect("collection method cursors"),
        concat!(
            "0,1,2;a,b,c;0:a,1:b,2:c;x,y,z;1,2,3;x=1,y=2,z=3;p,q,r;p,q,r;p:p,q:q,r:r | ",
            "0,1,2;1,P,3;0:1,1:P,2:3;0,1,2,3;a,c,d | 1;x,y,z;c0,c1;own;TypeError | ",
            "x:1;p:1;0,1:1 | pm;pa;ps"
        )
    );
    assert_eq!(
        eval_fresh(
            "(() => { const out = [];
               for (const [a, b] of new Map([[[1, 2], 9]]).keys()) out.push(a + ':' + b);
               return out.join(','); })()"
        )
        .expect("keys destructuring"),
        "1:2"
    );
    assert_eq!(
        eval_fresh("(() => { try { for (let m of m.keys()) {} } catch (e) { return e.name; } })()")
            .expect("keys tdz"),
        "ReferenceError"
    );
}
