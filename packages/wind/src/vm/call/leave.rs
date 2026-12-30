// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Returns that stay in the interpreter loop. The frame of the caller has everything the loop
//! needs to go on, so a plain return reads two frames and little else.

use crate::builtins::function::FLAG_BOUND;
use crate::compiler::bytecode::{
    CALL_ITER_NEXT, Entry, ExtOp, Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op,
};
use crate::heap::FLAG_CTOR;
use crate::host::HostHooks;
use crate::value::Value;

use super::super::dispatch_cold::Resume;
use super::super::frame::{
    CLEAR_ON_RETURN, FRAME_COLLECTS, FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_ASYNC,
    FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY, FRAME_IS_GENERATOR, FRAME_IS_INVOKE, FRAME_IS_ROUND,
    FRAME_IS_SAMPLED, FRAME_IS_STRICT, FRAME_IS_SUPER, FRAME_IS_TRAP, METHOD_GET_DST, NO_RESULT,
    PROMISE_EXEC_DST,
};
use super::super::indexed_ops::Ran;
use super::super::{Vm, exception, upvalue};
use super::start::Place;
use super::{chunk_is_derived_ctor, instance};

/// Frames that return to Rust, where the loop ends, and those whose value a built-in needs
/// first. Both can allocate or yield in ways that only the slow path expects.
const LEAVES_LOOP: u16 =
    FRAME_IS_ENTRY | FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_IS_ASYNC | FRAME_HAS_PARKED;
const SPECIAL_FLAGS: u32 =
    ((LEAVES_LOOP | FRAME_IS_ROUND | FRAME_IS_CONSTRUCT | FRAME_HAS_COLD | FRAME_IS_TRAP) as u32)
        << 16;
const SPECIAL_RET_FLAGS: u32 =
    SPECIAL_FLAGS | (METHOD_GET_DST | CLEAR_ON_RETURN | PROMISE_EXEC_DST) as u32;
const SLOW_RETURN_MASK: u32 = ((LEAVES_LOOP as u32) << 16) | CLEAR_ON_RETURN as u32;

/// Outcome of an in-loop return attempt. `Rewound` keeps the current `Pin` and jumps
/// straight to PC 0 without reading `vm.frames` again.
pub(crate) enum FastReturn {
    Resumed(Resume),
    Rewound,
    Slow,
}

pub(crate) enum IterReturn {
    Resumed(Resume),
    Object(Value),
}

/// `Option<Resume>` backed by `platform::OptPtrPair` so 32-bit targets return
/// one `u64` (`0` = `None`) in a register instead of spilling through the stack.
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct PackedResume(crate::platform::OptPtrPair<Value, u32>);

impl PackedResume {
    pub(crate) const NONE: Self = Self(crate::platform::OptPtrPair::NONE);

    #[inline(always)]
    pub(crate) fn some(resume: Resume) -> Self {
        Self(crate::platform::OptPtrPair::some(
            resume.pin.regs,
            resume.pc,
        ))
    }

    #[inline(always)]
    pub(crate) fn into_option(self) -> Option<Resume> {
        self.0.into_option().map(|(regs, pc)| Resume {
            pin: super::super::dispatch_cold::Pin { regs },
            pc,
        })
    }

    #[cfg(target_pointer_width = "32")]
    #[inline(always)]
    pub(crate) const fn to_bits(self) -> u64 {
        self.0.to_bits()
    }
}

/// Result of an accessor fast-path attempt, packed into one register on 32-bit targets.
/// `hi != 0` resumes a JS frame; `hi == 0` passes `native_index + 1` or `0` on miss.
#[cfg(target_pointer_width = "32")]
#[repr(transparent)]
#[derive(Clone, Copy)]
pub(crate) struct AccessorEnter(u64);

#[cfg(target_pointer_width = "32")]
impl AccessorEnter {
    pub(crate) const MISS: Self = Self(0);

