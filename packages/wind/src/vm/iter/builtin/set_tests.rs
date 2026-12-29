// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;

use super::SET_INTACT;
use crate::{Engine, eval_fresh};

#[test]
fn set_loop_handles_values_empty_destructuring_and_mutations() {
    let source = r#"
(() => {
  const out = [];
  {
    const s = new Set([1, undefined, null, NaN, -0, "a"]);
    const vals = [];
    for (const v of s) vals.push(String(v));
    out.push(vals.join(","));
  }
  {
    let n = 0;
    for (const v of new Set()) n++;
    out.push(String(n));
  }
  {
    let a, b;
    [a, b] = new Set([10, 20, 30]);
    out.push(a + "," + b);
  }
  {
    let e0, e1;
    [e0, e1] = new Set([7]);
    out.push(e0 + "," + e1);
  }
  {
    let head, rest;
    [head, ...rest] = new Set([1, 2, 3]);
    out.push(head + ":" + rest);
  }
  {
    const pairs = [];
    for (const [k, v] of new Set([[1, 2], [3, 4]])) pairs.push(k + ":" + v);
    out.push(pairs.join(","));
  }
  {
    const tagged = new Set([4, 5]);
    tagged.extra = 99;
    const vals = [];
    for (const v of tagged) vals.push(v);
    out.push(vals.join(","));
  }
  {
    const s = new Set([1, 2, 3]);
    const vals = [];
    for (const v of s) {
      vals.push(v);
      if (v === 1) { s.delete(2); s.add(4); }
    }
    out.push(vals.join(","));
  }
  {
    const s = new Set([1, 2, 3]);
    const vals = [];
    for (const v of s) {
      vals.push(v);
      if (v === 1) s.clear();
    }
    out.push(vals.join(","));
  }
  return out.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(source).expect("set loop values"),
        "1,undefined,null,NaN,0,a|0|10,20|7,undefined|1:2,3|1:2,3:4|4,5|1,3,4|1"
    );
}

const SET_SETUP: &str = "
    let closed = 0;
    const s = new Set([1, 2, 3]);
    const full = () => { let r = ''; for (const x of s) r += x; return r };
    const brk = () => { let r = ''; for (const x of s) { r += x; break } return r };
    const ret = () => { for (const x of s) return x };
    const thr = () => { try { for (const x of s) throw new Error('e') }
        catch (e) { return e.message === 'e' ? 'e' : e.name } };
    const pat = () => { const [a, b] = s; return '' + a + b };
    const setIter = Object.getPrototypeOf(s.values());
    const setNext = setIter.next;
    const iterProto = Object.getPrototypeOf(setIter);
    const close = () => { closed++; return {} };
    const attempt = (run) => { try { return run() } catch (e) { return e.name } };
    const all = () => [full, brk, ret, thr, pat].map(attempt).join();
    all(); all();";

fn check_set(change: &str, expected: &str) {
    let source =
        format!("(() => {{ {SET_SETUP} {change}; return [all(), all(), closed].join('|') }})()");
    let actual = eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(actual, expected, "{change}");
}

#[test]
fn set_loop_notices_prototype_and_iterator_mutations() {
    let usual = |closed: u32| format!("123,1,1,e,12|123,1,1,e,12|{closed}");
    check_set("0", &usual(0));
    check_set(
        "Set.prototype[Symbol.iterator] = function* () { yield 7; yield 8; }",
        "78,7,7,e,78|78,7,7,e,78|0",
    );
    check_set(
        "setIter.next = function () { const r = setNext.call(this); \
         if (typeof r.value === 'number') r.value *= 2; return r; }",
        "246,2,2,e,24|246,2,2,e,24|0",
    );
    check_set(
        "delete setIter.next",
        "TypeError,TypeError,TypeError,TypeError,TypeError|\
         TypeError,TypeError,TypeError,TypeError,TypeError|0",
    );
    check_set(
        "Object.defineProperty(setIter, 'next', { get() { closed++; return setNext; } })",
        &usual(10),
    );
    for change in [
        "setIter.return = close",
        "Object.defineProperty(setIter, 'return', { value: close, configurable: true })",
        "Object.setPrototypeOf(setIter, { return: close })",
        "iterProto.return = close",
        "Object.prototype.return = close",
    ] {
        check_set(change, &usual(8));
    }
    check_set(
        "setIter.return = close; all(); delete setIter.return; closed = 0",
        &usual(0),
    );
    check_set(
        "s[Symbol.iterator] = function* () { yield 9; }",
        "9,9,9,e,9undefined|9,9,9,e,9undefined|0",
    );
    let sub = r#"
(() => {
  class SubSet extends Set { *[Symbol.iterator]() { yield 8; } }
  const sub = new SubSet([1, 2]);
  let out = "";
  for (const x of sub) out += x;
  return out;
})()
"#;
    assert_eq!(eval_fresh(sub).expect("set subclass"), "8");
    let proto = r#"
(() => {
  const s = new Set([1, 2]);
  Object.setPrototypeOf(s, {
    __proto__: Set.prototype,
    [Symbol.iterator]: function* () { yield 6; },
  });
  let out = "";
  for (const x of s) out += x;
  return out;
})()
"#;
    assert_eq!(eval_fresh(proto).expect("set prototype"), "6");
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const setIter = Object.getPrototypeOf(new Set().values()); \
             const savedSet = Set.prototype[Symbol.iterator]; \
             const savedNext = setIter.next; const s = new Set([1, 2, 3]); \
             const run = () => { try { let r = ''; for (const x of s) r += x; return r } \
                 catch (e) { return e.name } };",
        )
        .expect("setup");
    engine
        .eval_script(
            "Set.prototype[Symbol.iterator] = function* () { yield 9; }; run(); \
             Set.prototype[Symbol.iterator] = savedSet; run()",
        )
        .expect("set iterator restore");
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & SET_INTACT != 0),
        Some(true)
    );
    engine
        .eval_script("setIter.next = 5; run(); setIter.next = savedNext; run()")
        .expect("set next restore");
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & SET_INTACT != 0),
        Some(true)
    );
}

