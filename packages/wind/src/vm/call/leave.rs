// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Returns that stay in the interpreter loop. The frame of the caller has everything the loop
//! needs to go on, so a plain return reads two frames and little else.

use crate::value::Value;

use super::super::dispatch_cold::Resume;
use super::super::frame::{
    FRAME_HAS_COLD, FRAME_HAS_PARKED, FRAME_IS_ASYNC, FRAME_IS_CONSTRUCT, FRAME_IS_ENTRY,
    FRAME_IS_GENERATOR, FRAME_IS_INVOKE, FRAME_IS_ROUND, FRAME_IS_SAMPLED, FRAME_IS_STRICT,
    FRAME_IS_SUPER, FRAME_IS_TRAP, NO_RESULT,
};
use super::super::{Vm, exception, upvalue};
use super::{chunk_is_derived_ctor, instance};

/// Frames that return to Rust, where the loop ends, and those whose value a built-in needs
/// first. Both can allocate or yield in ways that only the slow path expects.
const LEAVES_LOOP: u16 = FRAME_IS_ENTRY
    | FRAME_IS_INVOKE
    | FRAME_IS_GENERATOR
    | FRAME_IS_ASYNC
    | FRAME_IS_ROUND
    | FRAME_HAS_PARKED;

/// Returns `value` to a caller in the same loop, and tells the loop where to continue. `None`
/// leaves everything as it was, and `return_value` takes over.
#[inline(always)]
pub(crate) fn fast_return(vm: &mut Vm, value: Value) -> Option<Resume> {
    let [.., _, frame] = vm.frames.as_slice() else {
        return None;
    };
    let (flags, reg_base, ret_dst) = (frame.flags, frame.reg_base, frame.ret_dst);
    let mut value = value;
    if flags & (LEAVES_LOOP | FRAME_IS_CONSTRUCT | FRAME_HAS_COLD | FRAME_IS_TRAP) != 0 {
        if flags & LEAVES_LOOP != 0 {
            return None;
        }
        value = finish_unusual(vm, value)?;
    }
    if vm.open_upvals_top > reg_base {
        upvalue::close_upvalues(vm, reg_base);
    }
    vm.frames.pop();
    let caller = *vm.frames.last()?;
    let resume = Resume::at(vm, &caller);
    if ret_dst != NO_RESULT {
        resume.pin.set_reg(usize::from(ret_dst), value);
    }
    Some(resume)
}

/// Does what constructors and frames with a cold part need before they return, and gives the
/// result of the call. `None` leaves everything as it was, also when there is an error to throw.
#[inline(never)]
fn finish_unusual(vm: &mut Vm, value: Value) -> Option<Value> {
    let &[.., caller, frame] = vm.frames.as_slice() else {
        return None;
    };
    if frame.has_flag(FRAME_IS_TRAP) {
        if frame.has_cold() {
            return None;
        }
        let strict = caller.has_flag(FRAME_IS_STRICT);
        return super::trap::finish_trap_fast(vm, strict, frame.reg_base, frame.argc, value);
    }
    if frame.has_cold() {
        let cold = vm.cold_frames.get(frame.cold_idx as usize)?;
        if cold.pending_completion.is_some() {
            return None;
        }
    }
    let mut value = value;
    if frame.has_flag(FRAME_IS_CONSTRUCT) {
        let instance = *vm.regs.get(frame.reg_base as usize)?;
        if !value.is_object() {
            // A subclass may return nothing else than `undefined`, and only after `super()`.
            // The slow path throws the errors for that.
            let invalid = !value.is_undefined() || instance.is_empty();
            if invalid && chunk_is_derived_ctor(vm, frame.chunk) {
                return None;
            }
            value = instance;
        }
        if frame.has_flag(FRAME_IS_SAMPLED) {
            instance::learn(vm, instance);
        }
    }
    if frame.has_cold() {
        let index = vm.frames.len() - 1;
        exception::pop_cold_frame(vm, index, true, frame.cold_idx);
    }
    if frame.has_flag(FRAME_IS_SUPER)
        && let Some(this) = vm.regs.get_mut(caller.reg_base as usize)
    {
        *this = value;
    }
    Some(value)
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
