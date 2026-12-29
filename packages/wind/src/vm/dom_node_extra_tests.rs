// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use std::thread_local;

use crate::DefaultHost;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;
use crate::vm::ic::{FastTarget, GETTER_SLOTS, getter_at, setter_at};

fn value_text(vm: &Vm, value: Value) -> String {
    let id = value.as_string().expect("string result");
    vm.heap.string_lossy(id).expect("lossy string")
}

fn declare(vm: &mut Vm, name: &str, value: Value) {
    let atom = vm.atoms.intern(name);
    vm.declare_global(atom, value, true);
}

fn global_value(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.atoms.intern(name);
    vm.global_binding(atom).expect(name).value
}

thread_local! {
    static GET_CALLS: Cell<u32> = const { Cell::new(0) };
    static SET_CALLS: Cell<u32> = const { Cell::new(0) };
    static MORPH_CALLS: Cell<u32> = const { Cell::new(0) };
}

fn proto_native_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    SET_CALLS.with(|cell| cell.set(cell.get() + 1));
    let id = this.as_object().expect("dom receiver");
    let value = args.first().and_then(|arg| arg.as_i32()).unwrap_or(0);
    vm.set_dom_node_aux(id, value as u32);
    Ok(Value::UNDEFINED)
}

fn counted_native_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    GET_CALLS.with(|cell| cell.set(cell.get() + 1));
    let id = this.as_object().expect("dom receiver");
    Ok(Value::from_i32(
        vm.dom_node_aux(id).unwrap_or(0) as i32 + 100,
    ))
}

fn simple_native_get(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(5))
}

fn fail_native_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let id = this.as_object().expect("dom receiver");
    if vm.dom_node_aux(id) == Some(0) {
        return Ok(Value::from_i32(10));
    }
    Err(JsError::new(ErrorKind::RangeError, "boom"))
}

fn method_native_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(global_value(vm, "cbFn"))
}

fn morph_native_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let calls = MORPH_CALLS.with(|cell| {
        let next = cell.get() + 1;
        cell.set(next);
        next
    });
    if calls == 5 {
        let atom = vm.atoms.intern("swapMorph");
        let func = vm.global_binding(atom).expect("swapMorph").value;
        vm.call_value(func, Value::UNDEFINED, &[], host)?;
        return Ok(Value::from_i32(99));
    }
    Ok(Value::from_i32(10))
}

#[derive(Default)]
struct DomHost {
    preserve: Vec<Value>,
    swept: Vec<u64>,
}

impl HostHooks<Vm> for DomHost {
    fn visit_roots(&mut self, _vm: &Vm, visit: &mut dyn FnMut(Value)) {
        for &value in &self.preserve {
            visit(value);
        }
    }

    fn on_dom_node_swept(&mut self, payload: u64) {
        self.swept.push(payload);
    }
}

#[test]
fn dom_node_as_prototype_preserves_inheritance_and_epoch_invalidation() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let object_proto = realm.vm.intrinsics.object_proto;
    let proto_node = realm.vm.alloc_dom_node(0xA1, object_proto);
    declare(&mut realm.vm, "protoNode", Value::from_object(proto_node));
    let n_atom = realm.vm.atoms.intern("n");
    let n_name = realm.vm.atoms.intern("get n");
    let n_getter = realm.vm.register_native(n_name, simple_native_get);
    crate::vm::property::define_accessor_property(
        &mut realm.vm,
        proto_node,
        n_atom,
        n_getter,
        Value::UNDEFINED,
    )
    .expect("native n");
    realm
        .eval_value(
            "protoNode.a = 1;
             Object.defineProperty(protoNode, 'g', {
                 configurable: true,
                 get() { return this.a + 10; },
             });
             var child = Object.create(protoNode);",
            host,
        )
        .expect("setup");
    let child_node = realm.vm.alloc_dom_node(0xA2, Some(proto_node));
    declare(&mut realm.vm, "childNode", Value::from_object(child_node));
    let result = realm
        .eval_value(
            "(() => {
                const warm = (o) => [o.a, o.g, o.n, o.b].join('|');
                for (let i = 0; i < 4; i++) { warm(child); warm(childNode); }
                protoNode.a = 2;
                Object.defineProperty(protoNode, 'n', {
                    configurable: true,
                    get() { return 77; },
                });
                protoNode.b = 3;
                return [
                    child.a, child.g, child.n, child.b,
                    childNode.a, childNode.g, childNode.n, childNode.b,
                    Object.getPrototypeOf(child) === protoNode,
                    protoNode.isPrototypeOf(child),
                    Object.getPrototypeOf(childNode) === protoNode,
                    protoNode.isPrototypeOf(childNode),
                ].join('|');
            })()",
            host,
        )
        .expect("mutate");
    assert_eq!(
        value_text(&realm.vm, result),
        "2|12|77|3|2|12|77|3|true|true|true|true"
    );
}

