// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 32-bit constant loads and register-sourced regular expressions.

use crate::error::{ErrorKind, JsError};
use crate::builtins::regexp_cache::{alloc_regexp, parse_regexp_flags_from_heap};
use crate::heap::{LITERALS, RegExpData};
use crate::value::{ObjectId, Value};

use super::Vm;

fn internal(message: &'static str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

fn set_reg(vm: &mut Vm, base: usize, reg: u8, value: Value) {
    if let Some(slot) = vm.regs.get_mut(base + usize::from(reg)) {
        *slot = value;
    }
}

fn read_reg(vm: &Vm, base: usize, reg: u8) -> Value {
    vm.regs
        .get(base + usize::from(reg))
        .copied()
        .unwrap_or(Value::UNDEFINED)
}

pub(super) fn load_const(vm: &mut Vm, base: usize, arg0: u16, payload: u32) -> Result<(), JsError> {
    let reg = u8::try_from(arg0).map_err(|_| internal("wide const register out of range"))?;
    let chunk = vm
        .frames
        .last()
        .map(|frame| frame.chunk)
        .ok_or_else(|| internal("missing frame"))?;
    let body = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .ok_or_else(|| internal("chunk is not resident"))?;
    let value = body
        .consts
        .get(payload as usize)
        .copied()
        .ok_or_else(|| internal("const index out of range"))?;
    set_reg(vm, base, reg, value);
    Ok(())
}

pub(super) fn new_regexp_from_values(
    vm: &mut Vm,
    pattern: Value,
    flags: Value,
) -> Result<ObjectId, JsError> {
    let (Some(source), Some(flag_id)) = (pattern.as_string(), flags.as_string()) else {
        return Err(JsError::new(ErrorKind::TypeError, "invalid RegExp"));
    };
    let place = source.0 as usize % LITERALS;
    let known = vm.heap.regexp_lookups.literals[place]
        .filter(|known| known.source == source && known.flags == flag_id);
    let data = match known {
        Some(data) => data,
        None => {
            let bits = parse_regexp_flags_from_heap(&vm.heap, flag_id)?;
            let data = RegExpData::new(source, flag_id, bits.0);
            vm.heap.regexp_lookups.literals[place] = Some(data);
            data
        }
    };
    Ok(alloc_regexp(vm, data, vm.intrinsics.regexp_proto))
}

pub(super) fn new_regexp_regs(
    vm: &mut Vm,
    base: usize,
    arg0: u16,
    payload: u32,
) -> Result<(), JsError> {
    let dst = arg0 as u8;
    let pattern = read_reg(vm, base, (arg0 >> 8) as u8);
    let flags = read_reg(vm, base, payload as u8);
    let id = new_regexp_from_values(vm, pattern, flags)?;
    set_reg(vm, base, dst, Value::from_object(id));
    Ok(())
}
