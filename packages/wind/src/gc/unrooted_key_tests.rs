// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Property keys held only in Rust locals while page code runs. Each case collects inside a
//! getter or trap, then allocates symbols or strings that take the freed ids.

use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use super::young_tests::{engine, run};
use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::SlabClass;
use crate::host::{HostHandle, HostHooks, PropDesc};
use crate::realm::Realm;
use crate::value::{ObjectId, ShapeId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

fn root_len(engine: &mut crate::Engine) -> usize {
    engine.realm_mut().vm.heap.roots.len()
}

const REUSE: &str = r#"
    globalThis.keptSymbols = [];
    globalThis.keptStrings = [];
    function reuseSymbols() {
        full();
        for (let i = 0; i < 64; i++) keptSymbols.push(Symbol('junk' + i));
    }
    function reuseKeys() {
        full();
        for (let i = 0; i < 256; i++) {
            keptSymbols.push(Symbol('junk' + i));
            keptStrings.push('junk' + i);
        }
    }
    0
"#;

fn assert_run(name: &str, source: &str, expected: &str) {
    let mut engine = engine();
    run(&mut engine, REUSE);
    let source = format!("(() => {{ try {{ {source} }} catch (e) {{ return 'threw ' + e }} }})()");
    assert_eq!(run(&mut engine, &source), expected, "{name}");
}

#[test]
fn reflect_define_property_keeps_symbol_key_during_descriptor() {
    let source = r#"
        const target = {};
        const key = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        const desc = { get value() { reuseSymbols(); return 42; } };
        Reflect.defineProperty(target, key, desc);
        const syms = Object.getOwnPropertySymbols(target);
        return syms.length + ':' + syms[0].description + ':'
            + keptSymbols.indexOf(syms[0]) + ':' + target[syms[0]];
    "#;
    assert_run("Reflect.defineProperty", source, "1:k1:-1:42");
}

#[test]
fn object_define_property_keeps_symbol_key_during_descriptor() {
    let source = r#"
        const target = {};
        const key = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        const desc = { get value() { reuseSymbols(); return 42; } };
        Object.defineProperty(target, key, desc);
        const syms = Object.getOwnPropertySymbols(target);
        return syms.length + ':' + syms[0].description + ':'
            + keptSymbols.indexOf(syms[0]) + ':' + target[syms[0]];
    "#;
    assert_run("Object.defineProperty", source, "1:k1:-1:42");
}

#[test]
fn legacy_define_keeps_symbol_key_during_proxy_trap() {
    let source = r#"
        const got = [];
        const key = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        const proxy = new Proxy({}, {
            get defineProperty() {
                reuseSymbols();
                return (target, k) => { got.push(k); return true; };
            },
        });
        proxy.__defineGetter__(key, () => 1);
        return got.length + ':' + got[0].description + ':' + keptSymbols.indexOf(got[0]);
    "#;
    assert_run("__defineGetter__", source, "1:k1:-1");
}

#[test]
fn define_properties_keeps_proxy_symbol_key_until_defined() {
    let source = r#"
        const target = {};
        const props = new Proxy({}, {
            ownKeys() { return [Symbol('k' + 1)]; },
            getOwnPropertyDescriptor() { return { enumerable: true, configurable: true }; },
            get() {
                return {
                    enumerable: true,
                    configurable: true,
                    writable: true,
                    get value() { reuseSymbols(); return 42; },
                };
            },
        });
        Object.defineProperties(target, props);
        const syms = Object.getOwnPropertySymbols(target);
        return syms.length + ':' + syms[0].description + ':'
            + keptSymbols.indexOf(syms[0]) + ':' + target[syms[0]];
    "#;
    assert_run("Object.defineProperties", source, "1:k1:-1:42");
}

#[test]
fn assign_keeps_proxy_symbol_keys_while_get_traps_run() {
    let source = r#"
        const props = new Proxy({}, {
            ownKeys() { return [Symbol('a' + 1), Symbol('b' + 2)]; },
            getOwnPropertyDescriptor() { return { enumerable: true, configurable: true }; },
            get(t, k) { reuseSymbols(); return k.description; },
        });
        const out = Object.assign({}, props);
        const syms = Object.getOwnPropertySymbols(out);
        return syms.map((s) => s.description + ':' + keptSymbols.indexOf(s)).join(',');
    "#;
    assert_run("Object.assign", source, "a1:-1,b2:-1");
}

#[test]
fn get_own_property_descriptors_keeps_proxy_symbol_keys() {
    let source = r#"
        const props = new Proxy({}, {
            ownKeys() { return [Symbol('a' + 1), Symbol('b' + 2)]; },
            getOwnPropertyDescriptor(t, k) {
                reuseSymbols();
                return { enumerable: true, configurable: true, value: k.description };
            },
        });
        const out = Object.getOwnPropertyDescriptors(props);
        const syms = Object.getOwnPropertySymbols(out);
        return syms.map((s) => s.description + ':' + keptSymbols.indexOf(s)).join(',');
    "#;
    assert_run("Object.getOwnPropertyDescriptors", source, "a1:-1,b2:-1");
}

#[test]
fn proxy_get_keeps_symbol_key_while_reading_the_trap() {
    let source = r#"
        const got = [];
        const key = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        const proxy = new Proxy({}, {
            get get() {
                reuseSymbols();
                return (target, k) => { got.push(k); return 7; };
            },
        });
        const value = proxy[key];
        return value + ':' + got.length + ':' + got[0].description + ':'
            + keptSymbols.indexOf(got[0]);
    "#;
    assert_run("proxy get", source, "7:1:k1:-1");
}

fn freeze_source() -> &'static str {
    r#"
        const target = { a1: 1, b2: 2 };
        const seen = [];
        const p = new Proxy(target, {
            ownKeys() { return ['a' + 1, 'b' + 2]; },
            getOwnPropertyDescriptor(t, k) {
                seen.push(k);
                reuseKeys();
                return Reflect.getOwnPropertyDescriptor(t, k);
            },
            preventExtensions(t) { Object.preventExtensions(t); return true; },
        });
        Object.freeze(p);
    "#
}

