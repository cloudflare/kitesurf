// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::JsError;
use crate::host::{HostHandle, HostHooks, PropDesc};
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{Vm, ops};

#[derive(Default)]
struct ObjectHost {
    own_keys_calls: u32,
    desc_calls: u32,
    get_calls: u32,
    last_handle: Option<HostHandle>,
}

impl HostHooks<Vm> for ObjectHost {
    fn host_own_keys(&mut self, vm: &mut Vm, h: HostHandle) -> Result<Vec<Value>, JsError> {
        self.own_keys_calls += 1;
        self.last_handle = Some(h);
        let mut keys = Vec::new();
        for key in ["a", "b"] {
            keys.push(Value::from_string(vm.heap.strings.intern_str(key)));
        }
        Ok(keys)
    }

    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        self.desc_calls += 1;
        let Some(id) = key.as_string() else {
            return Ok(None);
        };
        let text = vm.heap.strings.to_rust_string_lossy(id);
        let value = match text.as_str() {
            "a" => 1,
            "b" => 2,
            _ => return Ok(None),
        };
        Ok(Some(PropDesc::data(
            Value::from_i32(value),
            true,
            true,
            true,
        )))
    }

    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        self.get_calls += 1;
        let text = vm.atoms.resolve(key).unwrap_or("").to_owned();
        let value = match text.as_str() {
            "a" => 1,
            "b" => 2,
            _ => 0,
        };
        Ok(Value::from_i32(value))
    }
}

fn eval(realm: &mut Realm, host: &mut ObjectHost, source: &str) -> String {
    let value = realm.vm.eval_source(source, host).expect("eval");
    let text = ops::to_string_value_with_host(&mut realm.vm, host, value).expect("string");
    let id = text.as_string().expect("string value");
    realm.vm.heap.strings.to_rust_string_lossy(id)
}

fn run(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"))
}

#[test]
fn object_statics_list_typed_array_indices() {
    for (source, expected) in [
        ("Object.keys(new Uint8Array([7, 8])).join()", "0,1"),
        ("Object.values(new Uint8Array([7, 8])).join()", "7,8"),
        ("Object.entries(new Uint8Array([7])).join()", "0,7"),
        (
            "let a = new Uint8Array(1); a.x = 1; Object.keys(a).join()",
            "0,x",
        ),
        (
            "Object.getOwnPropertyNames(new Uint8Array(2)).join()",
            "0,1",
        ),
        ("JSON.stringify({ ...new Uint8Array([7]) })", r#"{"0":7}"#),
        ("Object.assign([], new Uint8Array([7, 8])).join()", "7,8"),
        ("Object.keys(new DataView(new ArrayBuffer(2))).length", "0"),
        ("Object.keys(new Uint8Array(0)).length", "0"),
    ] {
        let actual = crate::eval_fresh(source).map_err(|error| error.to_string());
        assert_eq!(actual.as_deref(), Ok(expected), "{source}");
    }
    let detached = "let b = new ArrayBuffer(2), a = new Uint8Array(b); b.transfer(); \
        Object.keys(a).length";
    assert_eq!(crate::eval_fresh(detached).unwrap(), "0");
}

#[test]
fn for_in_visits_typed_array_indices() {
    let keys = "let n = []; for (const k in a) n.push(k); n.join()";
    for (setup, expected) in [
        ("let a = new Int16Array(2);", "0,1"),
        ("let a = new Uint8Array(2); a.x = 1;", "0,1,x"),
        ("let a = new Uint8Array(0);", ""),
        ("let a = new DataView(new ArrayBuffer(2));", ""),
        (
            "let b = new ArrayBuffer(2), a = new Uint8Array(b); b.transfer();",
            "",
        ),
    ] {
        let source = format!("{setup} {keys}");
        assert_eq!(crate::eval_fresh(&source).unwrap(), expected, "{setup}");
    }
}

#[test]
fn array_length_survives_dictionary_storage() {
    for (setup, expected) in [
        ("a.x = 1; a.y = 2; delete a.x;", "3,3,3"),
        ("Reflect.defineProperty(a, 'x', { value: 1 });", "3,3,3"),
        ("def(a, 'x', { value: 1 });", "3,3,3"),
        ("def(a, 'x', { get() { return 1; } });", "3,3,3"),
        ("for (let i = 0; i < 100; i++) a['k' + i] = i;", "3,3,3"),
        ("a.x = 1; a.y = 2; delete a.x; a.push(4);", "4,4,4"),
        ("def(a, 'x', { value: 1 }); a.push(4);", "4,4,4"),
        ("def(a, 'x', { value: 1 }); a[5] = 4;", "6,6,6"),
        ("def(a, 'x', { value: 1 }); a.length = 1;", "1,1,1"),
        ("a.x = 1; a.y = 2; delete a.x; a.length = 1;", "1,1,1"),
    ] {
        let source = format!(
            "const def = Object.defineProperty; let a = [1, 2, 3]; {setup} let n = 0; \
             for (let i = 0; i < a.length; i++) n++; \
             [n, a.length, Reflect.get(a, 'length')].join()"
        );
        assert_eq!(crate::eval_fresh(&source).unwrap(), expected, "{setup}");
    }
    let typed = "let a = new Uint8Array(3); a.x = 1; a.y = 2; delete a.x; a.length";
    assert_eq!(crate::eval_fresh(typed).unwrap(), "3");
}

#[test]
fn plain_spread_owns_its_slots_and_preserves_the_destination_prototype() {
    let source = r#"
        var base = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10 };
        var copy = { ...base };
        var extended = { __proto__: null, ...base, a: 11, extra: 12 };
        base.j = 13;
        copy.i = 14;
        [copy.a, copy.j, base.i, extended.a, extended.i, extended.j, extended.extra,
         Object.getPrototypeOf(extended) === null, Object.keys(copy).join("")].join("|")
    "#;
    assert_eq!(run(source), "1|10|9|11|9|10|12|true|abcdefghij");
}

#[test]
fn object_spread_orders_keys_and_rechecks_each_descriptor() {
    let source = r#"
        var log = [], sym = Symbol("end");
        var src = {
            get z() {
                log.push("z");
                delete this.gone;
                Object.defineProperty(this, "hidden", { enumerable: true });
                this.newKey = 7;
                return 2;
            },
            get [sym]() { log.push("sym"); return 3; },
            gone: 4,
            get 1() { log.push("1"); return 1; },
        };
        Object.defineProperty(src, "hidden", { value: 5, configurable: true });
        var copy = { ...src };
        [log.join(), Object.keys(copy).join(), copy[sym], copy.hidden].join("|")
    "#;
    assert_eq!(run(source), "1,z,sym|1,z,hidden|3|5");
}

#[test]
fn object_spread_copies_string_code_units_and_typed_indices() {
    let source = r#"
        var text = { ...null, ...undefined, ..."a😀" };
        var bytes = { ...new Uint8Array([4, 5]) };
        [Object.keys(text).join(), text[0], text[1] + text[2], bytes[0], bytes[1]].join("|")
    "#;
    assert_eq!(run(source), "0,1,2|a|😀|4|5");
}

#[test]
fn object_spread_reads_host_values_after_descriptors() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ObjectHost::default();
    let object = realm.vm.alloc_host_object(HostHandle::new(21), false);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let result = eval(&mut realm, &mut host, "var o = { ...hostObj }; o.a + o.b");
    assert_eq!(result, "3");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        (1, 2, 2)
    );
}

