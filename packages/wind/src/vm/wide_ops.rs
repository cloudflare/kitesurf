// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! 32-bit constant loads and register-sourced regular expressions.

use crate::builtins::regexp_cache::alloc_regexp;
use crate::compiler::bytecode::{REGEXP_REPLACE_LIT, REGEXP_SEARCH_LIT, REGEXP_TEST_LIT};
use crate::error::{ErrorKind, JsError};
use crate::heap::CompiledHandle;
use crate::host::HostHooks;
use crate::value::{ChunkId, Value};

use super::{ExtOutcome, Vm};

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
        .map(|frame| frame.chunk())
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
    let Some(source) = pattern.as_string() else {
        return Err(JsError::new(ErrorKind::TypeError, "invalid RegExp"));
    };
    let flags_bits = payload as u16;
    let id = alloc_regexp(
        vm,
        source,
        flags_bits,
        CompiledHandle::default(),
        vm.intrinsics.regexp_proto,
    );
    set_reg(vm, base, dst, Value::from_object(id));
    Ok(())
}

pub(super) fn new_regexp_cold(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    chunk: ChunkId,
    base: usize,
    arg0: u16,
    payload: u32,
    instr_pc: u32,
) -> Result<ExtOutcome, JsError> {
    let dst = arg0 as u8;
    let mode = (arg0 >> 8) as u8;
    let (source, flags_bits) = {
        let body = vm.chunk_body(chunk)?;
        let source = body
            .consts
            .get((payload & 0xFFFF) as usize)
            .and_then(|value| value.as_string())
            .ok_or_else(|| internal("invalid RegExp source"))?;
        (source, (payload >> 16) as u16)
    };
    if mode == REGEXP_REPLACE_LIT {
        let callee = read_reg(vm, base, dst);
        let recv = read_reg(vm, base, dst + 1);
        let repl = read_reg(vm, base, dst + 3);
        if let Some(input) = recv.as_string()
            && !repl.is_string()
            && crate::vm::call::is_string_replace(vm, callee)
            && let Some(result) = crate::builtins::regexp::replace_fn_literal_direct(
                vm, host, source, flags_bits, input, repl,
            )
        {
            set_reg(vm, base, dst, result?);
            return Ok(ExtOutcome::Continue);
        }
    }
    let id = alloc_regexp(
        vm,
        source,
        flags_bits,
        CompiledHandle::default(),
        vm.intrinsics.regexp_proto,
    );
    let rx = Value::from_object(id);
    match mode {
        0 => {
            set_reg(vm, base, dst, rx);
            Ok(ExtOutcome::Continue)
        }
        REGEXP_REPLACE_LIT => {
            set_reg(vm, base, dst + 2, rx);
            Ok(super::ext::dispatch_window(
                vm, host, base, dst, 2, false, instr_pc,
            ))
        }
        REGEXP_TEST_LIT => {
            set_reg(vm, base, dst + 1, rx);
            let atom = vm.atoms.intern("test");
            let callee = vm.with_root(rx, |vm| super::get_property(vm, host, rx, atom))?;
            set_reg(vm, base, dst, callee);
            Ok(super::ext::dispatch_window(
                vm, host, base, dst, 1, false, instr_pc,
            ))
        }
        REGEXP_SEARCH_LIT => {
            set_reg(vm, base, dst + 2, rx);
            Ok(super::ext::dispatch_window(
                vm, host, base, dst, 1, false, instr_pc,
            ))
        }
        _ => Err(internal("invalid NewRegExp mode")),
    }
}
