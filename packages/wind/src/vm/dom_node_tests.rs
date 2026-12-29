// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for DOM node wrappers and ordinary-object semantics.

use alloc::string::String;
use std::cell::Cell;
use std::thread_local;

use crate::DefaultHost;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;
use crate::vm::ic::{FastTarget, GETTER_SLOTS, getter_at, setter_at};

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

fn value_text(vm: &Vm, value: Value) -> String {
    let id = value.as_string().expect("string result");
    vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn dom_node_is_a_class0_ordinary_object() {
    let mut realm = Realm::new().expect("realm");
    let proto = realm.vm.intrinsics.object_proto;
    let id = realm.vm.alloc_dom_node(u64::MAX, proto);
    let header = realm.vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::DomNode);
    assert_eq!(header.shape, ShapeId::EMPTY);
    assert_eq!(header.proto, proto);
    assert_eq!(header.payload, u64::MAX);
    assert_eq!(header.flags, FLAG_EXTENSIBLE);
    assert_eq!(header.inline_cap, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(
        realm.vm.heap.class_of_granule(id.raw()),
        Some(SlabClass::Class0)
    );
    assert_eq!(SlabClass::Class0.cell_bytes(), 32);
    assert_eq!(SlabClass::Class0.inline_slots(), 0);
    assert_eq!(realm.vm.dom_node_payload(id), Some(u64::MAX));
    assert_eq!(realm.vm.dom_node_aux(id), Some(0));
    assert!(!realm.vm.heap.dom_node_has_expandos(id));

    realm.vm.set_dom_node_aux(id, u32::MAX);
    assert_eq!(realm.vm.dom_node_aux(id), Some(u32::MAX));
    assert_eq!(realm.vm.dom_node_payload(id), Some(u64::MAX));
    assert!(!realm.vm.heap.dom_node_has_expandos(id));

    let atom = realm.vm.atoms.intern("node");
    realm.vm.declare_global(atom, Value::from_object(id), true);
    let host = &mut DefaultHost;
    let result = realm
        .eval_value(
            "(() => {
                node.id = 'root';
                const props = [];
                for (let i = 0; i < 12; i++) { node['p' + i] = i; props.push(node['p' + i]) }
                return [typeof node, node instanceof Object,
                    Object.prototype.toString.call(node), node.id,
                    Object.keys(node).join(','), props.join(',')].join('|');
            })()",
            host,
        )
        .expect("expando");
    assert_eq!(
        value_text(&realm.vm, result),
        "object|true|[object Object]|root|\
         id,p0,p1,p2,p3,p4,p5,p6,p7,p8,p9,p10,p11|0,1,2,3,4,5,6,7,8,9,10,11"
    );

    let header = realm.vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::DomNode);
    assert_eq!(header.payload, u64::MAX);
    assert_eq!(header.aux_u32, u32::MAX);
    assert_eq!(header.inline_cap, 0);
    assert_ne!(header.shape, ShapeId::EMPTY);
    assert_ne!(header.aux, 0);
    assert!(realm.vm.heap.dom_node_has_expandos(id));

    realm.vm.collect_garbage(host);
    assert!(realm.vm.heap.is_live(id));
    let header = realm.vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::DomNode);
    assert_eq!(header.payload, u64::MAX);
    assert_eq!(header.aux_u32, u32::MAX);
    assert_eq!(header.inline_cap, 0);
    assert_ne!(header.shape, ShapeId::EMPTY);
    assert_ne!(header.aux, 0);
    assert!(realm.vm.heap.dom_node_has_expandos(id));
    let result = realm
        .eval_value("node.id + '|' + node.p11", host)
        .expect("after gc");
    assert_eq!(value_text(&realm.vm, result), "root|11");

    let bare = realm.vm.alloc_dom_node(0xBEEF, proto);
    assert!(!realm.vm.heap.dom_node_has_expandos(bare));
    crate::vm::prevent_extensions(&mut realm.vm, host, Value::from_object(bare))
        .expect("prevent extensions");
    assert!(realm.vm.heap.dom_node_has_expandos(bare));
}

