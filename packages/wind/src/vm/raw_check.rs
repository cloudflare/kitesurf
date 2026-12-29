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
    frame_depth: usize,
    code_ptr: usize,
    code_len: usize,
}

impl SavedState {
    pub(in crate::vm) const EMPTY: Self = Self {
        vm_addr: 0,
        regs_ptr: 0,
        regs_len: 0,
        frame_base: 0,
        frame_end: 0,
        frame_depth: 0,
        code_ptr: 0,
        code_len: 0,
    };
}

crate::platform::wind_local! {
    static STATE: Cell<SavedState> = const { Cell::new(SavedState::EMPTY) };
    static PIN_REGS: Cell<usize> = const { Cell::new(0) };
    static PIN_LEN: Cell<usize> = const { Cell::new(0) };
    static CODE_PTR: Cell<usize> = const { Cell::new(0) };
    static CODE_LEN: Cell<usize> = const { Cell::new(0) };
}

fn store(state: SavedState) {
    STATE.with(|cell| cell.set(state));
    let (pin_regs, pin_len, code_ptr, code_len) = if state.vm_addr == 0 || state.regs_ptr == 0 {
        (0, 0, 0, 0)
    } else {
        let end = state.frame_end.min(state.regs_len);
        (
            state
                .regs_ptr
                .wrapping_add(state.frame_base.wrapping_mul(size_of::<Value>())),
            end.saturating_sub(state.frame_base),
            state.code_ptr,
            state.code_len,
        )
    };
    PIN_REGS.with(|cell| cell.set(pin_regs));
    PIN_LEN.with(|cell| cell.set(pin_len));
    CODE_PTR.with(|cell| cell.set(code_ptr));
    CODE_LEN.with(|cell| cell.set(code_len));
}

/// Captures the active checked-build state before a nested run or callback driver.
/// Paired with `restore` so cross-realm reentrancy and unwinds leave no stale state.
#[inline(never)]
pub(in crate::vm) fn capture() -> SavedState {
    STATE.with(Cell::get)
}

/// Restores a captured frame snapshot after a nested run or callback driver exits.
/// Preserves register-buffer moves or truncations that happened on the same VM.
#[inline(never)]
pub(in crate::vm) fn restore(mut saved: SavedState) {
    let current = STATE.with(Cell::get);
    if saved.vm_addr != 0 && saved.vm_addr == current.vm_addr {
        saved.regs_ptr = current.regs_ptr;
        saved.regs_len = current.regs_len;
    }
    store(saved);
}

/// Restores a captured snapshot verbatim, including its saved register buffer pointer.
/// Used when a VM's register vector is swapped aside and restored intact across suspension.
#[inline(never)]
pub(in crate::vm) fn restore_exact(saved: SavedState) {
    store(saved);
}

/// Stores the active VM, frame, and resident code bounds in the checked state.
/// Keeps the precomputed register and code cells in sync for fast checks.
fn set_active_with_code(vm: &Vm, frame: &CallFrame, code_ptr: usize, code_len: usize) {
    store(SavedState {
        vm_addr: core::ptr::from_ref(vm).addr(),
        regs_ptr: vm.regs.as_ptr().addr(),
        regs_len: vm.regs.len(),
        frame_base: frame.reg_base() as usize,
        frame_end: frame.reg_end() as usize,
        frame_depth: vm.frames.len(),
        code_ptr,
        code_len,
    });
}

/// Records the active VM, its register buffer, and the running frame's bounds.
/// Keeps the precomputed `PIN_REGS` and `PIN_LEN` cells in sync for fast checks.
#[inline(never)]
pub(in crate::vm) fn set_active(vm: &Vm, frame: &CallFrame) {
    let (code_ptr, code_len) = vm
        .chunks
        .get(frame.chunk())
        .and_then(|c| c.as_resident())
        .map_or((0, 0), |body| (body.code.as_ptr().addr(), body.code.len()));
    set_active_with_code(vm, frame, code_ptr, code_len);
}

/// Validates a `Resume::at_code` frame against its resident chunk and updates state.
/// Catches stale cached chunk or code pointers before the frame executes a word.
#[inline(never)]
pub(in crate::vm) fn set_active_code(vm: &Vm, frame: &CallFrame, code: usize) {
    let code_len = vm
        .chunks
        .get(frame.chunk())
        .and_then(|c| c.as_resident())
        .filter(|body| {
            core::ptr::from_ref(*body).addr() == frame.body() && body.code.as_ptr().addr() == code
        })
        .map(|body| body.code.len());
    let valid = vm.frames.last().is_some_and(|top| {
        top.chunk() == frame.chunk()
            && top.reg_base() == frame.reg_base()
            && top.reg_end() == frame.reg_end()
            && top.body() == frame.body()
    }) && code_len.is_some();
    assert!(
        valid,
        "stale or mismatched chunk/code in Resume::at_code: body={:#x}, code={code:#x}",
        frame.body(),
    );
    set_active_with_code(vm, frame, code, code_len.unwrap_or(0));
}

/// Refreshes checked state from the live top frame after a parked-generator switch.
/// Uses live VM tables rather than cached pins so stale parked pointers are caught.
#[inline(never)]
pub(in crate::vm) fn sync_active_top(vm: &Vm) {
    let frame = vm
        .frames
        .last()
        .expect("active top frame for parked switch");
    set_active(vm, frame);
}

