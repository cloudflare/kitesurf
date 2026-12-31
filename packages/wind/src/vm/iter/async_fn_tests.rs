// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::{DefaultHost, Engine};

fn run_async(body: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    let script = format!(
        "var __res = 'pending'; \
         (async () => {{ {body} }})().then(\
            v => {{ __res = String(v); }}, \
            e => {{ __res = 'ERR:' + e; }}\
          ); 0"
    );
    assert_eq!(engine.eval_script(&script).expect("start"), "0", "{body}");
    engine.eval_script("__res").expect("result")
}

#[test]
fn inline_async_handoff_matches_v8_semantics() {
    let cases = [
        (
            r#"
var log = [];
async function leaf(x) { return x; }
async function worker(tag) {
  for (let i = 0; i < 3; i++) {
log.push(tag + i);
await leaf(tag + "1");
await leaf({ v: tag + "2" });
  }
  return tag;
}
return Promise.all([worker("A"), worker("B")]).then(() => log.join(","));
"#,
            "A0,B0,A1,B1,A2,B2",
        ),
        (
            r#"
var tlog = [];
async function thenable() {
  return { then(resolve) { tlog.push("then"); resolve(42); } };
}
async function badThen() { return { get then() { throw new Error("boom"); } }; }
async function rejected() { return Promise.reject("rej"); }
async function pending() {
  return new Promise(r => queueMicrotask(() => r("pend")));
}
const nullProtoP = Object.setPrototypeOf(Promise.resolve(99), null);
async function nullProto() { return nullProtoP; }
const out = [];
out.push(await thenable());
out.push(tlog.join());
try { await badThen(); } catch (e) { out.push(e.message); }
try { await rejected(); } catch (e) { out.push(e); }
out.push(await pending());
out.push(Object.getPrototypeOf(await nullProto()) === null);
return out.join("|");
"#,
            "42|then|boom|rej|pend|true",
        ),
        (
            r#"
await 0;
async function leaf(v) { return v; }
var ctorGets = 0, thenCalls = 0;
const desc = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
const origThen = Promise.prototype.then;
Object.defineProperty(Promise.prototype, "constructor", {
  get() { ctorGets++; return Promise; },
  configurable: true
});
Promise.prototype.then = function (a, b) {
  thenCalls++;
  return origThen.call(this, a, b);
};
let v;
try {
  v = await leaf(7);
  if (thenCalls !== 0) throw new Error("then called " + thenCalls);
} finally {
  Object.defineProperty(Promise.prototype, "constructor", desc);
  Promise.prototype.then = origThen;
}
return v + "," + ctorGets;
"#,
            "7,1",
        ),
        (
            r#"
var flog = [];
async function leaf(v) { return v; }
async function withFinally() {
  try {
flog.push("try");
return await leaf("ret");
  } finally {
flog.push("fin:" + await leaf("done"));
  }
}
async function* agen() { yield await leaf(11); yield await leaf(22); }
const a = await withFinally();
const p = leaf(5);
const isPromise = p instanceof Promise;
const b = await p;
const ag = [];
for await (const v of agen()) ag.push(v);
return [a, flog.join(","), isPromise, b, ag.join(",")].join("|");
"#,
            "ret|try,fin:done|true|5|11,22",
        ),
        (
            r#"
async function leaf(v) { return v; }
let x = 1;
const bump = () => ++x;
const a = await leaf(bump());
const o = await leaf({ n: bump() });
const b = await leaf(o.n);
const c = await leaf(bump());
return [a, o.n, b, c].join(",");
"#,
            "2,3,3,4",
        ),
        (
            r#"
var flog = [];
async function leaf(v) { return v; }
async function bad() { throw "sync-boom"; }
async function* genFinally() {
  try {
yield "g";
  } finally {
flog.push("fin:" + await leaf("done"));
  }
}
const out = [];
try { await bad(); } catch (e) { out.push("caught:" + e); }
for await (const v of genFinally()) {
  out.push("yield:" + v);
  break;
}
out.push(flog.join(","));
return out.join("|");
"#,
            "caught:sync-boom|yield:g|fin:done",
        ),
        (
            r#"
async function bad() { throw "sync-boom"; }
await bad();
"#,
            "ERR:sync-boom",
        ),
    ];
    for (body, expected) in cases {
        assert_eq!(run_async(body), expected, "{body}");
    }
}

