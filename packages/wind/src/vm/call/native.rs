// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls of built-in functions. Many do less than a call costs, so the frequent ones are
//! answered right here as long as their operands are the usual ones.

use crate::atom::Atom;
use crate::builtins::array::join;
use crate::builtins::array_ops::search_shortcut_rev;
use crate::builtins::collections::weak;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXOTIC, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, StringId, Value};

use super::super::fast_ops::push_array_many;
use super::super::indexed_ops::Ran;
use super::super::packed::Packed;
use super::super::{CallOutcome, OpResult, Vm, exception, iter, ops, plain_object};
use super::rounds::{self, Method};
use super::{CallSite, ERR_NATIVE_MISSING, fail_call, fail_kind, read_call_args, settle};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod object_string_tests;
#[macro_use]
mod shortcut;
pub(super) use shortcut::Shortcut;
pub(in crate::vm) use shortcut::{SHORTCUT_DIRECT, SHORTCUT_MAP};

macro_rules! miss {
    ($value:expr) => {
        match $value {
            Some(value) => value,
            None => return Value::EMPTY,
        }
    };
}

/// What a call reads from the object of a built-in function. All of it is in one half of the
/// header, next to the kind that has to be checked anyway.
#[derive(Clone, Copy)]
pub(super) struct Native {
    callee: ObjectId,
    index: u32,
    shortcut: Shortcut,
    has_state: bool,
}

impl Native {
    #[inline(always)]
    pub(super) fn find(vm: &Vm, callee: ObjectId) -> Option<Self> {
        let &[payload, word] = vm.heap.cells.get(callee.raw() as usize + 1)?;
        Self::from_words(callee, payload, word)
    }

    #[inline(always)]
    pub(super) fn from_words(callee: ObjectId, payload: u64, word: u64) -> Option<Self> {
        if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64 {
            return None;
        }
        Some(Self {
            callee,
            index: (word >> 32) as u32,
            shortcut: Shortcut((payload >> 32) as u32),
            has_state: word & u64::from(FLAG_EXOTIC | crate::heap::header::FLAG_INLINE_RESOLVING)
                != 0,
        })
    }

    #[inline(always)]
    pub(super) fn callee(self) -> ObjectId {
        self.callee
    }

    #[inline(always)]
    pub(super) fn forwards(self) -> bool {
        self.shortcut == Shortcut::FORWARD
    }

    #[inline(always)]
    pub(super) fn shortcut_id(self) -> u32 {
        self.shortcut.0
    }
}

#[inline(always)]
pub(in crate::vm) fn shortcut_id_of(vm: &Vm, callee: ObjectId) -> u32 {
    Native::find(vm, callee).map_or(0, Native::shortcut_id)
}

#[inline(always)]
fn read_operands(vm: &Vm, window: usize, argc: u8) -> (Value, Value, Value) {
    let rest = vm.regs.get(window + 1..).unwrap_or_default();
    let get = |at: usize| rest.get(at).copied().unwrap_or_default();
    let this = get(0);
    let first = if argc >= 1 { get(1) } else { Value::UNDEFINED };
    let second = if argc >= 2 { get(2) } else { Value::UNDEFINED };
    (this, first, second)
}

#[inline(always)]
pub(super) fn read_operands_fast(
    vm: &Vm,
    window: usize,
    argc: u8,
) -> Option<(Value, Value, Value)> {
    let base = window + 1;
    match argc {
        0 => Some((*vm.regs.get(base)?, Value::UNDEFINED, Value::UNDEFINED)),
        1 => {
            let &[this, first] = vm.regs.get(base..base + 2)? else {
                return None;
            };
            Some((this, first, Value::UNDEFINED))
        }
        _ => {
            let &[this, first, second] = vm.regs.get(base..base + 3)? else {
                return None;
            };
            Some((this, first, second))
        }
    }
}

const FAST_ARGS: usize = 4;
#[inline(always)]
fn pack_native_site(a: u8, argc: u8, instr_pc: u32, resume_pc: u32, has_state: bool) -> u64 {
    super::pack_call_site(a, argc, instr_pc, resume_pc) | (u64::from(has_state) << 24)
}

