// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls of built-in functions. Many do less than a call costs, so the frequent ones are
//! answered right here as long as their operands are the usual ones.

use crate::atom::Atom;
use crate::builtins::array::join;
use crate::builtins::array_ops::{IndexEqMode, search_shortcut_fwd, search_shortcut_rev};
use crate::builtins::collections::{keyed, weak};
use crate::builtins::object::{get_global, own_entry};
use crate::builtins::{date_math, math_ops};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_EXOTIC, ObjectKind};
use crate::host::HostHooks;
use crate::value::{ObjectId, ShapeId, StringId, Value};

use super::super::fast_ops::{pop_array_element, push_array_element, push_array_many};
use super::super::indexed_ops::Ran;
use super::super::packed::Packed;
use super::super::{CallOutcome, OpResult, Vm, exception, iter, ops, plain_object};
use super::rounds::{self, Method};
use super::{CallSite, ERR_NATIVE_MISSING, fail_call, fail_kind, read_call_args, settle};

#[cfg(test)]
mod tests;
#[macro_use]
mod shortcut;
pub(super) use shortcut::Shortcut;
pub(crate) use shortcut::is_string_replace;

const DECODE_URI_COMPONENT: Shortcut = Shortcut(111);
const DECODE_URI: Shortcut = Shortcut(112);

macro_rules! miss {
    ($value:expr) => {
        match $value {
            Some(value) => value,
            None => return Value::EMPTY,
        }
    };
}

