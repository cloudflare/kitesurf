// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `%RegExpStringIteratorPrototype%` and iterator instance state.

use super::*;

const PROTO_KEY: &str = "\0ks_regexp_iter_proto";
const STATE_KEY: &str = "\0ks_regexp_iter_state";

fn parent_iterator_proto(vm: &mut Vm) -> Option<Oid> {
    let iterator_atom = vm.atoms.intern("Iterator");
    let iterator = vm.global_binding(iterator_atom)?.value.as_object()?;
    let proto_atom = vm.atoms.intern("prototype");
    let mut host = crate::DefaultHost;
    get_property(vm, &mut host, V::from_object(iterator), proto_atom)
        .ok()?
        .as_object()
}

pub(super) fn install_iterator_proto(vm: &mut Vm, ctor: Oid) -> R<()> {
    let parent = parent_iterator_proto(vm).or(vm.intrinsics.object_proto);
    let proto_id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        parent,
    );
    vm.root_temp(V::from_object(proto_id));
    ensure_dict(vm, proto_id);
    add_native(
        vm,
        proto_id,
        "next",
        super::regexp_match_all_next,
        0,
        METHOD,
    );
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let tag = sval(vm, "RegExp String Iterator");
    vm.root_temp(tag);
    dict_put_atom(vm, proto_id, tag_atom, PFlags::CONFIGURABLE, tag);
    legacy::hidden_put(vm, ctor, PROTO_KEY, V::from_object(proto_id));
    Ok(())
}

fn iterator_proto(vm: &mut Vm, ctor: Oid) -> Option<Oid> {
    legacy::hidden_get(vm, ctor, PROTO_KEY).and_then(V::as_object)
}

pub(super) fn create_iterator(vm: &mut Vm, ctor: Oid, state: V) -> R<V> {
    let proto = iterator_proto(vm, ctor)
        .ok_or_else(|| type_err("missing RegExp String Iterator prototype"))?;
    let id = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class2,
        ShapeId::EMPTY,
        Some(proto),
    );
    ensure_dict(vm, id);
    legacy::hidden_put(vm, id, STATE_KEY, state);
    Ok(V::from_object(id))
}

pub(super) fn iterator_state(vm: &mut Vm, this: V) -> R<V> {
    let id = this
        .as_object()
        .ok_or_else(|| type_err("RegExp String Iterator next called on non-object"))?;
    if vm.heap.header(id).shape != ShapeId::DICT {
        return Err(type_err("incompatible RegExp String Iterator receiver"));
    }
    legacy::hidden_get(vm, id, STATE_KEY)
        .ok_or_else(|| type_err("incompatible RegExp String Iterator receiver"))
}