#[test]
fn dom_node_as_proxy_target_and_handler() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let object_proto = realm.vm.intrinsics.object_proto;
    let target = realm.vm.alloc_dom_node(0xB1, object_proto);
    declare(&mut realm.vm, "target", Value::from_object(target));
    let warm = realm
        .eval_value(
            "var log = [];
             var enforce = { get: false, has: false, del: false };
             var handler = {
                 get(t, k, r) {
                     if (k === 'locked' && enforce.get) return 99;
                     log.push('g:' + String(k));
                     return Reflect.get(t, k, r);
                 },
                 set(t, k, v, r) {
                     log.push('s:' + String(k) + ':' + v);
                     return Reflect.set(t, k, v, r);
                 },
                 has(t, k) {
                     if (k === 'locked' && enforce.has) return false;
                     log.push('h:' + String(k));
                     return Reflect.has(t, k);
                 },
                 deleteProperty(t, k) {
                     if (k === 'locked' && enforce.del) return true;
                     log.push('d:' + String(k));
                     return Reflect.deleteProperty(t, k);
                 },
             };
             var proxy = new Proxy(target, handler);
             var getProp = (o) => o.plain;
             var setProp = (o, v) => (o.plain = v);
             var hasProp = (o, k) => k in o;
             var deleteProp = (o, k) => delete o[k];
             for (let i = 0; i < 4; i++) {
                 setProp(proxy, i);
                 if (getProp(proxy) !== i) throw new Error('get');
                 if (!hasProp(proxy, 'plain')) throw new Error('has');
                 if (!deleteProp(proxy, 'plain')) throw new Error('del');
             }
             setProp(proxy, 7);
             [target.plain, log.some((x) => x === 's:plain:7'),
                 log.some((x) => x === 'g:plain'),
                 log.some((x) => x === 'h:plain'),
                 log.some((x) => x === 'd:plain')].join('|');",
            host,
        )
        .expect("warm target");
    assert_eq!(value_text(&realm.vm, warm), "7|true|true|true|true");
    let invariants = realm
        .eval_value(
            "Object.defineProperty(target, 'locked', {
                 value: 10, writable: false, configurable: false,
             });
             enforce.get = true;
             enforce.has = true;
             enforce.del = true;
             var readLocked = (o) => { try { return o.locked } catch (e) { return e.name } };
             var hasLocked = (o) => { try { return 'locked' in o } catch (e) { return e.name } };
             var deleteLocked = (o) => { try { return delete o.locked } catch (e) { return e.name } };
             [readLocked(proxy), hasLocked(proxy), deleteLocked(proxy)].join('|');",
            host,
        )
        .expect("invariants");
    assert_eq!(
        value_text(&realm.vm, invariants),
        "TypeError|TypeError|TypeError"
    );

    let handler_node = realm.vm.alloc_dom_node(0xB2, object_proto);
    declare(
        &mut realm.vm,
        "handlerNode",
        Value::from_object(handler_node),
    );
    let handler_result = realm
        .eval_value(
            "var trapLog = [];
             handlerNode.get = function(t, k, r) {
                 trapLog.push('hg:' + String(k));
                 return t[k];
             };
             handlerNode.set = function(t, k, v, r) {
                 trapLog.push('hs:' + String(k) + ':' + v);
                 t[k] = v;
                 return true;
             };
             var target2 = {};
             var proxy2 = new Proxy(target2, handlerNode);
             var read2 = (o) => o.plain;
             var write2 = (o, v) => { o.plain = v };
             for (let i = 0; i < 4; i++) {
                 write2(proxy2, i);
                 if (read2(proxy2) !== i) throw new Error('handler');
             }
             write2(proxy2, 5);
             [target2.plain, trapLog.some((x) => x === 'hg:plain'),
                 trapLog.some((x) => x === 'hs:plain:5')].join('|');",
            host,
        )
        .expect("handler");
    assert_eq!(value_text(&realm.vm, handler_result), "5|true|true");
}

