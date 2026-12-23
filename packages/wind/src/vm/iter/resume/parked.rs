// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::vm::frame::{FRAME_HAS_PARKED, MAX_CALL_DEPTH};

pub(super) const LOOP_HEADROOM: usize = 16;

#[inline(always)]
pub(super) fn loop_consumer(val_reg: u8, payload: u32) -> Consumer {
    let delta = sign_extend_24(payload);
    let dest = if delta > 0 && delta <= 255 {
        u16::from(val_reg) | ((delta as u16) << 8)
    } else {
        0
    };
    Consumer {
        flags: FRAME_FEEDS_LOOP,
        dest,
    }
}

/// A suspended `for-of` generator whose registers remain on `vm.regs` between steps.
/// `vm.regs_limit` fences all calls below `frame.reg_base - 1`, spilling on any overlap.
#[derive(Clone, Copy)]
pub(crate) struct ParkedGen {
    pub(crate) generator: ObjectId,
    pub(crate) payload: u32,
    pub(crate) frame: CallFrame,
    pub(crate) reg: u16,
    pub(crate) count: u16,
    pub(crate) owner_depth: u32,
    pub(crate) eviction_epoch: u32,
}

/// Resumes `id` directly from its parked stack slot without copying registers or building
/// a `CallFrame`. Spills and returns `false` if another generator or frame owns the slot.
#[inline(always)]
pub(super) fn resume_parked(
    vm: &mut Vm,
    id: ObjectId,
    val_reg: u8,
    payload: u32,
    instr_pc: u32,
) -> bool {
    let Some(parked) = vm.parked_gen else {
        return false;
    };
    if parked.generator != id
        || vm.frames.len() != parked.owner_depth as usize
        || parked.eviction_epoch != vm.chunks.eviction_epoch()
        || vm.frames.len() >= MAX_CALL_DEPTH
    {
        spill_parked(vm);
        return false;
    }
    vm.parked_gen = None;
    vm.regs_limit = vm.regs.len();
    if let Some(caller) = vm.frames.last_mut() {
        caller.pc = instr_pc + 2;
        caller.flags &= !FRAME_HAS_PARKED;
    }
    if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(parked.payload, Value::UNDEFINED)
    {
        data.state = GeneratorState::Executing;
    }
    let mut frame = parked.frame;
    frame.ret_dst = loop_consumer(val_reg, payload).dest;
    let dest = frame.reg_base as usize + usize::from(parked.reg as u8);
    if let Some(slot) = vm.regs.get_mut(dest) {
        *slot = Value::UNDEFINED;
    }
    vm.frames.push(frame);
    true
}

/// Parks a yielding `for-of` generator on `vm.regs` and fences `vm.regs_limit` below it.
/// Avoids copying registers to `saved` until another frame, GC, or call needs them.
#[inline(always)]
pub(super) fn park_on_stack(
    vm: &mut Vm,
    generator: ObjectId,
    payload: u32,
    reg: u16,
    instr_pc: u32,
    value: Value,
) -> Option<ExtOutcome> {
    let mut data = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)?;
    if data.saved.is_empty() {
        return None;
    }
    let count = data.saved.len();
    if data.flags != 0 {
        data.flags &= GEN_FLAG_ASYNC;
        if let Some(extra) = data.extra.as_deref_mut() {
            extra.yielded = Value::UNDEFINED;
            extra.delegate = Value::UNDEFINED;
            extra.next = Value::UNDEFINED;
        }
    }
    data.state = GeneratorState::SuspendedYield;
    drop(data);
    let mut frame = vm.frames.pop()?;
    let dest = frame.ret_dst;
    frame.pc = instr_pc + 2;
    let owner_depth = vm.frames.len() as u32;
    if let Some(caller) = vm.frames.last_mut() {
        caller.flags |= FRAME_HAS_PARKED;
    }
    feed_value(vm, dest, value);
    vm.regs_limit = (frame.reg_base as usize).saturating_sub(1);
    vm.parked_gen = Some(ParkedGen {
        generator,
        payload,
        frame,
        reg,
        count: count as u16,
        owner_depth,
        eviction_epoch: vm.chunks.eviction_epoch(),
    });
    Some(ExtOutcome::Caught)
}

/// Copies the parked generator's registers back into `GeneratorData::saved` and lifts the
/// `vm.regs_limit` fence so callers, GC, and other generator methods see normal state.
#[cold]
#[inline(never)]
pub(crate) fn spill_parked(vm: &mut Vm) {
    let Some(parked) = vm.parked_gen.take() else {
        return;
    };
    vm.regs_limit = vm.regs.len();
    for frame in vm.frames.iter_mut().rev() {
        if frame.flags & FRAME_HAS_PARKED != 0 {
            frame.flags &= !FRAME_HAS_PARKED;
            break;
        }
    }
    let base = parked.frame.reg_base as usize;
    let count = usize::from(parked.count);
    let gc = if let Some(mut data) = vm
        .heap
        .generators
        .get_raw_mut_storing(parked.payload, Value::UNDEFINED)
        && let Some(regs) = vm.regs.get(base..base + count)
    {
        data.pc = parked.frame.pc;
        data.reg = parked.reg;
        save_values(regs, &mut data.saved)
    } else {
        false
    };
    if gc {
        vm.heap.generators.note_write(parked.payload);
    }
}
