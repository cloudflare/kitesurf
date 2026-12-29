// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::num::NonZeroU32;
use core::ptr::NonNull;

use super::*;
use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_bx, decode_op};
use crate::value::ChunkId;
use crate::vm::dispatch_cold::Pin;
use crate::vm::frame::{FRAME_HAS_PARKED, MAX_CALL_DEPTH};

pub(super) const LOOP_HEADROOM: usize = 16;

const PARKED_EMPTY: u16 = 0;
const PARKED_READY: u16 = 1;
const PARKED_RUNNING: u16 = 2;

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

/// Packed `Pin` fields, with the 32-bit targets combining pointer pairs into `u64`s.
/// Restoring `pin` in `run_u32` then takes two 64-bit loads instead of walking frames and regs.
#[derive(Clone, Copy, Default)]
struct SavedPin {
    #[cfg(target_pointer_width = "32")]
    body_regs: u64,
    #[cfg(target_pointer_width = "32")]
    upvals_and_len: u64,
    #[cfg(not(target_pointer_width = "32"))]
    body: usize,
    #[cfg(not(target_pointer_width = "32"))]
    regs: usize,
    #[cfg(not(target_pointer_width = "32"))]
    upvals: usize,
    #[cfg(not(target_pointer_width = "32"))]
    upvals_len: u32,
}

impl SavedPin {
    const ZERO: Self = Self {
        #[cfg(target_pointer_width = "32")]
        body_regs: 0,
        #[cfg(target_pointer_width = "32")]
        upvals_and_len: 0,
        #[cfg(not(target_pointer_width = "32"))]
        body: 0,
        #[cfg(not(target_pointer_width = "32"))]
        regs: 0,
        #[cfg(not(target_pointer_width = "32"))]
        upvals: 0,
        #[cfg(not(target_pointer_width = "32"))]
        upvals_len: 0,
    };

    #[inline(always)]
    fn from_frame(regs_base: *mut Value, frame: &CallFrame) -> Self {
        let ptrs = frame.ptrs();
        let regs = regs_base
            .wrapping_add(frame.reg_base() as usize)
            .expose_provenance();
        #[cfg(target_pointer_width = "32")]
        {
            Self {
                body_regs: u64::from(ptrs.body() as u32) | (u64::from(regs as u32) << 32),
                upvals_and_len: u64::from(ptrs.upvals() as u32)
                    | (u64::from(frame.upvals_len()) << 32),
            }
        }
        #[cfg(not(target_pointer_width = "32"))]
        {
            Self {
                body: ptrs.body(),
                regs,
                upvals: ptrs.upvals(),
                upvals_len: frame.upvals_len(),
            }
        }
    }

    #[inline(always)]
    fn to_pin(self, code: usize) -> Pin {
        #[cfg(target_pointer_width = "32")]
        let (body, regs, upvals, upvals_len) = (
            self.body_regs as u32 as usize,
            (self.body_regs >> 32) as u32 as usize,
            self.upvals_and_len as u32 as usize,
            (self.upvals_and_len >> 32) as u32,
        );
        #[cfg(not(target_pointer_width = "32"))]
        let (body, regs, upvals, upvals_len) = (self.body, self.regs, self.upvals, self.upvals_len);
        crate::vm::slot::set_active_frame(body, code, upvals, upvals_len);
        Pin {
            regs: core::ptr::with_exposed_provenance_mut(regs),
        }
    }
}

/// A suspended or running `for-of` generator whose frame and registers stay cached across steps.
/// `state_and_reg` packs the lifecycle state in its low 16 bits and the `Yield` operand above.
#[derive(Clone, Copy)]
pub(crate) struct ParkedSlot {
    state_and_reg: u32,
    depth_and_epoch: u64,
    gen_base_and_dest: u64,
    iter_and_next_pc: u64,
    expected_gen: u64,
    expected_next: u64,
    caller_iter_ipc: usize,
    caller_pc: usize,
    caller_code_start: usize,
    gen_pc: usize,
    gen_code_start: usize,
    caller_pin: SavedPin,
    gen_pin: SavedPin,
    generator: Option<ObjectId>,
    frame: CallFrame,
}