#[test]
fn object_builtins_route_host_keys_and_descriptors() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ObjectHost::default();
    let object = realm.vm.alloc_host_object(HostHandle::new(21), false);
    let atom = realm.vm.intern("hostObj");
    realm.vm.declare_global(atom, object, true);
    let result = eval(
        &mut realm,
        &mut host,
        r#"(function () {
          const keys = Object.keys(hostObj);
          const names = Object.getOwnPropertyNames(hostObj);
          const values = Object.values(hostObj);
          const entries = Object.entries(hostObj);
          const desc = Object.getOwnPropertyDescriptor(hostObj, "a");
          const target = {};
          Object.assign(target, hostObj);
          return [
            keys.join(","),
            names.join(","),
            values.join(","),
            entries.map(function (entry) { return entry.join(":"); }).join(";"),
            desc.value, desc.writable, desc.enumerable, desc.configurable,
            target.a + ":" + target.b,
          ].join("|");
        })()"#,
    );
    assert_eq!(result, "a,b|a,b|1,2|a:1;b:2|1|true|true|true|1:2");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        (5, 9, 6)
    );
    assert_eq!(host.last_handle, Some(HostHandle::new(21)));
    let before = (host.own_keys_calls, host.desc_calls, host.get_calls);
    let plain = eval(
        &mut realm,
        &mut host,
        r#"Object.keys({ x: 1, y: 2 }).join(",") + "|" +
           Object.getOwnPropertyDescriptor({ z: 9 }, "z").value + "|" +
           Object.assign({}, { m: 4 }).m"#,
    );
    assert_eq!(plain, "x,y|9|4");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        before
    );
}

#[test]
fn object_builtins_route_proxy_traps() {
    let mut realm = Realm::new().expect("realm");
    let mut host = ObjectHost::default();
    let result = eval(
        &mut realm,
        &mut host,
        r#"(function () {
          let ownKeysCalls = 0;
          let gopdCalls = 0;
          const target = { a: 1, b: 2 };
          const proxy = new Proxy(target, {
            ownKeys: function (t) {
              ownKeysCalls += 1;
              return ["a", "b", "hidden"];
            },
            getOwnPropertyDescriptor: function (t, k) {
              gopdCalls += 1;
              if (k === "hidden") {
                return { value: 0, enumerable: false, configurable: true };
              }
              return Reflect.getOwnPropertyDescriptor(t, k);
            },
          });
          const keys = Object.keys(proxy).join(",");
          const names = Object.getOwnPropertyNames(proxy).join(",");
          const hidden = Object.getOwnPropertyDescriptor(proxy, "hidden");
          const assigned = Object.assign({}, proxy);
          return [
            keys, names, hidden.value, hidden.enumerable,
            assigned.a, assigned.b, assigned.hidden === undefined,
            ownKeysCalls, gopdCalls,
          ].join("|");
        })()"#,
    );
    assert_eq!(result, "a,b|a,b,hidden|0|false|1|2|true|3|7");
    assert_eq!(
        (host.own_keys_calls, host.desc_calls, host.get_calls),
        (0, 0, 0)
    );
}

