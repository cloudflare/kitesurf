// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::date::cache as date_cache;
use crate::builtins::date_math;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};
use crate::vm::Vm;
use crate::vm::exception;
use crate::vm::packed::Packed;

use super::{Native, Shortcut, number};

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

#[inline]
pub(super) fn date_time(vm: &Vm, this: Value) -> Option<f64> {
    let id = this.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Date).then(|| f64::from_bits(header.payload))
}

#[cold]
#[inline(never)]
pub(super) fn date_set_time(vm: &mut Vm, this: Value, time: Value) -> Value {
    let Some(id) = this.as_object() else {
        return Value::EMPTY;
    };
    if vm.heap.kind_of(id) != ObjectKind::Date {
        return Value::EMPTY;
    }
    let Some(time) = time.as_f64() else {
        return Value::EMPTY;
    };
    let clipped = date_math::time_clip(time);
    let mut header = vm.heap.header(id);
    header.payload = clipped.to_bits();
    vm.heap.set_header(id, &header);
    number(clipped)
}

#[inline(never)]
pub(super) fn date_part(vm: &Vm, host: &dyn HostHooks<Vm>, field: u8, this: Value) -> Value {
    let Some(t) = date_time(vm, this) else {
        return Value::EMPTY;
    };
    if !t.is_finite() {
        return Value::from_f64(f64::NAN);
    }
    let local = t + f64::from(host.local_tz_offset_ms(t));
    if !local.is_finite() {
        return Value::from_f64(f64::NAN);
    }
    let parts = date_cache::parts(local as i64);
    let value = match field {
        0 => parts.year,
        1 => i32::from(parts.month),
        2 => i32::from(parts.date),
        3 => i32::from(parts.week_day),
        4 => i32::from(parts.hours),
        5 => i32::from(parts.minutes),
        6 => i32::from(parts.seconds),
        _ => i32::from(parts.millis),
    };
    Value::from_i32(value)
}