/// Calls a built-in without running shortcuts, used by the cold non-slot VM path.
/// Keeps shortcut helpers single-caller so `call_known_slot` retains full inlining.
#[inline(always)]
pub(super) fn call_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    a: u8,
    argc: u8,
    instr_pc: u32,
    resume_pc: u32,
) -> Ran {
    let callee_index = u64::from(native.callee.raw()) | (u64::from(native.index) << 32);
    let site_bits = pack_native_site(a, argc, instr_pc, resume_pc, native.has_state);
    call_native_slow(vm, host, callee_index, site_bits)
}
#[inline(always)]
fn unpack_call_slow(
    callee_index: u64,
    site_bits: u64,
    caller_base: usize,
) -> Option<(Native, CallSite)> {
    let callee = ObjectId::from_raw(callee_index as u32)?;
    let a = site_bits as u8;
    let argc = (site_bits >> 8) as u8;
    let resume_pc = (site_bits >> 32) as u32;
    let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
    let native = Native {
        callee,
        index: (callee_index >> 32) as u32,
        shortcut: Shortcut::NONE,
        has_state: (site_bits & (1u64 << 24)) != 0,
    };
    let site = CallSite {
        caller_base,
        a,
        argc,
        instr_pc,
        resume_pc,
    };
    Some((native, site))
}
#[inline(never)]
fn call_native_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee_index: u64,
    site_bits: u64,
) -> Ran {
    let a = site_bits as u8;
    let argc = (site_bits >> 8) as u8;
    let has_state = (site_bits & (1u64 << 24)) != 0;
    let resume_pc = (site_bits >> 32) as u32;
    let Some(frame) = vm.frames.last_mut() else {
        return Ran::Unhandled;
    };
    frame.set_pc(resume_pc);
    let caller_base = frame.reg_base() as usize;
    let window = caller_base + usize::from(a);
    let (this, first, second) = read_operands(vm, window, argc);
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::BuiltinCall);
    let index = (callee_index >> 32) as u32;
    let few = [first, second];
    if !has_state
        && let Some(entry) = vm.natives.get(index as usize).copied()
        && let Some(args) = few.get(..usize::from(argc))
    {
        return match entry.invoke(vm, host, this, args) {
            Ok(value) => {
                if let Some(dst) = vm.regs.get_mut(window) {
                    *dst = value;
                }
                Ran::Done
            }
            Err(error) => failed_slow(vm, host, callee_index, site_bits, caller_base, error),
        };
    }
    call_native_rest(
        vm,
        host,
        callee_index,
        site_bits,
        caller_base,
        this,
        first,
        second,
    )
}
#[cold]
#[inline(never)]
fn failed_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee_index: u64,
    site_bits: u64,
    caller_base: usize,
    error: JsError,
) -> Ran {
    let Some((native, site)) = unpack_call_slow(callee_index, site_bits, caller_base) else {
        return Ran::Unhandled;
    };
    let outcome = failed(vm, host, native, site, error);
    settle(vm, site.window(), outcome)
}
/// Handles stateful built-ins and stateless calls with three or more arguments.
/// Kept out of `call_native_slow` so short calls build no `CallSite` on the stack.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn call_native_rest(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee_index: u64,
    site_bits: u64,
    caller_base: usize,
    this: Value,
    first: Value,
    second: Value,
) -> Ran {
    let Some((native, site)) = unpack_call_slow(callee_index, site_bits, caller_base) else {
        return Ran::Unhandled;
    };
    let window = site.window();
    if !native.has_state
        && usize::from(site.argc) <= FAST_ARGS
        && let Some(entry) = vm.natives.get(native.index as usize).copied()
    {
        let extra = window + 4;
        let get = |at: usize| vm.regs.get(at).copied().unwrap_or_default();
        let few = [first, second, get(extra), get(extra + 1)];
        let outcome = match entry.invoke(vm, host, this, &few[..usize::from(site.argc)]) {
            Ok(value) => CallOutcome::Value(value),
            Err(error) => failed(vm, host, native, site, error),
        };
        return settle(vm, window, outcome);
    }
    let outcome = call_general(vm, host, native, site);
    settle(vm, window, outcome)
}
/// Calls functions that carry state, and those that get a longer list of arguments. Only these
/// need the space for one, and it is a copy because the function can change the registers.
#[inline(never)]
fn call_general(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    site: CallSite,
) -> CallOutcome {
    let Some(entry) = vm.natives.get(native.index as usize).copied() else {
        let kind = ErrorKind::InternalError;
        return fail_kind(vm, site.instr_pc, kind, ERR_NATIVE_MISSING);
    };
    let this = vm.regs.get(site.window() + 1).copied().unwrap_or_default();
    let args = read_call_args(vm, site.window() + 2, site.argc);
    match entry.call(vm, host, native.callee, this, &args) {
        Ok(value) => CallOutcome::Value(value),
        Err(error) => fail_call(vm, site.instr_pc, error),
    }
}