    #[inline(always)]
    pub(crate) fn resume(packed: PackedResume) -> Self {
        Self(packed.to_bits())
    }

    #[inline(always)]
    pub(crate) fn native(index: u32) -> Self {
        match index.checked_add(1) {
            Some(bits) => Self(u64::from(bits)),
            None => Self::MISS,
        }
    }

    #[inline(always)]
    pub(crate) fn into_resume(self) -> Option<Resume> {
        let hi = (self.0 >> 32) as u32;
        (hi != 0).then(|| Resume {
            pin: super::super::dispatch_cold::Pin {
                regs: core::ptr::with_exposed_provenance_mut(self.0 as u32 as usize),
            },
            pc: core::ptr::with_exposed_provenance(hi as usize),
        })
    }

    #[inline(always)]
    pub(crate) fn native_bits(self) -> u32 {
        self.0 as u32
    }
}

/// Result of an accessor fast-path attempt on targets without packed pointer pairs.
/// `Resume` enters a JS frame; `Native` carries `native_index + 1` for the packed helper.
#[cfg(not(target_pointer_width = "32"))]
#[derive(Clone, Copy)]
pub(crate) enum AccessorEnter {
    Miss,
    Resume(Resume),
    Native(u32),
}

#[cfg(not(target_pointer_width = "32"))]
impl AccessorEnter {
    pub(crate) const MISS: Self = Self::Miss;

    #[inline(always)]
    pub(crate) fn resume(packed: PackedResume) -> Self {
        match packed.into_option() {
            Some(resume) => Self::Resume(resume),
            None => Self::Miss,
        }
    }

    #[inline(always)]
    pub(crate) fn native(index: u32) -> Self {
        match index.checked_add(1) {
            Some(bits) => Self::Native(bits),
            None => Self::Miss,
        }
    }

    #[inline(always)]
    pub(crate) fn into_resume(self) -> Option<Resume> {
        match self {
            Self::Resume(resume) => Some(resume),
            _ => None,
        }
    }

    #[inline(always)]
    pub(crate) fn native_bits(self) -> u32 {
        match self {
            Self::Native(bits) => bits,
            _ => 0,
        }
    }
}

impl PackedResume {
    /// Continues in the active frame at `resume_pc` without rewriting active-frame cells.
    /// Used by in-loop native `Array`/`Object` shortcuts that do not push a JS frame.
    #[inline(always)]
    pub(crate) fn same_frame(vm: &mut Vm, caller_base: usize, resume_pc: u32) -> Self {
        let regs = vm.regs.as_mut_ptr().wrapping_add(caller_base);
        let code = core::ptr::with_exposed_provenance::<u32>(super::super::slot::active_code());
        let pc = code.wrapping_add(resume_pc as usize);
        #[cfg(any(test, debug_assertions))]
        super::super::raw_check::check_same_frame(vm, caller_base, resume_pc);
        Self::some(Resume {
            pin: super::super::dispatch_cold::Pin { regs },
            pc,
        })
    }
}

