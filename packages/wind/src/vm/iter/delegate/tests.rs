// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::String;

use crate::{DefaultHost, Engine};

const PRELUDE: &str = r#"
var out = "pending";
function deferred() {
  var resolve, reject;
  var promise = new Promise(function(res, rej) { resolve = res; reject = rej; });
  return { promise: promise, resolve: resolve, reject: reject };
}
"#;

fn run(source: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(source).expect("setup");
    engine.eval_script("String(out)").expect("out")
}

fn run_case(script: &str) -> String {
    run(&format!("{PRELUDE}{script}"))
}

fn assert_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(run_case(source), *expected, "{source}");
    }
}

#[test]
fn lang19_page_orders_match_chrome() {
    let yieldstar = r#"
    var log = [];
    var out = "pending";
    var inner = {
      [Symbol.asyncIterator]() {
        return {
          next() { log.push("inner-next"); return Promise.resolve({ value: 7, done: false }); },
          return() { log.push("inner-return"); return Promise.resolve({ value: undefined, done: true }); }
        };
      }
    };
    async function* gen() { log.push("gen-start"); yield* inner; log.push("gen-after"); }
    var tick = Promise.resolve().then(function () { log.push("tick"); });
    var g = gen();
    var p = g.next();
    var outer = p.then(function (r) { log.push("outer-result:" + r.value + ",done:" + r.done); });
    var tick2 = Promise.resolve().then(function () { log.push("tick2"); });
    log.push("after-next");
    Promise.all([outer, tick, tick2]).then(function () { out = log.join("|"); });
    "#;
    assert_eq!(
        run(yieldstar),
        "gen-start|inner-next|after-next|tick|tick2|outer-result:7,done:false"
    );
    let sync = r#"
    var log = [];
    var out = "pending";
    async function* g() {
      log.push("g-start");
      Promise.resolve().then(function () { log.push("tick"); });
      yield* [1, 2];
      log.push("g-end");
    }
    var gen = g();
    var p = gen.next();
    log.push("after-next");
    var res = p.then(function (r) { log.push("r:" + r.value + ",done:" + r.done); });
    var tick2 = Promise.resolve().then(function () { log.push("tick2"); });
    Promise.all([res, tick2]).then(function () { out = log.join("|"); });
    "#;
    assert_eq!(run(sync), "g-start|after-next|tick|tick2|r:1,done:false");
    let pending = r#"
    var log = [];
    var out = "pending";
    var inner = {
      [Symbol.asyncIterator]() {
        return {
          next() {
            log.push("next");
            return new Promise(function (resolve) {
              Promise.resolve().then(function () { log.push("resolve-next"); resolve({ value: 7, done: false }); });
            });
          }
        };
      }
    };
    async function* g() { log.push("g-start"); yield* inner; log.push("g-end"); }
    Promise.resolve().then(function () { log.push("tick0"); });
    var gen = g();
    var p = gen.next();
    log.push("after-next");
    var res = p.then(function (r) { log.push("r:" + r.value + ",done:" + r.done); });
    var tick1 = Promise.resolve().then(function () { log.push("tick1"); });
    Promise.all([res, tick1]).then(function () { out = log.join("|"); });
    "#;
    assert_eq!(
        run(pending),
        "g-start|next|after-next|tick0|resolve-next|tick1|r:7,done:false"
    );
}

