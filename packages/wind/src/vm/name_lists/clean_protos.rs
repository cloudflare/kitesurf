// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Remembers that the shared prototypes still have only their built-in methods and names.
//! Every answer holds until a watched prototype is written to, which raises the shared epoch.

use crate::atom::Atom;
use crate::heap::ObjectKind;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::ic::watch;
use crate::vm::property::own_private;

pub(crate) fn json_plain_protos(vm: &mut Vm) -> (bool, bool, bool) {
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    if let Some((op, ap, ep, bits)) = vm.name_lists.json.as_deref().and_then(|j| j.protos)
        && op == object_proto
        && ap == array_proto
        && ep == epoch
    {
        return ((bits & 1) != 0, (bits & 2) != 0, (bits & 4) != 0);
    }
    json_plain_protos_slow(vm)
}

#[inline(never)]
fn json_plain_protos_slow(vm: &mut Vm) -> (bool, bool, bool) {
    let object_proto = vm.intrinsics.object_proto;
    let array_proto = vm.intrinsics.array_proto;
    let o_plain = object_proto
        .is_none_or(|id| crate::vm::plain_object::lacks_inherited(vm, id, Atom::TO_JSON));
    let a_plain = array_proto
        .is_none_or(|id| crate::vm::plain_object::lacks_inherited(vm, id, Atom::TO_JSON));
    let d_plain = date_proto_is_plain(vm);
    if let Some(id) = object_proto {
        watch(vm, id, None);
    }
    if let Some(id) = array_proto {
        watch(vm, id, None);
    }
    if let Some(id) = vm.intrinsics.date_proto {
        watch(vm, id, None);
    }
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    let bits = u8::from(o_plain) | (u8::from(a_plain) << 1) | (u8::from(d_plain) << 2);
    vm.name_lists.json_mut().protos = Some((object_proto, array_proto, epoch, bits));
    (o_plain, a_plain, d_plain)
}

fn date_proto_is_plain(vm: &mut Vm) -> bool {
    if !clean_date_to_primitive_proto(vm) {
        return false;
    }
    let (Some(proto), Some(to_json), Some(to_iso)) = (
        vm.intrinsics.date_proto,
        vm.intrinsics.date_to_json,
        vm.intrinsics.date_to_iso_string,
    ) else {
        return false;
    };
    let iso_atom = vm.atoms.intern("toISOString");
    has_data_object(vm, proto, Atom::TO_JSON, to_json)
        && has_data_object(vm, proto, iso_atom, to_iso)
}

pub(crate) fn is_known_empty_for_in_proto(vm: &Vm, proto: ObjectId) -> bool {
    if crate::heap::Heap::has_elements(&vm.heap.header(proto)) {
        return false;
    }
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let Some(t) = vm.name_lists.tables() else {
        return false;
    };
    if t.empty_enum_proto == Some((proto, epoch)) {
        return true;
    }
    if t.empty_arr_proto == Some((proto, epoch))
        && vm
            .intrinsics
            .object_proto
            .is_none_or(|op| !crate::heap::Heap::has_elements(&vm.heap.header(op)))
    {
        return true;
    }
    t.empty_fn_proto == Some((proto, epoch))
        && vm
            .intrinsics
            .object_proto
            .is_none_or(|op| !crate::heap::Heap::has_elements(&vm.heap.header(op)))
}

pub(crate) fn proto_is_empty_for_in(vm: &mut Vm, proto: Option<ObjectId>) -> bool {
    let Some(proto_id) = proto else {
        return true;
    };
    if is_known_empty_for_in_proto(vm, proto_id) {
        return true;
    }
    let is_obj = Some(proto_id) == vm.intrinsics.object_proto;
    let is_fn = !is_obj && Some(proto_id) == vm.intrinsics.function_proto;
    let is_arr = !is_obj && !is_fn && Some(proto_id) == vm.intrinsics.array_proto;
    if !is_obj && !is_fn && !is_arr {
        return false;
    }
    let header = vm.heap.header(proto_id);
    let ok_kind = if is_obj {
        header.kind == ObjectKind::Ordinary && header.proto.is_none()
    } else if is_fn {
        header.kind == ObjectKind::NativeFn && header.proto == vm.intrinsics.object_proto
    } else {
        header.kind == ObjectKind::Array && header.proto == vm.intrinsics.object_proto
    };
    if !ok_kind
        || header.shape == ShapeId::PROXY
        || crate::heap::Heap::has_elements(&header)
        || vm.global_object == Some(proto_id)
    {
        return false;
    }
    if (is_fn || is_arr) && !proto_is_empty_for_in(vm, header.proto) {
        return false;
    }
    let clean = crate::vm::plain_object::visit_names(vm, proto_id, |property| {
        !property.flags.contains(PropertyFlags::ENUMERABLE)
    });
    if !clean {
        return false;
    }
    watch(vm, proto_id, None);
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    let tables = vm.name_lists.tables_mut();
    if is_obj {
        tables.empty_enum_proto = Some((proto_id, epoch));
    } else if is_fn {
        tables.empty_fn_proto = Some((proto_id, epoch));
    } else {
        tables.empty_arr_proto = Some((proto_id, epoch));
    }
    true
}