#[test]
fn dom_node_for_in_object_keys_and_json_stringify() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let raw = realm
        .eval_value("JSON.rawJSON('1')", host)
        .expect("rawJSON");
    let raw_id = raw.as_object().expect("raw object");
    let raw_tag = realm.vm.heap.header(raw_id).aux_u32;
    realm
        .eval_value("var proto = { p: 9 };", host)
        .expect("proto");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let node = realm.vm.alloc_dom_node(0xC1, Some(proto_id));
    realm.vm.set_dom_node_aux(node, raw_tag);
    declare(&mut realm.vm, "node", Value::from_object(node));
    let shaped = realm
        .eval_value(
            "node.b = 2;
             node.a = 1;
             node[2] = 'two';
             node[0] = 'zero';
             Object.defineProperty(node, 'hidden', {
                 value: 3, enumerable: false, configurable: true,
             });
             function forIn(o) {
                 const out = [];
                 for (const k in o) out.push(k);
                 return out.join(',');
             }
             function keys(o) { return Object.keys(o).join(','); }
             function entries(o) {
                 return Object.entries(o).map(([k, v]) => k + ':' + v).join(',');
             }
             for (let i = 0; i < 4; i++) {
                 forIn(node); keys(node); entries(node); JSON.stringify(node);
             }
             [forIn(node), keys(node), entries(node), JSON.stringify(node)].join('|');",
            host,
        )
        .expect("shaped");
    assert_eq!(
        value_text(&realm.vm, shaped),
        r#"0,2,b,a,p|0,2,b,a|0:zero,2:two,b:2,a:1|{"0":"zero","2":"two","b":2,"a":1}"#
    );
    let dict = realm
        .eval_value(
            "delete node.b;
             delete node[2];
             [forIn(node), keys(node), JSON.stringify(node)].join('|');",
            host,
        )
        .expect("dict");
    assert_eq!(
        value_text(&realm.vm, dict),
        r#"0,a,p|0,a|{"0":"zero","a":1}"#
    );
    let empty = realm
        .vm
        .alloc_dom_node(0xC2, realm.vm.intrinsics.object_proto);
    realm.vm.set_dom_node_aux(empty, raw_tag);
    declare(&mut realm.vm, "emptyNode", Value::from_object(empty));
    let empty_json = realm
        .eval_value("JSON.stringify(emptyNode)", host)
        .expect("empty json");
    assert_eq!(value_text(&realm.vm, empty_json), "{}");
    realm
        .eval_value(
            "var jsonProto = { toJSON() { return { fromToJSON: true } } };",
            host,
        )
        .expect("json proto");
    let json_proto = global_value(&mut realm.vm, "jsonProto")
        .as_object()
        .expect("json proto object");
    let json_node = realm.vm.alloc_dom_node(0xC3, Some(json_proto));
    realm.vm.set_dom_node_aux(json_node, raw_tag);
    declare(&mut realm.vm, "jsonNode", Value::from_object(json_node));
    let json_result = realm
        .eval_value("JSON.stringify(jsonNode)", host)
        .expect("toJSON");
    assert_eq!(value_text(&realm.vm, json_result), r#"{"fromToJSON":true}"#);
}

