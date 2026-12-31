// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;

use super::{native_slot_get, native_slot_set};
use crate::value::Value;
use crate::{DefaultHost, Engine};

#[test]
fn hidden_slot_natives_are_not_page_visible() {
    let mut engine = Engine::new().expect("engine");
    assert_eq!(
        engine
            .eval_script("typeof __ks_slot_get + ',' + typeof __ks_slot_set")
            .expect("globals"),
        "undefined,undefined"
    );
}

#[test]
fn hidden_slots_stay_invisible_and_work_after_freeze() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"(function() {
      var h = Iterator.from([1, 2]).map(function(x) { return x * 10; });
      var keys = [
        Object.keys(h).length,
        Object.getOwnPropertyNames(h).length,
        Object.getOwnPropertySymbols(h).length,
        Reflect.ownKeys(h).length,
        JSON.stringify(h),
        Object.keys(Object.assign({}, h)).length,
        Object.keys({...h}).length
      ].join("|");
      Object.freeze(h);
      var first = h.next().value;
      var h2 = Iterator.from([3, 4]).map(function(x) { return x; });
      Object.preventExtensions(h2);
      var second = h2.next().value;
      return [keys, first, second, Object.isFrozen(h), Object.isExtensible(h2)].join(",");
    })()"#;
    assert_eq!(
        engine.eval_script(source).expect("slots"),
        "0|0|0|0|{}|0|0,10,3,true,false"
    );
}

#[test]
fn hidden_slots_ignore_proxy_receivers_without_running_traps() {
    let mut engine = Engine::new().expect("engine");
    let source = r#"(function() {
      var log = [];
      function trap(name) {
        return function() { log.push(name); return Reflect[name].apply(Reflect, arguments); };
      }
      var w = Iterator.from([1, 2]);
      var p = new Proxy(w, {
        get: trap("get"),
        set: trap("set"),
        has: trap("has"),
        getOwnPropertyDescriptor: trap("getOwnPropertyDescriptor"),
        ownKeys: trap("ownKeys"),
        getPrototypeOf: trap("getPrototypeOf"),
        deleteProperty: trap("deleteProperty")
      });
      var wrapNext = Object.getPrototypeOf(w).next;
      var helper = Iterator.from([1]).map(function(x) { return x; });
      var helperNext = Object.getPrototypeOf(helper).next;
      var out = [];
      try { wrapNext.call(p); out.push("wrap-ok"); } catch (e) { out.push("wrap-" + e.name); }
      try { helperNext.call(p); out.push("helper-ok"); } catch (e) { out.push("helper-" + e.name); }
      return out.join(",") + "|" + log.length;
    })()"#;
    assert_eq!(
        engine.eval_script(source).expect("proxies"),
        "wrap-TypeError,helper-TypeError|0"
    );
}

#[test]
fn hidden_slots_work_on_frozen_non_extensible_and_proxy_targets() {
    let mut engine = Engine::new().expect("engine");
    let mut host = DefaultHost;
    let frozen = engine
        .eval_value("var frozen = Object.freeze({}); frozen")
        .expect("frozen");
    let sealed = engine
        .eval_value("var sealed = Object.preventExtensions({}); sealed")
        .expect("sealed");
    let proxy = engine
        .eval_value("var proxied = new Proxy(frozen, {}); proxied")
        .expect("proxy");
    let vm = &mut engine.realm_mut().vm;
    for &target in &[frozen, sealed] {
        for (kind, value) in [(0, 41), (1, 42)] {
            let set_args = [target, Value::from_i32(kind), Value::from_i32(value)];
            native_slot_set(vm, &mut host, Value::UNDEFINED, &set_args).expect("set");
        }
        for (kind, value) in [(0, 41), (1, 42)] {
            let get_args = [target, Value::from_i32(kind)];
            let found = native_slot_get(vm, &mut host, Value::UNDEFINED, &get_args).expect("get");
            assert_eq!(found.as_i32(), Some(value));
        }
    }
    let get_args = [proxy, Value::from_i32(0)];
    assert!(
        native_slot_get(vm, &mut host, Value::UNDEFINED, &get_args)
            .expect("proxy get")
            .is_undefined()
    );
    let set_args = [proxy, Value::from_i32(0), Value::from_i32(9)];
    assert!(
        native_slot_set(vm, &mut host, Value::UNDEFINED, &set_args)
            .expect_err("proxy set")
            .kind
            == crate::ErrorKind::TypeError
    );
    assert_eq!(
        engine
            .eval_script(
                "Object.isFrozen(frozen) + ',' + Reflect.ownKeys(frozen).length + ',' + \
                 Object.isExtensible(sealed) + ',' + Reflect.ownKeys(sealed).length"
            )
            .expect("integrity"),
        "true,0,false,0"
    );
}

#[test]
fn collection_frees_many_async_generators() {
    // The gc_zeal build collects before every allocation; 1,000 still exceed the limit below.
    let count = if cfg!(feature = "gc_zeal") {
        1_000
    } else {
        10_000
    };
    let source = format!("for (var i = 0; i < {count}; i++) {{ g(); }} 'done'");
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script("async function* g() { yield 1; } 'ready'")
        .expect("setup");
    let baseline = engine
        .realm_mut()
        .vm
        .collect_garbage(&mut DefaultHost)
        .objects_live;
    for _ in 0..2 {
        engine.eval_script(&source).expect("loop");
        let stats = engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        assert!(
            stats.objects_live <= baseline + 200,
            "live {} baseline {} freed {}",
            stats.objects_live,
            baseline,
            stats.objects_freed
        );
    }
}
