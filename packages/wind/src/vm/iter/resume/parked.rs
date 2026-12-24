// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::vm::dispatch_cold::Resume;
use crate::vm::frame::{FRAME_HAS_PARKED, MAX_CALL_DEPTH};

pub(super) const LOOP_HEADROOM: usize = 16;

const PARK_YIELD_MASK: u16 = FRAME_IS_GENERATOR
    | FRAME_HAS_COLD
    | FRAME_FEEDS_LOOP
    | FRAME_IS_DELEGATE
    | FRAME_IS_INVOKE
    | FRAME_COLLECTS;
const PARK_YIELD_WANT: u16 = FRAME_IS_GENERATOR | FRAME_FEEDS_LOOP;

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
/// `data.state` stays `Executing` and `frame.cold_idx` holds `saved.len()` until spilled.
#[derive(Clone, Copy)]
pub(crate) struct ParkedGen {
    pub(crate) generator: ObjectId,
    pub(crate) frame: CallFrame,
    pub(crate) reg: u16,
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
        || parked.eviction_epoch != vm.chunks.evictions()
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
    let count = vm.frames.last().map_or(u16::MAX, |frame| frame.cold_idx);
    if count == u16::MAX {
        return None;
    }
    let mut data = vm
        .heap
        .generators
        .get_raw_mut_storing(payload, Value::UNDEFINED)?;
    if data.flags != 0 {
        data.flags &= GEN_FLAG_ASYNC;
        if let Some(extra) = data.extra.as_deref_mut() {
            extra.yielded = Value::UNDEFINED;
            extra.delegate = Value::UNDEFINED;
            extra.next = Value::UNDEFINED;
        }
    }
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
        frame,
        reg,
        owner_depth,
        eviction_epoch: vm.chunks.evictions(),
    });
    Some(ExtOutcome::Caught)
}

/// Resumes a parked `for-of` generator without touching the arena or calling `resume_plain`.
/// Returns `None` on any miss so `step_object_iter` handles spilling and fallback.
#[inline(never)]
pub(crate) fn resume_parked_fast(
    vm: &mut Vm,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> Option<Resume> {
    let parked = vm.parked_gen.as_ref()?;
    let gen_next = vm.intrinsics.generator.next?;
    let delta = ((payload as i32) << 8) >> 8;
    if vm.frames.len() != parked.owner_depth as usize
        || parked.eviction_epoch != vm.chunks.evictions()
        || (delta as u32).wrapping_sub(1) >= 255
        || vm.frames.len() == vm.frames.capacity()
    {
        return None;
    }
    let arg0 = decode_bx(word);
    let caller = vm.frames.last_mut()?;
    let iter = caller.reg_base as usize + usize::from(arg0 >> 8);
    let &[iterator, next] = vm.regs.get(iter..iter + 2)? else {
        return None;
    };
    if iterator.to_bits() != Value::from_object(parked.generator).to_bits()
        || next.to_bits() != Value::from_object(gen_next).to_bits()
    {
        return None;
    }
    caller.pc = instr_pc.wrapping_add(2);
    caller.flags &= !FRAME_HAS_PARKED;
    let mut frame = parked.frame;
    let reg = parked.reg as u8;
    vm.parked_gen = None;
    vm.regs_limit = vm.regs.len();
    frame.ret_dst = u16::from(arg0 as u8) | ((delta as u16) << 8);
    let resume = Resume::at(vm, &frame);
    resume.pin.set_reg(usize::from(reg), Value::UNDEFINED);
    vm.frames.push(frame);
    Some(resume)
}

/// Parks a yielding `for-of` generator without touching the arena and returns the caller's resume.
/// Returns `None` on any miss so `cold_ops::exec_ext` handles the general case.
#[inline(never)]
pub(crate) fn yield_parked_fast(
    vm: &mut Vm,
    word: u32,
    value: Value,
    instr_pc: u32,
) -> Option<Resume> {
    let [.., caller, frame] = vm.frames.as_mut_slice() else {
        return None;
    };
    let dest = frame.ret_dst;
    let skip = dest >> 8;
    if frame.flags & PARK_YIELD_MASK != PARK_YIELD_WANT
        || frame.cold_idx == u16::MAX
        || skip == 0
        || vm.open_upvals_top > frame.reg_base
        || vm.parked_gen.is_some()
    {
        return None;
    }
    let gen_slot = (frame.reg_base as usize).checked_sub(1)?;
    let generator = vm.regs.get(gen_slot)?.as_object()?;
    frame.pc = instr_pc.wrapping_add(2);
    caller.pc = caller.pc.wrapping_add(u32::from(skip));
    caller.flags |= FRAME_HAS_PARKED;
    let parked = *frame;
    let resume = Resume::at_regs(vm.regs.as_mut_ptr(), caller);
    vm.frames.pop();
    vm.regs_limit = gen_slot;
    vm.parked_gen = Some(ParkedGen {
        generator,
        frame: parked,
        reg: decode_bx(word),
        owner_depth: vm.frames.len() as u32,
        eviction_epoch: vm.chunks.evictions(),
    });
    resume.pin.set_reg(usize::from(dest as u8), value);
    Some(resume)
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
    let payload = vm.heap.kind_payload_of(parked.generator).1;
    let base = parked.frame.reg_base as usize;
    let count = usize::from(parked.frame.cold_idx);
    let Some(regs) = vm.regs.get(base..base + count) else {
        return;
    };
    let sized = vm
        .heap
        .generators
        .get_raw(payload)
        .is_some_and(|data| data.saved.len() == count);
    if sized {
        let gc = if let Some(mut data) = vm
            .heap
            .generators
            .get_raw_mut_storing(payload, Value::UNDEFINED)
        {
            data.state = GeneratorState::SuspendedYield;
            data.pc = parked.frame.pc;
            data.reg = parked.reg;
            save_values(regs, &mut data.saved)
        } else {
            false
        };
        if gc {
            vm.heap.generators.note_write(payload);
        }
    } else if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        data.state = GeneratorState::SuspendedYield;
        data.pc = parked.frame.pc;
        data.reg = parked.reg;
        data.saved.clear();
        data.saved.extend_from_slice(regs);
    }
}