pub(crate) fn clean_to_string_protos(vm: &mut Vm) -> bool {
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    if vm
        .name_lists
        .tables()
        .is_some_and(|t| t.clean_to_string_protos == Some(epoch))
    {
        return true;
    }
    let Some(obj_proto) = vm.intrinsics.object_proto else {
        return false;
    };
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let header = vm.heap.header(obj_proto);
    let clean_obj = header.proto.is_none()
        && header.kind == ObjectKind::Ordinary
        && header.shape != ShapeId::PROXY
        && vm.global_object != Some(obj_proto)
        && own_private(vm, obj_proto, tag_atom).is_none();
    if !clean_obj {
        return false;
    }
    let protos = [
        vm.intrinsics.array_proto,
        vm.intrinsics.regexp_proto,
        vm.intrinsics.function_proto,
        vm.intrinsics.string_proto,
        vm.intrinsics.number_proto,
        vm.intrinsics.boolean_proto,
    ];
    for proto in protos {
        let Some(p) = proto else {
            return false;
        };
        let header = vm.heap.header(p);
        let clean = header.proto == Some(obj_proto)
            && !matches!(header.kind, ObjectKind::Host | ObjectKind::Proxy)
            && header.shape != ShapeId::PROXY
            && vm.global_object != Some(p)
            && own_private(vm, p, tag_atom).is_none();
        if !clean {
            return false;
        }
    }
    watch(vm, obj_proto, None);
    for p in protos.into_iter().flatten() {
        watch(vm, p, None);
    }
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    vm.name_lists.tables_mut().clean_to_string_protos = Some(epoch);
    true
}

fn has_data_object(vm: &Vm, id: ObjectId, atom: Atom, expected: ObjectId) -> bool {
    own_private(vm, id, atom)
        .is_some_and(|(flags, val, _)| !flags.is_accessor() && val == Value::from_object(expected))
}

/// Reports whether `Object.prototype` and `Array.prototype` keep their default conversion hooks.
/// Watching both prototypes invalidates the cached epoch on any mutation or prototype change.
pub(crate) fn clean_to_primitive_protos(vm: &mut Vm) -> bool {
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    if vm
        .name_lists
        .tables()
        .is_some_and(|t| t.clean_to_primitive_protos == Some(epoch))
    {
        return true;
    }
    clean_to_primitive_protos_slow(vm)
}

#[inline(never)]
fn clean_to_primitive_protos_slow(vm: &mut Vm) -> bool {
    let (Some(obj_proto), Some(arr_proto)) =
        (vm.intrinsics.object_proto, vm.intrinsics.array_proto)
    else {
        return false;
    };
    let (Some(obj_val_of), Some(obj_to_str), Some(arr_to_str), Some(arr_join)) = (
        vm.intrinsics.object_value_of,
        vm.intrinsics.object_to_string,
        vm.intrinsics.array_to_string,
        vm.intrinsics.array_join,
    ) else {
        return false;
    };
    let prim_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let obj_h = vm.heap.header(obj_proto);
    let clean_obj = obj_h.proto.is_none()
        && obj_h.kind == ObjectKind::Ordinary
        && obj_h.shape != ShapeId::PROXY
        && vm.global_object != Some(obj_proto)
        && own_private(vm, obj_proto, prim_atom).is_none()
        && own_private(vm, obj_proto, tag_atom).is_none()
        && has_data_object(vm, obj_proto, Atom::VALUE_OF, obj_val_of)
        && has_data_object(vm, obj_proto, Atom::TO_STRING, obj_to_str);
    if !clean_obj {
        return false;
    }
    let join_atom = vm.atoms.intern("join");
    let arr_h = vm.heap.header(arr_proto);
    let clean_arr = arr_h.proto == Some(obj_proto)
        && !matches!(arr_h.kind, ObjectKind::Host | ObjectKind::Proxy)
        && arr_h.shape != ShapeId::PROXY
        && vm.global_object != Some(arr_proto)
        && own_private(vm, arr_proto, prim_atom).is_none()
        && own_private(vm, arr_proto, Atom::VALUE_OF).is_none()
        && has_data_object(vm, arr_proto, Atom::TO_STRING, arr_to_str)
        && has_data_object(vm, arr_proto, join_atom, arr_join);
    if !clean_arr {
        return false;
    }
    watch(vm, obj_proto, None);
    watch(vm, arr_proto, None);
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    vm.name_lists.tables_mut().clean_to_primitive_protos = Some(epoch);
    true
}