/// Returns `value` to a caller in the same loop, and tells the loop where to continue. `Slow`
/// leaves everything as it was, and `return_value` takes over.
#[inline(always)]
pub(crate) fn fast_return(vm: &mut Vm, value: Value) -> FastReturn {
    let [.., _, frame] = vm.frames.as_slice() else {
        return FastReturn::Slow;
    };
    let packed = frame.base_ret_flags();
    let reg_base = packed as u32;
    let ret_flags = (packed >> 32) as u32;
    let ret_dst = ret_flags as u16;
    let flags = (ret_flags >> 16) as u16;
    let value = if ret_flags & SPECIAL_RET_FLAGS != 0 {
        if ret_flags & SLOW_RETURN_MASK != 0 {
            return FastReturn::Slow;
        }
        if flags & FRAME_IS_ROUND != 0 {
            return if flags & FRAME_HAS_COLD == 0
                && super::rounds::step_fast(vm, reg_base, ret_dst, value)
            {
                FastReturn::Rewound
            } else {
                FastReturn::Slow
            };
        }
        if ret_dst & (METHOD_GET_DST | PROMISE_EXEC_DST) != 0 {
            return match finish_special_dst_packed(vm, value, ret_dst).into_option() {
                Some(res) => FastReturn::Resumed(res),
                None => FastReturn::Slow,
            };
        }
        let value = finish_unusual(vm, value);
        if value.is_empty() {
            return FastReturn::Slow;
        }
        value
    } else {
        if vm.open_upvals_top > reg_base {
            upvalue::close_upvalues(vm, reg_base);
        }
        vm.frames.pop();
        value
    };
    let regs = vm.regs.as_mut_ptr();
    let Some(caller) = vm.frames.last() else {
        return FastReturn::Slow;
    };
    let resume = Resume::at_regs(vm, regs, caller);
    if ret_dst != NO_RESULT {
        resume.pin.set_reg(usize::from(ret_dst), value);
    }
    FastReturn::Resumed(resume)
}

#[inline(never)]
fn finish_special_dst_packed(vm: &mut Vm, value: Value, ret_dst: u16) -> PackedResume {
    if ret_dst & PROMISE_EXEC_DST != 0 {
        let [.., caller, frame] = vm.frames.as_slice() else {
            return PackedResume::NONE;
        };
        let (caller, frame) = (*caller, *frame);
        let flags = frame.flags();
        if flags
            & (FRAME_HAS_COLD | FRAME_IS_CONSTRUCT | FRAME_IS_ROUND | FRAME_IS_TRAP | LEAVES_LOOP)
            != 0
        {
            return PackedResume::NONE;
        }
        let reg_base = frame.reg_base();
        if vm.open_upvals_top > reg_base {
            upvalue::close_upvalues(vm, reg_base);
        }
        vm.frames.pop();
        let regs = vm.regs.as_mut_ptr();
        return PackedResume::some(Resume::at_regs(vm, regs, &caller));
    }
    let a = ret_dst as u8;
    let Some(callee_id) = value.as_object() else {
        return PackedResume::NONE;
    };
    let [.., caller, frame] = vm.frames.as_slice() else {
        return PackedResume::NONE;
    };
    let (caller, frame) = (*caller, *frame);
    let flags = frame.flags();
    if flags & (FRAME_HAS_COLD | FRAME_IS_CONSTRUCT | FRAME_IS_ROUND | LEAVES_LOOP) != 0 {
        return PackedResume::NONE;
    }
    if vm.frames.len() > caller.call_depth(vm.heap.call_limit()) {
        return PackedResume::NONE;
    }
    let Some(word) = vm
        .chunks
        .get(caller.chunk())
        .and_then(|chunk| chunk.as_resident())
        .and_then(|body| body.code.get(caller.pc().saturating_sub(1) as usize))
        .copied()
    else {
        return PackedResume::NONE;
    };
    let Some((index, chunk, marks)) = super::start::closure_parts(vm, callee_id) else {
        return PackedResume::NONE;
    };
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return PackedResume::NONE;
    }
    let Some(target) = super::start::target_cached(vm, callee_id, index, chunk, marks) else {
        return PackedResume::NONE;
    };
    if target.entry.has(Entry::ASYNC_SYNC) {
        return PackedResume::NONE;
    }
    let caller_base = caller.reg_base() as usize;
    let Some(&this) = vm.regs.get(caller_base + usize::from(a) + 1) else {
        return PackedResume::NONE;
    };
    if target.entry.has(Entry::CONVERTS_THIS) && !this.is_object() {
        return PackedResume::NONE;
    }
    if flags & FRAME_IS_TRAP != 0 {
        let strict = caller.has_flag(FRAME_IS_STRICT);
        let answer =
            super::trap::finish_trap_fast(vm, strict, frame.reg_base(), frame.argc(), value);
        if answer.is_empty() {
            return PackedResume::NONE;
        }
    }
    let frame_reg_base = frame.reg_base();
    if vm.open_upvals_top > frame_reg_base {
        upvalue::close_upvalues(vm, frame_reg_base);
    }
    vm.frames.pop();
    vm.regs[caller_base + usize::from(a)] = value;
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(
            caller_base + usize::from(a) + 1,
            usize::from(decode_b(word)),
        )
    };
    let frame = super::start::push(vm, &target, place);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[inline(never)]
