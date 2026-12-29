// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 32-bit constant loads and register-sourced regular expressions.

use crate::error::{ErrorKind, JsError};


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
        .ok_or_else(|| internal("missing frame"))?;
    let value = {
        let body = vm.chunk_body(chunk)?;
        body.consts
            .get(payload as usize)
            .copied()
            .ok_or_else(|| internal("const index out of range"))?
    };
    set_reg(vm, base, reg, value);
    Ok(())
}

pub(super) fn new_regexp_regs(
    vm: &mut Vm,
    base: usize,
    arg0: u16,
    payload: u32,
) -> Result<(), JsError> {
    let dst = arg0 as u8;
    let pattern = read_reg(vm, base, (arg0 >> 8) as u8);
    set_reg(vm, base, dst, Value::from_object(id));
    Ok(())
}
            Ok(super::ext::dispatch_window(
            Ok(super::ext::dispatch_window(