/// Where the realm keeps a built-in: on a global object, or on the prototype of a global
/// constructor.
#[derive(Clone, Copy)]
enum Owner {
    Global,
    Object(&'static str),
    Prototype(&'static str),
}

#[rustfmt::skip]
const MARKS: [(Owner, &[(&str, Shortcut)]); 23] = [
    (
        Owner::Global,
        &[
            ("String", Shortcut::STRING_CALL),
            ("parseInt", Shortcut::PARSE_INT),
            ("Number", Shortcut::NUMBER_CALL),
            ("decodeURIComponent", DECODE_URI_COMPONENT),
            ("decodeURI", DECODE_URI),
        ],
    ),
    (
        Owner::Prototype("Function"),
        &[
            ("call", Shortcut::FORWARD),
            ("apply", Shortcut::FORWARD),
            ("bind", Shortcut::BIND),
        ],
    ),
    (
        Owner::Object("Math"),
        &[
            ("floor", Shortcut::FLOOR),
            ("ceil", Shortcut::CEIL),
            ("trunc", Shortcut::TRUNC),
            ("round", Shortcut::ROUND),
            ("abs", Shortcut::ABS),
            ("sqrt", Shortcut::SQRT),
            ("min", Shortcut::MIN),
            ("max", Shortcut::MAX),
            ("imul", Shortcut::IMUL),
            ("random", Shortcut::RANDOM),
            ("clz32", Shortcut::CLZ32),
        ],
    ),
    (
        Owner::Prototype("String"),
        &[
            ("charCodeAt", Shortcut::CHAR_CODE_AT),
            ("charAt", Shortcut::CHAR_AT),
            ("toLowerCase", Shortcut::TO_LOWER_CASE),
            ("toUpperCase", Shortcut::TO_UPPER_CASE),
            ("replace", Shortcut::REPLACE),
            ("codePointAt", Shortcut::CODE_POINT_AT),
            ("slice", Shortcut::STRING_SLICE),
            ("split", Shortcut::STRING_SPLIT),
            ("indexOf", Shortcut::STRING_INDEX_OF),
        ],
    ),
    (
        Owner::Object("String"),
        &[("fromCharCode", Shortcut::FROM_CHAR_CODE)],
    ),
    (
        Owner::Prototype("Object"),
        &[
            ("hasOwnProperty", Shortcut::HAS_OWN_PROPERTY),
            ("toString", Shortcut::OBJ_TO_STRING),
        ],
    ),
    (
        Owner::Object("Object"),
        &[
            ("hasOwn", Shortcut::HAS_OWN),
            ("keys", Shortcut::OBJECT_KEYS),
            ("entries", Shortcut::OBJECT_ENTRIES),
            ("assign", Shortcut::OBJECT_ASSIGN),
            ("defineProperty", Shortcut::OBJECT_DEFINE_PROPERTY),
        ],
    ),
    (
        Owner::Object("Array"),
        &[
            ("isArray", Shortcut::IS_ARRAY),
            ("from", Shortcut::round(Method::ARRAY_FROM)),
        ],
    ),
    (
        Owner::Object("JSON"),
        &[
            ("parse", Shortcut::JSON_PARSE),
            ("stringify", Shortcut::JSON_STRINGIFY),
        ],
    ),
    (
        Owner::Prototype("Array"),
        &[
            ("push", Shortcut::PUSH),
            ("pop", Shortcut::POP),
            ("indexOf", Shortcut::INDEX_OF),
            ("includes", Shortcut::INCLUDES),
            ("lastIndexOf", Shortcut::LAST_INDEX_OF),
            ("join", Shortcut::JOIN),
            ("slice", Shortcut::ARRAY_SLICE),
            ("concat", Shortcut::ARRAY_CONCAT),
            ("forEach", Shortcut::round(Method::FOR_EACH)),
            ("map", Shortcut::round(Method::MAP)),
            ("filter", Shortcut::round(Method::FILTER)),
            ("find", Shortcut::round(Method::FIND)),
            ("findIndex", Shortcut::round(Method::FIND_INDEX)),
            ("some", Shortcut::round(Method::SOME)),
            ("every", Shortcut::round(Method::EVERY)),
            ("reduce", Shortcut::round(Method::REDUCE)),
        ],
    ),
    (
        Owner::Prototype("Map"),
        &[
            ("get", Shortcut::MAP_GET),
            ("has", Shortcut::MAP_HAS),
            ("set", Shortcut::MAP_SET),
            ("size", Shortcut::MAP_SIZE),
            ("forEach", Shortcut::round(Method::FOR_EACH_ENTRY)),
        ],
    ),
    (
        Owner::Prototype("Set"),
        &[
            ("has", Shortcut::SET_HAS),
            ("add", Shortcut::SET_ADD),
            ("size", Shortcut::SET_SIZE),
            ("forEach", Shortcut::round(Method::FOR_EACH_MEMBER)),
        ],
    ),
    (
        Owner::Prototype("WeakMap"),
        &[
            ("get", Shortcut::WEAK_MAP_GET),
            ("has", Shortcut::WEAK_MAP_HAS),
            ("set", Shortcut::WEAK_MAP_SET),
        ],
    ),
    (Owner::Prototype("WeakSet"), &[("has", Shortcut::WEAK_SET_HAS)]),
    (
        Owner::Prototype("DataView"),
        &[
            ("getFloat64", Shortcut::DV_GET_F64),
            ("setFloat64", Shortcut::DV_SET_F64),
            ("byteLength", Shortcut::DV_BYTE_LENGTH),
        ],
    ),
    (Owner::Object("Date"), &[("now", Shortcut::DATE_NOW)]),
    (
        Owner::Prototype("Date"),
        &[
            ("getTime", Shortcut::DATE_GET_TIME),
            ("setTime", Shortcut::DATE_SET_TIME),
            ("getFullYear", Shortcut::DATE_GET_FULL_YEAR),
            ("getMonth", Shortcut::DATE_GET_MONTH),
            ("getDate", Shortcut::DATE_GET_DATE),
            ("getDay", Shortcut::DATE_GET_DAY),
            ("getHours", Shortcut::DATE_GET_HOURS),
            ("getMinutes", Shortcut::DATE_GET_MINUTES),
            ("getSeconds", Shortcut::DATE_GET_SECONDS),
            ("getMilliseconds", Shortcut::DATE_GET_MILLISECONDS),
        ],
    ),
    (
        Owner::Object("Reflect"),
        &[
            ("get", Shortcut::REFLECT_GET),
            ("has", Shortcut::REFLECT_HAS),
            ("set", Shortcut::REFLECT_SET),
        ],
    ),
    (
        Owner::Prototype("Number"),
        &[
            ("toFixed", Shortcut::TO_FIXED),
            ("toString", Shortcut::NUMBER_TO_STRING),
        ],
    ),
    (
        Owner::Prototype("RegExp"),
        &[
            ("exec", Shortcut::REGEXP_EXEC),
            ("test", Shortcut::REGEXP_TEST),
        ],
    ),
    (
        Owner::Prototype("ArrayBuffer"),
        &[("byteLength", Shortcut::AB_BYTE_LENGTH)],
    ),
    (Owner::Prototype("Promise"),
        &[("then", Shortcut::PROMISE_THEN), ("catch", Shortcut::PROMISE_CATCH)]),
    (Owner::Object("Promise"), &[("resolve", Shortcut::PROMISE_RESOLVE)]),
];

/// Marks the built-ins of a new realm. This has to happen before a script can run, because the
/// names in `MARKS` can lead to other functions afterwards.
pub(crate) fn mark_shortcuts(vm: &mut Vm) {
    for (owner, methods) in MARKS {
        match owner {
            Owner::Global => {
                for &(name, shortcut) in methods {
                    let method = get_global(vm, name).and_then(Value::as_object);
                    mark(vm, method, shortcut);
                }
            }
            _ => {
                let Some(owner) = find_owner(vm, owner) else {
                    continue;
                };
                for &(name, shortcut) in methods {
                    let atom = vm.atoms.intern(name);
                    let method =
                        own_entry(vm, owner, atom).and_then(|entry| entry.value.as_object());
                    mark(vm, method, shortcut);
                }
            }
        }
    }
    mark(vm, vm.intrinsics.generator.next, Shortcut::NEXT);
}

fn mark(vm: &mut Vm, method: Option<ObjectId>, shortcut: Shortcut) {
    let Some(id) = method.filter(|&id| vm.heap.kind_of(id) == ObjectKind::NativeFn) else {
        return;
    };
    let mut header = vm.heap.header(id);
    header.payload = u64::from(shortcut.0) << 32;
    vm.heap.set_header(id, &header);
}
fn find_owner(vm: &mut Vm, owner: Owner) -> Option<ObjectId> {
    match owner {
        Owner::Global => None,
        Owner::Object(name) => get_global(vm, name)?.as_object(),
        Owner::Prototype(name) => {
            let constructor = get_global(vm, name)?.as_object()?;
            let prototype = own_entry(vm, constructor, vm.atom_prototype)?;
            prototype.value.as_object()
        }
    }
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
            has_state: word & u64::from(FLAG_EXOTIC) != 0,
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
    if shortcut == Shortcut::DATE_NOW {
        return number(date_math::time_clip(host.now_ms())).to_bits();
    }
    let argc = (site_bits >> 8) as u8;
    let Some((this, first, second)) = read_operands_fast(vm, arg_window, argc) else {
        return Value::EMPTY.to_bits();
    };
    if shortcut == Shortcut::NEXT {
        let resume_pc = (site_bits >> 32) as u32;
        return call_next_packed(vm, host, window, argc, resume_pc);
    }
    if shortcut.0 >= Shortcut::BIND.0 {
        if shortcut == Shortcut::OBJECT_KEYS {
            return first
                .as_object()
                .map_or(Value::EMPTY, |id| {
                    crate::builtins::object::copy::copy_cached_keys(vm, id)
                })
                .to_bits();
        }
        if shortcut == Shortcut::STRING_SPLIT {
            return date_string::split_shortcut(vm, this, first, second).to_bits();
        }
        if shortcut == Shortcut::STRING_INDEX_OF {
            return date_string::string_index_of_shortcut(vm, argc, this, first, second).to_bits();
        }
        if shortcut == Shortcut::CLZ32 {
            return clz32_shortcut(first).to_bits();
        }
        if shortcut == Shortcut::WEAK_SET_HAS {
            return weak::weak_set_shortcut(vm, this, first).to_bits();
        }
        if shortcut == Shortcut::PARSE_INT {
            return date_string::parse_int_shortcut(vm, argc, first, second).to_bits();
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
        if shortcut.0 >= Shortcut::ARRAY_SLICE.0 && shortcut.0 <= Shortcut::ARRAY_CONCAT.0 {
            return crate::builtins::array::concat::array_copy_shortcut(
                vm,
                shortcut == Shortcut::ARRAY_SLICE,
                argc,
                this,
                first,
                second,
            );
        }
        if shortcut == DECODE_URI_COMPONENT || shortcut == DECODE_URI {
            return crate::builtins::uri::decode_uri_shortcut(
                vm,
                argc,
                first,
                shortcut == DECODE_URI,
            )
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
        Shortcut::FLOOR => rounded(first, f64::floor).unwrap_or(Value::EMPTY),
        Shortcut::CEIL => rounded(first, f64::ceil).unwrap_or(Value::EMPTY),
        Shortcut::TRUNC => rounded(first, f64::trunc).unwrap_or(Value::EMPTY),
        Shortcut::ROUND => rounded(first, math_ops::round).unwrap_or(Value::EMPTY),
        Shortcut::ABS => match first.as_i32() {
            Some(int) => Value::from_u32(int.unsigned_abs()),
            None => first
                .as_f64()
                .map_or(Value::EMPTY, |value| number(value.abs())),
        },
        Shortcut::SQRT => first
            .as_f64()
            .map_or(Value::EMPTY, |value| number(value.sqrt())),
        Shortcut::MIN if count == 2 => extreme(first, second, true),
        Shortcut::MAX if count == 2 => extreme(first, second, false),
        Shortcut::IMUL => {
            let (a, b) = (miss!(first.as_i32()), miss!(second.as_i32()));
            Value::from_i32(a.wrapping_mul(b))
        }
        Shortcut::CHAR_CODE_AT => {
            let (id, index) = (miss!(this.as_string()), miss!(first.as_i32()));
            let missing = Value::from_f64(f64::NAN);
            date_string::unit_at(vm, id, index)
                .map_or(missing, |unit| Value::from_i32(i32::from(unit)))
        }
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
        Shortcut::HAS_OWN_PROPERTY => {
            plain_object::has_own(vm, this, first).map_or(Value::EMPTY, bool_value)
        }
        Shortcut::HAS_OWN => {
            plain_object::has_own(vm, first, second).map_or(Value::EMPTY, bool_value)
        }
        Shortcut::IS_ARRAY => is_array(vm, first),
        Shortcut::PUSH => {
            let array = miss!(this.as_object());
            if count == 1 {
                push_array_element(vm, array, first)
            } else {
                push_array_many(vm, array, window, count)
            }
        }
        Shortcut::POP => {
            let array = miss!(this.as_object());
            pop_array_element(vm, array)
        }
        Shortcut::INDEX_OF if count == 1 => {
            search_shortcut_fwd(vm, this, first, IndexEqMode::StrictEq)
        }
        Shortcut::INCLUDES if count == 1 => {
            search_shortcut_fwd(vm, this, first, IndexEqMode::SameValueZero)
        }
        Shortcut::LAST_INDEX_OF if count == 1 => search_shortcut_rev(vm, this, first),
        Shortcut::JOIN => join::join_plain(vm, this, first),
        Shortcut::MAP_GET => {
            let map = miss!(payload_of(vm, this, ObjectKind::Map));
            keyed::map_get(vm, map, first)
        }
        Shortcut::MAP_HAS => {
            let map = miss!(payload_of(vm, this, ObjectKind::Map));
            bool_value(keyed::map_has(vm, map, first))
        }
        Shortcut::MAP_SET => {
            let (id, map) = miss!(object_payload_of(vm, this, ObjectKind::Map));
            keyed::map_store_obj(vm, id, map, first, second);
            this
        }
        Shortcut::SET_HAS => {
            let set = miss!(payload_of(vm, this, ObjectKind::Set));
            bool_value(keyed::set_has(vm, set, first))
        }
        Shortcut::SET_ADD => {
            let (id, set) = miss!(object_payload_of(vm, this, ObjectKind::Set));
            keyed::set_add_obj(vm, id, set, first);
            this
        }
        Shortcut::WEAK_MAP_GET => weak::weak_map_shortcut(vm, this, first, false),
        Shortcut::WEAK_MAP_HAS => weak::weak_map_shortcut(vm, this, first, true),
        Shortcut::WEAK_MAP_SET => {
            let map = miss!(payload_of(vm, this, ObjectKind::WeakMap));
            if first.as_object().is_none() {
                return Value::EMPTY;
            }
            weak::weak_map_store(vm, map, first, second);
            this
        }
        Shortcut::DATE_NOW => number(date_math::time_clip(host.now_ms())),
        Shortcut::DATE_GET_TIME => match date_string::date_time(vm, this) {
            Some(time) => number(time),
            None => Value::EMPTY,
        },
        Shortcut::DATE_SET_TIME if count == 1 => date_string::date_set_time(vm, this, first),
        Shortcut::DATE_GET_FULL_YEAR
        | Shortcut::DATE_GET_MONTH
        | Shortcut::DATE_GET_DATE
        | Shortcut::DATE_GET_DAY
        | Shortcut::DATE_GET_HOURS
        | Shortcut::DATE_GET_MINUTES
        | Shortcut::DATE_GET_SECONDS
        | Shortcut::DATE_GET_MILLISECONDS => {
            let field = match shortcut {
                Shortcut::DATE_GET_FULL_YEAR => 0,
                Shortcut::DATE_GET_MONTH => 1,
                Shortcut::DATE_GET_DATE => 2,
                Shortcut::DATE_GET_DAY => 3,
                Shortcut::DATE_GET_HOURS => 4,
                Shortcut::DATE_GET_MINUTES => 5,
                Shortcut::DATE_GET_SECONDS => 6,
                _ => 7,
            };
            date_string::date_part(vm, host, field, this)
        }
        Shortcut::STRING_CALL if count == 1 => {
            if first.is_string() {
                first
            } else if first.is_i32() {
                i32_to_string(vm, first)
            } else {
                Value::EMPTY
            }
        }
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
    vm.heap.strings.unit_at(id, index).map_or(-1, i32::from)
}
#[inline(always)]
pub(super) fn unit_at_fallback(vm: &mut Vm, id: StringId, index: u32) -> Option<u16> {
    let unit = unit_at_slow(vm, id, index);
    (unit >= 0).then_some(unit as u16)
}

#[inline(never)]
fn i32_to_string(vm: &mut Vm, value: Value) -> Value {
    vm.heap
        .strings
        .primitive_text(value)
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

#[inline(always)]
fn rounded(value: Value, round: impl FnOnce(f64) -> f64) -> Option<Value> {
    if value.is_i32() {
        return Some(value);
    }
    let exact = value.is_f64().then(|| value.as_f64_unchecked())?;
    Some(number(round(exact)))
}

#[inline(always)]
fn extreme(first: Value, second: Value, smaller: bool) -> Value {
    if Value::both_i32(first, second) {
        let (a, b) = (first.as_i32_unchecked(), second.as_i32_unchecked());
        return Value::from_i32(if smaller { a.min(b) } else { a.max(b) });
    }
    let (a, b) = (miss!(first.as_f64()), miss!(second.as_f64()));
    date_string::extreme_f64(a, b, smaller)
}

mod data_view;
mod date_string;
pub(crate) use date_string::{fast_getter_kind, raise_regexp_error, run_fast_getter};

/// A proxy is an array if its target is one, and only the host knows about its own objects.
/// Both can also throw, which `Value::EMPTY` leaves to the function itself.
#[inline(never)]
fn is_array(vm: &Vm, value: Value) -> Value {
    let Some(id) = value.as_object() else {
        return Value::FALSE;
    };
    let header = vm.heap.header(id);
    let elsewhere = matches!(header.kind, ObjectKind::Proxy | ObjectKind::Host);
    if elsewhere || header.shape == ShapeId::PROXY {
        return Value::EMPTY;
    }
    bool_value(header.kind == ObjectKind::Array)
}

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
    let direct = same_target
        || (super::trap::defines_on(vm, receiver, id)
            && super::super::property_cold::atom_index(vm, atom).is_none());
    (direct && plain_object::assign(vm, id, atom, value)).then_some(Value::TRUE)
}
