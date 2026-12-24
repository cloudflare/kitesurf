// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::{DefaultHost, Engine};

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

#[test]
fn async_generator_fast_paths_and_fallbacks_match_v8() {
    let source = r#"
    var log = [];
    var out = "pending";

    async function test1() {
      async function* g() {
        log.push("g0");
        yield { x: 1 };
        log.push("g1");
        yield { then(r) { log.push("then"); r(2); } };
        log.push("g2");
        yield { then: 42 };
        log.push("g3");
        try {
          yield { get then() { log.push("get-then"); throw new Error("bad-then"); } };
        } catch (e) {
          log.push("caught:" + e.message);
        }
        log.push("g4");
        return 9;
      }
      var it = g();
      var p1 = it.next();
      Promise.resolve().then(function() { log.push("tick1"); });
      var r1 = await p1;
      log.push("r1:" + r1.value.x + ":" + r1.done);
      var r2 = await it.next();
      log.push("r2:" + r2.value + ":" + r2.done);
      var r3 = await it.next();
      log.push("r3:" + r3.value.then + ":" + r3.done);
      var r4 = await it.next();
      log.push("r4:" + r4.value + ":" + r4.done);
    }

    async function test2() {
      async function* g1() { yield 1; }
      var i1 = g1();
      var a = await i1.return(77);
      var b = await i1.next();
      async function* g2() { yield 1; }
      var i2 = g2();
      var err = "none";
      try { await i2.throw("err2"); } catch (e) { err = e; }
      async function* g3() { yield 1; }
      var i3 = g3();
      var typeErr = "none";
      try { Object.getPrototypeOf((function*(){}).prototype).next.call(i3); } catch (e) { typeErr = e.name; }
      async function* g4() { yield 1; }
      var origProto = g4.prototype;
      g4.prototype = { custom: 123, __proto__: Object.getPrototypeOf(origProto) };
      var custom = g4().custom;
      log.push("t2:" + a.value + ":" + a.done + ":" + String(b.value) + ":" + b.done + ":" + err + ":" + typeErr + ":" + custom);
    }

    async function test3() {
      var fin = 0;
      async function* inner(a) {
        let local = a;
        const bump = () => ++local;
        try {
          yield arguments[0] + bump();
          const got = await Promise.resolve(10);
          yield got + bump();
        } finally {
          fin++;
        }
      }
      async function* outer() { yield* inner(5); yield 99; }
      var it = outer();
      var rs = await Promise.all([it.next(), it.next(), it.next(), it.next()]);
      log.push("t3:" + [rs[0].value, rs[1].value, rs[2].value, rs[3].done, fin].join(","));
    }

    async function test4() {
      class SubP extends Promise {}
      var ctorGets = 0;
      var p = new SubP(function(resolve) { resolve(55); });
      Object.defineProperty(p, "constructor", {
        get() { ctorGets++; return Promise; },
        configurable: true,
      });
      async function* g() { yield p; }
      var r = await g().next();
      log.push("t4:" + [r.value, r.done, ctorGets].join(":"));
    }

    async function test5() {
      var inherited = 0;
      async function* g() { yield { a: 1 }; }
      var r;
      try {
        Object.prototype.then = function(resolve) {
          inherited++;
          delete Object.prototype.then;
          resolve(321);
        };
        r = await g().next();
      } finally {
        delete Object.prototype.then;
      }
      log.push("t5:" + [r.value, inherited].join(":"));
    }

    Promise.resolve()
      .then(test1)
      .then(test2)
      .then(test3)
      .then(test4)
      .then(test5)
      .then(function() { out = log.join("|"); }, function(e) { out = "ERR:" + e; });
    "#;
    assert_eq!(
        run(source),
        "g0|tick1|r1:1:false|g1|then|r2:2:false|g2|r3:42:false|g3|get-then|caught:bad-then|g4|r4:9:true|t2:77:true:undefined:true:err2:TypeError:123|t3:11,17,99,true,1|t4:55:false:1|t5:321:1"
    );
}

#[test]
fn async_generator_promise_protocol_patches_match_v8() {
    let source = r#"
    var log = [];
    var out = "pending";
    var origThen = Promise.prototype.then;
    var origCtor = Object.getOwnPropertyDescriptor(Promise.prototype, "constructor");
    async function* g() {
      log.push("g0");
      yield Promise.resolve(1);
      log.push("g1");
      yield Object.create(Promise.prototype);
      log.push("g2");
      yield Promise.resolve(3);
      log.push("g3");
      return 4;
    }
    async function test() {
      var it = g();
      var r1 = await it.next();
      log.push("r1:" + r1.value + ":" + r1.done);
      Promise.prototype.then = function(onF, onR) {
        log.push("patched-then");
        return onF(7);
      };
      var r2 = await it.next();
      Promise.prototype.then = origThen;
      log.push("r2:" + r2.value + ":" + r2.done);
      Object.defineProperty(Promise.prototype, "constructor", {
        get: function() { log.push("get-ctor"); return Promise; },
        configurable: true,
      });
      var r3 = await it.next();
      Object.defineProperty(Promise.prototype, "constructor", origCtor);
      log.push("r3:" + r3.value + ":" + r3.done);
      var r4 = await it.next();
      log.push("r4:" + r4.value + ":" + r4.done);
      out = log.join("|");
    }
    test().catch(function(e) { out = "ERR:" + e; });
    "#;
    assert_eq!(
        run(source),
        "g0|r1:1:false|g1|patched-then|r2:7:false|g2|get-ctor|get-ctor|r3:3:false|g3|r4:4:true"
    );
}

#[test]
fn async_generator_intrinsics_and_plain_yield_elision() {
    let mut engine = Engine::new().expect("engine");
    assert!(engine.realm().vm.intrinsics.async_generator.proto.is_some());
    assert!(engine.realm().vm.intrinsics.async_generator.next.is_some());
    engine
        .eval_script(
            "async function* items() { for (let i = 0; i < 100; i++) yield { n: i }; } \
             var out = 0; async function sum() { let s = 0; \
             for await (const item of items()) s += item.n; out = s; }",
        )
        .expect("setup");
    engine.eval_script("sum(); 0").expect("warmup");
    let before = engine.realm().vm.heap.alloc_count();
    engine.eval_script("sum(); 0").expect("measured");
    let allocated = engine.realm().vm.heap.alloc_count() - before;
    if !cfg!(feature = "gc_zeal") {
        assert!(allocated < 350, "allocated {allocated}");
    }
    assert_eq!(engine.eval_script("String(out)").expect("out"), "4950");
}

fn collect_young_and_full(engine: &mut Engine) {
    let mut host = DefaultHost;
    engine.realm_mut().vm.collect_young(&mut host);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
    engine.realm_mut().vm.collect_garbage(&mut host);
    assert!(engine.realm().vm.heap.miscounted().is_empty());
}

#[test]
fn async_generator_survives_young_and_full_gc() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            "async function* g() { yield { k: this.tag }; await Promise.resolve(1); \
             yield { k: this.tag + 1 }; } var it = g.call({ tag: 7 }); var r1, r2;",
        )
        .expect("setup");
    collect_young_and_full(&mut engine);
    engine
        .eval_script("it.next().then(r => { r1 = r; }); 0")
        .expect("first");
    collect_young_and_full(&mut engine);
    engine
        .eval_script("it.next().then(r => { r2 = r; }); 0")
        .expect("second");
    collect_young_and_full(&mut engine);
    assert_eq!(
        engine
            .eval_script("r1.value.k + ',' + r1.done + ',' + r2.value.k + ',' + r2.done")
            .expect("values"),
        "7,false,8,false"
    );
}