#[test]
fn dom_node_inherits_prototype_accessors_and_keeps_own_keys() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .eval_value(
            "var proto = {
                inherited: 5,
                get computed() { return this.id + '!' },
                set computed(v) { this.id = v },
            };",
            host,
        )
        .expect("proto");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let node = realm.vm.alloc_dom_node(0x77, Some(proto_id));
    let node_atom = realm.vm.atoms.intern("node");
    realm
        .vm
        .declare_global(node_atom, Value::from_object(node), true);
    let result = realm
        .eval_value(
            "(() => {
                node.id = 'a';
                const own = Object.keys(node).join(',');
                const inherited = node.inherited;
                const get = node.computed;
                node.computed = 'b';
                return [own, inherited, get, node.id, 'computed' in node,
                    Object.prototype.hasOwnProperty.call(node, 'computed'),
                    node instanceof Object, typeof node].join('|');
            })()",
            host,
        )
        .expect("inherit");
    assert_eq!(
        value_text(&realm.vm, result),
        "id|5|a!|b|true|false|true|object"
    );
}

thread_local! {
    static NATIVE_GETS: Cell<u32> = const { Cell::new(0) };
    static NATIVE_SETS: Cell<u32> = const { Cell::new(0) };
}

fn native_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    NATIVE_GETS.with(|cell| cell.set(cell.get() + 1));
    let id = this.as_object().expect("dom receiver");
    let aux = vm.dom_node_aux(id).unwrap_or(0);
    Ok(Value::from_i32(aux as i32 + 100))
}

fn native_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    NATIVE_SETS.with(|cell| cell.set(cell.get() + 1));
    let id = this.as_object().expect("dom receiver");
    let value = args.first().and_then(|arg| arg.as_i32()).unwrap_or(0);
    vm.set_dom_node_aux(id, value as u32);
    Ok(Value::UNDEFINED)
}

#[test]
fn prototype_native_getters_and_setters_cache_and_invalidate() {
    NATIVE_GETS.with(|cell| cell.set(0));
    NATIVE_SETS.with(|cell| cell.set(0));
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm.eval_value("var proto = {};", host).expect("proto");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let vm = &mut realm.vm;
    let atom = vm.atoms.intern("x");
    let name = vm.atoms.intern("get x");
    let getter = vm.register_native(name, native_get);
    let setter = vm.register_native(name, native_set);
    crate::vm::property::define_accessor_property(vm, proto_id, atom, getter, setter)
        .expect("define accessor");
    let node = vm.alloc_dom_node(0x99, Some(proto_id));
    let node_atom = vm.atoms.intern("node");
    vm.declare_global(node_atom, Value::from_object(node), true);

    let warm = realm
        .eval_value(
            "var readNode = (o) => o.x;
             var writeNode = (o, v) => { o.x = v };
             var warm = (o) => {
                 let s = 0;
                 for (let i = 0; i < 4; i++) { s += readNode(o); writeNode(o, i + 1) }
                 return s + '|' + readNode(o);
             };
             warm(node)",
            host,
        )
        .expect("warm");
    assert_eq!(value_text(&realm.vm, warm), "406|104");
    assert_eq!(NATIVE_GETS.with(|cell| cell.get()), 5);
    assert_eq!(NATIVE_SETS.with(|cell| cell.get()), 4);

    let vm = &mut realm.vm;
    let header = vm.heap.header(node);
    let cached_getter = (0..GETTER_SLOTS).any(|slot| {
        matches!(
            getter_at(vm, header, node, atom, slot),
            Some(FastTarget::Native(_))
        )
    });
    let cached_setter = (0..GETTER_SLOTS).any(|slot| {
        matches!(
            setter_at(vm, header, node, atom, slot),
            Some(FastTarget::Native(_))
        )
    });
    assert!(cached_getter, "native getter is not cached");
    assert!(cached_setter, "native setter is not cached");

    let gets_before = NATIVE_GETS.with(|cell| cell.get());
    let sets_before = NATIVE_SETS.with(|cell| cell.get());
    let mutated = realm
        .eval_value(
            "(() => {
                Object.defineProperty(proto, 'x', {
                    configurable: true,
                    get() { return 500 },
                    set(v) { this.seen = 'js' + v },
                });
                writeNode(node, 7);
                return [readNode(node), node.seen].join('|');
            })()",
            host,
        )
        .expect("mutate");
    assert_eq!(value_text(&realm.vm, mutated), "500|js7");
    assert_eq!(NATIVE_GETS.with(|cell| cell.get()), gets_before);
    assert_eq!(NATIVE_SETS.with(|cell| cell.get()), sets_before);

    let vm = &mut realm.vm;
    let header = vm.heap.header(node);
    let still_native = (0..GETTER_SLOTS).any(|slot| {
        matches!(
            getter_at(vm, header, node, atom, slot),
            Some(FastTarget::Native(_))
        ) || matches!(
            setter_at(vm, header, node, atom, slot),
            Some(FastTarget::Native(_))
        )
    });
    assert!(!still_native, "prototype mutation kept the native cache");
}