/// A host object can be the receiver of a built-in that did not accept it. The registers still
/// hold what the call passed, so the calls that succeed need not keep it.
#[cold]
#[inline(never)]
fn failed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    site: CallSite,
    error: JsError,
) -> CallOutcome {
    let this = vm.regs.get(site.window() + 1).copied().unwrap_or_default();
    let args = read_call_args(vm, site.window() + 2, site.argc);
    let result = match vm.natives.get(native.index as usize).copied() {
        Some(entry) => entry.call_host(vm, host, this, &args, error),
        None => Err(error),
    };
    match result {
        Ok(value) => CallOutcome::Value(value),
        Err(error) => fail_call(vm, site.instr_pc, error),
    }
}

/// Calls a stateless built-in getter without the general call path. `None` leaves stateful
/// built-ins and non-natives to the caller.
#[inline(never)]
pub(super) fn call_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    function: Value,
    receiver: Value,
    instr_pc: u32,
) -> Option<OpResult> {
    let callee = function.as_object()?;
    let native = Native::find(vm, callee)?;
    if native.has_state {
        return None;
    }
    let entry = *vm.natives.get(native.index as usize)?;
    Some(match entry.invoke(vm, host, receiver, &[]) {
        Ok(value) => OpResult::Value(value),
        Err(error) => getter_failed(vm, host, native, receiver, instr_pc, error),
    })
}

#[cold]
#[inline(never)]
fn getter_failed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    receiver: Value,
    instr_pc: u32,
    error: JsError,
) -> OpResult {
    let result = match vm.natives.get(native.index as usize).copied() {
        Some(entry) => entry.call_host(vm, host, receiver, &[], error),
        None => Err(error),
    };
    match result {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// Handles `Math.clz32` for numeric values. `Value::EMPTY` leaves the call to the built-in.
#[inline(always)]
pub(super) fn clz32_shortcut(first: Value) -> Value {
    match first.as_i32() {
        Some(int) => Value::from_u32((int as u32).leading_zeros()),
        None if first.is_f64() => Value::from_u32(
            crate::builtins::number_ops::to_uint32(first.as_f64_unchecked()).leading_zeros(),
        ),
        None if first.is_undefined() || first.is_null() => Value::from_u32(32),
        None => Value::EMPTY,
    }
}

#[inline(never)]
pub(super) fn call_next_packed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    window: usize,
    argc: u8,
    resume_pc: u32,
) -> u64 {
    match iter::call_next(vm, host, window, argc, resume_pc) {
        Some(outcome) => Packed::from_call(outcome).to_bits(),
        None => Value::EMPTY.to_bits(),
    }
}

#[inline(never)]
pub(super) fn unit_at_slow(vm: &mut Vm, id: StringId, index: u32) -> i32 {
    vm.heap.string_unit_at(id, index).map_or(-1, i32::from)
}
#[inline(always)]
pub(super) fn unit_at_fallback(vm: &mut Vm, id: StringId, index: u32) -> Option<u16> {
    let unit = unit_at_slow(vm, id, index);
    (unit >= 0).then_some(unit as u16)
}

/// Converts primitive values, clean plain objects, and dense arrays for `String(x)`.
/// Symbols, BigInts, and customized objects return `Value::EMPTY` for `string_ctor`.

fn bool_value(flag: bool) -> Value {
    if flag { Value::TRUE } else { Value::FALSE }
}

/// Stores a result as an integer if it is one. Comparing the bits also rules out NaN, negative
/// zero and everything out of range, because none of these survives the way there and back.
#[inline(always)]
fn number(value: f64) -> Value {
    let int = value as i32;
    if f64::from(int).to_bits() == value.to_bits() {
        Value::from_i32(int)
    } else {
        Value::from_f64(value)
    }
}

<<<<<<< HEAD
=======
mod data_view;
mod date_string;
mod typed_array;
mod hot;
mod marks;
mod parse;
mod text_methods;
mod to_string;
pub(crate) use date_string::{native_getter_magic, raise_regexp_error, run_fast_getter};
pub(crate) use marks::mark_shortcuts;
pub(super) use hot::{HotOutcome, run_hot, run_leaf, run_map, run_rest};
#[cfg(test)]
use marks::MARKS;

#[inline(always)]
>>>>>>> bpereira/wind-shard3-heap-ic
fn object_payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<(ObjectId, u32)> {
    let id = this.as_object()?;
    let (found, payload) = vm.heap.kind_payload_of(id);
    (found == kind).then_some((id, payload))
}

#[inline(always)]
fn payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<u32> {
    object_payload_of(vm, this, kind).map(|(_, p)| p)
}

mod data_view;
mod date_string;
mod typed_array;
mod hot;
mod marks;
mod parse;
mod text_methods;
mod to_string;
pub(crate) use date_string::{fast_getter_kind, raise_regexp_error, run_fast_getter};
pub(crate) use marks::mark_shortcuts;
pub(super) use hot::{HotOutcome, run_hot, run_leaf, run_map};
#[cfg(test)]
use marks::MARKS;
