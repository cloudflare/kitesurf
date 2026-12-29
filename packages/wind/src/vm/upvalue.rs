// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lua-style open and closed upvalues with stack-slot indirection.

use crate::value::{ChunkId, ObjectId, ShapeId, UpvalId, Value};

use super::Vm;
use super::prop_policy::creates_on_first_use;
use super::property_cold::closure_has_prototype;


/// One open upvalue cell pointing at a live register slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenUpvalue {
    pub upval: UpvalId,
    pub slot: u32,
}

fn slot_for_raw(vm: &Vm, raw: u32) -> Option<u32> {
}

}

fn read_cell_opt(vm: &Vm, upval: UpvalId) -> Option<Value> {
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        return Some(
            vm.regs
                .get(slot as usize)
                .copied()
                .unwrap_or(Value::UNDEFINED),
        );
    }
}

/// Reads upvalue `index` of frame `frame_index`.
pub(crate) fn read_upval(vm: &Vm, frame_index: usize, index: usize) -> Option<Value> {
    let upval = closure_upvalue(vm, frame_index, index)?;
    read_cell_opt(vm, upval)
}

/// Writes `value` into upvalue `index` of frame `frame_index`.
pub(crate) fn write_upval(vm: &mut Vm, frame_index: usize, index: usize, value: Value) -> bool {
    let Some(upval) = closure_upvalue(vm, frame_index, index) else {
        return false;
    };
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
        }
        return true;
    }
    write_closed(vm, raw, value)
}

/// Reads an upvalue cell through its open register slot or closed value.
pub(crate) fn read_cell(vm: &Vm, upval: UpvalId) -> Value {
    read_cell_opt(vm, upval).unwrap_or(Value::UNDEFINED)
}

/// Writes an upvalue cell, through its open register slot or closed value.
pub(crate) fn write_cell(vm: &mut Vm, upval: UpvalId, value: Value) -> bool {
    let raw = upval.raw();
    if let Some(slot) = slot_for_raw(vm, raw) {
        let Some(reg) = vm.regs.get_mut(slot as usize) else {
            return false;
        };
        *reg = value;
        return true;
    }
    write_closed(vm, raw, value)
}

fn write_closed(vm: &mut Vm, raw: u32, value: Value) -> bool {
    let Some(mut cell) = vm.heap.upvalues.get_raw_mut_same_bytes(raw) else {
        return false;
    };
    true
}

fn closure_upvalue(vm: &Vm, frame_index: usize, index: usize) -> Option<UpvalId> {
    let frame = vm.frames.get(frame_index)?;
}

/// Closes every open upvalue at or above register `down_to`.
pub(crate) fn close_upvalues(vm: &mut Vm, down_to: u32) {
        }
}

/// Closes open upvalues at or above `frame_base`, keeping their register offsets.
pub(crate) fn suspend_upvalues(vm: &mut Vm, frame_base: u32) -> Vec<(u16, UpvalId)> {
    let mut saved = Vec::new();
}

/// Copies closed upvalue values back into registers and re-opens them.
pub(crate) fn resume_upvalues(vm: &mut Vm, frame_base: u32, saved: &[(u16, UpvalId)]) {
    for &(offset, upval) in saved {
        let slot = frame_base.saturating_add(u32::from(offset));
        if let Some(reg) = vm.regs.get_mut(slot as usize) {
            *reg = value;
        }
        }
    vm: &mut Vm,
    frame_index: usize,
    reg_base: u32,
) -> Vec<UpvalId> {
    }
}

/// Records an anonymous closure's name on its shared chunk, so the closure needs no properties
/// until something reads `name` or `length`. A chunk already naming another function keeps the
/// general path, because a computed key can differ between evaluations.
pub(super) fn record_closure_name(vm: &mut Vm, id: ObjectId, name: Atom) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure
        || header.flags & CLOSURE_META_FLAG != 0
        || header.shape != ShapeId::EMPTY
        || name.is_invalid()
    {
        return false;
    }
    let Some(chunk) = closure_chunk(header) else {
        return false;
    };
    let Some(current) = vm.chunks.get(chunk).map(|entry| entry.property_name()) else {
        return false;
    };
    if current == name {
        return true;
    }
    if !current.is_invalid() {
        return false;
    }
    let Some(body) = vm
        .chunks
        .get_mut(chunk)
    else {
        return false;
    };
    if !body.property_name().is_invalid() {
        return false;
    }
    true
}

pub(crate) fn materialize_closure_meta(vm: &mut Vm, id: ObjectId) -> Result<(), JsError> {
    if materialize_named_closure(vm, id, None) {
        return Ok(());
    }
    crate::builtins::boxed_string::store_characters(vm, id)
    if !define_plain_property(vm, id, atom, value, flags)
        && let Ok(raw) = crate::builtins::reflect::ensure_dict(vm, id)
        && let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw)
) -> Result<ObjHeader, JsError> {
    if !creates_on_first_use(vm, header, atom) {
        return Ok(header);
    materialize_closure_meta(vm, id)?;
    Ok(vm.heap.header(id))
fn define_plain_property(
    vm: &mut Vm,
    id: ObjectId,
    value: Value,
) -> bool {
    let header = vm.heap.header(id);
    let next = vm.heap.shapes.transition(header.shape, atom, flags);
    if !next.is_dynamic() {
        return false;
    }
    let offset = vm
        .heap
        .shapes
        .shape(next)
        .map(|shape| shape.prop_count().saturating_sub(1))
        .unwrap_or(0);
    let mut updated = header;
    updated.shape = next;
    vm.heap.set_header(id, &updated);
    let _ = super::property::write_own_slot(vm, id, offset, value);
    true
}

fn hidden_proto(vm: &mut Vm, name: &str) -> Option<ObjectId> {
    let atom = vm.atoms.intern(name);
    vm.hidden_global(atom).and_then(Value::as_object)
}

    }
}
