// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::atom::Atom;
use crate::builtins::to_bool;
use crate::heap::{FLAG_IS_PROTO, ObjHeader, ObjectKind};
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::name_lists::has_no_desc_fields;
use crate::vm::property::{alloc_accessor_pair, read_own_slot, write_own_slot};
use crate::vm::Vm;

use super::super::imp::is_callable;
use super::FIELDS;

pub(super) struct ShortcutDesc {
    pub(super) value: Value,
    pub(super) get: Value,
    pub(super) set: Value,
    pub(super) flags: PropertyFlags,
    pub(super) has_data: bool,
    pub(super) has_accessor: bool,
}

pub(super) fn read_shortcut_desc(vm: &mut Vm, desc_id: ObjectId) -> Option<ShortcutDesc> {
    if vm.global_object == Some(desc_id) {
        return None;
    }
    let desc_hdr = vm.heap.header(desc_id);
    if desc_hdr.kind != ObjectKind::Ordinary
        || desc_hdr.elements.is_some()
        || matches!(desc_hdr.shape, ShapeId::DICT | ShapeId::PROXY)
        || !has_no_desc_fields(vm, desc_hdr.proto, &FIELDS)
    {
        return None;
    }
    let mut out = ShortcutDesc {
        value: Value::UNDEFINED,
        get: Value::UNDEFINED,
        set: Value::UNDEFINED,
        flags: PropertyFlags::NONE,
        has_data: false,
        has_accessor: false,
    };
    let mut cursor = desc_hdr.shape;
    while cursor.is_dynamic() {
        let shape = vm.heap.shapes.shape(cursor)?;
        let atom = shape.last_atom();
        if matches!(
            atom,
            Atom::VALUE
                | Atom::WRITABLE
                | Atom::ENUMERABLE
                | Atom::CONFIGURABLE
                | Atom::GET
                | Atom::SET
        ) {
            let slot = shape.last_slot();
            if slot.flags.is_accessor() {
                return None;
            }
            let found = read_own_slot(vm, desc_id, desc_hdr, slot.offset);
            if found.is_empty() {
                return None;
            }
            match atom {
                Atom::VALUE => {
                    out.value = found;
                    out.has_data = true;
                }
                Atom::WRITABLE => {
                    out.has_data = true;
                    if to_bool(vm, found) {
                        out.flags = out.flags.union(PropertyFlags::WRITABLE);
                    }
                }
                Atom::ENUMERABLE => {
                    if to_bool(vm, found) {
                        out.flags = out.flags.union(PropertyFlags::ENUMERABLE);
                    }
                }
                Atom::CONFIGURABLE => {
                    if to_bool(vm, found) {
                        out.flags = out.flags.union(PropertyFlags::CONFIGURABLE);
                    }
                }
                Atom::GET => {
                    out.get = found;
                    out.has_accessor = true;
                }
                _ => {
                    out.set = found;
                    out.has_accessor = true;
                }
            }
        }
        cursor = shape.parent().unwrap_or(ShapeId::EMPTY);
    }
    if out.has_data && out.has_accessor {
        return None;
    }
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
    desc: ShortcutDesc,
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
