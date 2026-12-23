// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls of built-in functions. Many do less than a call costs, so the frequent ones are
//! answered right here as long as their operands are the usual ones.

use crate::atom::Atom;
use crate::builtins::array::join;
use crate::builtins::array_ops::{IndexEqMode, index_of_dense};
use crate::builtins::collections::{keyed, weak};
use crate::builtins::object::{get_global, own_entry};
use crate::builtins::typed_array::view::{buffer_info, buffer_is_immutable, view_parts};
use crate::builtins::typed_array_ops::TypedArrayKind;
use crate::builtins::{date_math, math_ops, number_ops};
use crate::error::{ErrorKind, JsError};
use crate::heap::{
    ElementsKind, FLAG_EXOTIC, FLAG_EXTENSIBLE, FLAG_FROZEN, FLAG_IS_PROTO, FLAG_SEALED, ObjectKind,
};
use crate::host::HostHooks;
use crate::string::StringKind;
use crate::value::{ObjectId, ShapeId, StringId, Value};

use super::super::fast_ops::{pop_array_element, push_array_element};
use super::super::{CallOutcome, NativeFnPtr, OpResult, Vm, exception, iter, ops, plain_object};
use super::rounds::{self, Method};
use super::{CallSite, ERR_NATIVE_MISSING, fail_call, fail_kind, read_call_args, store_pc};

#[cfg(test)]
mod tests;

/// Names a built-in that calls treat in a special way. Its function object holds the number, so
/// a page that replaces the method also gets rid of the shortcut.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shortcut(u32);

impl Shortcut {
    const NONE: Self = Self(0);
    /// `call` and `apply`, which only rearrange the arguments of another call. That call can
    /// then have a shortcut of its own.
    const FORWARD: Self = Self(1);
    const FLOOR: Self = Self(2);
    const CEIL: Self = Self(3);
    const TRUNC: Self = Self(4);
    const ROUND: Self = Self(5);
    const ABS: Self = Self(6);
    const SQRT: Self = Self(7);
    const MIN: Self = Self(8);
    const MAX: Self = Self(9);
    const IMUL: Self = Self(10);
    const CHAR_CODE_AT: Self = Self(11);
    const CHAR_AT: Self = Self(12);
    const FROM_CHAR_CODE: Self = Self(13);
    const HAS_OWN_PROPERTY: Self = Self(14);
    const HAS_OWN: Self = Self(15);
    const IS_ARRAY: Self = Self(16);
    const PUSH: Self = Self(17);
    const POP: Self = Self(18);
    const INDEX_OF: Self = Self(19);
    const INCLUDES: Self = Self(20);
    const JOIN: Self = Self(21);
    const MAP_GET: Self = Self(22);
    const MAP_HAS: Self = Self(23);
    const MAP_SET: Self = Self(24);
    const SET_HAS: Self = Self(25);
    const SET_ADD: Self = Self(26);
    const WEAK_MAP_GET: Self = Self(27);
    const WEAK_MAP_HAS: Self = Self(28);
    const WEAK_MAP_SET: Self = Self(29);
    const DATE_NOW: Self = Self(30);
    /// The `next` of generators, which run in the current loop, so it can push a frame. It has no
    /// name in `MARKS`, because scripts reach it only through a generator.
    const NEXT: Self = Self(31);
    const REFLECT_GET: Self = Self(32);
    const REFLECT_HAS: Self = Self(33);
    const REFLECT_SET: Self = Self(34);
    const TO_FIXED: Self = Self(35);
    const DV_GET_F64: Self = Self(36);
    const DV_SET_F64: Self = Self(37);
    const DATE_GET_TIME: Self = Self(38);
    const DATE_SET_TIME: Self = Self(39);
    const DATE_GET_FULL_YEAR: Self = Self(40);
    const DATE_GET_MONTH: Self = Self(41);
    const DATE_GET_DATE: Self = Self(42);
    const DATE_GET_DAY: Self = Self(43);
    const DATE_GET_HOURS: Self = Self(44);
    const DATE_GET_MINUTES: Self = Self(45);
    const DATE_GET_SECONDS: Self = Self(46);
    const DATE_GET_MILLISECONDS: Self = Self(47);
    const STRING_CALL: Self = Self(48);
    const TO_LOWER_CASE: Self = Self(49);
    const TO_UPPER_CASE: Self = Self(50);
    const REPLACE: Self = Self(51);

