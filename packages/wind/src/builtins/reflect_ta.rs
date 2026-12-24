// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Integer-Indexed Exotic Object rules (ECMA-262 10.4.5) for Reflect helpers.

use crate::atom::Atom;
use crate::builtins::R;
use crate::builtins::number_ops::{number_to_string, string_to_number};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::heap::ObjectKind;
use crate::host::{HostHooks, PropDesc};
use crate::realm::TYPED_DATA_VIEW;
use crate::value::{ObjectId, Value};
use crate::vm::{Vm, get_property, has_property, set_property};

fn canonical_numeric_index(vm: &Vm, atom: Atom) -> Option<f64> {
    let text = vm.atoms.resolve(atom)?;
    if text == "-0" {
        return Some(-0.0);
    }
    let number = string_to_number(text);
    (number_to_string(number, 10) == text).then_some(number)
}

/// Returns true when `atom` is a canonical numeric index of an integer-indexed object.
pub(super) fn is_typed_numeric_key(vm: &Vm, id: ObjectId, atom: Atom) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::TypedArray {
        return false;
    }
    let Some(view) = vm.heap.typed_arrays.get_raw(header.payload as u32) else {
        return false;
    };
    if view.kind() == TYPED_DATA_VIEW {
        return false;
    }
    canonical_numeric_index(vm, atom).is_some()
}

/// Implements `[[GetOwnProperty]]` for a TypedArray canonical numeric index.
pub(super) fn own_descriptor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
) -> R<Option<PropDesc>> {
    let target = Value::from_object(id);
    if !has_property(vm, host, target, atom)? {
        return Ok(None);
    }
    let value = get_property(vm, host, target, atom)?;
    Ok(Some(PropDesc::data(value, true, true, true)))
}

/// Implements `[[DefineOwnProperty]]` for a TypedArray canonical numeric index.
pub(super) fn define_own(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    id: ObjectId,
    atom: Atom,
    desc: &PropDesc,
) -> R<bool> {
    let target = Value::from_object(id);
    if !has_property(vm, host, target, atom)? {
        return Ok(false);
    }
    if desc.get.is_some() || desc.set.is_some() {
        return Ok(false);
    }
    let non_default = desc.configurable == Some(false)
        || desc.enumerable == Some(false)
        || desc.writable == Some(false);
    if non_default {
        return Ok(false);
    }
    if let Some(value) = desc.value {
        set_property(vm, host, target, atom, value, false)?;
    }
    Ok(true)
}

