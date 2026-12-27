// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared skeleton of the in-loop callback drivers: active-state sync, the unwind guard's
//! frame popping, and the loop that runs a built-in's frames and drains their completions.

use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::{RunStep, Vm, VmRunGuard};

use super::super::pop_frame_for_unwind;
use super::{Direct, LoopGuard};

/// Which built-in's active state a driver keeps in sync with the top frame.
#[derive(Clone, Copy)]
pub(super) enum ActiveKind {
    Sort,
    Replace,
    Revive,
}

/// Pops the frames left by a driver's calls, down to those that were there before it.
#[cold]
#[inline(never)]
pub(super) fn pop_frames(vm: &mut Vm, callers: usize) {
    while vm.frames.len() > callers {
        pop_frame_for_unwind(vm);
    }
}

/// Points a built-in's active state at the top frame.
#[inline(never)]
pub(super) fn sync_frame(vm: &mut Vm, kind: ActiveKind) {
    let reg_base = vm.top_reg_base();
    let frame_depth = vm.frames.len();
    match kind {
        ActiveKind::Sort => {
            if let Some(sort) = vm.active_sort.as_deref_mut() {
                sort.reg_base = reg_base;
                sort.frame_depth = frame_depth;
            }
        }
        ActiveKind::Replace => {
            if let Some(rep) = vm.active_replace.as_deref_mut() {
                rep.reg_base = reg_base;
                rep.frame_depth = frame_depth;
            }
        }
        ActiveKind::Revive => {
            if let Some(rev) = vm.active_revive.as_deref_mut() {
                rev.reg_base = reg_base;
                rev.frame_depth = frame_depth;
            }
        }
    }
}

/// Refreshes the static active-frame cells from the current top frame.
/// Keeps nested loops and accessor calls reading the frame they are running.
#[inline(always)]
pub(super) fn sync_active_frame(vm: &mut Vm) {
    let Some(frame) = vm.frames.last().copied() else {
        return;
    };
    if frame.body() == 0 {
        return;
    }
    let _ = crate::vm::dispatch_cold::Resume::at_regs(vm.regs.as_mut_ptr(), &frame);
}

/// The static active-frame cells a driver replaces while it runs.
pub(super) type ActiveFrame = (usize, usize, usize, u32);

/// Captures the static active-frame cells before a driver runs.
pub(super) fn capture_active_frame() -> ActiveFrame {
    (
        crate::vm::slot::active_body(),
        crate::vm::slot::active_code(),
        crate::vm::slot::active_upvals(),
        crate::vm::slot::active_upvals_len(),
    )
}

/// Restores the static active-frame cells a driver captured.
pub(super) fn restore_active_frame(active: ActiveFrame) {
    let (body, code, upvals, upvals_len) = active;
    crate::vm::slot::set_active_frame(body, code, upvals, upvals_len);
}

/// Runs the current loop for a driver, truncating temporary roots and draining the pending
/// completion of each returned frame. `on_return` handles a returned value and reports whether
/// the driver is done.
/// Runs a built-in's driver for a plain unbound function inside the current loop. Returns
/// `Ok(None)` when the function needs the general `with_callback_dyn` path instead.
#[inline(never)]
pub(super) fn with_direct_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    extra_roots: &[Value],
    run: &mut dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, &Direct, usize) -> Result<Value, JsError>,
) -> Result<Option<Value>, JsError> {
    crate::vm::slot::with_slot(vm, |vm| {
        vm.clear_pending_thrown();
        let Some(direct) =
            Direct::new(vm, callee, Value::UNDEFINED).filter(|direct| direct.bound.is_empty())
        else {
            return Ok(None);
        };
        if !vm.enter_stack_guard(1) {
            return Ok(None);
        }
        let base_roots = vm.enter_roots();
        vm.root_temp(callee);
        vm.root_temp(direct.this);
        for value in extra_roots {
            vm.root_temp(*value);
        }
        let callers = vm.frames.len();
        let mut loop_guard = LoopGuard {
            run: VmRunGuard::new(vm, callers),
            entered: true,
            root_base: Some(base_roots),
        };
        let result = run(loop_guard.run.vm, host, &direct, callers);
        loop_guard.run.armed = false;
        drop(loop_guard);
        result.map(Some)
    })
}

#[inline(never)]
pub(super) fn run_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    roots: usize,
    on_return: &mut dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, Value) -> Result<bool, JsError>,
) -> Result<(), JsError> {
    loop {
        let step = vm.run_bytecode(host);
        vm.heap.roots.truncate(roots);
        let RunStep::Return(value) = step else {
            continue;
        };
        if vm.pending_error.is_some() || vm.pending_throw.is_some() {
            return Err(vm.take_failure(host));
        }
        if vm.pending_thrown_error.is_some() {
            vm.clear_pending_thrown();
        }
        if on_return(vm, host, value)? {
            return Ok(());
        }
    }
}