pub(crate) fn finish_method_call(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, a: u8) -> Ran {
    let Some(caller) = vm.frames.last().copied() else {
        return Ran::Unhandled;
    };
    let resume_pc = caller.pc();
    let instr_pc = resume_pc.saturating_sub(1);
    let Some(word) = vm
        .chunks
        .get(caller.chunk())
        .and_then(|chunk| chunk.as_resident())
        .and_then(|body| body.code.get(instr_pc as usize))
        .copied()
    else {
        return Ran::Unhandled;
    };
    let slot = caller.reg_base() as usize + usize::from(a);
    let callee = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
    let site = super::pack_call_one(a, decode_b(word), resume_pc);
    match super::call_known(vm, host, callee, site) {
        Ran::Done | Ran::Caught => Ran::Caught,
        Ran::Unhandled => Ran::Unhandled,
    }
}

#[inline(always)]
fn finish_unusual(vm: &mut Vm, value: Value) -> Value {
    if core::ptr::eq(vm, super::super::slot::addr()) {
        finish_unusual_slot(vm, value)
    } else {
        Value::EMPTY
    }
}

/// Finishes settled constructor returns on the active VM slot without cold branches.
/// Traps, cold frames, sampling, and primitive returns split into `finish_unusual_cold`.
#[inline(never)]
fn finish_unusual_slot(vm: &mut Vm, value: Value) -> Value {
    let [.., caller, frame] = vm.frames.as_slice() else {
        return Value::EMPTY;
    };
    let packed = frame.base_ret_flags();
    let reg_base = packed as u32;
    let flags = (packed >> 48) as u16;
    if flags & (FRAME_IS_TRAP | FRAME_HAS_COLD | FRAME_IS_SAMPLED) == 0
        && flags & FRAME_IS_CONSTRUCT != 0
    {
        let Some(&instance) = vm.regs.get(reg_base as usize) else {
            return Value::EMPTY;
        };
        let result = if value.is_object() {
            value
        } else if value.is_undefined() && !instance.is_empty() {
            instance
        } else {
            return finish_unusual_cold(vm, value);
        };
        if flags & FRAME_IS_SUPER != 0 {
            let caller_base = caller.reg_base();
            if let Some(this) = vm.regs.get_mut(caller_base as usize) {
                *this = result;
            }
        }
        return pop_unusual(vm, reg_base, result);
    }
    if flags & (FRAME_IS_TRAP | FRAME_HAS_COLD) == FRAME_IS_TRAP {
        return finish_trap_unusual(
            vm,
            caller.has_flag(FRAME_IS_STRICT),
            reg_base,
            frame.argc(),
            value,
        );
    }
    finish_unusual_cold(vm, value)
}

/// Handles clean proxy trap returns without inflating `finish_unusual_slot`.
/// Keeping `finish_unusual_slot` small lets `wasm-opt` keep constructor returns in `run_u32`.
#[inline(never)]
fn finish_trap_unusual(vm: &mut Vm, strict: bool, reg_base: u32, argc: u16, value: Value) -> Value {
    let answer = super::trap::finish_trap_fast(vm, strict, reg_base, argc, value);
    if answer.is_empty() {
        Value::EMPTY
    } else {
        pop_unusual(vm, reg_base, answer)
    }
}

