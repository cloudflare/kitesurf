// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::heap::ObjectKind;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;
use crate::vm::exception;
use crate::vm::packed::Packed;

use super::{Native, Shortcut};

#[cold]
#[inline(never)]
pub(crate) fn raise_regexp_error(vm: &mut Vm, pcs: u64, error: crate::error::JsError) -> u64 {
    let instr_pc = pcs as u32;
    let resume_pc = (pcs >> 32) as u32;
    super::super::store_pc(vm, resume_pc);
    Packed::from(exception::raise_error(vm, instr_pc, error)).to_bits()
}

/// The magic of a stateless native getter that reads only its receiver's header or payload.
#[inline]
pub(crate) fn native_getter_magic(vm: &Vm, callee: ObjectId) -> Option<u16> {
    match Native::find(vm, callee).map(|native| native.shortcut) {
        Some(Shortcut::DV_BYTE_LENGTH) => Some(crate::vm::ic::NATIVE_DV_BYTE_LENGTH),
        Some(Shortcut::AB_BYTE_LENGTH) => Some(crate::vm::ic::NATIVE_AB_BYTE_LENGTH),
        Some(Shortcut::MAP_SIZE) => Some(crate::vm::ic::NATIVE_MAP_SIZE),
        Some(Shortcut::SET_SIZE) => Some(crate::vm::ic::NATIVE_SET_SIZE),
        _ => None,
    }
}

/// Runs a cached stateless native getter by the magic recorded with it.
#[inline(never)]
pub(crate) fn run_fast_getter(vm: &Vm, magic: u16, id: ObjectId) -> Value {
    match magic {
        crate::vm::ic::NATIVE_DV_BYTE_LENGTH => super::data_view::dv_byte_length_id(vm, id),
        crate::vm::ic::NATIVE_AB_BYTE_LENGTH => super::data_view::ab_byte_length_id(vm, id),
        crate::vm::ic::NATIVE_MAP_SIZE => map_size_id(vm, id),
        crate::vm::ic::NATIVE_SET_SIZE => set_size_id(vm, id),
        _ => Value::EMPTY,
    }
}

#[inline]
fn map_size_id(vm: &Vm, id: ObjectId) -> Value {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Map {
        return Value::EMPTY;
    }
    if payload == 0 {
        return Value::ZERO;
    }
    let Some(table) = vm.heap.maps.get_raw(payload) else {
        return Value::EMPTY;
    };
    Value::from_u32(table.len() as u32)
}

#[inline]
fn set_size_id(vm: &Vm, id: ObjectId) -> Value {
    let (kind, payload) = vm.heap.kind_payload_of(id);
    if kind != ObjectKind::Set {
        return Value::EMPTY;
    }
    if payload == 0 {
        return Value::ZERO;
    }
    let Some(table) = vm.heap.sets.get_raw(payload) else {
        return Value::EMPTY;
    };
    Value::from_u32(table.len() as u32)
}
