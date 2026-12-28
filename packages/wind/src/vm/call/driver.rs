// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared skeleton of the in-loop callback drivers: active-state sync, the unwind guard's
//! frame popping, and the loop that runs a built-in's frames and drains their completions.

use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::frame::FRAME_IS_ROUND;
use crate::vm::{RunStep, Vm, VmRunGuard};

use super::super::pop_frame_for_unwind;
use super::super::start::rewind_known;
use super::Direct;

/// Protects all calls of a loop the way `call_value` protects a single one: a panic leaves no
/// frame behind, and the calls count as one more level of native recursion.
struct LoopGuard<'a> {
    run: VmRunGuard<'a>,
    entered: bool,
    root_base: Option<usize>,
}

impl Drop for LoopGuard<'_> {
    fn drop(&mut self) {
        if let Some(base) = self.root_base {
            self.run.vm.exit_roots(base);
        }
        if self.entered {
            self.run.vm.leave_stack_guard(1);
        }
    }
}

/// Which built-in's active state a driver keeps in sync with the top frame.
#[derive(Clone, Copy)]
pub(super) enum ActiveKind {
    Sort,
    Replace,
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
    let regs = vm.regs.as_mut_ptr();
    let _ = crate::vm::dispatch_cold::Resume::at_regs(vm, regs, &frame);
}

/// The static active-frame cells a driver replaces while it runs.
/// Its only content is the body, code, upvalues, and length the loop reads.
#[cfg(not(any(test, debug_assertions)))]
pub(super) type ActiveFrame = (usize, usize, usize, u32);

/// Captures the static active-frame cells before a driver runs.
/// The driver restores them when its nested callback loop exits.
#[cfg(not(any(test, debug_assertions)))]
pub(super) fn capture_active_frame() -> ActiveFrame {
    (
        crate::vm::slot::active_body(),
        crate::vm::slot::active_code(),
        crate::vm::slot::active_upvals(),
        crate::vm::slot::active_upvals_len(),
    )
}

/// Restores the static active-frame cells a driver captured.
/// Runs on every driver exit path, including unwinds.
#[cfg(not(any(test, debug_assertions)))]
pub(super) fn restore_active_frame(active: ActiveFrame) {
    let (body, code, upvals, upvals_len) = active;
    crate::vm::slot::set_active_frame(body, code, upvals, upvals_len);
}

/// The static active-frame cells and checked-build snapshot a driver replaces.
/// Checked builds restore both so nested runs keep their own pointer state.
#[cfg(any(test, debug_assertions))]
pub(super) type ActiveFrame = ((usize, usize, usize, u32), crate::vm::raw_check::SavedState);

/// Captures the static active-frame cells before a driver runs.
/// Also snapshots the checked-build state paired with the cells.
#[cfg(any(test, debug_assertions))]
pub(super) fn capture_active_frame() -> ActiveFrame {
    (
        (
            crate::vm::slot::active_body(),
            crate::vm::slot::active_code(),
            crate::vm::slot::active_upvals(),
            crate::vm::slot::active_upvals_len(),
        ),
        crate::vm::raw_check::capture(),
    )
}

/// Restores the static active-frame cells a driver captured.
/// Also restores the checked-build state paired with the cells.
#[cfg(any(test, debug_assertions))]
pub(super) fn restore_active_frame(active: ActiveFrame) {
    let ((body, code, upvals, upvals_len), checked) = active;
    crate::vm::slot::set_active_frame(body, code, upvals, upvals_len);
    crate::vm::raw_check::restore(checked);
}

/// Runs `body` under the loop guard: the unwind guard covers every frame the body pushes, and
/// the root frame and stack-guard entry are released on every exit path.
#[inline(always)]
pub(super) fn guarded_loop<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    entered: bool,
    root_base: Option<usize>,
    body: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, usize) -> Result<T, JsError>,
) -> Result<T, JsError> {
    let callers = vm.frames.len();
    let mut guard = LoopGuard {
        run: VmRunGuard::new(vm, callers),
        entered,
        root_base,
    };
    let result = body(guard.run.vm, host, callers);
    guard.run.armed = false;
    drop(guard);
    result
}

type DirectRun<'a> =
    dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, &Direct, usize) -> Result<Value, JsError> + 'a;
type ReturnHook<'a> =
    dyn FnMut(&mut Vm, &mut dyn HostHooks<Vm>, Value) -> Result<bool, JsError> + 'a;

/// Runs a built-in's driver for a plain unbound function inside the current loop. Returns
/// `Ok(None)` when the function needs the general `with_callback_dyn` path instead.
#[inline(never)]
pub(super) fn with_direct_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    extra_roots: &[Value],
    run: &mut DirectRun<'_>,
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
        guarded_loop(vm, host, true, Some(base_roots), |vm, host, callers| {
            run(vm, host, &direct, callers)
        })
        .map(Some)
    })
}

/// Starts the next round of a driver: rewinds the live round frame when the callback returned
/// normally, otherwise pushes a fresh round frame, and syncs the active state to that frame.
/// Returns the frame base, where the driver seeds the round's registers.
pub(super) fn next_round(
    vm: &mut Vm,
    direct: &Direct,
    callers: usize,
    args: &[Value],
    kind: ActiveKind,
    sync_active: bool,
) -> Result<usize, JsError> {
    if vm.frames.len() > callers {
        rewind_known(vm, args.len(), usize::from(direct.params));
        if sync_active {
            sync_active_frame(vm);
        }
        return Ok(vm.top_reg_base());
    }
    direct.push(vm, args, FRAME_IS_ROUND)?;
    sync_frame(vm, kind);
    if sync_active {
        sync_active_frame(vm);
    }
    Ok(vm.top_reg_base())
}

/// Advances the round count, yields at a safe point and charges one unit of round work.
#[inline(always)]
pub(super) fn step_round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    charge: bool,
) -> Result<(), JsError> {
    vm.safe_point(host);
    vm.tier_up.rounds = vm.tier_up.rounds.wrapping_add(1);
    if charge {
        vm.charge_work(crate::vm::NATIVE_WORK_PER_STEP)?;
    }
    Ok(())
}

#[inline(never)]
pub(super) fn run_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    roots: usize,
    on_return: &mut ReturnHook<'_>,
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