#[cold]
#[inline(never)]
fn finish_unusual_cold(vm: &mut Vm, value: Value) -> Value {
    let [.., caller, frame] = vm.frames.as_slice() else {
        return Value::EMPTY;
    };
    let packed = frame.base_ret_flags();
    let reg_base = packed as u32;
    let flags = (packed >> 48) as u16;
    if flags & FRAME_IS_TRAP != 0 {
        return Value::EMPTY;
    }
    let (cold_idx, chunk, caller_base) = (frame.cold_idx(), frame.chunk(), caller.reg_base());
    if flags & FRAME_HAS_COLD != 0
        && vm
            .cold_frames
            .get(cold_idx as usize)
            .is_none_or(|cold| cold.pending_completion.is_some())
    {
        return Value::EMPTY;
    }
    let mut value = value;
    if flags & FRAME_IS_CONSTRUCT != 0 {
        let Some(&instance) = vm.regs.get(reg_base as usize) else {
            return Value::EMPTY;
        };
        if !value.is_object() {
            // A subclass may return nothing else than `undefined`, and only after `super()`.
            // The slow path throws the errors for that.
            let invalid = !value.is_undefined() || instance.is_empty();
            if invalid && chunk_is_derived_ctor(vm, chunk) {
                return Value::EMPTY;
            }
            value = instance;
        }
        if flags & FRAME_IS_SAMPLED != 0 {
            instance::learn(vm, instance);
        }
    }
    if flags & FRAME_HAS_COLD != 0 {
        let index = vm.frames.len() - 1;
        exception::pop_cold_frame(vm, index, true, cold_idx);
    }
    if flags & FRAME_IS_SUPER != 0
        && let Some(this) = vm.regs.get_mut(caller_base as usize)
    {
        *this = value;
    }
    pop_unusual(vm, reg_base, value)
}

#[inline(always)]
fn pop_unusual(vm: &mut Vm, reg_base: u32, value: Value) -> Value {
    if vm.open_upvals_top > reg_base {
        upvalue::close_upvalues(vm, reg_base);
    }
    vm.frames.pop();
    value
}

fn try_return_to_for_of(vm: &mut Vm, val_reg: u8, done_reg: u8) -> Option<Resume> {
    let len = vm.frames.len();
    if len < 2 {
        return None;
    }
    let caller = vm.frames.get(len - 2)?;
    let frame = vm.frames.get(len - 1)?;
    if frame.flags()
        & (LEAVES_LOOP
            | FRAME_IS_ROUND
            | FRAME_IS_CONSTRUCT
            | FRAME_HAS_COLD
            | FRAME_IS_TRAP
            | FRAME_IS_SAMPLED)
        != 0
        || caller.pc() < 5
        || caller.body() == 0
    {
        return None;
    }
    let (caller_chunk, caller_pc, ret_dst, reg_base) = (
        caller.chunk(),
        caller.pc() as usize,
        frame.ret_dst(),
        frame.reg_base(),
    );
    let body = vm.chunks.get(caller_chunk)?.as_resident()?;
    let call_word = *body.code.get(caller_pc - 1)?;
    let mov_word = *body.code.get(caller_pc - 2)?;
    let mov0_word = *body.code.get(caller_pc - 3)?;
    let step_word = *body.code.get(caller_pc - 5)?;
    let step_payload = *body.code.get(caller_pc - 4)?;
    if decode_op(call_word) != Opcode::Call
        || decode_c(call_word) != CALL_ITER_NEXT
        || u16::from(decode_a(call_word)) != ret_dst
        || decode_op(mov_word) != Opcode::Mov
        || decode_op(mov0_word) != Opcode::Mov
        || decode_op(step_word) != Opcode::Ext
        || decode_a(step_word) != ExtOp::IterStep as u8
    {
        return None;
    }
    let value = *vm.regs.get(reg_base as usize + usize::from(val_reg))?;
    let done_val = *vm.regs.get(reg_base as usize + usize::from(done_reg))?;
    let is_done = super::super::ops::to_boolean(vm, done_val);
    let step_bx = decode_bx(step_word);
    let target_val_reg = usize::from(step_bx as u8);
    let target_iter_reg = usize::from(step_bx >> 8);
    if target_val_reg >= usize::from(body.max_regs)
        || target_iter_reg + 2 >= usize::from(body.max_regs)
    {
        return None;
    }
    let stepped = (caller_pc as i64 - 5) + 2 + super::super::sign_extend_24(step_payload);
    let stepped_pc = usize::try_from(stepped).ok()?;
    if stepped_pc >= body.code.len() {
        return None;
    }
    let resume_pc = if is_done {
        stepped_pc as u32
    } else {
        let skip = stepped_pc + 1 < body.code.len()
            && body.code.get(stepped_pc).is_some_and(|&word| {
                decode_op(word) == Opcode::JmpIfTrue
                    && usize::from(decode_a(word)) == target_iter_reg + 2
            });
        (stepped_pc + usize::from(skip)) as u32
    };
    if vm.open_upvals_top > reg_base {
        upvalue::close_upvalues(vm, reg_base);
    }
    vm.frames.pop();
    let regs = vm.regs.as_mut_ptr();
    vm.frames.last_mut()?.set_pc(resume_pc);
    let caller = vm.frames.last()?;
    let resume = Resume::at_regs(vm, regs, caller);
    if is_done {
        resume.pin.set_reg(target_iter_reg + 2, Value::TRUE);
    } else {
        resume.pin.set_reg(target_val_reg, value);
    }
    Some(resume)
}

