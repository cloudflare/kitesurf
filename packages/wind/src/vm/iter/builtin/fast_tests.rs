// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{GENERATOR_RETURN_INTACT, STRING_INTACT};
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
