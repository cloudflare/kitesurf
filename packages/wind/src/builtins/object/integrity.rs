// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Integrity helpers for element storage and typed arrays.

use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;

use super::imp::convert_dict;

pub(super) fn materialize_elements(vm: &mut Vm, id: ObjectId) {
    let h = vm.heap.header(id);
    if h.kind == ObjectKind::Array || h.elements.is_none() {
        return;
    }
    let _ = convert_dict(vm, id);
    let h = vm.heap.header(id);
    let Some(elements) = h.elements else {
        return;
    };
    let flags = crate::vm::property_cold::element_flags(h);
    for index in 0..vm.heap.elements.len(elements) {
        let Some(value) = vm.heap.elements.get_elem(elements, index) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let atom = vm.atoms.intern(&index.to_string());
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(h.aux) {
            dict.insert(atom, flags, value, Value::UNDEFINED);
        }
    }
    let mut next = vm.heap.header(id);
    next.elements = None;
    vm.heap.set_header(id, &next);
}

pub(super) fn typed_array_integrity(vm: &Vm, id: ObjectId) -> (bool, bool) {
    let h = vm.heap.header(id);
    let Some(view) = vm.heap.typed_arrays.get_raw(h.payload as u32).copied() else {
        return (false, false);
    };
    if view.kind == crate::realm::TYPED_DATA_VIEW {
        return (false, false);
    }
    let Some(buffer) = view.buffer else {
        return (false, false);
    };
    let bh = vm.heap.header(buffer);
    if bh.kind != ObjectKind::ArrayBuffer {
        return (false, false);
    }
    // Flag bits mirror builtins/typed_array/view.rs (AB_RESIZABLE/AB_GROWABLE/VIEW_TRACKING).
    let blocked =
        bh.flags & (1 << 8) != 0 || (bh.flags & (1 << 10) != 0 && h.flags & (1 << 11) != 0);
    let live = !vm
        .heap
        .array_buffers
        .get_raw(bh.payload as u32)
        .is_some_and(|d| d.detached);
    (blocked, view.length > 0 && live)
}

pub(crate) fn typed_array_prevent_extensions_blocked(vm: &Vm, id: ObjectId) -> bool {
    typed_array_integrity(vm, id).0
}