fn try_return_to_collect(vm: &mut Vm, val_reg: u8, done_reg: u8) -> Option<IterReturn> {
    const BLOCKED: u16 = FRAME_IS_ENTRY
        | FRAME_IS_GENERATOR
        | FRAME_IS_ASYNC
        | FRAME_HAS_PARKED
        | FRAME_IS_ROUND
        | FRAME_IS_CONSTRUCT
        | FRAME_HAS_COLD
        | FRAME_IS_TRAP
        | FRAME_IS_SAMPLED;
    const NEEDED: u16 = FRAME_IS_INVOKE | FRAME_COLLECTS;
    let frame = vm.frames.last()?;
    let (flags, reg_base) = (frame.flags(), frame.reg_base());
    if flags & (BLOCKED | NEEDED) != NEEDED {
        return None;
    }
    let value = *vm.regs.get(reg_base as usize + usize::from(val_reg))?;
    let done_val = *vm.regs.get(reg_base as usize + usize::from(done_reg))?;
    if super::super::ops::to_boolean(vm, done_val) {
        return Some(IterReturn::Object(Value::EMPTY));
    }
    let rounds = vm.tier_up.rounds.wrapping_add(1);
    vm.tier_up.rounds = rounds;
    if (rounds & (crate::vm::TIER_UP_BACK_EDGES - 1)) == 0
        || vm.heap.call_limit() == 0
        || vm.fuel <= 1
        || vm.open_upvals_top > reg_base
    {
        return None;
    }
    if vm.fuel != u64::MAX {
        vm.fuel -= 1;
    }
    vm.handle_stack.push(value);
    let regs = vm.regs.as_mut_ptr();
    vm.frames.last_mut()?.set_pc(0);
    let frame = vm.frames.last()?;
    Some(IterReturn::Resumed(Resume::at_regs(vm, regs, frame)))
}