#[test]
fn parked_async_fn_survives_young_and_full_gc() {
    let mut engine = Engine::new().expect("engine");
    let source = "var go, out = 'waiting'; const gate = new Promise(r => { go = r; }); \
        async function hold() { const obj = { tag: 17 }; let n = 1; const get = () => n; \
        n = 2; const v = await gate; return obj.tag + get() + v; } \
        hold().then(v => { out = String(v); }); 0";
    assert_eq!(engine.eval_script(source).expect("start"), "0");
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    assert_eq!(engine.eval_script("go(23); 0").expect("settle"), "0");
    assert_eq!(engine.eval_script("out").expect("out"), "42");
    assert!(engine.realm().vm.heap.generators.accounting_exact());
}

#[test]
fn inline_async_start_and_for_await_match_v8() {
    let body = r#"
const out = [];
const add = s => out.push(s);
async function syncRet() { return 1; }
add("sync:" + await syncRet());
async function syncThrow() { throw "boom"; }
try { await syncThrow(); } catch (e) { add("caught:" + e + ":" + 2); }
let x = 10;
const runs = [];
for (let i = 0; i < 4; i++) {
  const base = x;
  const get = () => x;
  const value = await (async () => {
x++;
return i < 2 ? get() : { v: get() };
  })();
  runs.push(base + ":" + (typeof value === "object" ? value.v : value));
}
add(runs.join(","));
const fin = [];
async function* agA() {
  try { yield "A1"; yield "A2"; } finally { fin.push("fin:A"); }
}
async function useA() {
  const got = [];
  for await (const v of agA()) got.push(v);
  return got.join("/");
}
add(await useA());
async function* agB() {
  try { yield "B1"; yield "B2"; } finally { fin.push("fin:B"); }
}
async function useB() {
  let first;
  for await (const v of agB()) { first = v; break; }
  return first;
}
add(await useB());
async function* agC() {
  try { yield "C1"; throw "ag-err"; } finally { fin.push("fin:C"); }
}
async function useC() {
  let first;
  try {
for await (const v of agC()) first = v;
  } catch (e) {
return first + "/err:" + e;
  }
}
add(await useC());
add(fin.join(","));
async function* walk(n) {
  if (n <= 0) return;
  yield n;
  for await (const v of walk(n - 1)) yield v;
}
async function sumWalk(n) {
  let total = 0;
  for await (const v of walk(n)) total += v;
  return total;
}
add("walk:" + await sumWalk(3));
async function sloppyThis() {
  return this === globalThis ? "global" : typeof this + ":" + this;
}
add(await sloppyThis());
add(await sloppyThis.call(7));
return out.join("|");
"#;
    let expected = concat!(
        "sync:1|caught:boom:2|10:11,11:12,12:13,13:14|A1/A2|B1|",
        "C1/err:ag-err|fin:A,fin:B,fin:C|walk:6|global|object:7"
    );
    assert_eq!(run_async(body), expected);
    let locals = (0..300)
        .map(|i| format!("v{i}={i}"))
        .collect::<Vec<_>>()
        .join(",");
    let wide = format!(
        "async function wideFn(x) {{ return (await x) + 1; }} \
         async function wide() {{ let {locals}; \
         return (await wideFn(v299)) + ':' + v298 + ':' + v299; }} \
         return await wide();"
    );
    assert_eq!(run_async(&wide), "300:298:299");
}

fn collect_both(engine: &mut Engine) {
    engine.realm_mut().vm.collect_young(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    assert!(engine.realm().vm.heap.generators.accounting_exact());
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    assert!(engine.realm().vm.heap.generators.accounting_exact());
}

#[test]
fn async_fn_growing_and_shrinking_in_use_survives_gc() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"
var gates = [], out = 'waiting';
const gate = () => new Promise(r => gates.push(r));
async function f(seed) {
  const base = { v: seed };
  await gate();
  let result = 0;
  {
    const a = { v: base.v };
    const b = 1;
    const c = { v: 2 };
    const d = 3;
    const e = { v: 4 };
    const g = 5;
    const h = { v: 6 };
    const i = 7;
    const j = { v: 8 };
    const k = 9;
    const l = { v: 10 };
    const m = 11;
    const n = { v: 12 };
    const o = { v: 13 };
    await gate();
    result = a.v + b + c.v + d + e.v + g + h.v + i + j.v + k + l.v + m + n.v + o.v;
  }
  await gate();
  return result;
}
f(1).then(v => { out = 'gs:' + v; });
0
"#;
    assert_eq!(engine.eval_script(source).expect("start"), "0");
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(); 0").expect("gate1"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(); 0").expect("gate2"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(); 0").expect("gate3"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(engine.eval_script("out").expect("out"), "gs:92");

    let locals = (0..300)
        .map(|i| format!("v{i}={i}"))
        .collect::<Vec<_>>()
        .join(",");
    let wide = format!(
        "async function leaf(x) {{ return x; }} \
         async function wide() {{ let {locals}; \
         return (await leaf(v299)) + ':' + v298 + ':' + v299; }} \
         return await wide();"
    );
    assert_eq!(run_async(&wide), "299:298:299");
}