thread_local! {
    static SURVIVE_READS: Cell<u32> = const { Cell::new(0) };
}

fn surviving_native_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    SURVIVE_READS.with(|cell| cell.set(cell.get() + 1));
    let atom = vm.atoms.intern("clearHolder");
    let clear = vm.global_binding(atom).expect("clearHolder").value;
    vm.call_value(clear, Value::UNDEFINED, &[], host)
        .expect("clear holder");
    vm.collect_garbage(host);
    let id = this.as_object().expect("dom receiver");
    let payload = vm.dom_node_payload(id).expect("dom node");
    Ok(Value::from_number(payload as f64))
}

#[test]
fn native_getter_survives_receiver_cleared_and_collected_mid_call() {
    SURVIVE_READS.with(|cell| cell.set(0));
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .eval_value(
            "var proto = {}, pendingNode = null, clearHolder = null, kept = [];
             var readHolder = function() {
                 let holder = pendingNode;
                 pendingNode = null;
                 const clear = () => { holder = null; };
                 kept.push(clear);
                 clearHolder = clear;
                 return holder.value;
             };",
            host,
        )
        .expect("setup");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let vm = &mut realm.vm;
    let atom = vm.atoms.intern("value");
    let name = vm.atoms.intern("get value");
    let getter = vm.register_native(name, surviving_native_get);
    crate::vm::property::define_accessor_property(vm, proto_id, atom, getter, Value::UNDEFINED)
        .expect("define accessor");
    let pending_atom = vm.atoms.intern("pendingNode");
    let read_holder = global_value(vm, "readHolder");
    realm.vm.collect_garbage(host);
    for payload in [0x11u64, 0x22, 0x33] {
        let node = realm.vm.alloc_dom_node(payload, Some(proto_id));
        for _ in 0..3 {
            realm
                .vm
                .declare_global(pending_atom, Value::from_object(node), true);
            let value = realm
                .vm
                .call_value(read_holder, Value::UNDEFINED, &[], host)
                .expect("read holder");
            assert_eq!(value.as_f64(), Some(payload as f64));
        }
        realm.vm.collect_garbage(host);
        assert!(!realm.vm.heap.is_live(node));
    }
    assert_eq!(SURVIVE_READS.with(|cell| cell.get()), 9);
}

fn recursive_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern("getRecurse");
    let func = vm.global_binding(atom).expect("getRecurse").value;
    vm.call_value(func, Value::UNDEFINED, &[this], host)
}

fn recursive_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern("setRecurse");
    let func = vm.global_binding(atom).expect("setRecurse").value;
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    vm.call_value(func, Value::UNDEFINED, &[this, value], host)?;
    Ok(Value::UNDEFINED)
}