/// Returns `{ value, done }` directly into a sync `for-of` loop when the caller matches its
/// marked `next()` call, and otherwise allocates the result object for the caller.
#[inline(never)]
pub(crate) fn return_iter_result(vm: &mut Vm, val_reg: u8, done_reg: u8) -> IterReturn {
    if let Some(resume) = try_return_to_for_of(vm, val_reg, done_reg) {
        return IterReturn::Resumed(resume);
    }
    if let Some(outcome) = try_return_to_collect(vm, val_reg, done_reg) {
        return outcome;
    }
    let base = vm.top_reg_base();
    let value = vm
        .regs
        .get(base + usize::from(val_reg))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let done = vm
        .regs
        .get(base + usize::from(done_reg))
        .copied()
        .unwrap_or(Value::UNDEFINED);
    IterReturn::Object(super::super::iter::make_iter_result_raw(vm, value, done))
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use crate::eval_fresh;

    #[test]
    fn every_kind_of_frame_returns_to_the_right_place() {
        for (source, expected) in [
            (
                "function none() {} function one(a) { return a } function early(a) { if (a) return; return 'late' }
                 const seen = [];
                 for (let i = 0; i < 3; i++) seen.push([none(), none(1, 2), one(), one(i), early(i), new none() instanceof none].map(String).join());
                 seen.join('|')",
                "undefined,undefined,undefined,0,late,true|undefined,undefined,undefined,1,undefined,true|undefined,undefined,undefined,2,undefined,true",
            ),
            (
                "function f(n) { try { return n } finally { if (n === 2) return 'finally' } }
                 function g(n) { try { if (n) throw n; return 'none' } catch (e) { return 'caught' + e } finally { n = 0 } }
                 [f(1), f(2), g(0), g(3)].join()",
                "1,finally,none,caught3",
            ),
            (
                "function* g(a = 1) {} function* h() { const x = yield 1; return x } async function a() {}
                 const it = h(); it.next();
                 [g().next().done, g().next().value, JSON.stringify(it.next(5)), a() instanceof Promise].map(String).join()",
                "true,undefined,{\"value\":5,\"done\":true},true",
            ),
            (
                "function make(n) { let v = n; const read = () => v; v++; return n > 0 ? [read, ...make(n - 1)] : [read] }
                 make(3).map((read) => read()).join()",
                "4,3,2,1",
            ),
            (
                "function F(o) { this.a = 1; return o } function P() { this.b = 2; return 5 }
                 const o = {}; [new F(o) === o, new F().a, new F(null).a, new P().b].join()",
                "true,1,1,2",
            ),
        ] {
            let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, expected, "{source}");
        }
    }

    #[test]
    fn constructor_return_slot_and_cold_paths_match_chrome() {
        let actual = eval_fresh(
            "(() => {
                 const attempt = (f) => { try { f(); return 'ok'; } catch (e) { return e.name; } };
                 function Base(mode, obj) {
                     this.x = 1;
                     if (mode === 1) return obj;
                     if (mode === 2) return 42;
                     if (mode === 3) return null;
                 }
                 class Parent {
                     constructor(mode, obj) {
                         this.p = 1;
                         this.nt = new.target;
                         if (mode === 1) return obj;
                     }
                 }
                 class Child extends Parent {
                     y = 2;
                     constructor(mode, obj) {
                         if (mode === 4) return;
                         super(mode === 5 ? 1 : 0, obj);
                         if (mode === 2) return 42;
                         if (mode === 3) return obj;
                     }
                 }
                 let ok = true;
                 for (let i = 0; i < 12; i++) {
                     const o = { k: i };
                     ok = ok && new Base(0).x === 1 && new Base(1, o) === o &&
                         new Base(2).x === 1 && new Base(3).x === 1;
                     const c0 = new Child(0);
                     ok = ok && c0.p === 1 && c0.y === 2 && c0.nt === Child;
                     const o2 = { m: i };
                     ok = ok && new Child(3, o2) === o2;
                     const o3 = { n: i };
                     const c5 = new Child(5, o3);
                     ok = ok && c5 === o3 && o3.y === 2;
                 }
                 return [ok, attempt(() => new Child(2)), attempt(() => new Child(4))].join('|');
             })()",
        )
        .expect("constructor returns");
        assert_eq!(actual, "true|TypeError|ReferenceError");
    }
}
