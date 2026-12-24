// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for DOM node wrappers, embedder GC roots, and native prototype accessors.

use std::cell::Cell;

use crate::DefaultHost;
use crate::error::JsError;
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ShapeId, Value};
use crate::vm::ic::{FastTarget, GETTER_SLOTS, getter_at, setter_at};
use crate::vm::Vm;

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
    let id = realm.vm.alloc_dom_node(0xDEAD_BEEF, proto);
    let header = realm.vm.heap.header(id);
    assert_eq!(header.kind, ObjectKind::DomNode);
    assert_eq!(header.shape, ShapeId::EMPTY);
    assert_eq!(header.proto, proto);
    assert_eq!(header.payload, 0xDEAD_BEEF);
    assert_eq!(header.flags, FLAG_EXTENSIBLE);
    assert_eq!(header.inline_cap, 0);
    assert_eq!(header.aux_u32, 0);
    assert_eq!(
        realm.vm.heap.class_of_granule(id.raw()),
        Some(SlabClass::Class0)
    );
    assert_eq!(SlabClass::Class0.cell_bytes(), 32);
    assert_eq!(SlabClass::Class0.inline_slots(), 0);
    assert_eq!(realm.vm.dom_node_payload(id), Some(0xDEAD_BEEF));
    assert_eq!(realm.vm.dom_node_aux(id), Some(0));
    assert!(!realm.vm.heap.dom_node_has_expandos(id));

    realm.vm.set_dom_node_aux(id, 17);
    assert_eq!(realm.vm.dom_node_aux(id), Some(17));
    assert_eq!(realm.vm.dom_node_payload(id), Some(0xDEAD_BEEF));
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
    assert_eq!(header.payload, 0xDEAD_BEEF);
    assert_eq!(header.aux_u32, 17);
    assert_eq!(header.inline_cap, 0);
    assert_ne!(header.shape, ShapeId::EMPTY);
    assert_ne!(header.aux, 0);
    assert!(realm.vm.heap.dom_node_has_expandos(id));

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
fn dom_node_wrapper_survives_gc_through_visit_roots() {
    let mut realm = Realm::new().expect("realm");
    let proto = realm.vm.intrinsics.object_proto;
    let id = realm.vm.alloc_dom_node(0xD0, proto);
    let mut host = DomHost {
        preserve: vec![Value::from_object(id)],
        ..DomHost::default()
    };
    realm.vm.collect_young(&mut host);
    assert!(realm.vm.heap.is_live(id));
    assert!(host.swept.is_empty());
    realm.vm.collect_garbage(&mut host);
    assert!(realm.vm.heap.is_live(id));
    assert!(host.swept.is_empty());
    host.preserve.clear();
    realm.vm.collect_garbage(&mut host);
    assert!(!realm.vm.heap.is_live(id));
    assert_eq!(host.swept, [0xD0]);
}

#[test]
fn unpreserved_dom_nodes_are_swept_on_young_and_full_gc() {
    let mut realm = Realm::new().expect("realm");
    let proto = realm.vm.intrinsics.object_proto;
    let young = realm.vm.alloc_dom_node(0x101, proto);
    let mut host = DomHost::default();
    realm.vm.collect_young(&mut host);
    assert!(!realm.vm.heap.is_live(young));
    assert_eq!(host.swept, [0x101]);

    let full = realm.vm.alloc_dom_node(0x202, proto);
    let atom = realm.vm.atoms.intern("expando");
    let host_ref = &mut DefaultHost;
    realm.vm.with_root(Value::from_object(full), |vm| {
        crate::vm::property::set_property(
            vm,
            host_ref,
            Value::from_object(full),
            atom,
            Value::from_i32(7),
            false,
        )
        .expect("expando");
    });
    assert!(realm.vm.heap.dom_node_has_expandos(full));
    host.swept.clear();
    realm.vm.collect_garbage(&mut host);
    assert!(!realm.vm.heap.is_live(full));
    assert_eq!(host.swept, [0x202]);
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