#[test]
fn to_property_descriptor_rejects_invalid_descriptors_and_accepts_callable_proxies() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var ok = throws(function() { Object.defineProperty({}, "x", 1); });
ok = ok && throws(function() { Object.defineProperty({}, "x", "desc"); });
ok = ok && throws(function() { Object.defineProperty({}, "x", { value: 1, get: function() {} }); });
ok = ok && throws(function() { Object.defineProperty({}, "x", { value: 1, set: function() {} }); });
ok = ok && throws(function() { Object.defineProperty({}, "x", { get: 1 }); });
ok = ok && throws(function() { Object.defineProperty({}, "x", { set: {} }); });
var target = function() { return 7; };
var getter = new Proxy(target, { apply: function(t, th, a) { return t.apply(th, a); } });
var obj = {};
Object.defineProperty(obj, "p", { get: getter, configurable: true });
ok = ok && obj.p === 7;
var order = [];
var proxyDesc = new Proxy({ value: 3, enumerable: false, configurable: false }, {
  has: function(t, k) { order.push("has:" + String(k)); return k in t; },
  get: function(t, k) { order.push("get:" + String(k)); return t[k]; }
});
var o2 = {};
Object.defineProperty(o2, "q", proxyDesc);
ok = ok && o2.q === 3 && !Object.keys(o2).length && order.indexOf("has:enumerable") < order.indexOf("get:enumerable");
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn define_property_enforces_non_configurable_invariants_and_preserves_attributes() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var obj = {};
Object.defineProperty(obj, "writable", { value: 1, writable: true, configurable: false });
Object.defineProperty(obj, "writable", { value: 2 });
var desc = Object.getOwnPropertyDescriptor(obj, "writable");
var ok = desc.value === 2 && desc.writable === true && !desc.enumerable && !desc.configurable;
Object.defineProperty(obj, "locked", { value: "abc", writable: false, configurable: false });
Object.defineProperty(obj, "locked", { value: "abc" });
ok = ok && obj.locked === "abc";
ok = ok && throws(function() { Object.defineProperty(obj, "locked", { value: "xyz" }); });
ok = ok && throws(function() { Object.defineProperty(obj, "locked", { writable: true }); });
var getter = function() { return 1; };
Object.defineProperty(obj, "acc", { get: getter, configurable: false });
Object.defineProperty(obj, "acc", {});
Object.defineProperty(obj, "acc", { get: getter });
ok = ok && obj.acc === 1 && throws(function() { Object.defineProperty(obj, "acc", { get: function() { return 2; } }); });
ok = ok && throws(function() { Object.defineProperty(obj, "acc", { enumerable: true }); });
var conv = {};
Object.defineProperty(conv, "x", { value: 1, writable: true, configurable: true });
Object.defineProperty(conv, "x", { get: function() { return 9; } });
ok = ok && conv.x === 9 && Object.getOwnPropertyDescriptor(conv, "x").writable === undefined;
Object.defineProperty(conv, "x", { value: 4, writable: false });
desc = Object.getOwnPropertyDescriptor(conv, "x");
ok = ok && desc.value === 4 && desc.writable === false && desc.configurable === true;
var noop = {};
Object.defineProperty(noop, "e", { enumerable: false });
Object.defineProperty(noop, "e", {});
desc = Object.getOwnPropertyDescriptor(noop, "e");
ok = ok && desc.writable === false && desc.configurable === false && desc.enumerable === false;
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn array_length_and_index_definitions_follow_spec_basics() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var a = [0, 1, 2];
Object.defineProperty(a, "length", { value: 2 });
var ok = a.length === 2 && !a.hasOwnProperty("2") && a[1] === 1;
Object.defineProperty(a, "length", { value: 4 });
ok = ok && a.length === 4 && !a.hasOwnProperty("3");
Object.defineProperty(a, "3", { value: 9, writable: true, enumerable: true, configurable: true });
ok = ok && a[3] === 9 && a.length === 4;
var b = [];
Object.defineProperty(b, "1", { value: 10, writable: true, enumerable: true, configurable: true });
Object.defineProperty(b, "2", { value: 11, writable: true, enumerable: true, configurable: true });
ok = ok && b.length === 3 && b[1] === 10 && b[2] === 11 && Object.keys(b).join(",") === "1,2";
Object.defineProperty(b, "length", { writable: false });
ok = ok && Object.getOwnPropertyDescriptor(b, "length").writable === false;
ok = ok && throws(function() { Object.defineProperty(b, "length", { value: 1 }); });
ok = ok && throws(function() { Object.defineProperty(b, "3", { value: 1 }); });
ok = ok && b.length === 3 && b[2] === 11;
var c = [];
var bad = false;
try { Object.defineProperty(c, "length", { value: -1 }); } catch (e) { bad = e instanceof RangeError; }
ok = ok && bad && c.length === 0;
var blocked = [0, 1];
Object.defineProperty(blocked, "1", { value: 1, configurable: false });
ok = ok && throws(function() { Object.defineProperty(blocked, "length", { value: 1 }); });
ok = ok && blocked.length === 2;
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn freeze_seal_and_integrity_checks_handle_dense_elements_accessors_and_proxies() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var arr = [1, 2];
Object.seal(arr);
var ok = Object.isSealed(arr) && !Object.isFrozen(arr) && !Object.isExtensible(arr);
var frozen = Object.freeze([1, 2]);
ok = ok && Object.isFrozen(frozen) && Object.isSealed(frozen) && !Object.getOwnPropertyDescriptor(frozen, "length").writable;
var obj = {};
Object.defineProperty(obj, "acc", { get: function() { return 4; }, configurable: true });
Object.freeze(obj);
var desc = Object.getOwnPropertyDescriptor(obj, "acc");
ok = ok && Object.isFrozen(obj) && desc.configurable === false && typeof desc.get === "function" && obj.acc === 4;
var calls = [];
var target = { a: 1 };
var proxy = new Proxy(target, {
  preventExtensions: function(t) { calls.push("prevent"); Object.preventExtensions(t); return true; },
  ownKeys: function(t) { calls.push("keys"); return Reflect.ownKeys(t); },
  getOwnPropertyDescriptor: function(t, k) { calls.push("gopd:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); },
  defineProperty: function(t, k, d) { calls.push("define:" + String(k) + ":" + d.configurable + ":" + d.writable); return Reflect.defineProperty(t, k, d); }
});
Object.seal(proxy);
ok = ok && calls.join(",") === "prevent,keys,define:a:false:undefined";
ok = ok && Object.isSealed(proxy) && Object.getOwnPropertyDescriptor(target, "a").configurable === false;
var target2 = { b: 1 };
var order = [];
var proxy2 = new Proxy(target2, {
  getOwnPropertyDescriptor: function(t, k) { order.push(String(k)); return Reflect.getOwnPropertyDescriptor(t, k); }
});
Object.freeze(proxy2);
ok = ok && order.join(",") === "b" && Object.isFrozen(proxy2);
var badProxy = new Proxy({}, { preventExtensions: function() { return false; } });
ok = ok && throws(function() { Object.freeze(badProxy); }) && throws(function() { Object.seal(badProxy); });
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn define_properties_create_and_descriptor_collection_cover_proxies_and_primitives() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var obj = {};
Object.defineProperties(obj, { a: { value: 1, enumerable: true }, b: { get: function() { return 2; }, enumerable: true } });
var ok = obj.a === 1 && obj.b === 2 && Object.keys(obj).join(",") === "a,b";
var first = Object.create({ inherited: true }, true);
ok = ok && Object.getPrototypeOf(first).inherited === true && Object.getOwnPropertyNames(first).length === 0;
first = Object.create({ p: 1 }, 42);
ok = ok && Object.getOwnPropertyNames(first).length === 0;
var seen = [];
var props = new Proxy({ hidden: { value: 1, enumerable: false }, shown: { value: 2, enumerable: true } }, {
  ownKeys: function(t) { return ["hidden", "shown"]; },
  getOwnPropertyDescriptor: function(t, k) { seen.push(String(k)); return Object.getOwnPropertyDescriptor(t, k); }
});
var out = {};
Object.defineProperties(out, props);
ok = ok && out.shown === 2 && out.hidden === 1 && !Object.getOwnPropertyDescriptor(out, "hidden").enumerable && seen.join(",") === "hidden,shown";
var prim = Object.getOwnPropertyDescriptors("ab");
ok = ok && Object.keys(prim).join(",") === "0,1,length" && prim.length.value === 2 && prim[0].value === "a" && prim[0].configurable === false;
ok = ok && Object.keys(Object.getOwnPropertyDescriptors(7)).length === 0;
var descriptors = Object.getOwnPropertyDescriptors({ a: 1, b: 2 });
ok = ok && Object.keys(descriptors).join(",") === "a,b" && descriptors.a.value === 1;
ok = ok && !throws(function() { Object.defineProperties({}, false); });
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn enumeration_and_group_by_observe_mutation_and_iterator_keys() {
    let source = r#"
var log = [];
var obj = {
  a: "A",
  get b() { log.push("get:b"); Object.defineProperty(this, "c", { enumerable: false }); return "B"; },
  c: "C"
};
var values = Object.values(obj);
var ok = values.join(",") === "A,B" && log.join(",") === "get:b";
var removed = { a: 1, get b() { delete this.c; return 2; }, c: 3 };
ok = ok && Object.entries(removed).length === 2 && !removed.hasOwnProperty("c");
var proxyLog = "";
var source = { a: 0, b: 0 };
var proxy = new Proxy(source, {
  ownKeys: function() { proxyLog += "|ownKeys"; return ["a", "b"]; },
  getOwnPropertyDescriptor: function(t, k) { proxyLog += "|gopd:" + k; return Object.getOwnPropertyDescriptor(t, k); },
  get: function(t, k) { proxyLog += "|get:" + k; return t[k]; }
});
Object.entries(proxy);
ok = ok && proxyLog === "|ownKeys|gopd:a|get:a|gopd:b|get:b";
var grouped = Object.groupBy([1, "1", { toString: function() { return 1; } }], function(v) { return v; });
ok = ok && Object.keys(grouped).join(",") === "1" && grouped[1].length === 3;
var groupedLengths = Object.groupBy(["hello", "test", "world"], function(s) { return s.length; });
ok = ok && Object.keys(groupedLengths).join(",") === "4,5" && groupedLengths[5].join(",") === "hello,world";
var groupedString = Object.groupBy("🥰💩🙏😈", function(c) { return c < "🙏" ? "before" : "after"; });
ok = ok && Object.keys(groupedString).join(",") === "after,before" && groupedString.before.length === 2 && groupedString.after.length === 2;
ok = ok && Object.keys(Object.groupBy([1], function() { return 2; })).join(",") === "2";
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn legacy_accessors_and_to_string_tags_work_without_regressions() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var ok = true;
var obj = {};
var getter = function() { return 11; };
ok = obj.__defineGetter__("x", getter) === undefined;
var desc = Object.getOwnPropertyDescriptor(obj, "x");
ok = ok && desc.get === getter && desc.set === undefined && desc.enumerable === true && desc.configurable === true && obj.x === 11;
obj.__defineSetter__("x", function(v) { obj.saved = v; });
obj.x = 5;
ok = ok && obj.saved === 5 && obj.__lookupGetter__("x") === getter && typeof obj.__lookupSetter__("x") === "function";
var child = Object.create(obj);
ok = ok && child.__lookupGetter__("x") === getter && child.__lookupGetter__("missing") === undefined;
ok = ok && throws(function() { obj.__defineGetter__("bad", 1); });
ok = ok && throws(function() { Object.prototype.__defineGetter__.call(null, "x", getter); });
var locked = Object.defineProperty({}, "locked", { value: 1, configurable: false });
ok = ok && throws(function() { locked.__defineGetter__("locked", getter); });
var tagTarget = Boolean.prototype;
tagTarget[Symbol.toStringTag] = "Custom";
ok = ok && Object.prototype.toString.call(true) === "[object Custom]" && Object.prototype.toString.call(Boolean.prototype) === "[object Custom]";
delete tagTarget[Symbol.toStringTag];
ok = ok && Object.prototype.toString.call(true) === "[object Boolean]";
var gen = function*() {};
ok = ok && Object.prototype.toString.call(gen) === "[object GeneratorFunction]" && Object.prototype.toString.call(gen()) === "[object Generator]";
var fnProxy = new Proxy(function() {}, {});
ok = ok && Object.prototype.toString.call(fnProxy) === "[object Function]";
var arrProxy = new Proxy([], {});
ok = ok && Object.prototype.toString.call(arrProxy) === "[object Array]";
ok = ok && Object.prototype.toString.call(Reflect) === "[object Reflect]";
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn boxed_primitive_wrappers_match_constructor_and_object_semantics() {
    let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return e instanceof TypeError; } }
var ok = true;
var s = new String("hi");
ok = ok && typeof s === "object" && typeof String("hi") === "string";
ok = ok && s[0] === "h" && s[1] === "i" && s.length === 2;
ok = ok && s.valueOf() === "hi" && s.toString() === "hi";
ok = ok && String.prototype.valueOf.call(s) === "hi";
ok = ok && Object.getOwnPropertyNames(s).join(",") === "0,1,length";
var lengthDesc = Object.getOwnPropertyDescriptor(s, "length");
var indexDesc = Object.getOwnPropertyDescriptor(s, "0");
ok = ok && lengthDesc.value === 2 && !lengthDesc.writable && !lengthDesc.enumerable && !lengthDesc.configurable;
ok = ok && indexDesc.value === "h" && !indexDesc.writable && indexDesc.enumerable && !indexDesc.configurable;
ok = ok && Object.prototype.toString.call(s) === "[object String]";
var n = new Number(7);
ok = ok && typeof n === "object" && typeof Number(7) === "number";
ok = ok && n.valueOf() === 7 && n.toString() === "7" && n.toFixed(1) === "7.0";
ok = ok && Number.prototype.valueOf.call(n) === 7;
ok = ok && Object.prototype.toString.call(n) === "[object Number]";
var b = new Boolean(false);
ok = ok && typeof b === "object" && typeof Boolean(false) === "boolean";
ok = ok && b.valueOf() === false && b.toString() === "false";
ok = ok && Boolean(new Boolean(false)) === true;
ok = ok && Object.prototype.toString.call(b) === "[object Boolean]";
ok = ok && Object("x") instanceof String && Object(1) instanceof Number && Object(true) instanceof Boolean;
ok = ok && Object("x").valueOf() === "x" && Object(1).valueOf() === 1 && Object(true).valueOf() === true;
ok = ok && Object.prototype.valueOf.call("p").valueOf() === "p";
ok = ok && throws(function() { String.prototype.valueOf.call({}); });
ok = ok && throws(function() { Number.prototype.valueOf.call({}); });
ok = ok && throws(function() { Boolean.prototype.valueOf.call({}); });
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn ordinary_behavior_negative_controls_are_unchanged() {
    let source = r#"
var ok = Object.is("foo", String("foo")) && !Object.is(0, -0) && Object.is(NaN, NaN);
var proto = {};
var o = Object.create(proto);
o.a = 1;
ok = ok && Object.getPrototypeOf(o) === proto && Object.keys(o).join(",") === "a";
var assigned = Object.assign({}, { a: 1, b: 2 });
ok = ok && assigned.a === 1 && assigned.b === 2 && Object.isExtensible(assigned);
var arr = [1, 2, 3];
ok = ok && arr.length === 3 && arr[1] === 2 && arr.join(",") === "1,2,3";
var def = {};
Object.defineProperty(def, "m", { value: 1, writable: true, enumerable: true, configurable: true });
def.m = 2;
ok = ok && def.m === 2;
delete def.m;
ok = ok && !("m" in def);
ok ? "ok" : "fail";
"#;
    assert_eq!(run(source), "ok");
}

#[test]
fn typed_array_integrity_and_reflect_prevent_extensions() {
    let rows = [
        (
            "(()=>{var ta=new Int32Array(0);Object.preventExtensions(ta);\
             return [Object.isExtensible(ta),Object.isSealed(ta),Object.isFrozen(ta)].join(',')})()",
            "false,true,true",
        ),
        (
            "(()=>{var ta=new Int32Array(1);Object.preventExtensions(ta);\
             return [Object.isExtensible(ta),Object.isSealed(ta),Object.isFrozen(ta)].join(',')})()",
            "false,false,false",
        ),
        (
            "(()=>{var ta=new Int32Array(2);var err;try{Object.seal(ta)}catch(e){err=e.constructor.name}\
             return [err,Object.isExtensible(ta),Object.isSealed(ta)].join(',')})()",
            "TypeError,false,false",
        ),
        (
            "(()=>{var ta=new Int32Array(2);try{Object.seal(ta)}catch(e){};var err;\
             try{(function(){'use strict';ta.c=15})()}catch(e){err=e.constructor.name}\
             return [err,ta.c].join(',')})()",
            "TypeError,",
        ),
        (
            "(()=>{var rab=new ArrayBuffer(16,{maxByteLength:32});\
             return [Reflect.preventExtensions(new Int32Array(rab,0,4)),\
             Reflect.preventExtensions(new Int32Array(rab)),\
             Reflect.preventExtensions(new Int32Array(rab,4,2))].join(',')})()",
            "false,false,false",
        ),
        (
            "(()=>{var g=new SharedArrayBuffer(16,{maxByteLength:32});\
             return [Reflect.preventExtensions(new Int32Array(g,0,4)),\
             Reflect.preventExtensions(new Int32Array(g))].join(',')})()",
            "true,false",
        ),
        (
            "(()=>{var rab=new ArrayBuffer(16,{maxByteLength:32});\
             try{Object.preventExtensions(new Int32Array(rab,0,4));return 'no'}\
             catch(e){return e.constructor.name}})()",
            "TypeError",
        ),
        (
            "(()=>{var ta=new Int32Array(0);Object.seal(ta);\
             return [Object.isExtensible(ta),Object.isSealed(ta),Object.isFrozen(ta)].join(',')})()",
            "false,true,true",
        ),
        (
            "(()=>{var b=new ArrayBuffer(4);var ta=new Int32Array(b);b.transfer();Object.freeze(ta);\
             return [Object.isExtensible(ta),Object.isSealed(ta),Object.isFrozen(ta)].join(',')})()",
            "false,true,true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), expected, "{source}");
    }
    let error = crate::eval_fresh("(()=>{var ta=new Int32Array(2);Object.seal(ta);return 'no'})()")
        .expect_err("expected error");
    assert_eq!(error.kind, crate::error::ErrorKind::TypeError);
}

#[test]
fn array_length_define_property_order() {
    let rows: &[(&str, &str)] = &[
        (
            "(function(){try{Object.defineProperty([],'length',{value:-1,configurable:true});return 'none'}catch(e){return e.name}})()",
            "RangeError",
        ),
        (
            "(function(){try{Object.defineProperty([],'length',{value:NaN,enumerable:true});return 'none'}catch(e){return e.name}})()",
            "RangeError",
        ),
        (
            "(function(){try{Object.defineProperty({},'length',{value:-1,configurable:true});return 'none'}catch(e){return e.name}})()",
            "none",
        ),
        (
            "(function(){var calls=0;var value={valueOf:function(){calls++;return -1}};var r;try{Object.defineProperty([],'length',{value:value,configurable:true});r='none'}catch(e){r=e.name}return r+'|'+calls})()",
            "RangeError|2",
        ),
        (
            "(function(){var calls=0;var value={valueOf:function(){calls++;return 0}};var a=[1,2];Object.defineProperty(a,'length',{value:value});return a.length+'|'+calls})()",
            "0|2",
        ),
        (
            "(function(){var a=[1,2];var calls=0;var length={valueOf:function(){calls++;if(calls===2)Object.defineProperty(a,'length',{writable:false});return a.length}};var r;try{Object.defineProperty(a,'length',{value:length,writable:true});r='none'}catch(e){r=e.name}return r+'|'+calls+'|'+a.length+'|'+Object.getOwnPropertyDescriptor(a,'length').writable})()",
            "TypeError|2|2|false",
        ),
        (
            "(function(){var a=[];Object.defineProperty(a,'length',{value:0,writable:false});var c=0;var conv={valueOf:function(){c++;return 0}};Object.defineProperty(a,'length',{value:conv});Object.defineProperty(a,'length',{value:conv});return a.length+'|'+c})()",
            "0|4",
        ),
        (
            "(function(){var a=[];Object.defineProperty(a,'length',{value:0,writable:false});Object.defineProperty(a,'length',{value:''});return a.length+'|'+Object.getOwnPropertyDescriptor(a,'length').writable})()",
            "0|false",
        ),
        (
            "(function(){var a=[];Object.defineProperty(a,'length',{value:0,writable:false});var c=0;var conv={valueOf:function(){c++;if(c>2)return 0;throw new SyntaxError('fnord')}};var r;try{Object.defineProperty(a,'length',{value:conv,writable:true,configurable:true,enumerable:true});r='none'}catch(e){r=e.name}return r+'|'+c+'|'+a.length})()",
            "SyntaxError|1|0",
        ),
        (
            "(function(){var a=[1,2,3];Object.defineProperty(a,'length',{value:1});return a.length+'|'+a[0]+'|'+(1 in a)+'|'+a.hasOwnProperty(1)+'|'+Object.keys(a).join(',')})()",
            "1|1|false|false|0",
        ),
        (
            "(function(){try{Object.defineProperty([1,2],'length',{get:function(){return 1}});return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn in_operator_requires_object_right_operand() {
    let rows: &[(&str, &str)] = &[
        (
            r#"try { "toString" in true; "no" } catch (e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"try { "MAX_VALUE" in 1; "no" } catch (e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"try { "length" in "string"; "no" } catch (e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"try { "toString" in undefined; "no" } catch (e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"try { "toString" in null; "no" } catch (e) { e.constructor.name }"#,
            "TypeError",
        ),
        (
            r#"try { null in null; "no" } catch (e) { e.constructor.name }"#,
            "TypeError",
        ),
        (r#"var o = {a:1}; "a" in o"#, "true"),
        (r#"var o = {null:1}; null in o"#, "true"),
        (
            r#"var calls=0; var k={toString(){calls++; return "x"}}; try { k in true } catch(e){} calls"#,
            "0",
        ),
        (
            r#"var calls=0; var k={toString(){calls++; return "a"}}; var r = k in {a:1}; r + ":" + calls"#,
            "true:1",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn create_list_from_array_like_clamps_length() {
    let rows: &[(&str, &str)] = &[
        (
            "function count(){ return arguments.length } Reflect.apply(count, undefined, {length: -Infinity})",
            "0",
        ),
        (
            "function count(){ return arguments.length } Reflect.apply(count, undefined, {length: NaN})",
            "0",
        ),
        (
            "function count(){ return arguments.length } Reflect.apply(count, undefined, {length: -1})",
            "0",
        ),
        (
            "function count(){ return arguments.length } Reflect.apply(count, undefined, {length: 2})",
            "2",
        ),
        (
            "function count(){ return arguments.length } try { Reflect.apply(count, undefined, {length: Infinity}); \"no\" } catch(e) { e.constructor.name }",
            "RangeError",
        ),
        (
            "function count(){ return arguments.length } Reflect.construct(count, {length: -Infinity}).length",
            "undefined",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn ordinary_set_proto_stops_cycle_check_at_proxy() {
    let rows: &[(&str, &str)] = &[
        (
            "var obj = {}; var proxy = new Proxy(Object.create(obj), {}); Reflect.setPrototypeOf(obj, proxy)",
            "true",
        ),
        (
            "var obj = {}; var proxy = new Proxy(Object.create(obj), {}); Reflect.setPrototypeOf(obj, proxy); Reflect.getPrototypeOf(obj) === proxy",
            "true",
        ),
        ("var a = {}; Reflect.setPrototypeOf(a, a)", "false"),
        (
            "var a = {}, b = Object.create(a); Reflect.setPrototypeOf(a, b)",
            "false",
        ),
        (
            "var proto = {}, obj = Object.preventExtensions(Object.create(proto)); Reflect.setPrototypeOf(obj, {})",
            "false",
        ),
        (
            "var proto = {}, obj = Object.preventExtensions(Object.create(proto)); Reflect.setPrototypeOf(obj, proto)",
            "true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn object_prototype_set_proto_is_immutable() {
    let rows: &[(&str, &str)] = &[
        (
            "(function(){try{Object.setPrototypeOf(Object.prototype,Object.create(null));return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "Reflect.setPrototypeOf(Object.prototype,Object.create(null))",
            "false",
        ),
        ("Reflect.setPrototypeOf(Object.prototype,null)", "true"),
        (
            "(function(){var o={};o.__proto__={a:1};return Object.getPrototypeOf(o).a})()",
            "1",
        ),
        (
            "(function(){try{Object.prototype.__proto__=Object.create(null);return 'none'}catch(e){return e.name}})()",
            "TypeError",
        ),
        (
            "(function(){var p=Object.create(null);var o={};Object.setPrototypeOf(o,p);return [Object.getPrototypeOf(o)===p,Reflect.setPrototypeOf(Object.getPrototypeOf([]),null)].join('|')})()",
            "true|true",
        ),
        (
            "(function(){var o={};var p={};Object.setPrototypeOf(o,p);return [Object.getPrototypeOf(o)===p,Object.getPrototypeOf(Object.prototype)===null,Object.isExtensible(Object.prototype)].join('|')})()",
            "true|true|true",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(run(source), *expected, "{source}");
    }
}

#[test]
fn object_constructor_honours_subclass_new_target() {
    let rows = [
        (
            "(function(){class O extends Object{};var o=new O({a:1});return [String(o.a),Object.keys(o).length,Object.getPrototypeOf(o)===O.prototype,o instanceof O].join('|')})()",
            "undefined|0|true|true",
        ),
        (
            "(function(){class O extends Object{};var o=Reflect.construct(Object,[{b:2}],O);return [String(o.b),Object.keys(o).length,Object.getPrototypeOf(o)===O.prototype].join('|')})()",
            "undefined|0|true",
        ),
        (
            "(function(){var o=Reflect.construct(Object,[{a:1}],Array);return [o.a,Array.isArray(o),Object.getPrototypeOf(o)===Array.prototype,Object.getOwnPropertyNames(o).join(',')].join('|')})()",
            "|false|true|",
        ),
        (
            "(function(){var arg={a:1};return [new Object(arg)===arg,Object(arg)===arg,new Object(null).length===undefined].join('|')})()",
            "true|true|true",
        ),
        (
            "(function(){var d=Array.from.call(Date,['A','B']);return [Array.isArray(d),Object.prototype.toString.call(d),Object.getPrototypeOf(d)===Date.prototype,d.length,d[0],d[1]].join('|')})()",
            "false|[object Date]|true|2|A|B",
        ),
        (
            "(function(){function C(arg){this.args=arguments}var c=Array.from.call(C,{length:1,0:'zero'});return [c instanceof C,c.args.length,c.args[0],c.length,c[0]].join('|')})()",
            "true|1|1|1|zero",
        ),
        (
            "(function(){var o=null;function C(){o=this;this[0]=0;this[1]=0;this[2]=0;this[3]=0;Object.defineProperty(this,'length',{writable:false,configurable:true,value:4})}C.from=Array.from;var n;try{C.from([0,10,20,30]);n='none'}catch(e){n=e.name}return [n,o[0],o[1],o[2],o[3],o.length].join('|')})()",
            "TypeError|0|10|20|30|4",
        ),
        (
            "(function(){function D(){this[0]=7}var d=Array.from.call(D,[9]);var e=Array.from.call(D,{length:1,0:9});return [d[0],e[0],JSON.stringify(d)].join('|')})()",
            "9|9|{\"0\":9,\"length\":1}",
        ),
        (
            "(function(){var a=Array.from.call(Object,[]);return [Array.isArray(a),Object.getPrototypeOf(a)===Object.prototype,Object.getOwnPropertyNames(a).join(','),a.length].join('|')})()",
            "false|true|length|0",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(
            crate::eval_fresh(source).expect(source),
            *expected,
            "{source}"
        );
    }
}

#[test]
fn dictionary_delete_and_array_length_keep_order() {
    let rows: &[(&str, &str)] = &[
        (
            "var o={}; for(var i=0;i<100;i++)o['k'+i]=i; for(var i=0;i<100;i+=2)delete o['k'+i]; var ks=Object.keys(o); var r=[ks.length,ks[0],ks[49]]; o.new=1; r.push(Object.keys(o)[50]); r.join(',')",
            "50,k1,k99,new",
        ),
        (
            "var a=[]; for(var i=0;i<50;i++)a.push(i); a.x=1; a.push(50); a.length",
            "51",
        ),
    ];
    for (source, expected) in rows {
        assert_eq!(
            crate::eval_fresh(source).expect(source),
            *expected,
            "{source}"
        );
    }
}

#[test]
fn array_descriptors_agree_with_the_array() {
    let source = "var out = [], show = (d) => [d.value, d.writable, d.configurable].join('/'); \
         function check(a) { for (let key of ['length', '0']) { \
           let all = [Object.getOwnPropertyDescriptor(a, key), \
             Reflect.getOwnPropertyDescriptor(a, key), Object.getOwnPropertyDescriptors(a)[key], \
             Reflect.getOwnPropertyDescriptor(new Proxy(a, {}), key)].map(show); \
           out.push(new Set(all).size === 1 ? all[0] : all.join(' ')); } } \
         var grown = [1, 2]; Object.defineProperty(grown, 'g', { configurable: true }); \
         grown[9] = 1; check(grown); check(Object.freeze([1, 2])); check(Object.seal([1, 2])); \
         check(Object.defineProperty([1, 2], 'length', { writable: false })); out.join()";
    assert_eq!(
        crate::eval_fresh(source).expect("descriptors"),
        "10/true/false,1/true/true,2/false/false,1/false/false,\
         2/true/false,1/true/false,2/false/false,1/true/true"
    );
}

#[test]
fn reflect_define_property_respects_the_array() {
    let source = "var out = [], f = Object.freeze([1, 2]), s = Object.seal([1, 2]), a = [1, 2]; \
         out.push(Reflect.defineProperty(f, '0', { value: 9 }), f[0], \
           Reflect.defineProperty(f, '0', { enumerable: false }), \
           Reflect.defineProperty(f, '0', { value: 1 }), \
           Reflect.defineProperty(s, '0', { value: 9 }), s[0], \
           Reflect.defineProperty(s, '1', { configurable: true }), \
           Reflect.defineProperty(s, '2', { value: 9 }), \
           Reflect.defineProperty(a, '0', { enumerable: false }), Object.keys(a).join(), \
           Reflect.defineProperty(a, '4', { value: 5 }), a.length, \
           Object.getOwnPropertyDescriptor(a, '4').writable); \
         var r = /x/; Reflect.defineProperty(r, '0', { value: 3 }); \
         out.push(r[0], Object.keys(r).length); out.join()";
    assert_eq!(
        crate::eval_fresh(source).expect("reflect"),
        "false,1,false,true,true,9,false,false,true,1,true,5,false,3,0"
    );
}

#[test]
fn push_respects_an_inherited_read_only_element() {
    let source = "var p = []; Object.defineProperty(p, '0', { value: 1, configurable: true }); \
         var a = Object.setPrototypeOf([], p), out = []; \
         try { a.push(2); } catch (e) { out.push(e.name); } out.push(a.length, a.hasOwnProperty(0)); \
         var b = Object.setPrototypeOf([], [1]); out.push(b.push(2), b[0]); out.join()";
    assert_eq!(
        crate::eval_fresh(source).expect("push"),
        "TypeError,0,false,1,2"
    );
}

#[test]
fn defining_an_element_respects_its_stored_attributes() {
    let source = "var a = [1, 2]; Object.defineProperty(a, '1', { configurable: false }); \
         var all = { value: 9, writable: true, enumerable: true, configurable: true }; \
         var out = [Reflect.defineProperty(a, '1', all), a[1]]; \
         try { Object.defineProperty(a, '1', all); } catch (e) { out.push(e.name, a[1]); } \
         Object.defineProperty(a, '0', { enumerable: false }); \
         out.push(Reflect.defineProperty(a, '0', all), a[0], Object.keys(a).join('')); \
         out.join()";
    assert_eq!(
        crate::eval_fresh(source).expect("elements"),
        "false,2,TypeError,2,true,9,01"
    );
}

#[test]
fn object_tags_follow_the_value_and_its_prototype() {
    let eval = |source: &str| crate::eval_fresh(source).expect(source);
    assert_eq!(
        eval(
            "const tag = (v) => Object.prototype.toString.call(v).slice(8, -1); \
             const gen = function* () {}; \
             const bare = Object.setPrototypeOf(function* () {}, Function.prototype); \
             [[], new Proxy([], {}), new Proxy(function () {}, {}), new Proxy(new Date(0), {}), \
              gen, bare, 1, true, 's', Object(1), /x/, new Date(0), new Error()].map(tag).join()"
        ),
        "Array,Array,Function,Object,GeneratorFunction,Function,Number,Boolean,String,Number,\
         RegExp,Date,Error"
    );
    assert_eq!(
        eval("[true, 1, 's', {}, () => 1].map((v) => Array.prototype.toString.call(v)).join()"),
        "[object Boolean],[object Number],[object String],[object Object],[object Function]"
    );
}

#[test]
fn rope_string_key_lists_pass_the_old_limit() {
    let length = if cfg!(feature = "gc_zeal") {
        300
    } else {
        1_048_577
    };
    let make = format!("const s = 'a'.repeat({length}); ");
    for (body, expected) in [
        ("Object.keys(s).length", length),
        ("Object.getOwnPropertyNames(s).length", length + 1),
        (
            "(() => { let n = 0; for (const k in s) n++; return n; })()",
            length,
        ),
    ] {
        let source = format!("(() => {{ {make} return {body}; }})()");
        assert_eq!(
            crate::eval_fresh(&source).expect(&source),
            expected.to_string(),
            "{source}"
        );
    }
    assert_eq!(
        crate::eval_fresh("Object.keys('ab').join()").expect("small keys"),
        "0,1"
    );
    assert_eq!(
        crate::eval_fresh("Object.getOwnPropertyNames('ab').join()").expect("small names"),
        "0,1,length"
    );
    assert_eq!(
        crate::eval_fresh(
            "(() => { let out = ''; for (const k in 'ab') out += k; return out; })()"
        )
        .expect("small for-in"),
        "01"
    );
}

#[test]
fn string_primitive_names_reserve_exact_capacity() {
    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var names = Object.getOwnPropertyNames('a'.repeat(100000));")
        .expect("names");
    let id = engine
        .eval_value("names")
        .expect("array")
        .as_object()
        .expect("object");
    let elements = engine.realm().vm.heap.elements_of(id).expect("elements");
    let Some(crate::ElementsKind::PackedValues(data)) =
        engine.realm().vm.heap.elements.get(elements)
    else {
        panic!("expected PackedValues");
    };
    assert_eq!(data.len(), 100001);
    assert_eq!(data.capacity(), 100001);
}

#[test]
fn object_freeze_shortcut_and_cached_shape_match_builtin() {
    assert_eq!(
        run(r#"(() => {
                const sym = Symbol("s");
                const vals = [42, -0, "abc", null, undefined, true, false, sym, 7n];
                const same = vals.every((v) => Object.is(Object.freeze(v), v));
                return [Object.freeze() === undefined, same, Object.is(Object.freeze(-0), -0), Object.freeze(7n) === 7n].join("|");
            })()"#),
        "true|true|true|true"
    );

    assert_eq!(
        run(r#"(() => {
                const out = [];
                const empty = Object.freeze({});
                out.push(Object.isFrozen(empty), Object.isSealed(empty), Object.isExtensible(empty));
                const obj = Object.freeze({ a: 1, b: 2 });
                const da = Object.getOwnPropertyDescriptor(obj, "a");
                out.push(Object.isFrozen(obj), Object.isSealed(obj), !Object.isExtensible(obj),
                    da.value, da.writable, da.configurable);
                const strictErr = [];
                try { (function() { "use strict"; obj.a = 9; })(); strictErr.push("no"); }
                catch (e) { strictErr.push(e.name); }
                try { (function() { "use strict"; obj.c = 3; })(); strictErr.push("no"); }
                catch (e) { strictErr.push(e.name); }
                try { (function() { "use strict"; delete obj.a; })(); strictErr.push("no"); }
                catch (e) { strictErr.push(e.name); }
                out.push(strictErr.join(","));
                (function() { obj.a = 9; obj.c = 3; delete obj.a; })();
                out.push(obj.a, "c" in obj, "a" in obj);
                const many = {};
                for (let i = 0; i < 12; i++) many["k" + i] = i;
                Object.freeze(many);
                const dm = Object.getOwnPropertyDescriptor(many, "k11");
                out.push(Object.isFrozen(many), dm.writable, dm.configurable, many.k11);
                const key = Symbol("k");
                const symObj = Object.freeze({ [key]: 7, a: 1 });
                const ds = Object.getOwnPropertyDescriptor(symObj, key);
                out.push(symObj[key], ds.writable, ds.configurable);
                let gets = 0;
                const acc = Object.freeze({ get x() { gets++; return 5; } });
                const dx = Object.getOwnPropertyDescriptor(acc, "x");
                out.push(acc.x, gets, typeof dx.get, dx.set === undefined, dx.configurable,
                    dx.writable === undefined);
                const twice = Object.freeze(Object.freeze({ a: 1, b: 2 }));
                const dt = Object.getOwnPropertyDescriptor(twice, "a");
                out.push(Object.isFrozen(twice), dt.writable, dt.configurable, twice.a);
                return out.join("|");
            })()"#),
        "true|true|false|true|true|true|1|false|false|TypeError,TypeError,TypeError|\
         1|false|true|true|false|false|11|7|false|false|5|1|function|true|false|true|\
         true|false|false|1"
    );

    assert_eq!(
        run(r#"(() => {
                class C {
                    #x = 1;
                    a = 2;
                    bump() { this.#x += 1; return this.#x; }
                }
                const c = Object.freeze(new C());
                const d = Object.getOwnPropertyDescriptor(c, "a");
                const out = [Object.isFrozen(c), d.writable, d.configurable, c.bump(), c.bump()];
                let err = "";
                try { (function() { "use strict"; c.a = 5; })(); } catch (e) { err = e.name; }
                out.push(c.a, err);
                return out.join("|");
            })()"#),
        "true|false|false|2|3|2|TypeError"
    );

    assert_eq!(
        run(r#"(() => {
                const proto = { x: 1 };
                const child = Object.create(proto);
                let s = 0;
                for (let i = 0; i < 100; i++) { s += child.x; child.y = i; }
                delete child.y;
                Object.freeze(proto);
                let err = "";
                try { (function() { "use strict"; child.x = 2; })(); } catch (e) { err = e.name; }
                return [child.x, err, Object.isFrozen(proto),
                    Object.getOwnPropertyDescriptor(proto, "x").writable, s].join("|");
            })()"#),
        "1|TypeError|true|false|100"
    );

    assert_eq!(
        run(r#"(() => {
                const out = [];
                const order = [];
                const target = { a: 1 };
                const proxy = new Proxy(target, {
                    preventExtensions(t) { order.push("prevent"); Object.preventExtensions(t); return true; },
                    ownKeys(t) { order.push("keys"); return Reflect.ownKeys(t); },
                    getOwnPropertyDescriptor(t, k) { order.push("desc:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); },
                    defineProperty(t, k, d) { order.push("define:" + String(k)); return Reflect.defineProperty(t, k, d); },
                });
                Object.freeze(proxy);
                out.push(order.join(","), Object.isFrozen(proxy));
                const badProxy = new Proxy({}, { preventExtensions() { return false; } });
                let err = "";
                try { Object.freeze(badProxy); } catch (e) { err = e.name; }
                out.push(err);
                const arr = Object.freeze([1, 2]);
                const dl = Object.getOwnPropertyDescriptor(arr, "length");
                const d0 = Object.getOwnPropertyDescriptor(arr, "0");
                out.push(Object.isFrozen(arr), dl.writable, arr.length, arr[0],
                    d0.writable, d0.configurable);
                let taErr = "";
                try { Object.freeze(new Int32Array(2)); } catch (e) { taErr = e.name; }
                const emptyTa = new Int32Array(0);
                Object.freeze(emptyTa);
                out.push(taErr, Object.isExtensible(emptyTa), Object.isFrozen(emptyTa));
                const re = /a/;
                re.lastIndex = 5;
                Object.freeze(re);
                const dli = Object.getOwnPropertyDescriptor(re, "lastIndex");
                out.push(dli.writable, dli.configurable, re.lastIndex);
                function argsFn(a) {
                    Object.freeze(arguments);
                    return [Object.isFrozen(arguments), arguments[0],
                        Object.getOwnPropertyDescriptor(arguments, "0").writable].join(":");
                }
                out.push(argsFn(7));
                function f(a, b) {}
                Object.freeze(f);
                const fl = Object.getOwnPropertyDescriptor(f, "length");
                const fn = Object.getOwnPropertyDescriptor(f, "name");
                const fp = Object.getOwnPropertyDescriptor(f, "prototype");
                out.push(Object.isFrozen(f), fl.writable, fl.configurable, fn.writable,
                    fn.configurable, f.length, f.name, fp.writable);
                const bs = new String("ab");
                Object.freeze(bs);
                const b0 = Object.getOwnPropertyDescriptor(bs, "0");
                const b1 = Object.getOwnPropertyDescriptor(bs, "1");
                out.push(Object.isFrozen(bs), b0.value, b0.writable, b0.configurable,
                    b1.value, b1.writable, b1.configurable);
                const idx = Object.freeze({ 0: "a", a: 1 });
                const di = Object.getOwnPropertyDescriptor(idx, "0");
                out.push(Object.isFrozen(idx), idx[0], di.writable, di.configurable, idx.a);
                const d = { a: 1, b: 2 };
                delete d.a;
                Object.freeze(d);
                const db = Object.getOwnPropertyDescriptor(d, "b");
                out.push(Object.isFrozen(d), d.b, db.writable, db.configurable, "a" in d);
                return out.join("|");
            })()"#),
        "prevent,keys,desc:a,define:a|true|TypeError|true|false|2|1|false|false|\
         TypeError|false|true|false|false|5|true:7:false|true|false|false|false|false|\
         2|f|false|true|a|false|false|b|false|false|true|a|false|false|1|true|2|false|false|false"
    );

    assert_eq!(
        run(r#"(() => {
                const original = Object.freeze;
                let seen = 0;
                Object.freeze = (x) => { seen++; return "over"; };
                const a = Object.freeze({ a: 1 });
                Object.freeze = original;
                const b = Object.freeze({ a: 1 });
                return [a, seen, b.a, Object.isFrozen(b), Object.freeze === original].join("|");
            })()"#),
        "over|1|1|true|true"
    );

    let mut global = crate::Engine::new().expect("engine");
    assert_eq!(
        global
            .eval_script("Object.freeze(globalThis) === globalThis")
            .expect("freeze global"),
        "true"
    );
    assert_eq!(
        global
            .eval_script("Object.isFrozen(globalThis) + '|' + Object.isExtensible(globalThis)")
            .expect("global state"),
        "true|false"
    );

    if !cfg!(feature = "gc_zeal") {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(
                "function spin(n) { let s = 0; for (let i = 0; i < n; i++) { \
                 Object.freeze({ a: i, b: 2 }); Object.freeze({}); \
                 Object.freeze(42); Object.freeze(); s += i; } return s; }",
            )
            .expect("setup");
        assert_eq!(engine.eval_script("spin(4)").expect("warm"), "6");
        let before = crate::counters::total(crate::counters::Event::BuiltinCall);
        assert_eq!(engine.eval_script("spin(8)").expect("spin"), "28");
        assert_eq!(
            crate::counters::total(crate::counters::Event::BuiltinCall),
            before
        );
    }

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script("var a = { x: 1, y: 2 }, b = { x: 3, y: 4 };")
        .expect("objects");
    let a = engine
        .eval_value("a")
        .expect("a")
        .as_object()
        .expect("object");
    let b = engine
        .eval_value("b")
        .expect("b")
        .as_object()
        .expect("object");
    let (shape_a, shape_b) = {
        let vm = &engine.realm().vm;
        (vm.heap.header(a).shape, vm.heap.header(b).shape)
    };
    assert_eq!(shape_a, shape_b);
    assert!(shape_a.is_dynamic());
    let (frozen, before_len, again, after_len) = {
        let vm = &mut engine.realm_mut().vm;
        let frozen = vm.heap.shapes.frozen_shape(shape_a).expect("frozen shape");
        let before = vm.heap.shapes.len();
        let again = vm.heap.shapes.frozen_shape(shape_b).expect("cached shape");
        let after = vm.heap.shapes.len();
        (frozen, before, again, after)
    };
    assert_eq!(frozen, again);
    assert_eq!(before_len, after_len);
    assert_eq!(
        engine
            .realm_mut()
            .vm
            .heap
            .shapes
            .frozen_shape(crate::value::ShapeId::EMPTY),
        Some(crate::value::ShapeId::EMPTY)
    );
    let mut clone = engine.realm().vm.heap.shapes.clone();
    assert_eq!(clone.frozen_shape(shape_a), Some(frozen));
    assert_eq!(clone.frozen_shape(shape_b), Some(frozen));
    engine
        .eval_script("Object.freeze(a); Object.freeze(b);")
        .expect("freeze");
    assert_eq!(engine.realm().vm.heap.header(a).shape, frozen);
    assert_eq!(engine.realm().vm.heap.header(b).shape, frozen);

    let mut gc_engine = crate::Engine::new().expect("engine");
    gc_engine
        .eval_script(
            "var f = Object.freeze({ s: 'young' + '1', o: { v: 2 }, a: [3] }); \
             function check() { \
                 const ds = Object.getOwnPropertyDescriptor(f, 's'); \
                 const dobj = Object.getOwnPropertyDescriptor(f, 'o'); \
                 return [f.s, f.o.v, f.a[0], Object.isFrozen(f), ds.writable, \
                     ds.configurable, dobj.writable, dobj.configurable].join('|'); \
             }",
        )
        .expect("setup");
    let expected = gc_engine.eval_script("check()").expect("before");
    assert_eq!(expected, "young1|2|3|true|false|false|false|false");
    gc_engine
        .realm_mut()
        .vm
        .collect_young(&mut crate::DefaultHost);
    gc_engine.realm_mut().vm.heap.complete_sweep();
    assert_eq!(
        gc_engine.eval_script("check()").expect("after young"),
        expected
    );
    gc_engine
        .realm_mut()
        .vm
        .collect_garbage(&mut crate::DefaultHost);
    gc_engine.realm_mut().vm.heap.complete_sweep();
    assert_eq!(
        gc_engine.eval_script("check()").expect("after full"),
        expected
    );
    assert!(gc_engine.realm().vm.heap.miscounted().is_empty());
}
