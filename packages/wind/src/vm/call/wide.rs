// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Callee window placement when the caller owns wide locals above slot 256.

use super::caller_top;
use super::super::Vm;
use crate::compiler::bytecode::WIDE_SLOT_BASE;
use crate::value::Value;

/// True when the active caller frame owns wide locals past the fast window.
pub(super) fn caller_is_wide(vm: &Vm) -> bool {
    let Some(caller) = vm.frames.last() else {
        return false;
    };
    caller_top(vm, *caller).saturating_sub(caller.reg_base as usize) > usize::from(WIDE_SLOT_BASE)
}

/// Returns the caller top when wide locals must stay below the callee frame.
fn wide_caller_top(vm: &Vm, caller_base: usize) -> Option<usize> {
    let caller = vm.frames.last()?;
    let top = caller_top(vm, *caller);
    (top.saturating_sub(caller_base) > usize::from(WIDE_SLOT_BASE)).then_some(top)
}

/// Picks the callee base and moves the call window above wide caller locals.
pub(super) fn place_call_window(
    vm: &mut Vm,
    caller_base: usize,
    window_base: usize,
    argc: u8,
    max_regs: usize,
) -> usize {
    let Some(new_base) = wide_caller_top(vm, caller_base) else {
        grow_regs(vm, window_base + max_regs);
        return window_base;
    };
    let slots = 1 + usize::from(argc);
    grow_regs(vm, new_base + max_regs.max(slots));
    for offset in 0..slots {
        let value = vm
            .regs
            .get(window_base + offset)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        if let Some(slot) = vm.regs.get_mut(new_base + offset) {
            *slot = value;
        }
    }
    new_base
}

fn grow_regs(vm: &mut Vm, length: usize) {
    if vm.regs.len() < length {
        vm.regs.resize(length, Value::UNDEFINED);
    }
}