#[test]
fn own_property_hides_cached_native_accessor_on_dom_node() {
    GET_CALLS.with(|cell| cell.set(0));
    SET_CALLS.with(|cell| cell.set(0));
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm.eval_value("var proto = {};", host).expect("proto");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let x_atom = realm.vm.atoms.intern("x");
    let get_name = realm.vm.atoms.intern("get x");
    let set_name = realm.vm.atoms.intern("set x");
    let getter = realm.vm.register_native(get_name, counted_native_get);
    let setter = realm.vm.register_native(set_name, proto_native_set);
    crate::vm::property::define_accessor_property(&mut realm.vm, proto_id, x_atom, getter, setter)
        .expect("define accessor");
    let node = realm.vm.alloc_dom_node(0xD1, Some(proto_id));
    let dict_node = realm.vm.alloc_dom_node(0xD2, Some(proto_id));
    declare(&mut realm.vm, "node", Value::from_object(node));
    declare(&mut realm.vm, "dictNode", Value::from_object(dict_node));
    realm
        .eval_value(
            "var readNode = (o) => o.x;
             var writeNode = (o, v) => (o.x = v);
             for (let i = 0; i < 4; i++) { writeNode(node, i + 1); readNode(node); }
             readNode(node);",
            host,
        )
        .expect("warm shaped");
    let header = realm.vm.heap.header(node);
    let cached_getter = (0..GETTER_SLOTS).any(|slot| {
        matches!(
            getter_at(&realm.vm, header, node, x_atom, slot),
            Some(FastTarget::Native(_))
        )
    });
    let cached_setter = (0..GETTER_SLOTS).any(|slot| {
        matches!(
            setter_at(&realm.vm, header, node, x_atom, slot),
            Some(FastTarget::Native(_))
        )
    });
    assert!(cached_getter, "native getter not cached");
    assert!(cached_setter, "native setter not cached");
    let gets_before = GET_CALLS.with(|cell| cell.get());
    let sets_before = SET_CALLS.with(|cell| cell.get());
    let own = realm
        .eval_value(
            "Object.defineProperty(node, 'x', {
                 value: 777, writable: true, configurable: true,
             });
             [readNode(node), writeNode(node, 888), readNode(node)].join('|');",
            host,
        )
        .expect("own shadow");
    assert_eq!(value_text(&realm.vm, own), "777|888|888");
    assert_eq!(GET_CALLS.with(|cell| cell.get()), gets_before);
    assert_eq!(SET_CALLS.with(|cell| cell.get()), sets_before);
    let resumed = realm
        .eval_value(
            "delete node.x;
             writeNode(node, 9);
             readNode(node);",
            host,
        )
        .expect("resume");
    assert_eq!(resumed.as_i32(), Some(109));
    assert_eq!(GET_CALLS.with(|cell| cell.get()), gets_before + 1);
    assert_eq!(SET_CALLS.with(|cell| cell.get()), sets_before + 1);

    realm
        .eval_value("dictNode.tmp = 1; delete dictNode.tmp;", host)
        .expect("dict expando");
    crate::vm::property_cold::convert_to_dict(&mut realm.vm, dict_node).expect("dict");
    assert_eq!(realm.vm.heap.shape_of(dict_node), ShapeId::DICT);
    realm
        .eval_value(
            "for (let i = 0; i < 4; i++) { writeNode(dictNode, i + 3); readNode(dictNode); }",
            host,
        )
        .expect("warm dict");
    let dict_gets = GET_CALLS.with(|cell| cell.get());
    let dict_sets = SET_CALLS.with(|cell| cell.get());
    let dict_own = realm
        .eval_value(
            "Object.defineProperty(dictNode, 'x', {
                 value: 999, writable: true, configurable: true,
             });
             const got = [readNode(dictNode), writeNode(dictNode, 1000),
                 readNode(dictNode), Object.getOwnPropertyDescriptor(dictNode, 'x').value].join('|');
             got;",
            host,
        )
        .expect("dict shadow");
    assert_eq!(value_text(&realm.vm, dict_own), "999|1000|1000|1000");
    assert_eq!(GET_CALLS.with(|cell| cell.get()), dict_gets);
    assert_eq!(SET_CALLS.with(|cell| cell.get()), dict_sets);
}