/// Verifies `PackedResume::same_frame` targets the active frame and refreshes state.
/// Ensures `caller_base` and `resume_pc` stay inside the resident frame and code.
#[inline(never)]
pub(in crate::vm) fn check_same_frame(vm: &Vm, caller_base: usize, resume_pc: u32) {
    let frame = vm
        .frames
        .last()
        .expect("active top frame for PackedResume::same_frame");
    let body = vm.chunks.get(frame.chunk()).and_then(|c| c.as_resident());
    let (code_ptr, code_len) =
        body.map_or((0, 0), |body| (body.code.as_ptr().addr(), body.code.len()));
    let valid = frame.reg_base() as usize == caller_base
        && body.is_some_and(|body| {
            body.code.as_ptr().addr() == super::slot::active_code()
                && (resume_pc as usize) < body.code.len()
        });
    assert!(
        valid,
        "stale or out-of-bounds PackedResume::same_frame: base={caller_base}, pc={resume_pc}",
    );
    set_active_with_code(vm, frame, code_ptr, code_len);
}

/// Updates the tracked register buffer after `vm.regs` grows or truncates.
/// Ignores mutations on inactive VMs so cross-realm GC never clobbers the caller.
#[inline(never)]
pub(in crate::vm) fn note_regs_change(vm: &Vm) {
    let mut state = STATE.with(Cell::get);
    if state.vm_addr == core::ptr::from_ref(vm).addr() {
        state.regs_ptr = vm.regs.as_ptr().addr();
        state.regs_len = vm.regs.len();
        store(state);
    }
}

/// Updates the tracked frame end after `claim_registers` extends the top frame.
/// Ignores newly pushed frames that have not entered `run_bytecode` yet.
#[inline(never)]
pub(in crate::vm) fn note_frame_reg_end(vm: &Vm) {
    let mut state = STATE.with(Cell::get);
    if state.vm_addr == core::ptr::from_ref(vm).addr() {
        state.regs_ptr = vm.regs.as_ptr().addr();
        state.regs_len = vm.regs.len();
        if vm.frames.len() == state.frame_depth
            && let Some(frame) = vm.frames.last()
        {
            state.frame_end = frame.reg_end() as usize;
        }
        store(state);
    }
}

/// Verifies `regs` still points to the active frame's base and `index` is in range.
/// Catches stale pointers after `vm.regs` grows or truncates and out-of-frame indices.
#[inline(never)]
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
#[inline(never)]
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
#[inline(never)]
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

/// Verifies `ipc` lies in the active chunk's resident code slice and `offset` stays in range.
/// Catches stale, misaligned, cross-chunk, or out-of-bounds instruction-word reads.
#[inline(never)]
pub(in crate::vm) fn check_code_word(ipc: *const u32, offset: u32) {
    let start = CODE_PTR.with(Cell::get);
    let len = CODE_LEN.with(Cell::get);
    let active = super::slot::active_code();
    let addr = ipc.addr();
    let delta = addr.wrapping_sub(start);
    let valid = start != 0
        && active == start
        && addr >= start
        && delta.is_multiple_of(size_of::<u32>())
        && (delta / size_of::<u32>())
            .checked_add(offset as usize)
            .is_some_and(|index| index < len);
    assert!(
        valid,
        "stale or out-of-bounds code word: ipc={addr:#x}, offset={offset}, \
         start={start:#x}, active={active:#x}, len={len}",
    );
}

/// Verifies `pc` lies inside the top frame's live resident `code` slice and matches active state.
/// Catches evicted, moved, misaligned, cross-chunk, or out-of-bounds instruction fetches.
#[inline(never)]
pub(in crate::vm) fn check_code_ptr(vm: &Vm, pc: *const u32) {
    let addr = pc.addr();
    let active_body = super::slot::active_body();
    let active_code = super::slot::active_code();
    let state = STATE.with(Cell::get);
    let valid = vm.frames.last().is_some_and(|frame| {
        let Some(body) = vm.chunks.get(frame.chunk()).and_then(|c| c.as_resident()) else {
            return false;
        };
        let body_addr = core::ptr::from_ref(body).addr();
        let start = body.code.as_ptr().addr();
        let len = body.code.len();
        let delta = addr.wrapping_sub(start);
        let state_matches = state.vm_addr == core::ptr::from_ref(vm).addr()
            && state.regs_ptr == vm.regs.as_ptr().addr()
            && state.regs_len == vm.regs.len()
            && state.frame_base == frame.reg_base() as usize
            && state.frame_end == frame.reg_end() as usize
            && state.frame_depth == vm.frames.len()
            && state.code_ptr == start
            && state.code_len == len;
        body_addr == active_body
            && frame.body() == active_body
            && start == active_code
            && state_matches
            && addr >= start
            && delta.is_multiple_of(size_of::<u32>())
            && (delta / size_of::<u32>()) < len
    });
    assert!(
        valid,
        "stale or out-of-bounds instruction pointer: pc={addr:#x}, \
         active_code={active_code:#x}, active_body={active_body:#x}",
    );
}

#[cfg(test)]
#[path = "raw_check_tests.rs"]
mod tests;
