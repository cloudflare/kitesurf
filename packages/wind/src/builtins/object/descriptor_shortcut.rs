// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::property::{alloc_accessor_pair, write_own_slot};
use crate::vm::Vm;

use super::super::imp::is_callable;
use super::{ScannedDesc, scan_desc};

#[inline(always)]
pub(super) fn read_shortcut_desc(vm: &mut Vm, desc_id: ObjectId) -> Option<ScannedDesc> {
    let out = scan_desc(vm, desc_id)?;
    if out.has_accessor
        && ((!out.get.is_undefined() && !is_callable(vm, out.get))
            || (!out.set.is_undefined() && !is_callable(vm, out.set)))
    {
        return None;
    }
    Some(out)
}

pub(super) fn define_shortcut_accessor(
    vm: &mut Vm,
    target_id: ObjectId,
    target_hdr: ObjHeader,
    atom: Atom,
    desc: ScannedDesc,
) -> bool {
    let flags = desc.flags.union(PropertyFlags::ACCESSOR);
    let stored = if desc.set.is_undefined() {
        flags.without_accessor_pair()
    } else {
        flags.union(PropertyFlags::ACCESSOR_PAIR)
    };
    let next = match vm
        .heap
        .shapes
        .find_transition(target_hdr.shape, atom, stored)
    {
        Some(next) => next,
        None => {
            if target_hdr.shape != ShapeId::EMPTY
                && vm.heap.shapes.lookup(target_hdr.shape, atom).is_some()
            {
                return false;
            }
            vm.heap
                .shapes
                .transition_bounded(target_hdr.shape, atom, stored)
        }
    };
    if next == ShapeId::DICT {
        return false;
    }
    let Some(offset) = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset) else {
        return false;
    };
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(target_id));
    vm.root_temp(desc.get);
    vm.root_temp(desc.set);
    let slot_val = if desc.set.is_undefined() {
        desc.get
    } else {
        let pair = alloc_accessor_pair(vm, desc.get, desc.set);
        let pair_val = Value::from_object(pair);
        vm.root_temp(pair_val);
        pair_val
    };
    if target_hdr.kind == ObjectKind::Array
        && target_hdr.flags & crate::heap::FLAG_INLINE_ELEMENTS != 0
    {
        let _ = vm.heap.own_elements(target_id);
    }
    vm.heap.set_shape(target_id, next);
    let ok = if offset < u16::from(target_hdr.inline_cap) {
        vm.heap.set_inline_value(target_id, offset as u8, slot_val);
        true
    } else {
        write_own_slot(vm, target_id, offset, slot_val).is_ok()
    };
    if !ok {
        vm.heap.set_shape(target_id, target_hdr.shape);
    }
    vm.exit_roots(base);
    if !ok {
        return false;
    }
    vm.heap.shapes.bump_own_accessor_epoch();
    if target_hdr.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(target_id);
    }
    true
}