#[test]
fn cached_native_getter_throwing_and_mutating_prototype_in_loop() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm
        .eval_value(
            "var proto = {};
             var morphProto = {};
             function swapMorph() {
                 Object.defineProperty(morphProto, 'morph', {
                     configurable: true,
                     get() { return 42; },
                 });
             }
             function readFail(o) {
                 try { return o.fail }
                 catch (e) {
                     return e.name + ':' + e.message + ':' + e.stack.includes('readFail');
                 }
             }
             var readMorph = (o) => o.morph;",
            host,
        )
        .expect("setup");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let fail_atom = realm.vm.atoms.intern("fail");
    let fail_name = realm.vm.atoms.intern("get fail");
    let fail_getter = realm.vm.register_native(fail_name, fail_native_get);
    crate::vm::property::define_accessor_property(
        &mut realm.vm,
        proto_id,
        fail_atom,
        fail_getter,
        Value::UNDEFINED,
    )
    .expect("define fail");
    let node = realm.vm.alloc_dom_node(0xE1, Some(proto_id));
    declare(&mut realm.vm, "node", Value::from_object(node));
    let warm_fail = realm
        .eval_value(
            "for (let i = 0; i < 4; i++) readFail(node); readFail(node)",
            host,
        )
        .expect("warm fail");
    assert_eq!(warm_fail.as_i32(), Some(10));
    realm.vm.set_dom_node_aux(node, 1);
    let caught = realm.eval_value("readFail(node)", host).expect("caught");
    assert_eq!(value_text(&realm.vm, caught), "RangeError:boom:true");
    let err = realm.eval_value("node.fail", host).expect_err("unhandled");
    assert_eq!(err.kind, ErrorKind::RangeError);
    assert_eq!(err.message.as_str(), "boom");
    assert_eq!(realm.vm.native_depth, 0);
    assert_eq!(realm.vm.stack_weight, 0);
    assert!(realm.vm.frames.is_empty());
    let after = realm.eval_value("1 + 1", host).expect("after error");
    assert_eq!(after.as_i32(), Some(2));

    MORPH_CALLS.with(|cell| cell.set(0));
    let morph_proto = global_value(&mut realm.vm, "morphProto")
        .as_object()
        .expect("morph proto object");
    let morph_atom = realm.vm.atoms.intern("morph");
    let morph_name = realm.vm.atoms.intern("get morph");
    let morph_getter = realm.vm.register_native(morph_name, morph_native_get);
    crate::vm::property::define_accessor_property(
        &mut realm.vm,
        morph_proto,
        morph_atom,
        morph_getter,
        Value::UNDEFINED,
    )
    .expect("define morph");
    let morph_node = realm.vm.alloc_dom_node(0xE2, Some(morph_proto));
    declare(&mut realm.vm, "morphNode", Value::from_object(morph_node));
    let warm_morph = realm
        .eval_value("for (let i = 0; i < 4; i++) readMorph(morphNode);", host)
        .expect("warm morph");
    assert_eq!(warm_morph.as_i32(), Some(10));
    let swapped = realm
        .eval_value("readMorph(morphNode)", host)
        .expect("swap morph");
    assert_eq!(swapped.as_i32(), Some(99));
    let after_swap = realm
        .eval_value(
            "[readMorph(morphNode), readMorph(morphNode)].join('|')",
            host,
        )
        .expect("after swap");
    assert_eq!(value_text(&realm.vm, after_swap), "42|42");
    assert_eq!(MORPH_CALLS.with(|cell| cell.get()), 5);
}

