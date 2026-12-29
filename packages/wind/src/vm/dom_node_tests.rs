// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Tests for DOM node wrappers and ordinary-object semantics.

use alloc::string::String;

use crate::DefaultHost;
use crate::heap::{FLAG_EXTENSIBLE, ObjectKind, SlabClass};
use crate::realm::Realm;
use crate::value::{ShapeId, Value};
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
