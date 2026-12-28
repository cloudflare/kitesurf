// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runtime validation for hot raw-pointer accesses in checked and test builds.
//! Completely omitted from shipped builds via `cfg` so release codegen is unchanged.

use core::cell::Cell;

use crate::heap::{FLAG_INLINE_UPVALS, ObjectKind, UpvalListId};
use crate::value::{UpvalId, Value};

use super::Vm;
use super::frame::CallFrame;

/// Snapshot of the active VM's register buffer and frame window for nested runs.
/// Restoring keeps live register-buffer updates when returning within the same VM.
#[derive(Clone, Copy)]
pub(in crate::vm) struct SavedState {
    vm_addr: usize,
    regs_ptr: usize,
    regs_len: usize,
    frame_base: usize,
    frame_end: usize,
}

impl SavedState {
    const EMPTY: Self = Self {
        vm_addr: 0,
        regs_ptr: 0,
        regs_len: 0,
        frame_base: 0,
        frame_end: 0,
    };
}

thread_local! {
    static STATE: Cell<SavedState> = const { Cell::new(SavedState::EMPTY) };
    static PIN_REGS: Cell<usize> = const { Cell::new(0) };
    static PIN_LEN: Cell<usize> = const { Cell::new(0) };
}

#[inline(always)]
fn store(state: SavedState) {
    STATE.with(|cell| cell.set(state));
    let (pin_regs, pin_len) = if state.vm_addr == 0 || state.regs_ptr == 0 {
        (0, 0)
    } else {
        let end = state.frame_end.min(state.regs_len);
        (
            state
                .regs_ptr
                .wrapping_add(state.frame_base.wrapping_mul(size_of::<Value>())),
            end.saturating_sub(state.frame_base),
        )
    };
    PIN_REGS.with(|cell| cell.set(pin_regs));
    PIN_LEN.with(|cell| cell.set(pin_len));
}

/// Captures the active checked-build state before a nested run or callback driver.
/// Paired with `restore` so cross-realm reentrancy and unwinds leave no stale state.
#[inline(always)]
pub(in crate::vm) fn capture() -> SavedState {
    STATE.with(Cell::get)
}

/// Restores a captured frame snapshot after a nested run or callback driver exits.
/// Preserves register-buffer moves or truncations that happened on the same VM.
#[inline(always)]
pub(in crate::vm) fn restore(mut saved: SavedState) {
    let current = STATE.with(Cell::get);
    if saved.vm_addr != 0 && saved.vm_addr == current.vm_addr {
        saved.regs_ptr = current.regs_ptr;
        saved.regs_len = current.regs_len;
    }
    store(saved);
}

/// Records the active VM, its register buffer, and the running frame's bounds.
/// Keeps the precomputed `PIN_REGS` and `PIN_LEN` cells in sync for fast checks.
#[inline(always)]
pub(in crate::vm) fn set_active(vm: &Vm, frame: &CallFrame) {
    store(SavedState {
        vm_addr: core::ptr::from_ref(vm).addr(),
        regs_ptr: vm.regs.as_ptr().addr(),
        regs_len: vm.regs.len(),
        frame_base: frame.reg_base() as usize,
        frame_end: frame.reg_end() as usize,
    });
}

/// Validates a `Resume::at_code` frame against its resident chunk and updates state.
/// Catches stale cached chunk or code pointers before the frame executes a word.
#[inline(always)]
pub(in crate::vm) fn set_active_code(vm: &Vm, frame: &CallFrame, code: usize) {
    let valid = vm.frames.last().is_some_and(|top| {
        top.chunk() == frame.chunk()
            && top.reg_base() == frame.reg_base()
            && top.reg_end() == frame.reg_end()
            && top.body() == frame.body()
            && vm
                .chunks
                .get(frame.chunk())
                .and_then(|c| c.as_resident())
                .is_some_and(|body| {
                    core::ptr::from_ref(body).addr() == frame.body()
                        && body.code.as_ptr().addr() == code
                })
    });
    assert!(
        valid,
        "stale or mismatched chunk/code in Resume::at_code: body={:#x}, code={code:#x}",
        frame.body(),
    );
    set_active(vm, frame);
}

/// Refreshes checked state from the live top frame after a parked-generator switch.
/// Uses live VM tables rather than cached pins so stale parked pointers are caught.
#[inline(always)]
pub(in crate::vm) fn sync_active_top(vm: &Vm) {
    let frame = vm
        .frames
        .last()
        .expect("active top frame for parked switch");
    set_active(vm, frame);
}