#[test]
fn dom_node_young_and_full_collection_mixed_live_and_dead_graph() {
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    let proto = realm.vm.intrinsics.object_proto;
    let js_root = realm.vm.alloc_dom_node(0x11, proto);
    declare(&mut realm.vm, "jsRoot", Value::from_object(js_root));
    let child_atom = realm.vm.atoms.intern("child");
    let js_child = realm.vm.with_root(Value::from_object(js_root), |vm| {
        let child = vm.alloc_dom_node(0x12, proto);
        let base = vm.enter_roots();
        vm.root_temp(Value::from_object(child));
        crate::vm::property::set_property(
            vm,
            host,
            Value::from_object(js_root),
            child_atom,
            Value::from_object(child),
            false,
        )
        .expect("js child");
        vm.exit_roots(base);
        child
    });
    let host_kept = realm.vm.alloc_dom_node(0x13, proto);
    let mut dom_host = DomHost {
        preserve: vec![Value::from_object(host_kept)],
        swept: Vec::new(),
    };
    realm.vm.collect_young(&mut dom_host);
    assert!(realm.vm.heap.is_live(js_root));
    assert!(realm.vm.heap.is_live(js_child));
    assert!(realm.vm.heap.is_live(host_kept));
    assert!(dom_host.swept.is_empty());

    let dead_young = realm.vm.with_root(Value::from_object(host_kept), |vm| {
        vm.alloc_dom_node(0xD1, proto)
    });
    realm.vm.collect_young(&mut dom_host);
    assert!(!realm.vm.heap.is_live(dead_young));
    assert_eq!(dom_host.swept, [0xD1]);
    assert!(realm.vm.heap.is_live(js_root));
    assert!(realm.vm.heap.is_live(js_child));
    assert!(realm.vm.heap.is_live(host_kept));
    assert_eq!(realm.vm.dom_node_payload(js_root), Some(0x11));
    assert_eq!(realm.vm.dom_node_payload(js_child), Some(0x12));
    assert_eq!(realm.vm.dom_node_payload(host_kept), Some(0x13));

    let (dead_dict, dead_child) = realm.vm.with_rooted([Value::from_object(host_kept)], |vm| {
        let base = vm.enter_roots();
        let dead_child = vm.alloc_dom_node(0xD3, proto);
        vm.root_temp(Value::from_object(dead_child));
        let dead_dict = vm.alloc_dom_node(0xD2, proto);
        vm.root_temp(Value::from_object(dead_dict));
        let tmp_atom = vm.atoms.intern("tmp");
        let child_atom = vm.atoms.intern("child");
        crate::vm::property::set_property(
            vm,
            host,
            Value::from_object(dead_dict),
            tmp_atom,
            Value::from_i32(1),
            false,
        )
        .expect("tmp");
        crate::vm::property::set_property(
            vm,
            host,
            Value::from_object(dead_dict),
            child_atom,
            Value::from_object(dead_child),
            false,
        )
        .expect("dead child");
        crate::vm::property::delete_property(vm, host, Value::from_object(dead_dict), tmp_atom)
            .expect("delete tmp");
        crate::vm::property_cold::convert_to_dict(vm, dead_dict).expect("dead dict");
        vm.exit_roots(base);
        (dead_dict, dead_child)
    });
    assert_eq!(realm.vm.heap.shape_of(dead_dict), ShapeId::DICT);

    dom_host.swept.clear();
    dom_host.preserve.clear();
    let root_atom = realm.vm.atoms.intern("jsRoot");
    realm.vm.declare_global(root_atom, Value::NULL, true);
    realm.vm.collect_garbage(&mut dom_host);
    for id in [js_root, js_child, host_kept, dead_dict, dead_child] {
        assert!(!realm.vm.heap.is_live(id));
    }
    let mut swept = dom_host.swept.clone();
    swept.sort_unstable();
    assert_eq!(swept, [0x11, 0x12, 0x13, 0xD2, 0xD3]);
    assert!(realm.vm.heap.miscounted().is_empty());
    realm.vm.collect_garbage(&mut dom_host);
    assert_eq!(dom_host.swept.len(), 5);
}

