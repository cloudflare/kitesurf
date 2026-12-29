// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for upvalues captured by suspended async functions and generators.

use alloc::string::String;

use crate::builtins::promise::drain_microtasks;
use crate::realm::Realm;
use crate::vm::ops;
use crate::DefaultHost;

fn eval(realm: &mut Realm, src: &str) -> String {
    let mut host = DefaultHost;
    let value = realm.vm.eval_source(src, &mut host).expect("eval");
    let text = ops::to_string_value_with_host(&mut realm.vm, &mut host, value).expect("string");
    let id = text.as_string().expect("string id");
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

fn eval_drain(realm: &mut Realm, src: &str) -> String {
    let result = eval(realm, src);
    let mut host = DefaultHost;
    let steps = drain_microtasks(&mut realm.vm, &mut host, 4096).expect("drain");
    assert!(steps <= 4096, "microtasks did not settle: {steps}");
    result
}

#[test]
fn async_callback_reads_captured_array_while_suspended() {
    let mut realm = Realm::new().expect("realm");
    let src = r#"
        var eventsResult = "pending";
        async function f() {
          const events = [];
          const cb = () => events.push("x");
          Promise.resolve().then(cb);
          await Promise.resolve();
          await Promise.resolve();
          return events.join(",");
        }
        f().then(function(v) { eventsResult = v; });
        "started";
    "#;
    assert_eq!(eval_drain(&mut realm, src), "started");
    assert_eq!(eval(&mut realm, "eventsResult"), "x");
}

#[test]
fn generator_and_closure_share_mutations_across_yield() {
    let mut realm = Realm::new().expect("realm");
    let src = r#"
        function* g() {
          let count = 0;
          const read = () => count;
          const bump = () => { count = count + 1; return count; };
          yield bump;
          count = count + 1;
          return count + ":" + read() + ":" + count;
        }
        var it = g();
        var bump = it.next().value;
        bump();
        var resumed = it.next();
        [resumed.value, resumed.done, bump()].join("|");
    "#;
    assert_eq!(eval(&mut realm, src), "2:2:2|true|3");
}

#[test]
fn sequential_awaits_call_local_helper_closures() {
    let mut realm = Realm::new().expect("realm");
    let src = r#"
        var chainResult = "pending";
        async function run() {
          const log = [];
          const open = (x) => { log.push("open" + x); return x + 1; };
          const load = () => open(log.length);
          const a = await Promise.resolve(load());
          const b = await Promise.resolve(load());
          return log.join(",") + ":" + a + ":" + b;
        }
        run().then(function(v) { chainResult = v; });
        "started";
    "#;
    assert_eq!(eval_drain(&mut realm, src), "started");
    assert_eq!(eval(&mut realm, "chainResult"), "open0,open1:1:2");
}

#[test]
fn closures_share_a_variable_before_and_after_its_scope_ends() {
    let mut realm = Realm::new().expect("realm");
    let src = r#"
        (() => {
          const make = () => {
            const log = [];
            const early = () => late;
            try { early() } catch (e) { log.push(e.name) }
            let late = 1;
            const bump = () => { late = late + 1; return late };
            bump();
            late = late * 10;
            log.push(early());
            return [log, bump, early];
          };
          const [log, bump, read] = make();
          bump();
          bump();
          return [...log, read(), bump(), read()].join();
        })()
    "#;
    assert_eq!(eval(&mut realm, src), "ReferenceError,20,22,23,23");
}