#[test]
fn async_fn_gc_while_executing_and_across_multi_await_resumes() {
    let mut engine = Engine::new().expect("engine");
    let junk = if cfg!(feature = "gc_zeal") {
        40
    } else {
        30_000
    };
    let source = r#"
var gates = [], extraGates = [], finallyLog = [], out = 'pending';
const gate = () => new Promise(r => gates.push(r));
const egate = () => new Promise(r => extraGates.push(r));
async function leafObj(tag) { return { tag }; }
async function leafPrim(n) { return n + 1; }
async function worker(seed) {
  const kept = { a: seed };
  const s = 'k-' + seed + '-' + 'z'.repeat(32);
  const g1 = await gate();
  const mid = { b: g1 + kept.a, text: s + '!' };
  const h1 = await leafPrim(mid.b);
  const h2 = await leafObj(mid.text);
  const g2 = await gate();
  return h1 + ':' + h2.tag + ':' + g2;
}
async function failing(seed) {
  const held = { v: seed };
  await gate();
  const tmp = { x: held.v };
  throw new Error('fail:' + tmp.x);
}
async function* seq() { yield 'g1'; yield 'g2'; }
async function forAwaitWorker() {
  let captured = 'before';
  const read = () => captured;
  const acc = [];
  for await (const v of seq()) {
    captured = v + '!';
    const g = await egate();
    const junk = [];
    for (let i = 0; i < JUNK; i++) junk.push({ i });
    acc.push(read() + ':' + g + ':' + junk.length);
  }
  return acc.join(',');
}
async function finallyWorker() {
  let captured = 'before';
  const read = () => captured;
  try {
    await egate();
    captured = 'thrown';
    throw new Error('fw');
  } finally {
    const g = await egate();
    captured = captured + ':' + g;
    const junk = [];
    for (let i = 0; i < JUNK; i++) junk.push({ i });
    finallyLog.push(read() + ':' + junk.length);
  }
}
async function growWorker() {
  let captured = 'first';
  const read = () => captured;
  const head = { h: 'head' };
  const g1 = await egate();
  const v0 = { n: 0 }, v1 = { n: 1 }, v2 = { n: 2 }, v3 = { n: 3 };
  const v4 = { n: 4 }, v5 = { n: 5 }, v6 = { n: 6 }, v7 = { n: 7 };
  const v8 = { n: 8 }, v9 = { n: 9 }, v10 = { n: 10 }, v11 = { n: 11 };
  captured = 'second';
  const tail = { t: 'tail' };
  const g2 = await egate();
  const junk = [];
  for (let i = 0; i < JUNK; i++) junk.push({ i });
  return [head.h, g1, read(), tail.t, g2,
          v0.n+v1.n+v2.n+v3.n+v4.n+v5.n+v6.n+v7.n+v8.n+v9.n+v10.n+v11.n,
          junk.length].join(':');
}
Promise.all([
  worker(5),
  failing(9).catch(e => e.message),
  forAwaitWorker(),
  finallyWorker().catch(e => e.message + '|' + finallyLog.join(',')),
  growWorker(),
]).then(v => { out = v.join('|'); });
0
"#
    .replace("JUNK", &junk.to_string());
    assert_eq!(engine.eval_script(&source).expect("start"), "0");
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(10); 0").expect("gate1"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(); 0").expect("gate2"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(77); 0").expect("gate3"),
        "0"
    );
    collect_both(&mut engine);
    for (value, label) in [
        (10, "extra1"),
        (20, "extra2"),
        (30, "extra3"),
        (40, "extra4"),
        (50, "extra5"),
        (60, "extra6"),
    ] {
        let script = format!("extraGates.shift()({value}); 0");
        assert_eq!(engine.eval_script(&script).expect(label), "0");
        collect_both(&mut engine);
    }
    assert_eq!(
        engine.eval_script("out").expect("out"),
        concat!(
            "16:k-5-zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz!:77|fail:9|",
            "g1!:30:JUNK,g2!:60:JUNK|fw|thrown:40:JUNK|",
            "head:20:second:tail:50:66:JUNK"
        )
        .replace("JUNK", &junk.to_string())
    );
}