impl ParkedSlot {
    pub(crate) const fn empty() -> Self {
        Self {
            state_and_reg: PARKED_EMPTY as u32,
            depth_and_epoch: 0,
            gen_base_and_dest: 0,
            iter_and_next_pc: 0,
            expected_gen: 0,
            expected_next: 0,
            caller_iter_ipc: 0,
            caller_pc: 0,
            caller_code_start: 0,
            gen_pc: 0,
            gen_code_start: 0,
            caller_pin: SavedPin::ZERO,
            gen_pin: SavedPin::ZERO,
            generator: None,
            frame: CallFrame::new(
                ChunkId::new(NonZeroU32::MIN),
                ObjectId::new(NonZeroU32::MIN),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
            ),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    #[inline(always)]
    pub(crate) const fn is_none(&self) -> bool {
        self.state_and_reg as u16 == PARKED_EMPTY
    }

    #[inline(always)]
    pub(crate) const fn is_some(&self) -> bool {
        self.state_and_reg as u16 != PARKED_EMPTY
    }

    #[inline(always)]
    pub(crate) const fn is_parked(&self) -> bool {
        self.state_and_reg as u16 == PARKED_READY
    }

    #[inline(always)]
    pub(crate) const fn is_running_at(&self, index: usize) -> bool {
        self.state_and_reg as u16 == PARKED_RUNNING && self.depth_and_epoch as u32 as usize == index
    }

    #[inline(always)]
    pub(crate) fn caller_pin(&self) -> Pin {
        self.caller_pin.to_pin(self.caller_code_start)
    }

    #[inline(always)]
    pub(crate) fn gen_pin(&self) -> Pin {
        self.gen_pin.to_pin(self.gen_code_start)
    }

    #[inline(always)]
    pub(crate) fn parked_frame(&self) -> Option<CallFrame> {
        (self.state_and_reg as u16 == PARKED_READY).then_some(self.frame)
    }

    #[inline(always)]
    fn gen_u32_pc(&self) -> u32 {
        (self.gen_pc.wrapping_sub(self.gen_code_start) / size_of::<u32>()) as u32
    }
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
    if !vm.parked_gen.is_parked() {
        return false;
    }
    let depth = vm.frames.len() as u64;
    let want = depth | (u64::from(vm.chunks.evictions()) << 32);
    if vm.parked_gen.generator != Some(id)
        || vm.chunks.evictions() == u32::MAX
        || vm.parked_gen.depth_and_epoch != want
        || vm.frames.len() >= MAX_CALL_DEPTH
    {
        spill_parked(vm);
        return false;
    }
    let reg = (vm.parked_gen.state_and_reg >> 16) as u8;
    let mut frame = vm.parked_gen.frame;
    frame.set_pc(vm.parked_gen.gen_u32_pc());
    frame.set_ret_dst(loop_consumer(val_reg, payload).dest);
    vm.parked_gen.state_and_reg = u32::from(PARKED_EMPTY);
    vm.regs_limit = vm.regs.len();
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(instr_pc + 2);
        caller.clear_flags(FRAME_HAS_PARKED);
    }
    let dest = frame.reg_base() as usize + usize::from(reg);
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
    let count = vm.frames.last().map_or(u16::MAX, |frame| frame.cold_idx());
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
    let mut frame = *vm.frames.last()?;
    let gen_code_start = vm
        .chunks
        .get(frame.chunk())?
        .as_resident()?
        .code
        .as_ptr()
        .expose_provenance();
    vm.frames.pop()?;
    let dest = frame.ret_dst();
    frame.set_pc(instr_pc + 2);
    let owner_depth = vm.frames.len() as u32;
    let eviction_epoch = vm.chunks.evictions();
    if let Some(caller) = vm.frames.last_mut() {
        caller.add_flags(FRAME_HAS_PARKED);
    }
    feed_value(vm, dest, value);
    vm.regs_limit = (frame.reg_base() as usize).saturating_sub(1);
    vm.parked_gen = ParkedSlot {
        state_and_reg: u32::from(PARKED_READY) | (u32::from(reg) << 16),
        depth_and_epoch: u64::from(owner_depth) | (u64::from(eviction_epoch) << 32),
        gen_base_and_dest: u64::from(frame.reg_base()),
        iter_and_next_pc: 0,
        expected_gen: 0,
        expected_next: 0,
        caller_iter_ipc: 0,
        caller_pc: 0,
        caller_code_start: 0,
        gen_pc: gen_code_start.wrapping_add((instr_pc as usize + 2) * size_of::<u32>()),
        gen_code_start,
        caller_pin: SavedPin::ZERO,
        gen_pin: SavedPin::ZERO,
        generator: Some(generator),
        frame,
    };
    Some(ExtOutcome::Caught)
}

/// Resumes a parked `for-of` generator in `run_u32` without touching the arena or calling
/// `resume_plain`; kept inlined to fold `parked_gen`/`frames`/`regs` to static addresses.
#[inline(always)]
pub(crate) fn resume_parked_fast(vm: &mut Vm, ipc: *const u32) -> Option<NonNull<u32>> {
    let state_and_reg = vm.parked_gen.state_and_reg;
    if state_and_reg as u16 != PARKED_READY {
        return None;
    }
    let depth = vm.frames.len();
    let want = (depth as u64) | (u64::from(vm.chunks.evictions()) << 32);
    if want != vm.parked_gen.depth_and_epoch
        || vm.chunks.evictions() == u32::MAX
        || ipc.addr() != vm.parked_gen.caller_iter_ipc
        || depth == vm.frames.capacity()
    {
        return None;
    }
    let iter_and_next = vm.parked_gen.iter_and_next_pc;
    let iter_slot = iter_and_next as u32 as usize;
    let &[iterator, next] = vm.regs.get(iter_slot..iter_slot + 2)? else {
        return None;
    };
    if (iterator.to_bits() ^ vm.parked_gen.expected_gen)
        | (next.to_bits() ^ vm.parked_gen.expected_next)
        != 0
    {
        return None;
    }
    let gen_reg_base = vm.parked_gen.gen_base_and_dest as u32 as usize;
    let yield_dest = gen_reg_base + usize::from((state_and_reg >> 16) as u8);
    if yield_dest >= vm.regs.len() || depth == 0 {
        return None;
    }
    vm.regs[yield_dest] = Value::UNDEFINED;
    vm.frames[depth - 1].set_pc((iter_and_next >> 32) as u32);
    vm.regs_limit = vm.regs.len();
    vm.parked_gen.state_and_reg = u32::from(PARKED_RUNNING);
    let frame = vm.parked_gen.frame;
    vm.frames.push(frame);
    #[cfg(any(test, debug_assertions))]
    crate::vm::raw_check::sync_active_top(vm);
    NonNull::new(core::ptr::with_exposed_provenance_mut(vm.parked_gen.gen_pc))
}

/// Parks an already-armed `for-of` generator in `run_u32` without spilling `Ext` state.
/// Returns `None` if another generator owns the slot so the cold `park_first` path runs.
#[inline(always)]
pub(crate) fn yield_parked_running(
    vm: &mut Vm,
    word: u32,
    value: Value,
    ipc: *const u32,
) -> Option<NonNull<u32>> {
    if vm.parked_gen.state_and_reg as u16 != PARKED_RUNNING {
        return None;
    }
    let owner_depth = vm.parked_gen.depth_and_epoch as u32 as usize;
    if vm.frames.len() != owner_depth + 1 {
        return None;
    }
    let flags = vm.frames[owner_depth].flags();
    let base_and_dest = vm.parked_gen.gen_base_and_dest;
    let gen_reg_base = base_and_dest as u32;
    if flags & FRAME_HAS_COLD != 0 || vm.open_upvals_top > gen_reg_base {
        spill_parked(vm);
        return None;
    }
    let dest_slot = (base_and_dest >> 32) as usize;
    let reg_slot = vm.regs.get_mut(dest_slot)?;
    *reg_slot = value;
    vm.frames.pop();
    vm.regs_limit = gen_reg_base as usize - 1;
    vm.parked_gen.state_and_reg = u32::from(PARKED_READY) | (u32::from(decode_bx(word)) << 16);
    vm.parked_gen.gen_pc = ipc.wrapping_add(2).expose_provenance();
    #[cfg(any(test, debug_assertions))]
    crate::vm::raw_check::sync_active_top(vm);
    NonNull::new(core::ptr::with_exposed_provenance_mut(
        vm.parked_gen.caller_pc,
    ))
}

/// Caches `ParkedSlot` on first yield so later yields skip the frame copy and stay inlineable.
/// Cold and out of line because it only runs once per parked generator, not on every step.
#[cold]
#[inline(never)]
pub(crate) fn park_first_yield(
    vm: &mut Vm,
    word: u32,
    value: Value,
    ipc: *const u32,
) -> Option<NonNull<u32>> {
    if vm.parked_gen.is_parked() {
        return None;
    }
    let gen_next = vm.intrinsics.generator.next?;
    let [.., caller, frame] = vm.frames.as_mut_slice() else {
        return None;
    };
    let dest = frame.ret_dst();
    let skip = dest >> 8;
    if frame.flags() & PARK_YIELD_MASK != PARK_YIELD_WANT
        || frame.cold_idx() == u16::MAX
        || skip == 0
        || vm.open_upvals_top > frame.reg_base()
        || caller.body() == 0
        || frame.body() == 0
    {
        return None;
    }
    let gen_slot = (frame.reg_base() as usize).checked_sub(1)?;
    let generator = vm.regs.get(gen_slot)?.as_object()?;
    let caller_after = caller.pc() as usize;
    if caller_after < 2 {
        return None;
    }
    let caller_body = vm.chunks.get(caller.chunk())?.as_resident()?;
    let iter_word = *caller_body.code.get(caller_after - 2)?;
    if decode_op(iter_word) != Opcode::Ext
        || decode_a(iter_word) != ExtOp::IterStep as u8
        || caller_after + usize::from(skip) >= caller_body.code.len()
    {
        return None;
    }
    let stepped = caller_after + usize::from(skip);
    let exhausted = ((decode_bx(iter_word) >> 8) as u8).wrapping_add(2);
    let skip_check = u32::from(
        stepped + 1 < caller_body.code.len()
            && caller_body.code.get(stepped).is_some_and(|&word| {
                decode_op(word) == Opcode::JmpIfTrue && decode_a(word) == exhausted
            }),
    );
    let caller_code = caller_body.code.as_ptr();
    let caller_iter_ipc = caller_code
        .wrapping_add(caller_after - 2)
        .expose_provenance();
    let caller_pc = caller_code
        .wrapping_add(stepped + skip_check as usize)
        .expose_provenance();
    let gen_code_start = vm
        .chunks
        .get(frame.chunk())?
        .as_resident()?
        .code
        .as_ptr()
        .expose_provenance();
    let caller_iter_slot = caller.reg_base() + u32::from(decode_bx(iter_word) >> 8);
    let caller_dest_slot = caller.reg_base() + u32::from(dest as u8);
    if caller_dest_slot as usize >= vm.regs.len() {
        return None;
    }
    if vm.parked_gen.is_some() {
        spill_parked(vm);
    }
    let [.., caller, frame] = vm.frames.as_mut_slice() else {
        return None;
    };
    let gen_pc = ipc.wrapping_add(2).expose_provenance();
    let gen_u32_pc = (gen_pc.wrapping_sub(gen_code_start) / size_of::<u32>()) as u32;
    let caller_next_u32_pc = caller.pc();
    frame.set_pc(gen_u32_pc);
    caller.set_pc(caller_next_u32_pc.wrapping_add(u32::from(skip) + skip_check));
    caller.add_flags(FRAME_HAS_PARKED);
    let regs_ptr = vm.regs.as_mut_ptr();
    let parked_frame = *frame;
    let caller_pin = SavedPin::from_frame(regs_ptr, caller);
    let gen_pin = SavedPin::from_frame(regs_ptr, &parked_frame);
    vm.frames.pop();
    vm.regs[caller_dest_slot as usize] = value;
    vm.regs_limit = gen_slot;
    let owner_depth = vm.frames.len() as u32;
    vm.parked_gen = ParkedSlot {
        state_and_reg: u32::from(PARKED_READY) | (u32::from(decode_bx(word)) << 16),
        depth_and_epoch: u64::from(owner_depth) | (u64::from(vm.chunks.evictions()) << 32),
        gen_base_and_dest: u64::from(parked_frame.reg_base()) | (u64::from(caller_dest_slot) << 32),
        iter_and_next_pc: u64::from(caller_iter_slot) | (u64::from(caller_next_u32_pc) << 32),
        expected_gen: Value::from_object(generator).to_bits(),
        expected_next: Value::from_object(gen_next).to_bits(),
        caller_iter_ipc,
        caller_pc,
        caller_code_start: caller_code.expose_provenance(),
        gen_pc,
        gen_code_start,
        caller_pin,
        gen_pin,
        generator: Some(generator),
        frame: parked_frame,
    };
    #[cfg(any(test, debug_assertions))]
    crate::vm::raw_check::sync_active_top(vm);
    NonNull::new(core::ptr::with_exposed_provenance_mut(caller_pc))
}

/// Discards a parked generator on early `for-of` exit when its `yield` needs no `finally`
/// cleanup, skipping the register copy into `GeneratorData::saved`.
pub(in crate::vm::iter) fn try_discard_parked(vm: &mut Vm, id: ObjectId) -> Option<bool> {
    let state_and_reg = vm.parked_gen.state_and_reg;
    let state = state_and_reg as u16;
    if vm.parked_gen.generator != Some(id) || state == PARKED_EMPTY {
        return None;
    }
    if state != PARKED_READY || ((state_and_reg >> 16) as u16) & YIELD_RETURN_PATH != 0 {
        return Some(false);
    }
    vm.parked_gen.state_and_reg = u32::from(PARKED_EMPTY);
    for frame in vm.frames.iter_mut().rev() {
        if frame.flags() & FRAME_HAS_PARKED != 0 {
            frame.clear_flags(FRAME_HAS_PARKED);
            break;
        }
    }
    vm.regs_limit = vm.regs.len();
    Some(true)
}

/// Copies the parked generator's registers back into `GeneratorData::saved` and lifts the
/// `vm.regs_limit` fence so callers, GC, and other generator methods see normal state.
#[cold]
#[inline(never)]
pub(crate) fn spill_parked(vm: &mut Vm) {
    let state_and_reg = vm.parked_gen.state_and_reg;
    let state = state_and_reg as u16;
    if state == PARKED_EMPTY {
        return;
    }
    vm.parked_gen.state_and_reg = u32::from(PARKED_EMPTY);
    for frame in vm.frames.iter_mut().rev() {
        if frame.flags() & FRAME_HAS_PARKED != 0 {
            frame.clear_flags(FRAME_HAS_PARKED);
            break;
        }
    }
    if state != PARKED_READY {
        return;
    }
    vm.regs_limit = vm.regs.len();
    let pc = vm.parked_gen.gen_u32_pc();
    let reg = (state_and_reg >> 16) as u16;
    let Some(generator) = vm.parked_gen.generator else {
        return;
    };
    let payload = vm.heap.kind_payload_of(generator).1;
    let base = vm.parked_gen.frame.reg_base() as usize;
    let count = usize::from(vm.parked_gen.frame.cold_idx());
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
            debug_assert!(!data.saved_stale);
            data.state = GeneratorState::SuspendedYield;
            data.pc = pc;
            data.reg = reg;
            save_values(regs, &mut data.saved)
        } else {
            false
        };
        if gc {
            vm.heap.generators.note_write(payload);
        }
    } else if let Some(mut data) = vm.heap.generators.get_raw_mut(payload) {
        debug_assert!(!data.saved_stale);
        data.state = GeneratorState::SuspendedYield;
        data.pc = pc;
        data.reg = reg;
        data.saved.clear();
        data.saved.extend_from_slice(regs);
    }
}
