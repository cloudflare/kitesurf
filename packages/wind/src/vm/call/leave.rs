// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Returns that stay in the interpreter loop. The frame of the caller has everything the loop
//! needs to go on, so a plain return reads two frames and little else.

use crate::compiler::bytecode::decode_b;
use crate::host::HostHooks;
use crate::value::Value;

use super::super::dispatch_cold::Resume;
use super::super::frame::{
    FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_ASYNC, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY,
    FRAME_IS_GENERATOR, FRAME_IS_INVOKE, FRAME_IS_ROUND, FRAME_IS_SAMPLED, FRAME_IS_STRICT,
    FRAME_IS_SUPER, FRAME_IS_TRAP, METHOD_GET_DST, NO_RESULT,
};
use super::super::indexed_ops::Ran;
use super::super::{Vm, exception, upvalue};
use super::{chunk_is_derived_ctor, instance};

/// Frames that return to Rust, where the loop ends, and those whose value a built-in needs
/// first. Both can allocate or yield in ways that only the slow path expects.
const LEAVES_LOOP: u16 =
    FRAME_IS_ENTRY | FRAME_IS_INVOKE | FRAME_IS_GENERATOR | FRAME_IS_ASYNC | FRAME_HAS_PARKED;

/// Outcome of an in-loop return attempt. `Rewound` keeps the current `Pin` and jumps
/// straight to PC 0 without reading `vm.frames` again.
pub(crate) enum FastReturn {
    Resumed(Resume),
    CallMethod(u8),
    Rewound,
    Slow,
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
    let ret_dst = (packed >> 32) as u16;
    let flags = (packed >> 48) as u16;
    let value = if flags
        & (LEAVES_LOOP | FRAME_IS_ROUND | FRAME_IS_CONSTRUCT | FRAME_HAS_COLD | FRAME_IS_TRAP)
        != 0
    {
        if flags & LEAVES_LOOP != 0 {
            return FastReturn::Slow;
        }
        if flags & FRAME_IS_ROUND != 0 {
            return if flags & FRAME_HAS_COLD == 0 && super::rounds::step_fast(vm, reg_base, value) {
                FastReturn::Rewound
            } else {
                FastReturn::Slow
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
    let resume = Resume::at_regs(regs, caller);
    if ret_dst < METHOD_GET_DST {
        resume.pin.set_reg(usize::from(ret_dst), value);
    } else if ret_dst != NO_RESULT {
        return finish_method_get(vm, value, ret_dst as u8);
    }
    FastReturn::Resumed(resume)
}

#[inline(never)]
fn finish_method_get(vm: &mut Vm, value: Value, a: u8) -> FastReturn {
    let Some(caller) = vm.frames.last().copied() else {
        return FastReturn::CallMethod(a);
    };
    let resume_pc = caller.pc();
    let instr_pc = resume_pc.saturating_sub(1);
    let word = super::super::dispatch_cold::active_chunk_body()
        .code
        .get(instr_pc as usize)
        .copied();
    if let Some(word) = word
        && let Some(callee_id) = value.as_object()
        && let Some(res) =
            super::enter::push_closure_fast::<true>(vm, callee_id, a, decode_b(word), resume_pc)
    {
        return FastReturn::Resumed(res);
    }
    let slot = caller.reg_base() as usize + usize::from(a);
    if slot < vm.regs.len() {
        vm.regs[slot] = value;
    }
    FastReturn::CallMethod(a)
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
    match super::call_known(vm, host, callee, a, decode_b(word), instr_pc, resume_pc) {
        Ran::Done | Ran::Caught => Ran::Caught,
        Ran::Unhandled => Ran::Unhandled,
    }
}

/// Finishes traps, constructors, and cold frames in one call.
/// Returns `Value::EMPTY` when `return_value` must handle errors, yields, or completions.
#[inline(never)]
fn finish_unusual(vm: &mut Vm, value: Value) -> Value {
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
        } else if chunk_is_derived_ctor(vm, frame.chunk()) {
            return Value::EMPTY;
        } else {
            instance
        };
        if flags & FRAME_IS_SUPER != 0 {
            let caller_base = caller.reg_base();
            if let Some(this) = vm.regs.get_mut(caller_base as usize) {
                *this = result;
            }
        }
        return pop_unusual(vm, reg_base, result);
    }
    if flags & FRAME_IS_TRAP != 0 {
        if flags & FRAME_HAS_COLD != 0 {
            return Value::EMPTY;
        }
        let (strict, argc) = (caller.has_flag(FRAME_IS_STRICT), frame.argc());
        let answer = super::trap::finish_trap_fast(vm, strict, reg_base, argc, value);
        return if answer.is_empty() {
            Value::EMPTY
        } else {
            pop_unusual(vm, reg_base, answer)
        };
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

#[cfg(test)]
mod tests {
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
}