#[test]
fn async_fn_handoff_via_call_async_fn_and_thenables() {
    let body = r#"
const log = [];
const good = { then(resolve) { log.push('good-then'); resolve(77); } };
const bad = { then(resolve, reject) { log.push('bad-then'); reject('bad-rej'); } };
const boom = { get then() { log.push('boom-get'); throw new Error('boom-err'); } };
async function h(v) { return v; }
await h(1);
await h({ x: 2 });
await h.call(null, 3);
await h.apply(null, [4]);
await Reflect.apply(h, null, [5]);
const r1 = await h(good);
log.push('t1:' + r1);
try { await h.call(null, bad); } catch (e) { log.push('t2:' + e); }
try { await Reflect.apply(h, null, [boom]); } catch (e) { log.push('t3:' + e.message); }
return log.join('|');
"#;
    assert_eq!(
        run_async(body),
        "good-then|t1:77|bad-then|t2:bad-rej|boom-get|t3:boom-err"
    );
}

#[test]
fn async_gen_single_and_queued_requests_match_chrome_and_gc() {
    let body = r#"
const log = [];
const fmt = r => r.value + "/" + r.done;
let x = 0;
const bump = () => ++x;
async function* gA(a, b) {
  try {
    yield a + b + bump();
    yield a + b + bump();
  } finally {
    log.push("fin:" + (a + b + x));
  }
}
async function* aux(a, b) {
  try {
    yield a + b;
    yield a + b + 1;
  } finally {}
}
const itA = gA(10, 5);
const p1 = itA.next();
const p2 = itA.next();
const p3 = itA.return("ret");
const p4 = itA.next();
log.push("after1:s" + x + ":" + (10 + 5 + x));
log.push("p1:" + fmt(await p1));
log.push("p2:" + fmt(await p2));
log.push("p3:" + fmt(await p3));
log.push("p4:" + fmt(await p4));
const unstartedRet = await aux(1, 2).return("u");
if (fmt(unstartedRet) !== "u/true") throw new Error("unstarted return");
let unstartedThrow = "";
try { await aux(1, 2).throw("ut"); } catch (e) { unstartedThrow = e; }
if (unstartedThrow !== "ut") throw new Error("unstarted throw");
const itT = aux(1, 2);
const t1 = itT.next();
const t2 = itT.throw("qt").catch(e => e);
const t3 = itT.next();
if (fmt(await t1) !== "3/false") throw new Error("queued throw first");
if ((await t2) !== "qt") throw new Error("queued throw");
if (fmt(await t3) !== "undefined/true") throw new Error("queued throw after");
async function* gB() {
  yield "first";
  yield 1;
}
let reentered = false, re1, re2;
Object.defineProperty(Object.prototype, "then", {
  get() {
    if (!reentered && this && this.value === "first" && this.done === false) {
      reentered = true;
      log.push("reenter");
      re1 = reIt.next();
      re2 = reIt.return(2);
    }
    return undefined;
  },
  configurable: true
});
const reIt = gB();
const pB = reIt.next();
await pB;
log.push("re:" + fmt(await re1) + "," + fmt(await re2));
delete Object.prototype.then;
async function* inner() {
  try {
    yield "i1";
    yield { then(resolve) { log.push("then1"); resolve("i2"); } };
  } finally {
    log.push("inner-fin");
  }
}
async function* outer() {
  try {
    yield* inner();
  } finally {
    log.push("outer-fin");
  }
}
const itD = outer();
const pa = itD.next();
const pb = itD.next();
const pc = itD.throw("boom");
const pd = itD.next();
const a = await pa;
log.push("a:" + fmt(a));
const b = await pb;
log.push("b:" + fmt(b));
try { const c = await pc; log.push("c:" + fmt(c)); }
catch (e) { log.push("c:err:" + e); }
const dd = await pd;
log.push("d:" + fmt(dd));
return log.join("|");
"#;
    assert_eq!(
        run_async(body),
        concat!(
            "after1:s1:16|p1:16/false|p2:17/false|fin:17|p3:ret/true|",
            "p4:undefined/true|reenter|re:1/false,2/true|a:i1/false|then1|",
            "inner-fin|b:i2/false|outer-fin|c:err:boom|d:undefined/true"
        )
    );
    let done_body = r#"
const log = [];
const fmt = r => r.value + "/" + r.done;
async function* g() { return 2; }
let reentered = false, r1, r2;
Object.defineProperty(Object.prototype, "then", {
  get() {
    if (!reentered && this && this.value === 2 && this.done === true) {
      reentered = true;
      log.push("reenter-done");
      r1 = it.next();
      r2 = it.return(9);
    }
    return undefined;
  },
  configurable: true
});
const it = g();
const p = it.next();
const v = await p;
log.push("done:" + fmt(v) + "," + fmt(await r1) + "," + fmt(await r2));
delete Object.prototype.then;
return log.join("|");
"#;
    assert_eq!(
        run_async(done_body),
        "reenter-done|done:2/true,undefined/true,9/true"
    );
    let mut engine = Engine::new().expect("engine");
    let source = r#"
var gates = [], out = 'waiting';
const gate = () => new Promise(r => gates.push(r));
async function* leaf() { yield 1; yield 2; }
async function* mid() { for await (const v of leaf()) yield v * 10; }
async function* top() { for await (const v of mid()) yield v + 1; }
(async () => {
  const vals = [];
  for await (const v of top()) {
    vals.push(v);
    if (vals.length === 1) await gate();
  }
  out = vals.join(',');
})();
0
"#;
    assert_eq!(engine.eval_script(source).expect("start"), "0");
    collect_both(&mut engine);
    assert_eq!(
        engine.eval_script("gates.shift()(); 0").expect("resume"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(engine.eval_script("out").expect("out"), "11,21");
}

#[test]
fn guarded_async_resume_restores_active_frame_and_handles_rejections() {
    let body = r#"
async function inner(x) { return x * 3; }
async function caught() {
  try {
    await Promise.reject('boom');
    return 'missed';
  } catch (e) {
    const v = await inner(4);
    return e + ':' + v;
  }
}
async function uncaught() {
  await Promise.reject('fatal');
}
const results = await Promise.all([
  caught(),
  uncaught().catch(e => 'caught:' + e),
  Promise.resolve(5).then(x => inner(x)),
]);
return results.join('|');
"#;
    assert_eq!(run_async(body), "boom:12|caught:fatal|15");
}

#[test]
fn inline_async_handoff_active_body_bailouts_cold_and_eviction() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"
var gates = [], out = 'pending';
const gate = () => new Promise(r => gates.push(r));
async function leaf(x) { return x; }
async function fin() {
  let x = 1;
  const bump = () => ++x;
  try {
    return 42;
  } finally {
    return 'fin' + bump();
  }
}
(async () => {
  const p = leaf(10);
  leaf(20);
  const finInline = await fin();
  const q = leaf(30);
  const other = 5;
  await other;
  const constRead = 4 + 4;
  const obj = { prop: 9 };
  const read = (o) => o.prop;
  if (constRead !== 8 || read(obj) !== 9 || read({ prop: 11 }) !== 11) {
    throw new Error('caller reads');
  }
  const first = await p;
  const second = await q;
  const resumed = await gate();
  const finResumed = await fin();
  if (finResumed !== 'fin2') throw new Error('resumed fin');
  leaf(99);
  const later = leaf(42);
  const laterVal = await later;
  out = [first, second, finInline, resumed, laterVal].join(':');
})();
0
"#;
    assert_eq!(engine.eval_script(source).expect("start"), "0");
    collect_both(&mut engine);
    engine.realm_mut().vm.chunks.note_eviction();
    assert_eq!(
        engine.eval_script("gates.shift()(2); 0").expect("gate"),
        "0"
    );
    collect_both(&mut engine);
    assert_eq!(engine.eval_script("out").expect("out"), "10:30:fin2:2:42");
}