#[test]
fn next_result_awaits_match_d8() {
    let already = r#"
    (async function () {
      var log = [];
      var it = { [Symbol.asyncIterator]() { return it; }, next() { log.push("next"); return Promise.resolve({ value: 7, done: true }); } };
      async function* g() { log.push("start"); var r = yield* it; log.push("after:" + r); return "end"; }
      var p = g().next();
      p.then(function (r) { log.push("result:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let plain = r#"
    (async function () {
      var log = [];
      var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next(v) { log.push("next:" + String(v)); n++; return n === 1 ? { value: "a", done: false } : { value: "b", done: true }; } };
      async function* g() { log.push("start"); var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g();
      var a = await gen.next(); log.push("a:" + a.value + ":" + a.done);
      var b = await gen.next("x"); log.push("b:" + b.value + ":" + b.done);
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let waiting = r#"
    (async function () {
      var log = [];
      var d = deferred();
      var it = { [Symbol.asyncIterator]() { return it; }, next() { log.push("next"); return d.promise; } };
      async function* g() { log.push("start"); var r = yield* it; log.push("after:" + r); return "end"; }
      var p = g().next();
      p.then(function (r) { log.push("result:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: 3, done: false }); }).then(function () { log.push("t2"); }).then(function () { log.push("t3"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let rejected = r#"
    (async function () {
      var log = [];
      var it = { [Symbol.asyncIterator]() { return it; }, next() { log.push("next"); return Promise.reject(new RangeError("no")); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var r = await g().next();
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let next_rejected = r#"
    (async function () {
      var log = [];
      var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; log.push("next" + n); return n === 1 ? Promise.resolve({ value: 1, done: false }) : Promise.reject("nrej"); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e); return "caught"; } }
      var gen = g();
      var a = await gen.next();
      var b = await gen.next();
      out = [log.join("|"), a.value, a.done, b.value, b.done].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let non_object = r#"
    (async function () {
      var log = [];
      var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve(n === 1 ? { value: 1, done: false } : 42); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.next();
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let subsequent_pending = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() {
        n++; log.push("next" + n);
        if (n === 1) return Promise.resolve({ value: 1, done: false });
        if (n === 2) return d.promise;
        return Promise.resolve({ value: 3, done: true });
      } };
      async function* g() { log.push("start"); var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g();
      var a = await gen.next(); log.push("a:" + a.value + ":" + a.done);
      var p = gen.next("x");
      p.then(function (r) { log.push("b:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: 2, done: false }); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      var c = await gen.next("y"); log.push("c:" + c.value + ":" + c.done);
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    assert_cases(&[
        (already, "start|next|after:7|t1|t2|result:end:true"),
        (
            plain,
            "start|next:undefined|a:a:false|next:x|after:b|b:end:true",
        ),
        (waiting, "start|next|t1|t2|result:3:false|t3"),
        (rejected, "caught,true,next|caught:RangeError"),
        (next_rejected, "next1|next2|caught:nrej,1,false,caught,true"),
        (non_object, "caught,true,caught:TypeError"),
        (
            subsequent_pending,
            "start|next1|a:1:false|next2|t1|t2|b:2:false|next3|after:3|c:end:true",
        ),
    ]);
}

#[test]
fn return_result_awaits_match_d8() {
    let already = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return { value: n, done: false }; }, return(v) { log.push("return:" + v); return { value: "rv", done: true }; } };
      async function* g() { yield* it; }
      var gen = g(); await gen.next();
      var p = gen.return("R");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let already_resolved = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return(v) { log.push("return:" + v); return Promise.resolve({ value: "rv", done: true }); } };
      async function* g() { yield* it; }
      var gen = g(); await gen.next();
      var p = gen.return("R");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let pending_true = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return(v) { log.push("return:" + v); return d.promise; } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught"); } return "end"; }
      var gen = g(); await gen.next();
      var p = gen.return("R");
      p.then(function (r) { log.push("result:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: "ret", done: true }); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let pending_false = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; log.push("next:" + n); return Promise.resolve({ value: n, done: false }); }, return(v) { log.push("return:" + v); return d.promise; } };
      async function* g() { yield* it; }
      var gen = g(); await gen.next();
      var p = gen.return("R");
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: "rv", done: false }); });
      var r = await p; log.push("r:" + r.value + ":" + r.done);
      var r2 = await gen.next("N"); log.push("r2:" + r2.value + ":" + r2.done);
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let rejected = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return() { log.push("return"); return Promise.reject(new SyntaxError("bad")); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.return("R");
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let non_object = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return() { log.push("return"); return Promise.resolve(42); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.return("R");
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    assert_cases(&[
        (already, "return:R|t1|t2|r:rv:true"),
        (already_resolved, "return:R|t1|t2|r:rv:true"),
        (pending_true, "return:R|t1|t2|result:ret:true"),
        (
            pending_false,
            "next:1|return:R|t1|r:rv:false|next:2|r2:2:false",
        ),
        (rejected, "caught,true,return|caught:SyntaxError"),
        (non_object, "caught,true,return|caught:TypeError"),
    ]);
}

#[test]
fn throw_and_missing_throw_awaits_match_d8() {
    let throw_already = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return { value: n, done: false }; }, throw(v) { log.push("throw:" + v); return { value: "tv", done: true }; } };
      async function* g() { var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g(); await gen.next();
      var p = gen.throw("T");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let throw_resolved = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, throw(v) { log.push("throw:" + v); return Promise.resolve({ value: "tv", done: true }); } };
      async function* g() { var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g(); await gen.next();
      var p = gen.throw("T");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let throw_pending = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, throw(v) { log.push("throw:" + v); return d.promise; } };
      async function* g() { var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g(); await gen.next();
      var p = gen.throw("T");
      p.then(function (r) { log.push("result:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: "tv", done: true }); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let throw_rejected = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, throw() { log.push("throw"); return Promise.reject(new Error("tbad")); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.message); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.throw("T");
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let throw_non_object = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, throw() { log.push("throw"); return Promise.resolve(42); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.throw("T");
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let close_already = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return { value: n, done: false }; }, return() { log.push("return"); return { value: "close", done: true }; } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var p = gen.throw("T");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let close_resolved = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return() { log.push("return"); return Promise.resolve({ value: "close", done: true }); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var p = gen.throw("T");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let close_pending = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return() { log.push("return"); return d.promise; } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var p = gen.throw("T");
      p.then(function (r) { log.push("result:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: "close", done: true }); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let close_rejected = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, get return() { return function () { log.push("return"); return Promise.reject("crej"); }; } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.throw("T");
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let close_non_object = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); }, return() { log.push("return"); return Promise.resolve(42); } };
      async function* g() { try { yield* it; } catch (e) { log.push("caught:" + e.name); return "caught"; } }
      var gen = g(); await gen.next();
      var r = await gen.throw("T");
      out = [r.value, r.done, log.join("|")].join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    assert_cases(&[
        (throw_already, "throw:T|after:tv|t1|t2|r:end:true"),
        (throw_resolved, "throw:T|after:tv|t1|t2|r:end:true"),
        (throw_pending, "throw:T|t1|after:tv|t2|result:end:true"),
        (throw_rejected, "caught,true,throw|caught:tbad"),
        (throw_non_object, "caught,true,throw|caught:TypeError"),
        (close_already, "return|caught:TypeError|t1|t2|r:caught:true"),
        (
            close_resolved,
            "return|caught:TypeError|t1|t2|r:caught:true",
        ),
        (
            close_pending,
            "return|t1|caught:TypeError|t2|result:caught:true",
        ),
        (close_rejected, "caught,true,return|caught:crej"),
        (close_non_object, "caught,true,return|caught:TypeError"),
    ]);
}

#[test]
fn missing_return_awaits_value_match_d8() {
    let already_plain = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); } };
      async function* g() { var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g(); await gen.next();
      var p = gen.return("R");
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let already_resolved = r#"
    (async function () {
      var log = []; var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); } };
      async function* g() { var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g(); await gen.next();
      var p = gen.return(Promise.resolve("R"));
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let pending_thenable = r#"
    (async function () {
      var log = []; var n = 0, calls = 0; var d = deferred();
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); } };
      async function* g() { var r = yield* it; log.push("after:" + r); return "end"; }
      var gen = g(); await gen.next();
      var arg = { get then() { calls++; log.push("get then:" + calls); if (calls === 1) return undefined; return function (resolve, reject) { log.push("then2"); d.promise.then(resolve, reject); }; } };
      var p = gen.return(arg);
      p.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve("waited"); }).then(function () { log.push("t2"); });
      await p; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let rejected_thenable = r#"
    (async function () {
      var log = []; var n = 0, calls = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; return Promise.resolve({ value: n, done: false }); } };
      async function* g() { try { var r = yield* it; log.push("after:" + r); } catch (e) { log.push("caught:" + e); return "caught"; } }
      var gen = g(); await gen.next();
      var arg = { get then() { calls++; log.push("get then:" + calls); if (calls === 1) return undefined; return function (resolve, reject) { log.push("then2"); reject("bad2"); }; } };
      var r;
      try { r = await gen.return(arg); log.push("r:" + r.value + ":" + r.done); }
      catch (e) { log.push("rejected:" + e); }
      await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    assert_cases(&[
        (already_plain, "t1|t2|r:R:true"),
        (already_resolved, "t1|t2|r:R:true"),
        (
            pending_thenable,
            "get then:1|get then:2|t1|then2|t2|r:waited:true",
        ),
        (
            rejected_thenable,
            "get then:1|get then:2|then2|caught:bad2|r:caught:true",
        ),
    ]);
}

#[test]
fn return_and_throw_while_delegation_waits_match_d8() {
    let return_while_waiting = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; log.push("next:" + n); return n === 1 ? d.promise : Promise.resolve({ value: "n2", done: false }); }, return(v) { log.push("return:" + v); return Promise.resolve({ value: "rv", done: true }); } };
      async function* g() { log.push("start"); try { var r = yield* it; log.push("after:" + r); } finally { log.push("finally"); } }
      var gen = g();
      var p = gen.next();
      p.then(function (r) { log.push("n:" + r.value + ":" + r.done); });
      var rp = gen.return("R");
      rp.then(function (r) { log.push("r:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: "v1", done: false }); }).then(function () { log.push("t2"); }).then(function () { log.push("t3"); });
      await p; await rp; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    let throw_while_waiting = r#"
    (async function () {
      var log = []; var d = deferred(); var n = 0;
      var it = { [Symbol.asyncIterator]() { return it; }, next() { n++; log.push("next:" + n); return n === 1 ? d.promise : Promise.resolve({ value: "n2", done: false }); }, throw(v) { log.push("throw:" + v); return Promise.resolve({ value: "tv", done: true }); } };
      async function* g() { log.push("start"); try { var r = yield* it; log.push("after:" + r); } catch (e) { log.push("caught:" + e); } finally { log.push("finally"); } }
      var gen = g();
      var p = gen.next();
      p.then(function (r) { log.push("n:" + r.value + ":" + r.done); });
      var tp = gen.throw("T");
      tp.then(function (r) { log.push("t:" + r.value + ":" + r.done); }, function (e) { log.push("trej:" + e); });
      Promise.resolve().then(function () { log.push("t1"); d.resolve({ value: "v1", done: false }); }).then(function () { log.push("t2"); }).then(function () { log.push("t3"); });
      await p; await tp; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    assert_cases(&[
        (
            return_while_waiting,
            "start|next:1|t1|t2|n:v1:false|return:R|t3|finally|r:rv:true",
        ),
        (
            throw_while_waiting,
            "start|next:1|t1|throw:T|t2|n:v1:false|after:tv|finally|t3|t:undefined:true",
        ),
    ]);
}

#[test]
fn nested_delegation_and_interleaving_match_d8() {
    let nested = r##"
    (async function () {
      var log = [];
      async function* leaf() { log.push("leaf1"); yield 1; log.push("leaf2"); yield 2; return 3; }
      async function* mid() { log.push("mid1"); var r = yield* leaf(); log.push("mid2:" + r); yield 4; return 5; }
      async function* top() { log.push("top1"); var r = yield* mid(); log.push("top2:" + r); return 6; }
      var gen = top();
      var vals = [];
      for (var i = 0; i < 4; i++) { var r = await gen.next(); vals.push(r.value + ":" + r.done); }
      out = log.join("|") + "#" + vals.join(",");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "##;
    let interleave = r#"
    (async function () {
      var log = []; var d1 = deferred(), d2 = deferred();
      function make(d, name) { return { [Symbol.asyncIterator]() { return this; }, next() { log.push(name + "-next"); return d.promise; } }; }
      async function* g(d, name) { log.push(name + "-start"); yield* make(d, name); log.push(name + "-end"); }
      var pa = g(d1, "A").next(), pb = g(d2, "B").next();
      pa.then(function (r) { log.push("A:" + r.value + ":" + r.done); });
      pb.then(function (r) { log.push("B:" + r.value + ":" + r.done); });
      Promise.resolve().then(function () { log.push("t1"); d2.resolve({ value: 2, done: true }); }).then(function () { log.push("t2"); d1.resolve({ value: 1, done: true }); }).then(function () { log.push("t3"); });
      await pa; await pb; await Promise.resolve();
      out = log.join("|");
    })().catch(function (e) { out = "ERR:" + (e && e.name); });
    "#;
    assert_cases(&[
        (
            nested,
            "top1|mid1|leaf1|leaf2|mid2:3|top2:5#1:false,2:false,4:false,6:true",
        ),
        (
            interleave,
            "A-start|A-next|B-start|B-next|t1|B-end|t2|B:undefined:true|A-end|t3|A:undefined:true",
        ),
    ]);
}

#[test]
fn no_microtasks_run_while_delegation_starts() {
    let source = r#"
    var order = [];
    var out = "pending";
    Promise.resolve().then(function () { order.push("queued-job"); });
    async function* g() {
      order.push("start");
      yield* {
        [Symbol.asyncIterator]() { return this; },
        next() {
          order.push("next");
          return new Promise(function (resolve) {
            Promise.resolve().then(function () { order.push("inner-resolve"); resolve({ value: 1, done: true }); });
          });
        }
      };
      order.push("end");
    }
    var pending = g().next();
    order.push("after-call");
    out = order.join("|");
    "#;
    assert_eq!(run(source), "start|next|after-call");
}

#[test]
fn forced_collection_keeps_delegate_and_next_but_not_the_awaited_thenable() {
    let mut engine = Engine::new().expect("engine");
    let mut host = DefaultHost;
    engine
        .eval_script(
            r#"
            var weakIter, weakNext, weakWait, resumeWait, pending, result;
            function makeIterator() {
              var iter = {
                [Symbol.asyncIterator]() { return this; },
                next: function () {
                  delete iter.next;
                  var wait = { then: function (resolve) { resumeWait = resolve; } };
                  weakWait = new WeakRef(wait);
                  return wait;
                }
              };
              weakIter = new WeakRef(iter);
              weakNext = new WeakRef(iter.next);
              return iter;
            }
            async function* g() { var r = yield* makeIterator(); result = "done:" + r; }
            pending = g().next();
            "setup"
            "#,
        )
        .expect("setup");
    let _ = engine.realm_mut().vm.collect_garbage(&mut host);
    assert_eq!(
        engine
            .eval_script(
                "[weakIter.deref() !== undefined, weakNext.deref() !== undefined, weakWait.deref() !== undefined].join(',')"
            )
            .expect("live"),
        "true,true,false"
    );
    engine
        .eval_script("resumeWait({ value: 'ok', done: true }); 'resuming'")
        .expect("resume");
    assert_eq!(
        engine.eval_script("String(result)").expect("result"),
        "done:ok"
    );
}

#[test]
fn forced_collection_keeps_delegate_while_return_result_awaits() {
    let mut engine = Engine::new().expect("engine");
    let mut host = DefaultHost;
    engine
        .eval_script(
            r#"
            var weakIter, weakNext, weakWait, resumeWait, gen, pending, outcome;
            function makeIterator() {
              var iter = {
                [Symbol.asyncIterator]() { return this; },
                next: function () {
                  delete iter.next;
                  return { value: 1, done: false };
                }
              };
              weakIter = new WeakRef(iter);
              weakNext = new WeakRef(iter.next);
              iter.return = function () {
                delete iter.return;
                var wait = { then: function (resolve) { resumeWait = resolve; } };
                weakWait = new WeakRef(wait);
                return wait;
              };
              return iter;
            }
            async function* g() { yield* makeIterator(); }
            gen = g();
            pending = gen.next();
            "setup"
            "#,
        )
        .expect("setup");
    engine.eval_script("'checkpoint'").expect("checkpoint");
    engine
        .eval_script("pending = gen.return('R'); pending.then(function (r) { outcome = r.value + ':' + r.done; }); 'returning'")
        .expect("return");
    let _ = engine.realm_mut().vm.collect_garbage(&mut host);
    assert_eq!(
        engine
            .eval_script(
                "[weakIter.deref() !== undefined, weakNext.deref() !== undefined, weakWait.deref() !== undefined].join(',')"
            )
            .expect("live"),
        "true,true,false"
    );
    engine
        .eval_script("resumeWait({ value: 'rv', done: true }); 'resuming'")
        .expect("resume");
    assert_eq!(
        engine.eval_script("String(outcome)").expect("outcome"),
        "rv:true"
    );
}

#[test]
fn abandoned_generator_waiting_in_delegation_is_collected() {
    let mut engine = Engine::new().expect("engine");
    let mut host = DefaultHost;
    engine
        .eval_script(
            r#"
            var weakGen, weakIter, weakPromise;
            (function () {
              var iter = {
                [Symbol.asyncIterator]() { return this; },
                next() {
                  var p = new Promise(function () {});
                  weakPromise = new WeakRef(p);
                  return p;
                }
              };
              async function* g() { yield* iter; }
              var gen = g();
              weakGen = new WeakRef(gen);
              weakIter = new WeakRef(iter);
              var pending = gen.next();
              pending = null;
              gen = null;
            })();
            "setup"
            "#,
        )
        .expect("setup");
    let stats = engine.realm_mut().vm.collect_garbage(&mut host);
    if !cfg!(feature = "gc_zeal") {
        assert!(stats.objects_freed >= 3, "freed {}", stats.objects_freed);
    }
    assert_eq!(
        engine
            .eval_script(
                "typeof weakGen.deref() + ',' + typeof weakIter.deref() + ',' + typeof weakPromise.deref()"
            )
            .expect("collected"),
        "undefined,undefined,undefined"
    );
}

#[test]
fn queued_requests_through_delegation_use_one_loop() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"
        var out = "pending";
        var last = "";
        var ps = [];
        async function* inner() { for (let i = 0; i < 3000; i++) yield i; }
        async function* outer() { yield* inner(); }
        var g = outer();
        for (let i = 0; i < 3000; i++) {
          var p = g.next();
          ps.push(p);
          if (i === 2999) p.then(function (r) { last = r.value + ":" + r.done; });
        }
        Promise.all(ps).then(function (rs) { out = rs.length + ":" + last; });
    "#;
    engine.eval_script(source).expect("setup");
    let mut result = String::from("pending");
    for _ in 0..16 {
        result = engine.eval_script("String(out)").expect("out");
        if result != "pending" {
            break;
        }
    }
    assert_eq!(result, "3000:2999:false");
}

#[test]
fn for_await_over_delegation_keeps_item_order() {
    let source = r#"
    var out = "pending";
    async function* inner() { yield 1; yield 2; yield 3; }
    async function* outer() { yield* inner(); }
    (async function () {
      var items = [];
      for await (var value of outer()) items.push(value);
      out = items.join(",");
    })();
    "#;
    assert_eq!(run_case(source), "1,2,3");
}

#[test]
fn queued_next_throw_return_next_order_matches_node() {
    let source = r#"
    var log = [];
    var out = "pending";
    async function* inner() {
      log.push("inner-start");
      try {
        log.push("inner-yield-a");
        yield "a";
        log.push("inner-yield-b");
        yield "b";
      } catch (e) {
        log.push("inner-caught:" + e);
        yield "c";
      }
      log.push("inner-end");
      return "inner-ret";
    }
    async function* outer() {
      log.push("outer-start");
      try {
        var r = yield* inner();
        log.push("outer-after:" + r);
      } catch (e) {
        log.push("outer-caught:" + e);
      }
      log.push("outer-end");
      return "outer-ret";
    }
    var g = outer();
    var ps = [g.next(), g.throw("boom"), g.return("ret"), g.next()];
    ps.forEach(function (p, i) {
      p.then(function (r) { log.push("p" + (i + 1) + ":" + r.value + ":" + r.done); },
             function (e) { log.push("p" + (i + 1) + "rej:" + e); });
    });
    (async function () {
      await Promise.allSettled(ps);
      for (var i = 0; i < 4; i++) await Promise.resolve();
      out = log.join("|");
    })();
    "#;
    assert_eq!(
        run_case(source),
        "outer-start|inner-start|inner-yield-a|inner-caught:boom|p1:a:false|p2:c:false|p3:ret:true|p4:undefined:true"
    );
}

#[test]
fn sync_inner_done_getter_cannot_reenter_while_outer_runs() {
    let source = r#"
    var log = [];
    var out = "pending";
    var g;
    var attempted = false;
    var it = {
      [Symbol.iterator]() {
        var n = 0;
        return {
          next: function () {
            n++;
            if (n > 1) return { done: true };
            return {
              get done() {
                if (!attempted) {
                  attempted = true;
                  try { g.next(); log.push("next-ok"); }
                  catch (e) { log.push("next:" + e.name + ":" + e.message); }
                  try { g.return(); log.push("return-ok"); }
                  catch (e) { log.push("return:" + e.name + ":" + e.message); }
                }
                return false;
              },
              get value() { return 1; }
            };
          }
        };
      }
    };
    function* outer() { yield* it; }
    g = outer();
    var r1 = g.next();
    var r2 = g.next();
    out = [r1.value, r1.done, r2.value, r2.done, log.join("|")].join(",");
    "#;
    assert_eq!(
        run_case(source),
        "1,false,,true,next:TypeError:Generator is already running|return:TypeError:Generator is already running"
    );
}

#[test]
fn async_inner_done_getter_queues_calls_on_outer() {
    let source = r#"
    var log = [];
    var out = "pending";
    var g;
    var it = {
      [Symbol.asyncIterator]() {
        var n = 0;
        return {
          next: function () {
            n++;
            if (n > 1) return Promise.resolve({ done: true });
            return Promise.resolve({
              get done() {
                var p1 = g.next();
                var p2 = g.return();
                log.push("queued");
                p1.then(function (r) { log.push("p1:" + r.value + ":" + r.done); },
                        function (e) { log.push("p1rej:" + e); });
                p2.then(function (r) { log.push("p2:" + r.value + ":" + r.done); },
                        function (e) { log.push("p2rej:" + e); });
                return false;
              },
              get value() { return 1; }
            });
          }
        };
      }
    };
    async function* outer() { yield* it; }
    g = outer();
    (async function () {
      var r = await g.next();
      log.push("first:" + r.value + ":" + r.done);
      for (var i = 0; i < 4; i++) await Promise.resolve();
      out = log.join("|");
    })();
    "#;
    assert_eq!(
        run_case(source),
        "queued|first:1:false|p1:undefined:true|p2:undefined:true"
    );
}
