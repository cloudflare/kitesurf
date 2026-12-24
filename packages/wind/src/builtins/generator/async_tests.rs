// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::Engine;

fn run(source: &str) -> String {
    let mut engine = Engine::new().expect("engine");
    engine.eval_script(source).expect("setup");
    engine.eval_script("String(out)").expect("out")
}

#[test]
fn yield_star_sync_iterator_order_and_results() {
    let source = r#"
    var log = [];
    function makeIterator() {
      return {
        [Symbol.iterator]() {
          var count = 0;
          return {
            get next() { log.push("get next"); return function(v) { count++; log.push("call next:" + arguments.length + ":" + String(v)); return count === 1 ? { value: "next", done: false } : { value: "done", done: true }; }; },
            get return() { log.push("get return"); return function(v) { log.push("call return:" + arguments.length + ":" + String(v)); return { value: "ret", done: true }; }; },
            get throw() { log.push("get throw"); return function(v) { log.push("call throw:" + arguments.length + ":" + String(v)); return { value: "thr", done: true }; }; }
          };
        }
      };
    }
    async function* nextGen() { var r = yield* makeIterator(); log.push("after next:" + r); return "end"; }
    async function* returnGen() { yield* makeIterator(); }
    async function* throwGen() { var r = yield* makeIterator(); log.push("after throw:" + r); return "end"; }
    var out = "pending";
    var it = nextGen();
    var chain = it.next().then(function(v) {
      log.push("n1:" + v.value + ":" + v.done);
      return it.next("arg");
    }).then(function(v) {
      log.push("n2:" + v.value + ":" + v.done);
      var rt = returnGen();
      return rt.next().then(function(v) {
        log.push("r1:" + v.value + ":" + v.done);
        return rt.return("R");
      }).then(function(v) {
        log.push("r2:" + v.value + ":" + v.done);
        var th = throwGen();
        return th.next().then(function(v) {
          log.push("t1:" + v.value + ":" + v.done);
          return th.throw("T");
        }).then(function(v) { log.push("t2:" + v.value + ":" + v.done); });
      });
    }).then(function() { out = log.join("|"); }, function(e) { out = "ERR:" + e; });
    chain.then(function() {});
    "#;
    assert_eq!(
        run(source),
        "get next|call next:1:undefined|n1:next:false|call next:1:arg|after next:done|n2:end:true|get next|call next:1:undefined|r1:next:false|get return|call return:1:R|r2:ret:true|get next|call next:1:undefined|t1:next:false|get throw|call throw:1:T|after throw:thr|t2:end:true"
    );
}

#[test]
fn async_from_sync_throw_undefined_closes_iterator() {
    let source = r#"
    var thrown = new TypeError("close");
    function run(kind) {
      var log = [];
      var obj = {
        [Symbol.iterator]() {
          return {
            next() { return { value: 1, done: false }; },
            get throw() { log.push("get throw"); return undefined; },
            get return() {
              log.push("get return");
              if (kind === "getter-undefined") return undefined;
              if (kind === "poisoned") return function() { log.push("call return:" + arguments.length); throw thrown; };
              if (kind === "bad") return function() { log.push("call return:" + arguments.length); return 2; };
              if (kind === "object") return function() { log.push("call return:" + arguments.length); return { value: 2, done: true }; };
              return function() { log.push("call return:" + arguments.length); return undefined; };
            }
          };
        }
      };
      async function* wrap() { yield* obj; }
      var iter = wrap();
      return iter.next().then(function() {
        return iter.throw("T").then(function() { return "resolved"; }, function(e) {
          return (e === thrown ? "same" : e.constructor.name) + ":" + log.join("|");
        });
      }).then(function(body) {
        return iter.next().then(function(r) { return body + "|next:" + r.done + ":" + r.value; });
      });
    }
    var out = "pending";
    Promise.all(["getter-undefined", "undefined", "poisoned", "bad", "object"].map(run)).then(function(values) { out = values.join("\n"); });
    "#;
    assert_eq!(
        run(source),
        "TypeError:get throw|get return|next:true:undefined\nTypeError:get throw|get return|call return:0|next:true:undefined\nsame:get throw|get return|call return:0|next:true:undefined\nTypeError:get throw|get return|call return:0|next:true:undefined\nTypeError:get throw|get return|call return:0|next:true:undefined"
    );
}

#[test]
fn async_generator_resumption_ticks_match_await_order() {
    let star = r#"
    var actual = [];
    var asyncIter = {
      [Symbol.asyncIterator]() { return this; },
      next() { return { done: false }; },
      get return() { actual.push("get return"); }
    };
    async function* f() { actual.push("start"); yield* asyncIter; }
    var out = "pending";
    Promise.resolve(0).then(function() { actual.push("tick 1"); })
      .then(function() { actual.push("tick 2"); })
      .then(function() { actual.push("tick 3"); })
      .then(function() { out = actual.join(","); });
    var it = f();
    it.next();
    it.return({ get then() { actual.push("get then"); } });
    "#;
    assert_eq!(
        run(star),
        "start,tick 1,get then,tick 2,get return,get then,tick 3"
    );
    let plain = r#"
    var actual = [];
    async function* f() { actual.push("start"); yield 123; }
    var out = "pending";
    Promise.resolve(0).then(function() { actual.push("tick 1"); })
      .then(function() { actual.push("tick 2"); })
      .then(function() { out = actual.join(","); });
    var it = f();
    it.next();
    it.return({ get then() { actual.push("get then"); } });
    "#;
    assert_eq!(run(plain), "start,tick 1,get then,tick 2");
}

#[test]
fn iterator_results_have_no_visible_delegate_marker() {
    let source = r#"
    var out = "pending";
    var make = function(flag) {
      return {
        [Symbol.asyncIterator]() {
          return { next() { var r = { value: 9, done: false }; if (flag) { r.__ksDelegateYield = true; } return r; } };
        }
      };
    };
    async function* a() { yield* make(false); }
    async function* b() { yield* make(true); }
    async function* c() { yield 5; }
    async function* d() { yield* [7]; }
    Promise.all([a().next(), b().next(), c().next(), d().next()]).then(function(rs) {
      out = rs.map(function(r) {
        return [r.value, r.done, Object.keys(r).join(","), "__ksDelegateYield" in r, Object.getOwnPropertyNames(r).join(",")].join(":");
      }).join("|");
    });
    "#;
    assert_eq!(
        run(source),
        "9:false:value,done:false:value,done|9:false:value,done:false:value,done|5:false:value,done:false:value,done|7:false:value,done:false:value,done"
    );
}
