// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::{FLAG_EXTENSIBLE, ObjectId, ObjectKind, PropertyFlags, ShapeId, Vm, read_own_slot};

pub(super) fn excludes(vm: &Vm, set: Option<ObjectId>, atom: crate::atom::Atom) -> bool {
    set.is_some_and(|id| crate::builtins::object::own_entry(vm, id, atom).is_some())
}

pub(super) fn copy_plain(vm: &mut Vm, dest: ObjectId, source: ObjectId) -> bool {
    let src = vm.heap.header(source);
    let mut dst = vm.heap.header(dest);
    if src.kind != ObjectKind::Ordinary
        || src.flags != FLAG_EXTENSIBLE
        || src.elements.is_some()
        || !src.shape.is_dynamic()
        || dst.kind != ObjectKind::Ordinary
        || dst.flags != FLAG_EXTENSIBLE
        || dst.elements.is_some()
        || dst.shape != ShapeId::EMPTY
        || dst.aux != 0
    {
        return false;
    }

    // Without getters or attribute changes the copy has exactly the source shape.
    // Validate the entire chain before committing any writes to the destination.
    let mut cursor = src.shape;
    let mut count = 0u16;
    while cursor != ShapeId::EMPTY {
        let Some(shape) = vm.heap.shapes.shape(cursor) else {
            return false;
        };
        if shape.last_slot().flags != PropertyFlags::DEFAULT || shape.last_atom().is_symbol() {
            return false;
        }
        let Some(parent) = shape.parent() else {
            return false;
        };
        cursor = parent;
        count += 1;
    }

    let inline = count.min(u16::from(dst.inline_cap));
    for offset in 0..inline {
        let value = read_own_slot(vm, source, src, offset);
        vm.heap.set_inline_value(dest, offset as u8, value);
    }
    if inline < count {
        let values = (inline..count)
            .map(|offset| read_own_slot(vm, source, src, offset))
            .collect();
        dst.aux = vm.heap.alloc_overflow(values).raw();
    }
    dst.shape = src.shape;
    vm.heap.set_header(dest, &dst);
    true
}