#[test]
fn freeze_keeps_proxy_keys_across_descriptor_traps() {
    let source = format!(
        "{} return seen.join() + ':' + Object.getOwnPropertyNames(target).join();",
        freeze_source()
    );
    assert_run("Object.freeze", &source, "a1,b2:a1,b2");
}

#[test]
fn is_frozen_restores_the_root_stack() {
    let mut engine = engine();
    run(&mut engine, REUSE);
    let before = root_len(&mut engine);
    let source = format!(
        "(() => {{ {} const frozen = Object.isFrozen(p); return frozen + ':' + seen.join(); }})()",
        freeze_source()
    );
    assert_eq!(run(&mut engine, &source), "true:a1,b2,a1,b2");
    assert_eq!(root_len(&mut engine), before);
}

#[test]
fn registered_symbols_and_strings_keep_their_behavior() {
    let source = r#"
        const registeredTarget = {};
        const registeredKey = { [Symbol.toPrimitive]() { return Symbol.for('x'); } };
        Reflect.defineProperty(registeredTarget, registeredKey, {
            get value() { reuseSymbols(); return 42; },
        });
        const registeredSymbols = Object.getOwnPropertySymbols(registeredTarget);
        const registered = registeredSymbols.length === 1
            && registeredSymbols[0] === Symbol.for('x')
            && registeredTarget[Symbol.for('x')] === 42;

        const stringTarget = {};
        const stringKey = { [Symbol.toPrimitive]() { return 'k' + 1; } };
        Reflect.defineProperty(stringTarget, stringKey, {
            get value() { reuseSymbols(); return 42; },
        });
        const strings = Object.getOwnPropertyNames(stringTarget).join() === 'k1'
            && stringTarget.k1 === 42
            && Object.getOwnPropertySymbols(stringTarget).length === 0;

        const out = Object.assign({}, { get a() { reuseSymbols(); return 1; }, b: 'two' });
        return [registered, strings, out.a + ',' + out.b].join(':');
    "#;
    assert_run("controls", source, "true:true:1,two");
}