#[test]
fn polymorphic_megamorphic_and_method_call_native_accessors() {
    GET_CALLS.with(|cell| cell.set(0));
    SET_CALLS.with(|cell| cell.set(0));
    let mut realm = Realm::new().expect("realm");
    let host = &mut DefaultHost;
    realm.eval_value("var proto = {};", host).expect("proto");
    let proto_id = global_value(&mut realm.vm, "proto")
        .as_object()
        .expect("proto object");
    let x_atom = realm.vm.atoms.intern("x");
    let get_name = realm.vm.atoms.intern("get x");
    let set_name = realm.vm.atoms.intern("set x");
    let getter = realm.vm.register_native(get_name, counted_native_get);
    let setter = realm.vm.register_native(set_name, proto_native_set);
    crate::vm::property::define_accessor_property(&mut realm.vm, proto_id, x_atom, getter, setter)
        .expect("define accessor");
    let cb_atom = realm.vm.atoms.intern("cb");
    let cb_get_name = realm.vm.atoms.intern("get cb");
    let cb_getter = realm.vm.register_native(cb_get_name, method_native_get);
    crate::vm::property::define_accessor_property(
        &mut realm.vm,
        proto_id,
        cb_atom,
        cb_getter,
        Value::UNDEFINED,
    )
    .expect("define method getter");
    let names = ["n0", "n1", "n2", "n3", "n4", "n5"];
    for (i, name) in names.into_iter().enumerate() {
        let node = realm.vm.alloc_dom_node(0xF0 + i as u64, Some(proto_id));
        declare(&mut realm.vm, name, Value::from_object(node));
    }
    realm
        .eval_value(
            "n0.k0 = 0; n1.k1 = 1; n2.k2 = 2; n3.k3 = 3; n4.k4 = 4; n5.k5 = 5;
             var polyNodes = [n0, n1, n2, n3];
             var megaNodes = [n0, n1, n2, n3, n4, n5];
             var cbFn = function(d) { return this.x + d; };
             function polyRound() {
                 let sum = 0;
                 let i = 1;
                 for (const o of polyNodes) { o.x = i; sum += o.x; i++; }
                 return sum;
             }
             function megaRound() {
                 let sum = 0;
                 let i = 1;
                 for (const o of megaNodes) { o.x = i; sum += o.x; i++; }
                 return sum;
             }
             for (let r = 0; r < 3; r++) polyRound();",
            host,
        )
        .expect("warm polymorphic");
    let gets_before = GET_CALLS.with(|cell| cell.get());
    let sets_before = SET_CALLS.with(|cell| cell.get());
    let poly_sum = realm.eval_value("polyRound()", host).expect("poly round");
    assert_eq!(poly_sum.as_i32(), Some(410));
    assert_eq!(GET_CALLS.with(|cell| cell.get()), gets_before + 4);
    assert_eq!(SET_CALLS.with(|cell| cell.get()), sets_before + 4);
    realm
        .eval_value("for (let r = 0; r < 2; r++) megaRound();", host)
        .expect("warm megamorphic");
    let mega_gets_before = GET_CALLS.with(|cell| cell.get());
    let mega_sets_before = SET_CALLS.with(|cell| cell.get());
    let mega_sum = realm.eval_value("megaRound()", host).expect("mega round");
    assert_eq!(mega_sum.as_i32(), Some(621));
    assert_eq!(GET_CALLS.with(|cell| cell.get()), mega_gets_before + 6);
    assert_eq!(SET_CALLS.with(|cell| cell.get()), mega_sets_before + 6);
    realm
        .eval_value("for (let i = 0; i < 4; i++) { polyNodes[0].cb; }", host)
        .expect("warm cb read");
    let n0 = global_value(&mut realm.vm, "n0")
        .as_object()
        .expect("n0 object");
    let header = realm.vm.heap.header(n0);
    let cached_cb = (0..GETTER_SLOTS).any(|slot| {
        matches!(
            getter_at(&realm.vm, header, n0, cb_atom, slot),
            Some(FastTarget::Native(_))
        )
    });
    assert!(cached_cb, "native cb getter not cached");
    let called = realm
        .eval_value("polyNodes[0].cb(5)", host)
        .expect("method call");
    assert_eq!(called.as_i32(), Some(106));
}