#[test]
fn native_getter_and_setter_endless_recursion_throws_range_error() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .eval_value(
            "var proto = {}, recurse = false;
             var getRecurse = (o) => recurse ? o.loopGet : 1;
             var setRecurse = (o, v) => { if (recurse) o.loopSet = v };
             var getLoop = (o) => o.loopGet;
             var setLoop = (o, v) => { o.loopSet = v };",
            host,
        )
        .expect("setup");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let vm = &mut realm.vm;
    let get_atom = vm.atoms.intern("loopGet");
    let set_atom = vm.atoms.intern("loopSet");
    let get_name = vm.atoms.intern("get loopGet");
    let set_name = vm.atoms.intern("set loopSet");
    let getter = vm.register_native(get_name, recursive_get);
    let setter = vm.register_native(set_name, recursive_set);
    crate::vm::property::define_accessor_property(vm, proto_id, get_atom, getter, Value::UNDEFINED)
        .expect("define getter");
    crate::vm::property::define_accessor_property(vm, proto_id, set_atom, Value::UNDEFINED, setter)
        .expect("define setter");
    let node = vm.alloc_dom_node(0x44, Some(proto_id));
    let node_atom = vm.atoms.intern("node");
    vm.declare_global(node_atom, Value::from_object(node), true);
    let warm = realm
        .eval_value(
            "for (let i = 0; i < 4; i++) { getLoop(node); setLoop(node, i) }
             getLoop(node)",
            host,
        )
        .expect("warm");
    assert_eq!(warm.as_i32(), Some(1));
    let caught = realm
        .eval_value(
            "(() => {
                recurse = true;
                const seen = [];
                try { getLoop(node) } catch (e) { seen.push(e.name) }
                try { setLoop(node, 5) } catch (e) { seen.push(e.name) }
                recurse = false;
                return seen.join(',');
            })()",
            host,
        )
        .expect("recursion");
    assert_eq!(value_text(&realm.vm, caught), "RangeError,RangeError");
    assert_eq!(realm.vm.native_depth, 0);
    assert_eq!(realm.vm.stack_weight, 0);
    assert!(realm.vm.frames.is_empty());
    let after = realm.eval_value("1 + 2", host).expect("after");
    assert_eq!(after.as_i32(), Some(3));
}

fn throwing_native_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let id = this.as_object().expect("dom receiver");
    let value = args.first().and_then(|arg| arg.as_i32()).unwrap_or(0);
    if value < 0 {
        return Err(JsError::new(ErrorKind::TypeError, "bad value"));
    }
    vm.set_dom_node_aux(id, value as u32);
    Ok(Value::UNDEFINED)
}

fn fuel_native_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    vm.charge_work(10_000)?;
    let id = this.as_object().expect("dom receiver");
    vm.set_dom_node_aux(id, 1);
    Ok(Value::UNDEFINED)
}

#[test]
fn native_setter_preserves_error_stack_and_fuel() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .eval_value(
            "var proto = {};
             function writeBad(o, v) {
                 try { o.x = v; return 'ok' }
                 catch (e) { return [e.name, e.message, e.stack.includes('writeBad')].join('|') }
             }
             var setFuel = (o, v) => { o.fuel = v };
             var fuelTry = (o) => {
                 try { setFuel(o, 1); return 'caught' } catch (e) { return 'caught' }
             };",
            host,
        )
        .expect("setup");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let vm = &mut realm.vm;
    let x_atom = vm.atoms.intern("x");
    let fuel_atom = vm.atoms.intern("fuel");
    let x_name = vm.atoms.intern("set x");
    let fuel_name = vm.atoms.intern("set fuel");
    let throw_setter = vm.register_native(x_name, throwing_native_set);
    let fuel_setter = vm.register_native(fuel_name, fuel_native_set);
    crate::vm::property::define_accessor_property(
        vm,
        proto_id,
        x_atom,
        Value::UNDEFINED,
        throw_setter,
    )
    .expect("define x");
    crate::vm::property::define_accessor_property(
        vm,
        proto_id,
        fuel_atom,
        Value::UNDEFINED,
        fuel_setter,
    )
    .expect("define fuel");
    let node = vm.alloc_dom_node(0x55, Some(proto_id));
    let node_atom = vm.atoms.intern("node");
    vm.declare_global(node_atom, Value::from_object(node), true);
    realm
        .eval_value(
            "for (let i = 1; i <= 4; i++) writeBad(node, i);
             for (let i = 0; i < 4; i++) setFuel(node, i);",
            host,
        )
        .expect("warm");
    let bad = realm
        .eval_value("writeBad(node, -1)", host)
        .expect("writeBad");
    assert_eq!(value_text(&realm.vm, bad), "TypeError|bad value|true");
    realm.vm.reset_fuel(1);
    let error = realm
        .eval_value("fuelTry(node)", host)
        .expect_err("fuel exhaustion");
    assert_eq!(error.message.as_str(), crate::vm::FUEL_EXHAUSTED_MESSAGE);
    assert!(realm.vm.is_terminated());
}