fn full(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn realm_with_full() -> Realm {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let atom = vm.intern("full");
    let value = vm.register_native(atom, full as NativeFnPtr);
    vm.declare_global(atom, value, true);
    realm
}

fn value_string(vm: &Vm, value: Value) -> String {
    value
        .as_string()
        .map(|id| vm.heap.strings.to_rust_string_lossy(id))
        .unwrap_or_default()
}

fn symbol_description(vm: &Vm, symbol: SymbolId) -> String {
    vm.heap
        .symbol(symbol)
        .and_then(|data| data.description)
        .map(|id| vm.heap.strings.to_rust_string_lossy(id))
        .unwrap_or_default()
}

fn value_symbol_description(vm: &Vm, value: Value) -> String {
    value
        .as_symbol()
        .map(|symbol| symbol_description(vm, symbol))
        .unwrap_or_default()
}

fn atom_symbol_description(vm: &Vm, atom: Atom) -> String {
    atom.symbol_id()
        .map(|symbol| symbol_description(vm, symbol))
        .unwrap_or_default()
}

#[derive(Default)]
struct ReuseHost {
    target_id: Option<ObjectId>,
}

fn churn(vm: &mut Vm, host: &mut ReuseHost) {
    vm.collect_garbage(host);
    for i in 0..64 {
        let text = format!("junk{i}");
        let id = vm.heap.strings.intern_str(&text);
        vm.heap.alloc_symbol(Some(id), false);
    }
}

impl HostHooks<Vm> for ReuseHost {
    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        key: Atom,
    ) -> Result<Value, JsError> {
        churn(vm, self);
        let text = atom_symbol_description(vm, key);
        let id = vm.heap.strings.intern_str(&text);
        Ok(Value::from_string(id))
    }

    fn host_set_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        recv: Value,
        key: Atom,
        val: Value,
    ) -> Result<bool, JsError> {
        churn(vm, self);
        Ok(atom_symbol_description(vm, key) == "k1" && vm.heap.exists(recv) && vm.heap.exists(val))
    }

    fn host_has_prop(&mut self, vm: &mut Vm, _h: HostHandle, key: Value) -> Result<bool, JsError> {
        churn(vm, self);
        Ok(value_symbol_description(vm, key) == "k1")
    }

    fn host_delete_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        key: Value,
    ) -> Result<bool, JsError> {
        churn(vm, self);
        Ok(value_symbol_description(vm, key) == "k1")
    }

    fn host_get_own_prop_desc(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        key: Value,
    ) -> Result<Option<PropDesc>, JsError> {
        churn(vm, self);
        let text = value_symbol_description(vm, key);
        let id = vm.heap.strings.intern_str(&text);
        Ok(Some(PropDesc::data(
            Value::from_string(id),
            true,
            true,
            true,
        )))
    }

    fn host_define_own_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        key: Value,
        _desc: PropDesc,
    ) -> Result<bool, JsError> {
        churn(vm, self);
        Ok(value_symbol_description(vm, key) == "k1")
    }

    fn host_set_proto(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        proto: Option<ObjectId>,
    ) -> Result<bool, JsError> {
        churn(vm, self);
        let target_live = self.target_id.is_none_or(|id| vm.heap.is_live(id));
        let proto_live = proto.is_none_or(|id| vm.heap.is_live(id));
        Ok(target_live && proto_live)
    }

    fn host_get_proto(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
    ) -> Result<Option<ObjectId>, JsError> {
        Ok(None)
    }

    fn host_is_extensible(&mut self, _vm: &mut Vm, _h: HostHandle) -> Result<bool, JsError> {
        Ok(true)
    }
}

fn eval_with_host<H: HostHooks<Vm>>(host: &mut H, source: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let host_object = vm.alloc_host_object(HostHandle::new(1), false);
    let atom = vm.intern("host");
    vm.declare_global(atom, host_object, true);
    let value = vm
        .eval_source(source, host)
        .unwrap_or_else(|error| panic!("{error}: {source}"));
    value_string(vm, value)
}

#[test]
fn reflect_helpers_keep_symbol_keys_for_host_operations() {
    let source = r#"
        const key = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        const got = Reflect.get(host, key);
        const has = Reflect.has(host, key);
        const set = Reflect.set(host, key, 1);
        const desc = Reflect.getOwnPropertyDescriptor(host, key);
        const del = Reflect.deleteProperty(host, key);
        return [got, has, set, desc.value, del].join(':');
    "#;
    let source = format!("(() => {{ {source} }})()");
    let mut host = ReuseHost::default();
    assert_eq!(eval_with_host(&mut host, &source), "k1:true:true:k1:true");
}

#[test]
fn object_set_keeps_host_target_value_and_symbol() {
    let mut realm = realm_with_full();
    let vm = &mut realm.vm;
    let target = vm.alloc_host_object(HostHandle::new(1), false);
    let value = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let text = vm.heap.strings.intern_str("k1");
    let symbol = vm.heap.alloc_symbol(Some(text), false);
    let atom = Atom::from_symbol(symbol);
    let mut host = ReuseHost::default();
    let result = crate::builtins::reflect::object_set(vm, &mut host, target, atom, value, target)
        .expect("set");
    assert!(result);
}

