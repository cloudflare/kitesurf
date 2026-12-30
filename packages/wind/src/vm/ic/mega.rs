// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Megamorphic named property writes, including cached shape-transition additions.
//! Kept out of `ic.rs` so polymorphic PIC paths and `add_outside` frames stay small.

use crate::atom::Atom;
use crate::heap::{FLAG_EXTENSIBLE, FLAG_IS_PROTO, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;
use crate::vm::prop_policy::is_global;
use crate::vm::property::write_own_slot;

use super::{may_add_miss, proto_cache};

/// Overwrites or adds a data property on an ordinary object at a megamorphic site.
/// Outlined so `set_elsewhere_ic` stays compact for `add_outside` and tail-calls here.
#[inline(never)]
pub(super) fn write_by_name(
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    value: Value,
    can_add: bool,
) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary || header.flags & FLAG_IS_PROTO != 0 || is_global(vm, id)
    {
        return false;
    }
    if header.shape.is_dynamic() {
        if let Some(slot) = proto_cache::place_inline(vm, header.shape, atom) {
            return slot.flags.is_writable()
                && !slot.flags.is_accessor()
                && store_slot(vm, id, header.inline_cap, slot.offset, value);
        }
    } else if header.shape != ShapeId::EMPTY {
        return false;
    }
    if !can_add || header.flags & FLAG_EXTENSIBLE == 0 {
        return false;
    }
    let Some(next) = vm
        .heap
        .shapes
        .find_transition(header.shape, atom, PropertyFlags::DEFAULT)
    else {
        return false;
    };
    let Some(next_shape) = vm.heap.shapes.shape(next) else {
        return false;
    };
    let offset = next_shape.last_slot().offset;
    let proto_raw = header.proto.map_or(0, ObjectId::raw);
    if !vm.heap.shapes.is_clean_add_proto(proto_raw) && !may_add_miss(vm, proto_raw, atom) {
        return false;
    }
    if !store_slot(vm, id, header.inline_cap, offset, value) {
        return false;
    }
    vm.heap.set_shape(id, next);
    true
}

#[inline(always)]
fn store_slot(vm: &mut Vm, id: ObjectId, inline_cap: u8, offset: u16, value: Value) -> bool {
    if offset < u16::from(inline_cap) {
        if value.is_gc_managed() {
            vm.heap.set_inline_value(id, offset as u8, value);
        } else {
            vm.heap.set_inline_primitive(id, offset as u8, value);
        }
        true
    } else {
        write_own_slot(vm, id, offset, value).is_ok()
    }
}