/// Reports whether `Date.prototype` keeps its original `[Symbol.toPrimitive]` and `valueOf`.
/// Guards with `proto_write_epoch` because the Date intrinsics stay permanently rooted.
#[inline(always)]
pub(crate) fn clean_date_to_primitive_proto(vm: &mut Vm) -> bool {
    let epoch = vm.heap.shapes.proto_write_epoch();
    if vm
        .name_lists
        .tables()
        .is_some_and(|t| t.clean_date_to_primitive_proto == Some(epoch))
    {
        return true;
    }
    clean_date_to_primitive_proto_slow(vm)
}

#[cold]
#[inline(never)]
fn clean_date_to_primitive_proto_slow(vm: &mut Vm) -> bool {
    let (Some(date_proto), Some(date_to_prim), Some(date_val_of)) = (
        vm.intrinsics.date_proto,
        vm.intrinsics.date_to_primitive,
        vm.intrinsics.date_value_of,
    ) else {
        return false;
    };
    let prim_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_PRIMITIVE);
    let h = vm.heap.header(date_proto);
    let clean = !matches!(h.kind, ObjectKind::Host | ObjectKind::Proxy)
        && h.shape != ShapeId::PROXY
        && vm.global_object != Some(date_proto)
        && has_data_object(vm, date_proto, prim_atom, date_to_prim)
        && has_data_object(vm, date_proto, Atom::VALUE_OF, date_val_of);
    if !clean {
        return false;
    }
    watch(vm, date_proto, Some(date_proto));
    let epoch = vm.fresh_proto_write_epoch();
    debug_assert_ne!(epoch, u32::MAX);
    vm.name_lists.tables_mut().clean_date_to_primitive_proto = Some(epoch);
    true
}

/// Reports whether `proto` and its ancestors are plain ordinary objects with none of `fields`.
/// Watched prototypes bump the global epoch on any write, invalidating the cached answer.
pub(crate) fn has_no_desc_fields(vm: &mut Vm, proto: Option<ObjectId>, fields: &[Atom; 6]) -> bool {
    let Some(proto) = proto else {
        return true;
    };
    let header = vm.heap.header(proto);
    if header.proto.is_none()
        && header.kind == ObjectKind::Ordinary
        && vm.global_object != Some(proto)
        && (header.shape == ShapeId::EMPTY || header.shape.is_dynamic())
    {
        if vm.name_lists.tables().and_then(|t| t.plain_desc_root_shape) == Some(header.shape) {
            return true;
        }
        if !check_no_desc_fields(vm, proto, fields) {
            return false;
        }
        vm.name_lists.tables_mut().plain_desc_root_shape = Some(header.shape);
        return true;
    }
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    if vm.name_lists.tables().and_then(|t| t.plain_desc_proto) == Some((proto, epoch)) {
        return true;
    }
    if !check_no_desc_fields(vm, proto, fields) {
        return false;
    }
    watch(vm, proto, None);
    let epoch = vm.fresh_global_proto_epoch_u32();
    debug_assert_ne!(epoch, u32::MAX);
    vm.name_lists.tables_mut().plain_desc_proto = Some((proto, epoch));
    true
}

fn check_no_desc_fields(vm: &Vm, start: ObjectId, fields: &[Atom; 6]) -> bool {
    let mut current = Some(start);
    while let Some(id) = current {
        let header = vm.heap.header(id);
        if header.kind != ObjectKind::Ordinary
            || header.shape == ShapeId::PROXY
            || vm.global_object == Some(id)
        {
            return false;
        }
        if fields
            .iter()
            .any(|&atom| own_private(vm, id, atom).is_some())
        {
            return false;
        }
        current = header.proto;
    }
    true
}
