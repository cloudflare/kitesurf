// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold fallback paths for built-in calls and nested VMs outside the static slot.
//! Keeps the hot call dispatcher in `vm::call` small enough for inlining.

use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

use super::super::frame::MAX_CALL_DEPTH;
use super::super::indexed_ops::Ran;
use super::super::packed::Packed;
use super::super::{OpResult, Vm, iter};
use super::native::Native;
use super::{
    call_known_slot, call_known_slow, call_other, enter, fail_callee_ran, forward, native, set_reg,
};

#[inline(always)]
fn ran_to_packed(vm: &Vm, slot: usize, ran: Ran) -> Packed {
    match ran {
        Ran::Done => Packed::from_bits(vm.regs.get(slot).copied().unwrap_or_default().to_bits()),
        Ran::Caught => OpResult::Caught.into(),
        Ran::Unhandled => OpResult::Unhandled.into(),
    }
}

#[inline(always)]
fn reenter_shortcut(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    shortcut_id: u32,
    slot: usize,
    new_argc: u8,
    site_bits: u64,
) -> Packed {
    let shifted = (site_bits & !0xFF00) | (u64::from(new_argc) << 8);
    let win_sc = u64::from(slot as u32) | (u64::from(shortcut_id) << 32);
    call_known_slot(vm, host, Value::from_object(target), shifted, win_sc)
}

#[cold]
#[inline(never)]
pub(super) fn call_known_fallback(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
) -> Packed {
    let a = site_bits as u8;
    let argc = (site_bits >> 8) as u8;
    let resume_pc = (site_bits >> 32) as u32;
    let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
    let Some(caller) = vm.frames.last() else {
        return OpResult::Unhandled.into();
    };
    let caller_base = caller.reg_base() as usize;
    let slot = caller_base + usize::from(a);
    set_reg(vm, slot, callee);
    let Some(callee_id) = callee.as_object() else {
        let ran = fail_callee_ran(vm, instr_pc, callee);
        return ran_to_packed(vm, slot, ran);
    };
    vm.safe_point(host);
    if let Some((native, new_argc)) = forward::direct_native(vm, callee_id, slot, argc) {
        if native.callee() != callee_id && native.shortcut_id() >= 2 {
            let target = native.callee();
            let id = native.shortcut_id();
            return reenter_shortcut(vm, host, target, id, slot, new_argc, site_bits);
        }
        let ran = native::call_slow(vm, host, native, a, new_argc, instr_pc, resume_pc);
        return ran_to_packed(vm, slot, ran);
    }
    if argc >= 3
        && Some(callee_id) == vm.intrinsics.function_call
        && enter::push_call_more(vm, MAX_CALL_DEPTH, caller_base, a, argc, resume_pc)
    {
        return ran_to_packed(vm, slot, Ran::Caught);
    }
    let site = super::CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        resume_pc,
    };
    if let Some(ran) = iter::try_call_special(vm, callee_id, site) {
        return ran_to_packed(vm, slot, ran);
    }
    let a_argc = u32::from(a) | (u32::from(argc) << 8);
    let r = call_other(
        vm,
        host,
        callee_id,
        caller_base,
        a_argc,
        instr_pc,
        resume_pc,
    );
    if r <= 2 {
        let ran = match r {
            0 => Ran::Done,
            1 => Ran::Caught,
            _ => Ran::Unhandled,
        };
        return ran_to_packed(vm, slot, ran);
    }
    let Some(id) = vm.regs[slot].as_object() else {
        return ran_to_packed(vm, slot, Ran::Unhandled);
    };
    let Some(native) = Native::find(vm, id) else {
        return ran_to_packed(vm, slot, Ran::Unhandled);
    };
    let new_argc = (r >> 8) as u8;
    if id != callee_id && native.shortcut_id() >= 2 {
        let sc = native.shortcut_id();
        return reenter_shortcut(vm, host, id, sc, slot, new_argc, site_bits);
    }
    let ran = native::call_slow(vm, host, native, a, new_argc, instr_pc, resume_pc);
    ran_to_packed(vm, slot, ran)
}

#[cold]
#[inline(never)]
#[optimize(size)]
pub(super) fn call_known_hint_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
) -> Packed {
    let Some(caller) = vm.frames.last() else {
        return OpResult::Unhandled.into();
    };
    let slot = caller.reg_base() as usize + usize::from(site_bits as u8);
    set_reg(vm, slot, callee);
    let ran = call_known_slow(vm, host, callee, site_bits);
    ran_to_packed(vm, slot, ran)
}