#[test]
fn set_loop_materializes_iterator_when_return_appears() {
    let source = r#"
(() => {
  const out = [];
  const setIter = Object.getPrototypeOf(new Set().values());
  {
    const s = new Set([10, 20, 30]);
    const log = [];
    for (const v of s) {
      log.push("v:" + v);
      setIter.return = function () {
        const next = this.next();
        log.push("ret:" + next.value + ":" + next.done);
        return {};
      };
      break;
    }
    delete setIter.return;
    out.push(log.join(","));
  }
  {
    let dClosed = 0;
    const [a = (setIter.return = () => { dClosed++; return {}; }, 5), b] =
      new Set([undefined, 9, 8]);
    delete setIter.return;
    out.push(String(a), String(b), String(dClosed));
  }
  return out.join("|");
})()
"#;
    assert_eq!(
        eval_fresh(source).expect("set return materialization"),
        "v:10,ret:20:false|5|9|1"
    );
}

#[test]
fn set_loop_allocates_no_objects() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "const s = new Set(); for (let i = 0; i < 1000; i++) s.add(i); \
             let sum = 0; function add() { for (const x of s) sum += x; } add(); add();",
        )
        .expect("setup");
    let before = engine.realm().vm.heap.live_bytes();
    engine.eval_script("add()").expect("add");
    let after = engine.realm().vm.heap.live_bytes();
    let grown = after.saturating_sub(before);
    assert!(grown < 1000 * 16, "grown {grown}");
    assert_eq!(
        engine
            .realm()
            .vm
            .array_iteration
            .map(|(.., flags)| flags & SET_INTACT != 0),
        Some(true)
    );
}