    /// Built-ins that call a function for each element. They push frames too, one after another,
    /// and `call::rounds` numbers them after all others.
    const fn round(method: Method) -> Self {
        Self(method.number())
    }
}

/// Where the realm keeps a built-in: on a global object, or on the prototype of a global
/// constructor.
#[derive(Clone, Copy)]
enum Owner {
    Global,
    Object(&'static str),
    Prototype(&'static str),
}

const MARKS: [(Owner, &[(&str, Shortcut)]); 17] = [
    (Owner::Global, &[("String", Shortcut::STRING_CALL)]),
    (
        Owner::Prototype("Function"),
        &[("call", Shortcut::FORWARD), ("apply", Shortcut::FORWARD)],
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
        ],
    ),
    (
        Owner::Object("String"),
        &[("fromCharCode", Shortcut::FROM_CHAR_CODE)],
    ),
    (
        Owner::Prototype("Object"),
        &[("hasOwnProperty", Shortcut::HAS_OWN_PROPERTY)],
    ),
    (Owner::Object("Object"), &[("hasOwn", Shortcut::HAS_OWN)]),
    (Owner::Object("Array"), &[("isArray", Shortcut::IS_ARRAY)]),
    (
        Owner::Prototype("Array"),
        &[
            ("push", Shortcut::PUSH),
            ("pop", Shortcut::POP),
            ("indexOf", Shortcut::INDEX_OF),
            ("includes", Shortcut::INCLUDES),
            ("join", Shortcut::JOIN),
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
            ("forEach", Shortcut::round(Method::FOR_EACH_ENTRY)),
        ],
    ),
    (
        Owner::Prototype("Set"),
        &[
            ("has", Shortcut::SET_HAS),
            ("add", Shortcut::SET_ADD),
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
    (
        Owner::Prototype("DataView"),
        &[
            ("getFloat64", Shortcut::DV_GET_F64),
            ("setFloat64", Shortcut::DV_SET_F64),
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
        &[("toFixed", Shortcut::TO_FIXED)],
    ),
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
}

/// The receiver and the first two arguments. Those that the call does not pass are `undefined`,
/// as in `arg`, and `count` tells the difference where there is one.
#[derive(Clone, Copy)]
struct Operands {
    this: Value,
    first: Value,
    second: Value,
    count: usize,
}

impl Operands {
    #[inline(always)]
    fn read(vm: &Vm, site: CallSite) -> Self {
        let count = usize::from(site.argc);
        let base = site.window() + 1;
        let rest = vm.regs.get(base..).unwrap_or_default();
        let this = rest.first().copied().unwrap_or_default();
        let first = if count >= 1 {
            rest.get(1).copied().unwrap_or_default()
        } else {
            Value::UNDEFINED
        };
        let second = if count >= 2 {
            rest.get(2).copied().unwrap_or_default()
        } else {
            Value::UNDEFINED
        };
        Self {
            this,
            first,
            second,
            count,
        }
    }
}

const FAST_ARGS: usize = 4;

/// Calls a stateless built-in with three or four arguments on the stack instead of through
/// `call_general`, without enlarging the frame of shorter calls.
#[inline(never)]
fn call_four(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    site: CallSite,
    operands: Operands,
    func: NativeFnPtr,
) -> CallOutcome {
    let extra = site.window() + 4;
    let third = vm.regs.get(extra).copied().unwrap_or_default();
    let fourth = if operands.count == 4 {
        vm.regs.get(extra + 1).copied().unwrap_or_default()
    } else {
        Value::UNDEFINED
    };
    let few = [operands.first, operands.second, third, fourth];
    match func(vm, host, operands.this, &few[..operands.count]) {
        Ok(value) => CallOutcome::Value(value),
        Err(error) => failed(vm, host, native, site, error),
    }
}

/// Calls `native` with the receiver and the arguments in the call window. The caller stores the
/// result, and nothing before that may allocate an object.
#[inline(always)]
pub(super) fn call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    native: Native,
    site: CallSite,
) -> CallOutcome {
    // Most built-ins have no shortcut, and many of those are short as well. One comparison is all
    // that they may pay for the others, which is why the number is looked at before its cases.
    if native.shortcut != Shortcut::NONE {
        if native.shortcut.0 >= Method::FOR_EACH.number() || native.shortcut == Shortcut::NEXT {
            if let Some(outcome) = take_frame_shortcut(vm, host, native.shortcut, site) {
                return outcome;
            }
        } else {
            let operands = Operands::read(vm, site);
            let value = take_value_shortcut(vm, host, native.shortcut, site, operands);
            if !value.is_empty() {
                return CallOutcome::Value(value);
            }
        }
    }
    let operands = Operands::read(vm, site);
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::BuiltinCall);
    store_pc(vm, site.resume_pc);
    let few = [operands.first, operands.second];
    if !native.has_state
        && let Some(func) = vm.natives.get(native.index as usize).map(|it| it.func)
    {
        if let Some(args) = few.get(..operands.count) {
            return match func(vm, host, operands.this, args) {
                Ok(value) => CallOutcome::Value(value),
                Err(error) => failed(vm, host, native, site, error),
            };
        }
        if operands.count <= FAST_ARGS {
            return call_four(vm, host, native, site, operands, func);
        }
    }
    call_general(vm, host, native, site)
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
    let this = Operands::read(vm, site).this;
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
    let this = Operands::read(vm, site).this;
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
    let func = vm.natives.get(native.index as usize)?.func;
    Some(match func(vm, host, receiver, &[]) {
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

#[inline(never)]
fn take_frame_shortcut(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    site: CallSite,
) -> Option<CallOutcome> {
    if shortcut == Shortcut::NEXT {
        return iter::call_next(vm, host, site.window(), site.argc, site.resume_pc);
    }
    let method = Method::of(shortcut.0)?;
    rounds::start(vm, host, method, site)
}

#[inline(always)]
fn take_value_shortcut(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    site: CallSite,
    operands: Operands,
) -> Value {
    #[cfg(test)]
    let before = footprint(vm);
    let value = if matches!(
        shortcut,
        Shortcut::REFLECT_GET | Shortcut::REFLECT_HAS | Shortcut::REFLECT_SET
    ) {
        reflect_shortcut(vm, shortcut, site, operands)
    } else {
        answer(vm, host, shortcut, operands, site)
    };
    #[cfg(test)]
    if !value.is_empty() {
        assert_eq!(footprint(vm), before, "{shortcut:?} needs a call");
    }
    value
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
#[inline(always)]
fn answer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shortcut: Shortcut,
    operands: Operands,
    site: CallSite,
) -> Value {
    let mut answer = || -> Option<Value> {
        let Operands {
            this,
            first,
            second,
            count,
        } = operands;
        match shortcut {
            Shortcut::FLOOR => rounded(first, f64::floor),
            Shortcut::CEIL => rounded(first, f64::ceil),
            Shortcut::TRUNC => rounded(first, f64::trunc),
            Shortcut::ROUND => rounded(first, math_ops::round),
            Shortcut::ABS => match first.as_i32() {
                Some(int) => Some(Value::from_u32(int.unsigned_abs())),
                None => Some(number(first.as_f64()?.abs())),
            },
            Shortcut::SQRT => Some(number(first.as_f64()?.sqrt())),
            Shortcut::MIN if count == 2 => extreme(first, second, true),
            Shortcut::MAX if count == 2 => extreme(first, second, false),
            Shortcut::IMUL => {
                let product = first.as_i32()?.wrapping_mul(second.as_i32()?);
                Some(Value::from_i32(product))
            }
            Shortcut::CHAR_CODE_AT => {
                let unit = unit_at(vm, this.as_string()?, first.as_i32()?);
                let missing = Value::from_f64(f64::NAN);
                Some(unit.map_or(missing, |unit| Value::from_i32(i32::from(unit))))
            }
            Shortcut::CHAR_AT => {
                let (id, index) = (this.as_string()?, first.as_i32()? as u32);
                Some(Value::from_string(vm.heap.strings.slice(id, index, 1)))
            }
            Shortcut::FROM_CHAR_CODE if count == 1 => {
                let unit = first.as_i32()? as u16;
                Some(Value::from_string(vm.heap.strings.unit_text(unit)))
            }
            Shortcut::HAS_OWN_PROPERTY => plain_object::has_own(vm, this, first).map(bool_value),
            Shortcut::HAS_OWN => plain_object::has_own(vm, first, second).map(bool_value),
            Shortcut::IS_ARRAY => Some(is_array(vm, first)),
            Shortcut::PUSH if count == 1 => {
                push_array_element(vm, this.as_object()?, first).map(Value::from_u32)
            }
            Shortcut::POP => pop_array_element(vm, this.as_object()?),
            Shortcut::INDEX_OF if count == 1 => {
                let found = search(vm, this, first, IndexEqMode::StrictEq)?;
                Some(found.map_or(Value::from_i32(-1), Value::from_u32))
            }
            Shortcut::INCLUDES if count == 1 => {
                let found = search(vm, this, first, IndexEqMode::SameValueZero)?;
                Some(bool_value(found.is_some()))
            }
            Shortcut::JOIN => join::join_plain(vm, this, first),
            Shortcut::MAP_GET => {
                payload_of(vm, this, ObjectKind::Map).map(|map| keyed::map_get(vm, map, first))
            }
            Shortcut::MAP_HAS => payload_of(vm, this, ObjectKind::Map)
                .map(|map| bool_value(keyed::map_has(vm, map, first))),
            Shortcut::MAP_SET => {
                let map = payload_of(vm, this, ObjectKind::Map)?;
                keyed::map_store(vm, map, first, second);
                Some(this)
            }
            Shortcut::SET_HAS => payload_of(vm, this, ObjectKind::Set)
                .map(|set| bool_value(keyed::set_has(vm, set, first))),
            Shortcut::SET_ADD => {
                let set = payload_of(vm, this, ObjectKind::Set)?;
                keyed::set_add_value(vm, set, first);
                Some(this)
            }
            Shortcut::WEAK_MAP_GET => Some(weak_map_lookup(vm, this, first, false)),
            Shortcut::WEAK_MAP_HAS => Some(weak_map_lookup(vm, this, first, true)),
            Shortcut::WEAK_MAP_SET => {
                let map = payload_of(vm, this, ObjectKind::WeakMap)?;
                first.as_object()?;
                weak::weak_map_store(vm, map, first, second);
                Some(this)
            }
            Shortcut::DATE_NOW => Some(number(date_math::time_clip(host.now_ms()))),
            Shortcut::DATE_GET_TIME => Some(number(date_string::date_time(vm, this)?)),
            Shortcut::DATE_SET_TIME if count == 1 => {
                let id = this.as_object()?;
                if vm.heap.kind_of(id) != ObjectKind::Date {
                    return None;
                }
                let clipped = date_math::time_clip(first.as_f64()?);
                let mut header = vm.heap.header(id);
                header.payload = clipped.to_bits();
                vm.heap.set_header(id, &header);
                Some(number(clipped))
            }
            s if (Shortcut::DATE_GET_FULL_YEAR.0..=Shortcut::DATE_GET_MILLISECONDS.0)
                .contains(&s.0) =>
            {
                let field = s.0 - Shortcut::DATE_GET_FULL_YEAR.0;
                Some(date_string::date_local_field(vm, host, field, this))
            }
            Shortcut::STRING_CALL if count == 1 => {
                if first.is_string() {
                    Some(first)
                } else if first.is_i32() {
                    vm.heap
                        .strings
                        .primitive_text(first)
                        .map(Value::from_string)
                } else {
                    None
                }
            }
            Shortcut::TO_FIXED => Some(to_fixed_short(vm, this, first)),
            Shortcut::DV_GET_F64 => Some(dv_get_f64(vm, operands)),
            Shortcut::DV_SET_F64 => Some(dv_set_f64(vm, site, operands)),
            Shortcut::TO_LOWER_CASE => Some(date_string::string_case(vm, this, false)),
            Shortcut::TO_UPPER_CASE => Some(date_string::string_case(vm, this, true)),
            Shortcut::REPLACE => Some(date_string::string_replace(vm, this, first, second)),
            _ => None,
        }
    };
    answer().unwrap_or(Value::EMPTY)
}

/// Returns the buffer, byte offset, and length of an ordinary in-bounds DataView. `None` leaves
/// detached, external, resizable, shared, tracking, or out-of-bounds views to the generic path.
#[inline]
fn fast_data_view(vm: &Vm, this: Value) -> Option<(ObjectId, usize, usize)> {
    let id = this.as_object()?;
    let parts = view_parts(vm, id)?;
    if TypedArrayKind::from_code(parts.kind).is_some() || parts.tracking {
        return None;
    }
    let info = buffer_info(vm, parts.buffer)?;
    if info.detached || info.external.is_some() || info.resizable || info.growable || info.shared {
        return None;
    }
    let start = parts.byte_offset as usize;
    let length = parts.length as usize;
    if start.checked_add(length)? > info.len as usize {
        return None;
    }
    Some((parts.buffer, start, length))
}

/// Converts an offset that is already a number without calling any conversion code. Non-numbers
/// and offsets outside the range of `u32` return `None` so the function handles them itself.
#[inline]
fn fast_dv_offset(value: Value) -> Option<u32> {
    if let Some(int) = value.as_i32() {
        return u32::try_from(int).ok();
    }
    let number = value.as_f64()?;
    if number.is_nan() {
        return Some(0);
    }
    let trunc = number.trunc();
    if !(0.0..=f64::from(u32::MAX)).contains(&trunc) {
        return None;
    }
    Some(trunc as u32)
}

/// Reads a float64 from an ordinary in-bounds DataView without the generic wrappers.
/// `Value::EMPTY` leaves every other case to the built-in function.
#[inline(never)]
fn dv_get_f64(vm: &Vm, operands: Operands) -> Value {
    let read = || -> Option<Value> {
        let (buffer, start, length) = fast_data_view(vm, operands.this)?;
        let offset = fast_dv_offset(operands.first)? as usize;
        if offset.checked_add(8)? > length {
            return None;
        }
        let at = start.checked_add(offset)?;
        let end = at.checked_add(8)?;
        let little = operands.count > 1 && ops::to_boolean(vm, operands.second);
        let payload = vm.heap.header(buffer).payload as u32;
        let data = vm.heap.array_buffers.get_raw(payload)?;
        let bytes: [u8; 8] = data.bytes.get(at..end)?.try_into().ok()?;
        let raw = if little {
            u64::from_le_bytes(bytes)
        } else {
            u64::from_be_bytes(bytes)
        };
        Some(Value::from_number(f64::from_bits(raw)))
    };
    read().unwrap_or(Value::EMPTY)
}

/// Writes a float64 to an ordinary in-bounds DataView without the generic wrappers.
/// `Value::EMPTY` leaves every other case to the built-in function.
#[inline(never)]
fn dv_set_f64(vm: &mut Vm, site: CallSite, operands: Operands) -> Value {
    let mut write = || -> Option<Value> {
        let (buffer, start, length) = fast_data_view(vm, operands.this)?;
        if buffer_is_immutable(vm, buffer) {
            return None;
        }
        let offset = fast_dv_offset(operands.first)? as usize;
        if offset.checked_add(8)? > length || !operands.second.is_number() {
            return None;
        }
        let value = operands.second.as_f64()?;
        let little = if operands.count > 2 {
            let third = vm.regs.get(site.window() + 4).copied().unwrap_or_default();
            ops::to_boolean(vm, third)
        } else {
            false
        };
        let at = start.checked_add(offset)?;
        let end = at.checked_add(8)?;
        let raw = value.to_bits();
        let bytes = if little {
            raw.to_le_bytes()
        } else {
            raw.to_be_bytes()
        };
        let payload = vm.heap.header(buffer).payload as u32;
        let mut data = vm.heap.array_buffers.get_raw_mut_same_bytes(payload)?;
        data.bytes.get_mut(at..end)?.copy_from_slice(&bytes);
        Some(Value::UNDEFINED)
    };
    write().unwrap_or(Value::EMPTY)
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
fn extreme(first: Value, second: Value, smaller: bool) -> Option<Value> {
    if Value::both_i32(first, second) {
        let (a, b) = (first.as_i32_unchecked(), second.as_i32_unchecked());
        return Some(Value::from_i32(if smaller { a.min(b) } else { a.max(b) }));
    }
    let pair = [first.as_f64()?, second.as_f64()?];
    Some(number(if smaller {
        math_ops::min(&pair)
    } else {
        math_ops::max(&pair)
    }))
}

/// Flat text is read in place. Everything else, such as a rope that has to be joined first,
/// takes the way that knows all kinds of strings.
#[inline(always)]
fn unit_at(vm: &mut Vm, id: StringId, index: i32) -> Option<u16> {
    let index = index as u32;
    match vm.heap.strings.get(id).map(|data| &data.kind) {
        Some(StringKind::Ascii(text)) => {
            let byte = text.as_bytes().get(index as usize)?;
            Some(u16::from(*byte))
        }
        Some(StringKind::Utf16(units)) => units.get(index as usize).copied(),
        _ => vm.heap.strings.unit_at(id, index),
    }
}

/// Searches a whole array, for calls that name no position. It stops at a hole, where only the
/// prototypes know the value, and leaves that and a used up budget to the function.
#[inline(never)]
fn search(vm: &mut Vm, array: Value, wanted: Value, mode: IndexEqMode) -> Option<Option<u32>> {
    let header = vm.heap.header(array.as_object()?);
    if header.kind != ObjectKind::Array || header.shape == ShapeId::DICT {
        return None;
    }
    let kind = vm.heap.elements.get(header.elements?)?;
    let found = match kind {
        ElementsKind::Sparse(_) => return None,
        ElementsKind::PackedValues(data) => {
            let finds_nan = mode == IndexEqMode::SameValueZero && wanted.is_number();
            let same = |value: Value| {
                if finds_nan && value.is_number() {
                    return Value::same_value_zero(value, wanted);
                }
                ops::strict_eq_value(vm, value, wanted)
            };
            let mut values = data.iter().copied();
            let end = values.position(|value| value.is_empty() || same(value));
            if end.is_some_and(|index| data[index].is_empty()) {
                return None;
            }
            end.map(|index| index as u32)
        }
        unboxed => index_of_dense(unboxed, wanted, 0, mode),
    };
    let visited = found.map_or(kind.len(), |index| index + 1);
    vm.charge_work(u64::from(visited)).ok()?;
    Some(found)
}

mod date_string;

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
fn payload_of(vm: &Vm, this: Value, kind: ObjectKind) -> Option<u32> {
    let (found, payload) = vm.heap.kind_payload_of(this.as_object()?);
    (found == kind).then_some(payload)
}

/// Handles `Reflect.get`, `Reflect.has`, and `Reflect.set` out-of-line so `answer` stays
/// small for arithmetic and string shortcuts. `Value::EMPTY` leaves everything to the built-in.
#[inline(never)]
fn reflect_shortcut(vm: &mut Vm, shortcut: Shortcut, site: CallSite, operands: Operands) -> Value {
    let mut reflect = || -> Option<Value> {
        let id = operands.first.as_object()?;
        let atom = match operands.second.as_symbol() {
            Some(symbol) => Atom::from_symbol(symbol),
            None => ops::string_to_atom(vm, operands.second.as_string()?),
        };
        match shortcut {
            Shortcut::REFLECT_SET => reflect_set(vm, site, operands.first, id, atom),
            Shortcut::REFLECT_HAS => plain_object::has_cached(vm, id, atom).map(bool_value),
            _ => plain_object::read_cached(vm, id, atom),
        }
    };
    reflect().unwrap_or(Value::EMPTY)
}

#[inline(always)]
fn reflect_set(
    vm: &mut Vm,
    site: CallSite,
    target: Value,
    id: ObjectId,
    atom: Atom,
) -> Option<Value> {
    let count = usize::from(site.argc);
    let first = site.window() + 2;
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
        let checked = FLAG_EXTENSIBLE | FLAG_IS_PROTO | FLAG_FROZEN | FLAG_SEALED;
        if header.flags & checked != FLAG_EXTENSIBLE {
            return None;
        }
        let index = super::super::property_cold::atom_index(vm, atom)?;
        if !same_target && !super::trap::defines_on(vm, receiver, id) {
            return None;
        }
        vm.heap.elements.overwrite(header.elements?, index, value)?;
        return Some(Value::TRUE);
    }
    let direct = same_target
        || (super::trap::defines_on(vm, receiver, id)
            && super::super::property_cold::atom_index(vm, atom).is_none());
    (direct && plain_object::assign(vm, id, atom, value)).then_some(Value::TRUE)
}

#[inline(never)]
fn weak_map_lookup(vm: &Vm, this: Value, key: Value, has_only: bool) -> Value {
    let lookup = || -> Option<Value> {
        let map = payload_of(vm, this, ObjectKind::WeakMap)?;
        key.as_object()?;
        let data = vm.heap.weak_maps.get_raw(map)?;
        let entry = data.entries.get(&key).copied();
        Some(if has_only {
            bool_value(entry.is_some())
        } else {
            entry.unwrap_or(Value::UNDEFINED)
        })
    };
    lookup().unwrap_or(Value::EMPTY)
}

/// Formats primitive numbers with small integer digit counts without a full
/// builtin call, leaving boxing, large magnitudes and errors to `number_to_fixed`.
#[inline(never)]
fn to_fixed_short(vm: &mut Vm, this: Value, digits: Value) -> Value {
    let mut format = || -> Option<Value> {
        let value = this.as_f64()?;
        let digits = if digits.is_undefined() {
            0
        } else {
            u32::try_from(digits.as_i32()?).ok()?
        };
        let mut buffer = [0; number_ops::FIXED_DIGITS];
        let text = number_ops::short_fixed(value, digits, &mut buffer)?;
        Some(Value::from_string(vm.heap.strings.intern_ascii(text)))
    };
    format().unwrap_or(Value::EMPTY)
}