#[test]
fn object_define_own_keeps_host_symbol() {
    let mut realm = realm_with_full();
    let vm = &mut realm.vm;
    let target = vm.alloc_host_object(HostHandle::new(1), false);
    let text = vm.heap.strings.intern_str("k1");
    let symbol = vm.heap.alloc_symbol(Some(text), false);
    let atom = Atom::from_symbol(symbol);
    let mut host = ReuseHost::default();
    let desc = PropDesc::data(Value::from_i32(1), true, true, true);
    let result = crate::builtins::reflect::object_define_own(vm, &mut host, target, atom, &desc)
        .expect("define");
    assert!(result);
}

#[test]
fn object_set_proto_keeps_host_target_and_proto() {
    let mut realm = realm_with_full();
    let vm = &mut realm.vm;
    let target = vm.alloc_host_object(HostHandle::new(1), false);
    // Only this frame keeps the target while the prototype is made. It is closed before the call.
    let base = vm.enter_roots();
    vm.root_temp(target);
    let target_id = target.as_object().expect("target id");
    let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let proto_id = proto.as_object().expect("proto id");
    vm.exit_roots(base);
    let mut host = ReuseHost {
        target_id: Some(target_id),
    };
    let result = crate::builtins::reflect::object_set_proto(vm, &mut host, target, Some(proto_id))
        .expect("set proto");
    assert!(result);
}

#[test]
fn legacy_lookup_keeps_symbol_key_across_get_prototype_of_trap() {
    let source = r#"
        const seen = [];
        const key = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        const inner = new Proxy({}, {
            getOwnPropertyDescriptor(t, k) { seen.push(k); return undefined; },
        });
        const outer = new Proxy({}, {
            getPrototypeOf() { reuseSymbols(); return inner; },
        });
        Object.prototype.__lookupGetter__.call(outer, key);
        return seen.length + ':' + seen[0].description + ':' + keptSymbols.indexOf(seen[0]);
    "#;
    assert_run("__lookupGetter__", source, "1:k1:-1");
}

struct KeysHost {
    keys: Vec<ObjectId>,
}

impl HostHooks<Vm> for KeysHost {
    fn host_own_keys(&mut self, _vm: &mut Vm, _h: HostHandle) -> Result<Vec<Value>, JsError> {
        Ok(self.keys.iter().map(|&id| Value::from_object(id)).collect())
    }

    fn host_get_proto(
        &mut self,
        _vm: &mut Vm,
        _h: HostHandle,
    ) -> Result<Option<ObjectId>, JsError> {
        Ok(None)
    }
}

#[test]
fn host_own_keys_keeps_converted_symbol_keys_while_later_keys_convert() {
    let mut realm = realm_with_full();
    let vm = &mut realm.vm;
    let mut host = KeysHost { keys: Vec::new() };
    let host_object = vm.alloc_host_object(HostHandle::new(1), false);
    let atom = vm.intern("host");
    vm.declare_global(atom, host_object, true);
    vm.eval_source(REUSE, &mut host).expect("reuse");
    let setup = r#"
        globalThis.first = { [Symbol.toPrimitive]() { return Symbol('k' + 1); } };
        globalThis.second = {
            [Symbol.toPrimitive]() { reuseSymbols(); return Symbol('k' + 2); }
        };
        0
    "#;
    vm.eval_source(setup, &mut host).expect("setup");
    let first_atom = vm.intern("first");
    let second_atom = vm.intern("second");
    let first = vm
        .global_binding(first_atom)
        .and_then(|b| b.value.as_object())
        .expect("first");
    let second = vm
        .global_binding(second_atom)
        .and_then(|b| b.value.as_object())
        .expect("second");
    host.keys = vec![first, second];
    let query = r#"
        (() => {
            const syms = Object.getOwnPropertySymbols(host);
            return syms.length + ':'
                + syms.map((s) => s.description + ':' + keptSymbols.indexOf(s)).join(',');
        })()
    "#;
    let value = vm.eval_source(query, &mut host).expect("query");
    assert_eq!(value_string(vm, value), "2:k1:-1,k2:-1");
}