/// Returns the number of integer index keys, or `None` for non-indexed objects.
pub(crate) fn own_index_count(vm: &Vm, id: ObjectId) -> Option<u32> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::TypedArray {
        return None;
    }
    let view = vm
        .heap
        .typed_arrays
        .get_raw(header.payload as u32)
        .copied()?;
    if view.kind() == TYPED_DATA_VIEW {
        return None;
    }
    let Some(kind) = TypedArrayKind::from_code(view.kind()) else {
        return Some(0);
    };
    let Some(buffer) = view.buffer() else {
        return Some(0);
    };
    let buffer_header = vm.heap.header(buffer);
    if buffer_header.kind != ObjectKind::ArrayBuffer {
        return Some(0);
    }
    let Some(data) = vm.heap.array_buffers.get_raw(buffer_header.payload as u32) else {
        return Some(0);
    };
    let byte_length =
        u64::from(view.byte_offset()) + u64::from(view.length()) * u64::from(kind.elem_size());
    let in_bounds = !data.is_detached()
        && byte_length <= crate::builtins::typed_array::view::buffer_byte_len(vm, buffer) as u64;
    Some(if in_bounds { view.length() } else { 0 })
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::error::ErrorKind;
    use crate::{Engine, RealmSnapshot};
    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}\n{source}"))
    }
    fn eval_err(source: &str) -> ErrorKind {
        let snapshot = RealmSnapshot::shared().expect("snapshot");
        let mut engine = Engine::from_snapshot(snapshot);
        engine.eval_value(source).expect_err("expected error").kind
    }
    #[test]
    fn reflect_keeps_signed_names_distinct_from_element_indices() {
        let source = r#"
            var a = [10, 20];
            a.tag = 0;
            a['+1'] = 30;
            var keys = Reflect.ownKeys(a).join();
            var named = Reflect.getOwnPropertyDescriptor(a, '+1').value;
            Reflect.deleteProperty(a, '+1');
            var deleted = !Reflect.has(a, '+1');
            Reflect.defineProperty(a, '+4', { value: 40 });
            [keys, named, deleted, a[1], a.length, a['+4'], 4 in a].join('|');
        "#;
        assert_eq!(eval(source), "0,1,length,tag,+1|30|true|20|2|40|false");
    }

    #[test]
    fn reflect_methods_cover_all_thirteen_operations_on_ordinary_objects() {
        let source = r#"
var proto = {}; var o = { a: 1 }; var ok = true; ok = ok && Reflect.getPrototypeOf(o) !== proto; ok = ok && Reflect.setPrototypeOf(o, proto) === true && Reflect.getPrototypeOf(o) === proto; ok = ok && Reflect.get(o, "a") === 1; ok = ok && Reflect.set(o, "b", 2) === true && Reflect.get(o, "b") === 2; ok = ok && Reflect.has(o, "a") === true && Reflect.has(o, "z") === false; ok = ok && Reflect.deleteProperty(o, "b") === true && Reflect.has(o, "b") === false; ok = ok && Reflect.defineProperty(o, "c", { value: 3, writable: true, enumerable: true, configurable: true }) === true; var d = Reflect.getOwnPropertyDescriptor(o, "c"); ok = ok && d.value === 3 && d.writable === true && d.enumerable === true && d.configurable === true; ok = ok && Reflect.getOwnPropertyDescriptor(o, "missing") === undefined; ok = ok && Reflect.isExtensible(o) === true; ok = ok && Reflect.preventExtensions(o) === true && Reflect.isExtensible(o) === false; ok = ok && Reflect.set(o, "fresh", 8) === false; ok = ok && Reflect.ownKeys(o).join(",") === "a,c"; ok = ok && Reflect.apply(function(a, b) { return a + b; }, null, [2, 4]) === 6; var C = function(x) { this.x = x; }; var instance = Reflect.construct(C, [9]); ok = ok && Reflect.get(instance, "x") === 9;
ok && typeof Reflect.set === "function" && Reflect.ownKeys(Reflect).length === 14 ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_traps_cover_all_thirteen_operations() {
        let source = r#"
var log = []; var target = { a: 1 }; var handler = {
  get: function(t, k, r) { log.push("get:" + k); return 11; },
  set: function(t, k, v, r) { log.push("set:" + k); return true; },
  has: function(t, k) { log.push("has:" + k); return true; },
  deleteProperty: function(t, k) { log.push("del:" + k); return true; },
  getOwnPropertyDescriptor: function(t, k) { log.push("gopd:" + k); return { value: 5, writable: true, enumerable: true, configurable: true }; },
  defineProperty: function(t, k, d) { log.push("def:" + k); return true; },
  ownKeys: function(t) { log.push("keys"); return ["a"]; },
  getPrototypeOf: function(t) { log.push("proto"); return null; },
  setPrototypeOf: function(t, v) { log.push("setproto"); return true; },
  isExtensible: function(t) { log.push("ext"); return true; },
  preventExtensions: function(t) { log.push("prev"); return false; }
}; var p = new Proxy(target, handler); var ok = Reflect.get(p, "a") === 11; ok = ok && Reflect.set(p, "x", 9) === true; ok = ok && Reflect.has(p, "missing") === true; ok = ok && Reflect.deleteProperty(p, "a") === true; ok = ok && Reflect.getOwnPropertyDescriptor(p, "a").value === 5; ok = ok && Reflect.defineProperty(p, "b", { value: 2, configurable: true }) === true; ok = ok && Reflect.ownKeys(p).join(",") === "a"; ok = ok && Reflect.getPrototypeOf(p) === null; ok = ok && Reflect.setPrototypeOf(p, null) === true; ok = ok && Reflect.isExtensible(p) === true; ok = ok && Reflect.preventExtensions(p) === false; var callable = function() { return 0; }; var callProxy = new Proxy(callable, {
  apply: function(t, th, a) { log.push("apply"); return a[0] + a[1]; },
  construct: function(t, a, nt) { log.push("construct"); return { value: a[0] }; }
}); ok = ok && Reflect.apply(callProxy, null, [2, 3]) === 5; ok = ok && Reflect.get(Reflect.construct(callProxy, [7]), "value") === 7; ok = ok && log.join(",") === "get:a,set:x,has:missing,del:a,gopd:a,def:b,keys,proto,setproto,ext,prev,apply,construct";
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_constructor_validates_and_missing_traps_forward() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var ok = throws(function() { new Proxy(1, {}); }); ok = ok && throws(function() { Proxy({}, {}); }); var target = { a: 1, b: 2 }; var p = new Proxy(target, {}); ok = ok && Reflect.get(p, "a") === 1; ok = ok && Reflect.set(p, "c", 3) === true && target.c === 3; ok = ok && Reflect.has(p, "c") === true; ok = ok && Reflect.deleteProperty(p, "b") === true && Reflect.has(target, "b") === false; ok = ok && Reflect.getPrototypeOf(p) === Reflect.getPrototypeOf(target); ok = ok && Reflect.ownKeys(p).join(",") === "a,c"; ok = ok && Reflect.defineProperty(p, "d", { value: 4, enumerable: true, configurable: true }) === true; ok = ok && Reflect.get(p, "d") === 4; ok = ok && Reflect.isExtensible(p) === true && Reflect.preventExtensions(p) === true; ok = ok && Reflect.isExtensible(target) === false && Reflect.ownKeys(p).join(",") === "a,c,d"; ok = ok && throws(function() { Reflect.apply(new Proxy({}, {}), null, []); }); ok = ok && throws(function() { Reflect.construct(new Proxy({}, {}), []); }); var badConstruct = new Proxy(function() {}, { construct: function() { return 1; } }); ok = ok && throws(function() { Reflect.construct(badConstruct, []); }); var proxyViaReflect = Reflect.construct(Proxy, [{ z: 9 }, {}]); ok = ok && Reflect.get(proxyViaReflect, "z") === 9;
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_revocable_revokes_all_operations_and_is_idempotent() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var r = Proxy.revocable({ a: 1 }, { get: function() { return 9; } }); var ok = r.proxy !== undefined && typeof r.revoke === "function"; ok = ok && Reflect.ownKeys(r).join(",") === "proxy,revoke"; ok = ok && Reflect.get(r.proxy, "a") === 9;
r.revoke(); ok = ok && throws(function() { Reflect.get(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.set(r.proxy, "a", 2); }); ok = ok && throws(function() { Reflect.has(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.deleteProperty(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.getOwnPropertyDescriptor(r.proxy, "a"); }); ok = ok && throws(function() { Reflect.defineProperty(r.proxy, "a", { value: 1 }); }); ok = ok && throws(function() { Reflect.ownKeys(r.proxy); }); ok = ok && throws(function() { Reflect.getPrototypeOf(r.proxy); }); ok = ok && throws(function() { Reflect.setPrototypeOf(r.proxy, null); }); ok = ok && throws(function() { Reflect.isExtensible(r.proxy); }); ok = ok && throws(function() { Reflect.preventExtensions(r.proxy); }); ok = ok && r.revoke() === undefined; var rf = Proxy.revocable(function(a) { return a; }, {});
rf.revoke(); ok = ok && throws(function() { Reflect.apply(rf.proxy, null, [1]); }); ok = ok && throws(function() { Reflect.construct(rf.proxy, [1]); }); var r2 = Proxy.revocable({ a: 1 }, {}); var extracted = r2.revoke;
extracted(); ok = ok && throws(function() { Reflect.get(r2.proxy, "a"); });
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_enforces_trap_invariants() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var locked = {};
Reflect.defineProperty(locked, "locked", { value: 1, writable: false, enumerable: true, configurable: false }); var ok = throws(function() { Reflect.get(new Proxy(locked, { get: function() { return 2; } }), "locked"); }); ok = ok && Reflect.get(new Proxy(locked, { get: function() { return 1; } }), "locked") === 1; ok = ok && throws(function() { Reflect.set(new Proxy(locked, { set: function() { return true; } }), "locked", 2); }); ok = ok && Reflect.set(new Proxy(locked, { set: function() { return true; } }), "locked", 1) === true; var acc = {}; var getter = function() { return 4; };
Reflect.defineProperty(acc, "acc", { get: getter, enumerable: true, configurable: false }); ok = ok && throws(function() { Reflect.set(new Proxy(acc, { set: function() { return true; } }), "acc", 1); }); ok = ok && Reflect.get(new Proxy(acc, {}), "acc") === 4; ok = ok && throws(function() { Reflect.has(new Proxy(locked, { has: function() { return false; } }), "locked"); }); var sealed = {};
Reflect.preventExtensions(sealed); ok = ok && Reflect.has(new Proxy(sealed, { has: function() { return true; } }), "missing") === true; ok = ok && throws(function() { Reflect.deleteProperty(new Proxy(locked, { deleteProperty: function() { return true; } }), "locked"); }); ok = ok && throws(function() { Reflect.getOwnPropertyDescriptor(new Proxy(locked, { getOwnPropertyDescriptor: function() { return undefined; } }), "locked"); }); ok = ok && Reflect.getOwnPropertyDescriptor(new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return undefined; } }), "a") === undefined; ok = ok && throws(function() {
  Reflect.getOwnPropertyDescriptor(new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return { value: 1, writable: true, enumerable: true, configurable: false }; } }), "a");
}); ok = ok && throws(function() { Reflect.defineProperty(new Proxy(sealed, { defineProperty: function() { return true; } }), "x", { value: 1 }); }); ok = ok && throws(function() { Reflect.defineProperty(new Proxy({ a: 1 }, { defineProperty: function() { return true; } }), "a", { configurable: false }); }); ok = ok && throws(function() { Reflect.getPrototypeOf(new Proxy(sealed, { getPrototypeOf: function() { return null; } })); }); ok = ok && throws(function() { Reflect.setPrototypeOf(new Proxy(sealed, { setPrototypeOf: function() { return true; } }), {}); }); ok = ok && throws(function() { Reflect.isExtensible(new Proxy({}, { isExtensible: function() { return false; } })); }); ok = ok && throws(function() { Reflect.isExtensible(new Proxy(sealed, { isExtensible: function() { return true; } })); }); ok = ok && throws(function() { Reflect.preventExtensions(new Proxy({}, { preventExtensions: function() { return true; } })); });
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_descriptors_reconfigure_configurable_kinds() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var accessor = { configurable: true, enumerable: true, get: function() { return 1; }, set: function() { return true; } };
var ok = Reflect.getOwnPropertyDescriptor(new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return accessor; } }), "a").get() === 1;
ok = ok && Reflect.getOwnPropertyDescriptor(new Proxy([1], { getOwnPropertyDescriptor: function() { return accessor; } }), "0").get() === 1;
var inner = new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return { value: 2, writable: true, enumerable: true, configurable: true }; } });
ok = ok && Reflect.getOwnPropertyDescriptor(new Proxy(inner, { getOwnPropertyDescriptor: function() { return accessor; } }), "a").get() === 1;
ok = ok && Reflect.getOwnPropertyDescriptor(new Proxy({ get a() { return 2; } }, { getOwnPropertyDescriptor: function() { return { value: 2, writable: true, enumerable: true, configurable: true }; } }), "a").value === 2;
ok = ok && throws(function() { Reflect.getOwnPropertyDescriptor(new Proxy({ a: 1 }, { getOwnPropertyDescriptor: function() { return { value: 1, writable: false, configurable: false }; } }), "a"); });
ok ? "ok" : "fail";
"#;
        assert_eq!(eval(source), "ok");
    }
    #[test]
    fn proxy_enforces_own_keys_invariants() {
        let source = r#"
function throws(fn) { try { fn(); return false; } catch (e) { return true; } }
var keyTarget = { a: 1 };
Reflect.preventExtensions(keyTarget); var ok = Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return ["a"]; } })).join(",") === "a"; ok = ok && throws(function() { Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return []; } })); }); ok = ok && throws(function() { Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return ["b"]; } })); }); ok = ok && throws(function() { Reflect.ownKeys(new Proxy(keyTarget, { ownKeys: function() { return ["a", "a"]; } })); }); var locked = {};
Reflect.defineProperty(locked, "locked", { value: 1, writable: false, enumerable: true, configurable: false }); ok = ok && throws(function() { Reflect.ownKeys(new Proxy(locked, { ownKeys: function() { return []; } })); }); ok = ok && Reflect.ownKeys(new Proxy({ a: 1 }, { ownKeys: function() { return ["x", "y"]; } })).join(",") === "x,y"; ok = ok && throws(function() { Reflect.ownKeys(new Proxy({}, { ownKeys: function() { return [1]; } })); });
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn revoked_proxy_and_invariant_failures_are_type_errors() {
        assert_eq!(eval_err("var r = Proxy.revocable({}, {}); r.revoke(); Reflect.get(r.proxy, 'a')"), ErrorKind::TypeError);
        assert_eq!(eval_err("var t = {}; Reflect.defineProperty(t, 'x', { value: 1, writable: false, configurable: false }); Reflect.get(new Proxy(t, { get: function() { return 2; } }), 'x')"), ErrorKind::TypeError);
        assert_eq!(eval_err("new Proxy(1, {})"), ErrorKind::TypeError);
    }
    #[test]
    fn ordinary_objects_unchanged_negative_control() {
        let source = r#"
var o = { x: 1 };
o.y = 2;
delete o.x; var proto = {};
Reflect.setPrototypeOf(o, proto);
(o.y === 2 && !("x" in o) && o.z === undefined && Reflect.getPrototypeOf(o) === proto) ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    #[test]
    fn typed_array_reflect_internals_follow_exotic_rules() {
        let source = r#"
var ta = new Int32Array([1, 2]);
ta.test262 = 3;
var ok = Reflect.getOwnPropertyDescriptor(ta, "0").value === 1;
ok = ok && Reflect.getOwnPropertyDescriptor(ta, "0").writable === true;
ok = ok && Reflect.getOwnPropertyDescriptor(ta, "-0") === undefined;
ok = ok && Reflect.has(ta, "0") === true && Reflect.has(ta, "2") === false;
ok = ok && Reflect.has(ta, "-0") === false && Reflect.has(ta, "1.5") === false;
ok = ok && Reflect.defineProperty(ta, "0", { value: 7, writable: true, enumerable: true, configurable: true }) === true && ta[0] === 7;
ok = ok && Reflect.defineProperty(ta, "0", { get: function() { return 1; } }) === false;
ok = ok && Reflect.defineProperty(ta, "2", { value: 9 }) === false;
ok = ok && Reflect.ownKeys(ta).join(",") === "0,1,test262";
ok = ok && Reflect.set(ta, "-0", 5) === true;
ok = ok && Reflect.set(ta, "9", { valueOf: function() { throw new Error("coerced"); } }, {}) === true;
var receiver = {};
ok = ok && Reflect.set(ta, "0", 4, receiver) === true && receiver[0] === 4 && ta[0] === 7;
ok ? "ok" : "fail";
"#; assert_eq!(eval(source), "ok");
    }
    fn own_keys_engine(setup: &str, fuel: u64) -> Engine {
        let mut engine = Engine::from_snapshot(RealmSnapshot::shared().expect("snapshot"));
        engine.eval_script(setup).expect("setup");
        engine.realm_mut().vm.reset_fuel(fuel);
        engine
    }
    #[test]
    fn own_keys_fuel_charges_each_key_once() {
        for (setup, expected) in [
            ("var x = new Uint8Array(256)", ("256", 936)),
            ("var x = new Uint8Array(252); x.a = 1; x.b = 2; x.c = 3; x[Symbol.iterator] = 4", ("256", 936)),
            ("var x = new Proxy(new Uint8Array(256), {})", ("256", 936)),
            ("var x = []; for (var i = 0; i < 256; i++) x.push(i)", ("257", 936)),
            ("var x = [, 1, , 3, , 5, , 7]", ("5", 998)),
            ("var x = []; x[1e5] = 1; x[1e6] = 2; x[1e7] = 3; x[2e9 - 1] = 4", ("5", 999)),
            ("var x = { a: 1, b: 2, c: 3, [Symbol.iterator]: 4 }", ("4", 999)),
        ] {
            let mut engine = own_keys_engine(setup, 1_000);
            let text = engine.eval_script("Reflect.ownKeys(x).length").unwrap_or_else(|e| e.message);
            assert_eq!((text.as_str(), engine.realm().vm.fuel), expected, "{setup}");
        }
    }
    #[test]
    fn own_keys_fuel_stops_typed_arrays_before_materializing_keys() {
        let mut engine = own_keys_engine("var x = new Uint8Array(65536)", u64::MAX);
        let target = engine.eval_value("x").expect("typed array");
        let vm = &mut engine.realm_mut().vm;
        vm.reset_fuel(1_000);
        let before = vm.heap.strings.live_bytes();
        let error = super::super::object_own_keys(vm, &mut crate::DefaultHost, target).err();
        let outcome = (error.map(|e| e.message), vm.fuel, vm.heap.strings.live_bytes());
        assert_eq!(outcome, (Some(crate::vm::FUEL_EXHAUSTED_MESSAGE.to_owned()), 0, before));
    }
    #[test]
    fn own_keys_order_holds_for_every_element_storage() {
        for (source, expected) in [
            ("var t = new Uint8Array(3); t.b = 1; t.a = 2; t[Symbol.iterator] = 3; Reflect.ownKeys(t).map(String).join()", "0,1,2,b,a,Symbol(Symbol.iterator)"),
            ("var k = Reflect.ownKeys(new Float64Array(1001)); k.every(function (key, i) { return key === String(i); }) + ',' + k.length", "true,1001"),
            ("var a = []; for (var i = 0; i < 300; i++) a.push(i); var k = Reflect.ownKeys(a); k.every(function (key, i) { return i === 300 ? key === 'length' : key === String(i); }) + ',' + k.length", "true,301"),
            ("var a = [10, 20, 30]; a.x = 1; a[Symbol.iterator] = 0; Reflect.ownKeys(a).map(String).join()", "0,1,2,length,x,Symbol(Symbol.iterator)"),
            ("Reflect.ownKeys(['a', {}, 1.5]).join()", "0,1,2,length"),
            ("var a = [, 1, , 3]; a.y = 0; Reflect.ownKeys(a).join()", "1,3,length,y"),
            ("var a = []; a[70000] = 1; a[5] = 2; a[4294967294] = 3; a[100000] = 4; Reflect.ownKeys(a).join()", "5,70000,100000,4294967294,length"),
            ("var o = { 1: 'a', 5: 'b', x: 0 }; o[0] = 0; Reflect.ownKeys(o).join()", "0,1,5,x"),
            ("var o = { b: 1, 2: 'x', a: 2, 1: 'y' }; o[0] = 'z'; o[1] = 'w'; o[100000] = 0; Reflect.ownKeys(o).join()", "0,1,2,100000,b,a"),
            ("var o = { a: 1 }; o[4294967295] = 2; o[3] = 4; Reflect.ownKeys(o).join()", "3,a,4294967295"),
        ] {
            assert_eq!(eval(source), expected, "{source}");
        }
    }
}