/// Verifies `PackedResume::same_frame` targets the active frame and refreshes state.
/// Ensures `caller_base` and `resume_pc` stay inside the resident frame and code.
#[inline(always)]
pub(in crate::vm) fn check_same_frame(vm: &Vm, caller_base: usize, resume_pc: u32) {
    let frame = vm
        .frames
        .last()
        .expect("active top frame for PackedResume::same_frame");
    let valid = frame.reg_base() as usize == caller_base
        && vm
            .chunks
            .get(frame.chunk())
            .and_then(|c| c.as_resident())
            .is_some_and(|body| {
                body.code.as_ptr().addr() == super::slot::active_code()
                    && (resume_pc as usize) < body.code.len()
            });
    assert!(
        valid,
        "stale or out-of-bounds PackedResume::same_frame: base={caller_base}, pc={resume_pc}",
    );
    set_active(vm, frame);
}

/// Updates the tracked register buffer after `vm.regs` grows or truncates.
/// Ignores mutations on inactive VMs so cross-realm GC never clobbers the caller.
#[inline(always)]
pub(in crate::vm) fn note_regs_change(vm: &Vm) {
    let mut state = STATE.with(Cell::get);
    if state.vm_addr == core::ptr::from_ref(vm).addr() {
        state.regs_ptr = vm.regs.as_ptr().addr();
        state.regs_len = vm.regs.len();
        store(state);
    }
}

/// Updates the tracked frame end after `claim_registers` extends the top frame.
/// Keeps the active VM's register bounds aligned with `frame.reg_end()`.
#[inline(always)]
pub(in crate::vm) fn note_frame_reg_end(vm: &Vm) {
    let mut state = STATE.with(Cell::get);
    if state.vm_addr == core::ptr::from_ref(vm).addr() {
        state.regs_ptr = vm.regs.as_ptr().addr();
        state.regs_len = vm.regs.len();
        state.frame_end = vm.frames.last().map_or(0, |frame| frame.reg_end() as usize);
        store(state);
    }
}

/// Verifies `regs` still points to the active frame's base and `index` is in range.
/// Catches stale pointers after `vm.regs` grows or truncates and out-of-frame indices.
#[inline(always)]
pub(in crate::vm) fn check_reg(regs: *mut Value, index: usize) {
    let expected = PIN_REGS.with(Cell::get);
    let len = PIN_LEN.with(Cell::get);
    assert!(
        expected != 0 && regs.addr() == expected && index < len,
        "stale or out-of-bounds register pointer: regs={:#x}, expected={expected:#x}, \
         index={index}, len={len}",
        regs.addr(),
    );
}

/// Verifies `ACTIVE_BODY` still points to the top frame's live resident `ChunkBody`.
/// Catches evicted, moved, zero, or cross-VM chunk body pointers before dereference.
#[inline(always)]
pub(in crate::vm) fn check_active_body(vm: &Vm, addr: usize) {
    let valid = vm.frames.last().is_some_and(|frame| {
        addr != 0
            && frame.body() == addr
            && vm
                .chunks
                .get(frame.chunk())
                .and_then(|c| c.as_resident())
                .is_some_and(|body| core::ptr::from_ref(body).addr() == addr)
    });
    assert!(
        valid,
        "stale or mismatched active chunk body pointer: body={addr:#x}",
    );
}

/// Verifies `upvals` still points to the top frame's closure's live upvalue slice.
/// Catches freed, trimmed, cross-frame, or out-of-bounds captured-variable accesses.
#[inline(always)]
pub(in crate::vm) fn check_active_upval(vm: &Vm, upvals: *const UpvalId, index: usize) {
    let addr = upvals.addr();
    let len = super::slot::active_upvals_len();
    let valid = vm.frames.last().is_some_and(|frame| {
        if addr == 0 || frame.upvals() != addr || frame.upvals_len() != len {
            return false;
        }
        let header = vm.heap.header(frame.closure());
        if header.kind != ObjectKind::Closure {
            return false;
        }
        let raw = header.payload as u32;
        let list_id = if header.flags & FLAG_INLINE_UPVALS != 0 {
            UpvalListId::from_raw(raw)
        } else {
            vm.heap
                .closures
                .get_raw(raw)
                .map(|closure| closure.upvalues)
        };
        let Some(list_id) = list_id else {
            return false;
        };
        let slice = vm.heap.upval_lists.slice(list_id);
        slice.as_ptr().addr() == addr && slice.len() == len as usize && index < slice.len()
    });
    assert!(
        valid,
        "stale or out-of-bounds upvalue pointer: upvals={addr:#x}, index={index}, len={len}",
    );
}

#[cfg(test)]
#[path = "raw_check_tests.rs"]
mod tests;
