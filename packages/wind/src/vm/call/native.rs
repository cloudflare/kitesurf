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
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};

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
pub(in crate::vm) use shortcut::{
    SHORTCUT_DIRECT, SHORTCUT_FN_CALL, SHORTCUT_FN_CALL_NATIVE, SHORTCUT_MAP,
};
pub(crate) use shortcut::is_string_replace;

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
        self.shortcut.0 == Shortcut::FORWARD.0 || self.shortcut.0 == Shortcut::FN_CALL.0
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
fn read_operands_fast(vm: &Vm, window: usize, argc: u8) -> Option<(Value, Value, Value)> {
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

/// Handles a call whose function has a number. `Value::EMPTY` has changed nothing, and leaves
/// the call to the function itself.
#[inline(always)]
pub(super) fn run_shortcut(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    window: usize,
    arg_window: usize,
    site_bits: u64,
) -> u64 {
    let argc = (site_bits >> 8) as u8;
    let Some((this, first, second)) = read_operands_fast(vm, arg_window, argc) else {
        return Value::EMPTY.to_bits();
    };
    if shortcut == Shortcut::NEXT {
        let resume_pc = (site_bits >> 32) as u32;
        return call_next_packed(vm, host, window, argc, resume_pc);
    }
    if Shortcut::is_map(shortcut.0) {
        let packed_sc = u32::from(argc) | (shortcut.0 << 8);
        let val = super::call_map_slot(vm, arg_window as u32, packed_sc);
        if !val.is_empty() {
            return val.to_bits();
        }
    }
    if shortcut.0 >= Shortcut::BIND.0 && shortcut.0 & SHORTCUT_DIRECT == 0 {
        if shortcut == Shortcut::OBJECT_GET_PROTOTYPE_OF {
            return get_prototype_of_shortcut(vm, first).to_bits();
        }
        if (Shortcut::STRING_INDEX_OF.0..=Shortcut::STRING_TRIM.0).contains(&shortcut.0) {
            return date_string::string_search_shortcut(vm, shortcut, argc, this, first, second)
                .to_bits();
        }
        if shortcut == Shortcut::CLZ32 {
            return clz32_shortcut(first).to_bits();
        }
        if let Some(method) = Method::of(shortcut.0) {
            let a = site_bits as u8;
            let resume_pc = (site_bits >> 32) as u32;
            let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
            return rounds::start(vm, host, method, window, a, argc, instr_pc, resume_pc);
        }
        if shortcut.0 >= Shortcut::REGEXP_EXEC.0 && shortcut.0 <= Shortcut::REGEXP_TEST.0 {
            let resume_pc = (site_bits >> 32) as u32;
            let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
            return date_string::regexp_packed(vm, shortcut, this, first, instr_pc, resume_pc);
        }
        if shortcut == Shortcut::DECODE_URI_COMPONENT || shortcut == Shortcut::DECODE_URI {
            return crate::builtins::uri::decode_uri_shortcut(
                vm,
                argc,
                first,
                shortcut == Shortcut::DECODE_URI,
            )
            .to_bits();
        }
        if shortcut == Shortcut::ENCODE_URI_COMPONENT || shortcut == Shortcut::ENCODE_URI {
            return crate::builtins::uri::encode_uri_shortcut(
                vm,
                argc,
                first,
                shortcut == Shortcut::ENCODE_URI,
            )
            .to_bits();
        }
        if (Shortcut::STRING_SUBSTRING.0..=Shortcut::ARRAY_AT.0).contains(&shortcut.0) {
            return text_methods::run(vm, shortcut, argc, this, first, second).to_bits();
        }
        if shortcut == Shortcut::REFLECT_CONSTRUCT {
            return super::super_call::reflect_construct_packed(
                vm, window, site_bits, first, second,
            );
        }
        if shortcut == Shortcut::SYMBOL_FOR {
            return crate::builtins::symbol::symbol_for_shortcut(vm, argc, first).to_bits();
        }
        if shortcut == Shortcut::IS_PROTOTYPE_OF {
            return crate::builtins::object::is_prototype_of_shortcut(vm, argc, this, first)
                .to_bits();
        }
        if shortcut == Shortcut::GET_OWN_PROPERTY_SYMBOLS {
            return crate::builtins::object::get_own_property_symbols_shortcut(vm, argc, first)
                .to_bits();
        }
        if shortcut == Shortcut::OBJECT_CREATE {
            return crate::builtins::object::create_shortcut(vm, argc, first, second).to_bits();
        }
        if shortcut == Shortcut::OBJECT_DEFINE_PROPERTIES {
            return crate::builtins::object::define_properties_shortcut(vm, argc, first, second)
                .to_bits();
        }
        if shortcut.0 >= Shortcut::TA_SUBARRAY.0 && shortcut.0 <= Shortcut::DV_SET_F32.0 {
            return match shortcut {
                Shortcut::TA_SUBARRAY => typed_array::subarray(vm, argc, this, first, second),
                Shortcut::TA_SET => typed_array::set(vm, argc, this, first, second),
                Shortcut::TA_FILL => typed_array::fill(vm, arg_window, argc, this, first, second),
                Shortcut::DV_GET_INT8 => {
                    data_view::dv_get_small(vm, data_view::DV_I8, this, first, second, argc)
                }
                Shortcut::DV_GET_UINT8 => {
                    data_view::dv_get_small(vm, data_view::DV_U8, this, first, second, argc)
                }
                Shortcut::DV_SET_8 => data_view::dv_set_small(
                    vm,
                    data_view::DV_W8,
                    arg_window,
                    this,
                    first,
                    second,
                    argc,
                ),
                Shortcut::DV_GET_INT16 => {
                    data_view::dv_get_small(vm, data_view::DV_I16, this, first, second, argc)
                }
                Shortcut::DV_GET_UINT16 => {
                    data_view::dv_get_small(vm, data_view::DV_U16, this, first, second, argc)
                }
                Shortcut::DV_SET_16 => data_view::dv_set_small(
                    vm,
                    data_view::DV_W16,
                    arg_window,
                    this,
                    first,
                    second,
                    argc,
                ),
                Shortcut::DV_GET_INT32 => {
                    data_view::dv_get_small(vm, data_view::DV_I32, this, first, second, argc)
                }
                Shortcut::DV_GET_UINT32 => {
                    data_view::dv_get_small(vm, data_view::DV_U32, this, first, second, argc)
                }
                Shortcut::DV_SET_32 => data_view::dv_set_small(
                    vm,
                    data_view::DV_W32,
                    arg_window,
                    this,
                    first,
                    second,
                    argc,
                ),
                Shortcut::DV_GET_F32 => {
                    data_view::dv_get_small(vm, data_view::DV_F32, this, first, second, argc)
                }
                Shortcut::DV_SET_F32 => data_view::dv_set_small(
                    vm,
                    data_view::DV_WF32,
                    arg_window,
                    this,
                    first,
                    second,
                    argc,
                ),
                _ => Value::EMPTY,
            }
            .to_bits();
        }
        return date_string::extended_shortcut(
            vm, host, shortcut, arg_window, argc, this, first, second,
        );
    }
    if shortcut == Shortcut::REFLECT_GET {
        let a = site_bits as u8;
        let resume_pc = (site_bits >> 32) as u32;
        return super::accessor::reflect_get_packed(vm, window, a, argc, resume_pc, first, second);
    }
    #[cfg(test)]
    let before = footprint(vm);
    let reflect = matches!(shortcut, Shortcut::REFLECT_HAS | Shortcut::REFLECT_SET);
    let value = if reflect {
        reflect_shortcut(vm, shortcut, arg_window, argc, first, second)
    } else {
        answer(
            vm,
            host,
            shortcut,
            this,
            first,
            second,
            usize::from(argc),
            arg_window,
        )
    };
    if value.is_empty() {
        return Value::EMPTY.to_bits();
    }
    #[cfg(test)]
    assert_eq!(footprint(vm), before, "{shortcut:?} needs a call");
    value.to_bits()
}

#[inline(always)]
fn clz32_shortcut(first: Value) -> Value {
    match first.as_i32() {
        Some(int) => Value::from_u32((int as u32).leading_zeros()),
        None if first.is_f64() => Value::from_u32(
            crate::builtins::number_ops::to_uint32(first.as_f64_unchecked()).leading_zeros(),
        ),
        None if first.is_undefined() || first.is_null() => Value::from_u32(32),
        None => Value::EMPTY,
    }
}

#[inline(always)]
fn get_prototype_of_shortcut(vm: &Vm, first: Value) -> Value {
    let Some(id) = first.as_object() else {
        return Value::EMPTY;
    };
    if vm.global_object == Some(id) {
        return Value::EMPTY;
    }
    let Some((word0, _, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::Proxy as u64
        || kind == ObjectKind::Host as u64
        || word0 as u32 == ShapeId::PROXY.0
    {
        return Value::EMPTY;
    }
    ObjectId::from_raw((word0 >> 32) as u32).map_or(Value::NULL, Value::from_object)
}

#[inline(never)]
fn call_next_packed(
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

/// A shortcut skips the roots and copies that protect a real call. This catches one that
/// creates objects, runs a function or moves the registers, and so needs that protection.
#[cfg(test)]
fn footprint(vm: &Vm) -> (u64, usize, usize, usize) {
    let registers = vm.regs.as_ptr() as usize;
    let objects = vm.heap.alloc_count();
    (objects, vm.frames.len(), registers, vm.heap.roots.len())
}

/// Answers a call without making it. `Value::EMPTY` has changed nothing, and then the function
/// itself handles the operands, with all conversions and errors.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn answer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    this: Value,
    first: Value,
    second: Value,
    count: usize,
    window: usize,
) -> Value {
    match shortcut {
        Shortcut::CHAR_AT => {
            let (id, index) = (miss!(this.as_string()), miss!(first.as_i32()));
            let out = match date_string::unit_at(vm, id, index) {
                Some(unit) if unit < 128 => StringId(u32::from(unit) + 1),
                Some(unit) => vm.heap.strings.unit_text(unit),
                None => StringId::EMPTY,
            };
            Value::from_string(out)
        }
        Shortcut::FROM_CHAR_CODE if count == 1 => {
            let unit = match first.as_i32() {
                Some(int) => int as u16,
                None if first.is_f64() => {
                    crate::builtins::number_ops::to_int32(first.as_f64_unchecked()) as u16
                }
                None => return Value::EMPTY,
            };
            let id = if unit < 128 {
                StringId(u32::from(unit) + 1)
            } else {
                vm.heap.strings.unit_text(unit)
            };
            Value::from_string(id)
        }
        Shortcut::CODE_POINT_AT => date_string::code_point_at(vm, this, first, count),
        Shortcut::PUSH if count != 1 => {
            let array = miss!(this.as_object());
            push_array_many(vm, array, window, count)
        }
        Shortcut::LAST_INDEX_OF if count == 1 => search_shortcut_rev(vm, this, first),
        Shortcut::JOIN => join::join_plain(vm, this, first),
        Shortcut::WEAK_MAP_SET => {
            let map = miss!(payload_of(vm, this, ObjectKind::WeakMap));
            if first.as_object().is_none() {
                return Value::EMPTY;
            }
            weak::weak_map_store(vm, map, first, second);
            this
        }
        Shortcut::DATE_GET_FULL_YEAR
        | Shortcut::DATE_GET_MONTH
        | Shortcut::DATE_GET_DATE
        | Shortcut::DATE_GET_DAY
        | Shortcut::DATE_GET_HOURS
        | Shortcut::DATE_GET_MINUTES
        | Shortcut::DATE_GET_SECONDS
        | Shortcut::DATE_GET_MILLISECONDS => {
            let field = (shortcut.0 - Shortcut::DATE_GET_FULL_YEAR.0) as u8;
            date_string::date_part(vm, host, field, this)
        }
        Shortcut::STRING_CALL => string_call_shortcut(vm, count, first),
        Shortcut::TO_FIXED => date_string::to_fixed_short(vm, this, first),
        Shortcut::DV_GET_F64 => data_view::dv_get_f64(vm, this, first, second, count),
        Shortcut::DV_SET_F64 => data_view::dv_set_f64(vm, window, this, first, second, count),
        Shortcut::TO_LOWER_CASE => date_string::string_case(vm, this, false),
        Shortcut::TO_UPPER_CASE => date_string::string_case(vm, this, true),
        Shortcut::REPLACE => date_string::string_replace(vm, this, first, second),
        _ => Value::EMPTY,
    }
}

#[cold]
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
#[inline(never)]
fn string_call_shortcut(vm: &mut Vm, count: usize, first: Value) -> Value {
    if count == 0 {
        return Value::from_string(StringId::EMPTY);
    }
    if first.is_string() {
        return first;
    }
    if first.is_undefined() {
        return vm.type_names[0].unwrap_or_else(|| {
            let val = Value::from_string(vm.heap.strings.literal_ascii(b"undefined"));
            vm.type_names[0] = Some(val);
            val
        });
    }
    if first.is_object() {
        return ops::to_primitive_object_fast(vm, first, false).unwrap_or(Value::EMPTY);
    }
    vm.heap
        .strings
        .primitive_text(first)
        .map_or(Value::EMPTY, Value::from_string)
}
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
fn object_payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<(ObjectId, u32)> {
    let id = this.as_object()?;
    let (found, payload) = vm.heap.kind_payload_of(id);
    (found == kind).then_some((id, payload))
}

#[inline(always)]
fn payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<u32> {
    object_payload_of(vm, this, kind).map(|(_, p)| p)
}

/// Handles `Reflect.get`, `Reflect.has`, and `Reflect.set` out-of-line so `answer` stays
/// small for arithmetic and string shortcuts. `Value::EMPTY` leaves everything to the built-in.
#[inline(never)]
fn reflect_shortcut(
    vm: &mut Vm,
    shortcut: Shortcut,
    window: usize,
    argc: u8,
    first: Value,
    second: Value,
) -> Value {
    let id = miss!(first.as_object());
    if shortcut == Shortcut::REFLECT_HAS
        && let Some(text) = second.as_string()
    {
        let base = (id.raw() as usize) << 1;
        let flat = vm.heap.cells.as_flattened();
        if let Some(&[w0, w1, _, w3]) = flat.get(base..).and_then(|s| s.first_chunk::<4>()) {
            let shape = ShapeId(w0 as u32);
            let elements = w1 as u32;
            let w3_lo = w3 as u32;
            let kind = ((w3_lo >> 16) & 0xFF) as u8;
            if vm.global_object != Some(id)
                && kind == ObjectKind::Ordinary as u8
                && elements == 0
                && shape.0 >= ShapeId::FIRST_DYNAMIC
                && shape.0 < crate::string::MAX_CACHED_SHAPE
                && vm.heap.strings.text_places.find(shape, text).is_some()
            {
                return Value::TRUE;
            }
            if kind == ObjectKind::Array as u8 && shape == ShapeId::DENSE_ARRAY {
                if Some(text) == Atom::LENGTH.static_text() {
                    return Value::TRUE;
                }
                if let Some(index) = plain_object::dense_index_of_string(&vm.heap.strings, text)
                    && ElementsId::from_raw(elements)
                        .and_then(|elements| vm.heap.elements.get_elem(elements, index))
                        .is_some_and(|value| !value.is_empty())
                {
                    return Value::TRUE;
                }
            }
        }
    }
    let atom = match second.as_symbol() {
        Some(symbol) => Atom::from_symbol(symbol),
        None => match second.as_string() {
            Some(text) => ops::string_to_atom(vm, text),
            None => return Value::EMPTY,
        },
    };
    if shortcut == Shortcut::REFLECT_SET {
        return reflect_set(vm, window, argc, first, id, atom).unwrap_or(Value::EMPTY);
    }
    plain_object::has_cached(vm, id, atom).map_or(Value::EMPTY, bool_value)
}

#[inline(always)]
fn reflect_set(
    vm: &mut Vm,
    window: usize,
    argc: u8,
    target: Value,
    id: ObjectId,
    atom: Atom,
) -> Option<Value> {
    let count = usize::from(argc);
    let first = window + 2;
    let value = if count > 2 {
        vm.regs.get(first + 2).copied().unwrap_or_default()
    } else {
        Value::UNDEFINED
    };
    let receiver = if count > 3 {
        vm.regs.get(first + 3).copied().unwrap_or_default()
    } else {
        target
    };
    let same_target = receiver.as_object() == Some(id);
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Array && header.shape == ShapeId::DENSE_ARRAY {
        return super::trap::reflect_set_dense_array(
            vm,
            id,
            header,
            atom,
            value,
            receiver,
            same_target,
        );
    }
    if header.kind == ObjectKind::Ordinary
        && header.shape.is_dynamic()
        && header.elements.is_none()
        && vm.global_object != Some(id)
        && !super::super::call_cold::is_private_atom(atom)
        && let Some(slot) = super::super::ic::place_inline(vm, header.shape, atom)
    {
        if !((same_target || super::trap::defines_on(vm, receiver, id))
            && slot.flags.is_writable()
            && !slot.flags.is_accessor())
        {
            return None;
        }
        if header.flags & crate::heap::FLAG_IS_PROTO == 0
            && slot.offset < u16::from(header.inline_cap)
        {
            if value.is_gc_managed() {
                vm.heap.set_inline_value(id, slot.offset as u8, value);
            } else {
                vm.heap.set_inline_primitive(id, slot.offset as u8, value);
            }
            return Some(Value::TRUE);
        }
        return plain_object::assign(vm, id, atom, value).then_some(Value::TRUE);
    }
    let direct = same_target
        || (super::trap::defines_on(vm, receiver, id) && vm.atoms.index_of(atom).is_none());
    (direct && plain_object::assign(vm, id, atom, value)).then_some(Value::TRUE)
}
