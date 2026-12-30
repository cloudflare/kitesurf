// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-call leaf shortcuts and fast direct-return dispatch for the hottest built-ins.
//! Keeps `call_leaf_slot` free of calls and avoids extra hops on every other shortcut.

use crate::builtins::array_ops::{IndexEqMode, search_shortcut_fwd};
use crate::builtins::collections::{keyed, weak};
use crate::builtins::{date_math, math_ops, number_ops};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::platform::math;
use crate::string::{BUFFER_PARENT, JsStringData};
use crate::value::{ShapeId, StringId, Value};

use super::super::super::fast_ops::{pop_array_element, push_array_element};
use super::super::super::packed::Packed;
use super::super::rounds::Method;
use super::super::super::{Vm, plain_object};
use super::{
    SHORTCUT_DIRECT, SHORTCUT_MAP, Shortcut, bool_value, number, object_payload_of, payload_of,
    unit_at_fallback,
};

#[cfg(test)]
#[path = "hot_tests.rs"]
mod hot_tests;

pub(in crate::vm::call) enum HotOutcome {
    Done(Packed),
    Fallback,
    Rest,
}

#[inline(always)]
fn flat_byte_at(data: &JsStringData, index: usize) -> Option<Option<u16>> {
    match data {
        JsStringData::AsciiShort { hi, bytes, .. } => {
            let len = usize::from(*hi >> 4);
            Some(if index < len {
                bytes.get(index).copied().map(u16::from)
            } else {
                None
            })
        }
        JsStringData::AsciiLong { text, .. } => {
            Some(text.as_bytes().get(index).copied().map(u16::from))
        }
        JsStringData::Latin1 { bytes, .. } => Some(bytes.get(index).copied().map(u16::from)),
        _ => None,
    }
}

#[inline(always)]
fn unit_at_leaf(vm: &Vm, id: StringId, index: i32) -> Option<Option<u16>> {
    let index = index as u32;
    if !id.is_gc_managed() {
        return Some((index == 0 && id.0 != 0).then(|| (id.0 - 1) as u16));
    }
    let data = vm.heap.strings.get(id)?;
    if let Some(found) = flat_byte_at(data, index as usize) {
        return Some(found);
    }
    match data {
        JsStringData::Utf16 { units, .. } => Some(units.get(index as usize).copied()),
        &JsStringData::Slice {
            parent, start, len, ..
        } if parent == BUFFER_PARENT => {
            if index >= len {
                return Some(None);
            }
            Some(
                vm.heap
                    .strings
                    .buffer_byte(start, index as usize)
                    .map(u16::from),
            )
        }
        &JsStringData::Slice {
            parent, start, len, ..
        } if parent.is_gc_managed() => {
            if index >= len {
                return Some(None);
            }
            let at = (start + index) as usize;
            let parent_data = vm.heap.strings.get(parent)?;
            if let Some(found) = flat_byte_at(parent_data, at) {
                return Some(found);
            }
            match parent_data {
                JsStringData::Utf16 { units, .. } => Some(units.get(at).copied()),
                &JsStringData::Slice {
                    parent: p,
                    start: s,
                    ..
                } if p == BUFFER_PARENT => Some(vm.heap.strings.buffer_byte(s, at).map(u16::from)),
                _ => None,
            }
        }
        _ => None,
    }
}

#[inline(always)]
fn read_arg1(vm: &Vm, window: usize, argc: u8) -> Option<Value> {
    (argc >= 1).then(|| vm.regs.get(window + 2).copied())?
}

#[inline(always)]
fn read_args2(vm: &Vm, window: usize, argc: u8) -> Option<(Value, Value)> {
    if argc < 2 {
        return None;
    }
    let &[first, second] = vm.regs.get(window + 2..window + 4)? else {
        return None;
    };
    Some((first, second))
}

#[inline(always)]
fn read_this_arg1(vm: &Vm, window: usize, argc: u8) -> Option<(Value, Value)> {
    let base = window + 1;
    if argc >= 1 {
        let &[this, first] = vm.regs.get(base..base + 2)? else {
            return None;
        };
        Some((this, first))
    } else {
        Some((*vm.regs.get(base)?, Value::UNDEFINED))
    }
}

#[inline(always)]
fn read_this_args2(vm: &Vm, window: usize, argc: u8) -> Option<(Value, Value, Value)> {
    let base = window + 1;
    match argc {
        1 => {
            let &[this, first] = vm.regs.get(base..base + 2)? else {
                return None;
            };
            Some((this, first, Value::UNDEFINED))
        }
        0 => Some((*vm.regs.get(base)?, Value::UNDEFINED, Value::UNDEFINED)),
        _ => {
            let &[this, first, second] = vm.regs.get(base..base + 3)? else {
                return None;
            };
            Some((this, first, second))
        }
    }
}

#[inline(always)]
fn arg_or_undef(vm: &Vm, window: usize, argc: u8) -> Value {
    if argc >= 1 {
        vm.regs.get(window + 2).copied().unwrap_or(Value::UNDEFINED)
    } else {
        Value::UNDEFINED
    }
}

#[inline(always)]
fn args2_or_undef(vm: &Vm, window: usize, argc: u8) -> (Value, Value) {
    if argc >= 2 {
        match vm.regs.get(window + 2..window + 4) {
            Some(&[first, second]) => (first, second),
            _ => (Value::UNDEFINED, Value::UNDEFINED),
        }
    } else if argc == 1 {
        (
            vm.regs.get(window + 2).copied().unwrap_or(Value::UNDEFINED),
            Value::UNDEFINED,
        )
    } else {
        (Value::UNDEFINED, Value::UNDEFINED)
    }
}

#[inline(always)]
fn done_or_fallback(value: Value) -> HotOutcome {
    if !value.is_empty() {
        HotOutcome::Done(Packed::from_bits(value.to_bits()))
    } else {
        HotOutcome::Fallback
    }
}

#[inline(always)]
fn finish_str_unit_leaf(sc: u32, unit: Option<u16>) -> Value {
    if sc == Shortcut::CHAR_CODE_AT.0 {
        return unit.map_or(Value::from_f64(f64::NAN), |u| Value::from_i32(i32::from(u)));
    }
    let Some(u) = unit else {
        return if sc == Shortcut::CHAR_AT.0 {
            Value::from_string(StringId::EMPTY)
        } else {
            Value::UNDEFINED
        };
    };
    if sc == Shortcut::CODE_POINT_AT.0 {
        if u.wrapping_sub(0xD800) > 0x3FF {
            Value::from_i32(i32::from(u))
        } else {
            Value::EMPTY
        }
    } else if u < 128 {
        Value::from_string(StringId(u32::from(u) + 1))
    } else {
        Value::EMPTY
    }
}

#[inline(never)]
fn math_extreme_many(vm: &Vm, window: usize, argc: u8, is_min: bool) -> Value {
    let Some(args) = vm.regs.get(window + 2..window + 2 + usize::from(argc)) else {
        return Value::EMPTY;
    };
    let mut acc = if is_min {
        f64::INFINITY
    } else {
        f64::NEG_INFINITY
    };
    for &value in args {
        let Some(number_value) = value.as_f64() else {
            return Value::EMPTY;
        };
        acc = if is_min {
            math_ops::extreme::<true>(acc, number_value)
        } else {
            math_ops::extreme::<false>(acc, number_value)
        };
    }
    number(acc)
}

/// Runs pure zero-call leaf shortcuts `0x80..=0x9B` directly from the caller's register window.
/// Shares `number()` across math arms so `call_leaf_slot` stays small with zero spills.
#[inline(always)]
pub(in crate::vm::call) fn run_leaf(vm: &Vm, window: u32, argc_sc: u32) -> Value {
    let window = window as usize;
    let argc = argc_sc as u8;
    let sc = argc_sc >> 8;
    match Shortcut(sc) {
        Shortcut::FLOOR | Shortcut::CEIL | Shortcut::TRUNC | Shortcut::ROUND | Shortcut::SQRT => {
            let Some(first) = read_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            if sc == Shortcut::SQRT.0 {
                let Some(exact) = first.as_f64() else {
                    return Value::EMPTY;
                };
                return number(math::sqrt(exact));
            }
            if first.is_i32() {
                return first;
            }
            if !first.is_f64() {
                return Value::EMPTY;
            }
            let exact = first.as_f64_unchecked();
            let out = match Shortcut(sc) {
                Shortcut::FLOOR => math::floor(exact),
                Shortcut::CEIL => math::ceil(exact),
                Shortcut::TRUNC => math::trunc(exact),
                _ => math_ops::round(exact),
            };
            number(out)
        }
        Shortcut::ABS => {
            let Some(first) = read_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            match first.as_i32() {
                Some(int) => Value::from_u32(int.unsigned_abs()),
                None => first
                    .as_f64()
                    .map_or(Value::EMPTY, |value| number(value.abs())),
            }
        }
        Shortcut::MIN | Shortcut::MAX if argc == 2 => {
            let Some((first, second)) = read_args2(vm, window, argc) else {
                return Value::EMPTY;
            };
            if Value::both_i32(first, second) {
                let (a, b) = (first.as_i32_unchecked(), second.as_i32_unchecked());
                return Value::from_i32(if sc == Shortcut::MIN.0 {
                    a.min(b)
                } else {
                    a.max(b)
                });
            }
            let (Some(a), Some(b)) = (first.as_f64(), second.as_f64()) else {
                return Value::EMPTY;
            };
            let out = if sc == Shortcut::MIN.0 {
                math_ops::extreme::<true>(a, b)
            } else {
                math_ops::extreme::<false>(a, b)
            };
            number(out)
        }
        Shortcut::MIN | Shortcut::MAX if argc >= 3 => {
            math_extreme_many(vm, window, argc, sc == Shortcut::MIN.0)
        }
        Shortcut::IMUL => {
            let Some((first, second)) = read_args2(vm, window, argc) else {
                return Value::EMPTY;
            };
            if Value::both_i32(first, second) {
                Value::from_i32(
                    first
                        .as_i32_unchecked()
                        .wrapping_mul(second.as_i32_unchecked()),
                )
            } else {
                Value::EMPTY
            }
        }
        Shortcut::CHAR_CODE_AT
        | Shortcut::CHAR_AT
        | Shortcut::CODE_POINT_AT
        | Shortcut::STRING_AT => {
            if argc == 0 {
                return Value::EMPTY;
            }
            let Some(&[this, first]) = vm.regs.get(window + 1..window + 3) else {
                return Value::EMPTY;
            };
            let (Some(id), Some(mut index)) = (this.as_string(), first.as_i32()) else {
                return Value::EMPTY;
            };
            if index < 0 && sc == Shortcut::STRING_AT.0 {
                let shifted = i64::from(vm.heap.strings.len(id)) + i64::from(index);
                if shifted < 0 {
                    return Value::UNDEFINED;
                }
                index = shifted as i32;
            }
            let Some(unit) = unit_at_leaf(vm, id, index) else {
                return Value::EMPTY;
            };
            finish_str_unit_leaf(sc, unit)
        }
        Shortcut::DATE_GET_TIME => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some(id) = this.as_object() else {
                return Value::EMPTY;
            };
            let Some(&[payload, word]) = vm.heap.cells.get(id.raw() as usize + 1) else {
                return Value::EMPTY;
            };
            if (word >> 16) & 0xFF != ObjectKind::Date as u64 {
                return Value::EMPTY;
            }
            number(f64::from_bits(payload))
        }
        Shortcut::NUMBER_IS_FINITE | Shortcut::NUMBER_IS_INTEGER | Shortcut::NUMBER_IS_NAN => {
            let Some(first) = read_arg1(vm, window, argc) else {
                return Value::FALSE;
            };
            if sc == Shortcut::NUMBER_IS_NAN.0 {
                return bool_value(first.is_f64() && first.as_f64_unchecked().is_nan());
            }
            if first.is_i32() {
                return Value::TRUE;
            }
            if !first.is_f64() {
                return Value::FALSE;
            }
            let n = first.as_f64_unchecked();
            bool_value(if sc == Shortcut::NUMBER_IS_FINITE.0 {
                n.is_finite()
            } else {
                n.is_finite() && math::trunc(n) == n
            })
        }
        Shortcut::IS_ARRAY => {
            let Some(first) = read_arg1(vm, window, argc) else {
                return Value::FALSE;
            };
            let Some(id) = first.as_object() else {
                return Value::FALSE;
            };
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
            bool_value(kind == ObjectKind::Array as u64)
        }
        Shortcut::OBJECT_VALUE_OF => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            if this.is_object() { this } else { Value::EMPTY }
        }
        Shortcut::FROM_CHAR_CODE if argc == 1 => {
            let Some(first) = read_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            let Some(int) = first.as_i32() else {
                return Value::EMPTY;
            };
            let unit = int as u16;
            if unit < 128 {
                Value::from_string(StringId(u32::from(unit) + 1))
            } else {
                Value::EMPTY
            }
        }
        Shortcut::DATE_GET_FULL_YEAR
        | Shortcut::DATE_GET_MONTH
        | Shortcut::DATE_GET_DATE
        | Shortcut::DATE_GET_DAY
        | Shortcut::DATE_GET_HOURS
        | Shortcut::DATE_GET_MINUTES
        | Shortcut::DATE_GET_SECONDS
        | Shortcut::DATE_GET_MILLISECONDS => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some(id) = this.as_object() else {
                return Value::EMPTY;
            };
            let Some(&[payload, word]) = vm.heap.cells.get(id.raw() as usize + 1) else {
                return Value::EMPTY;
            };
            if (word >> 16) & 0xFF != ObjectKind::Date as u64 {
                return Value::EMPTY;
            }
            vm.date_cache
                .get_field(payload, sc - Shortcut::DATE_GET_FULL_YEAR.0)
        }
        _ => Value::EMPTY,
    }
}

#[inline(always)]
fn call_forward_hot(vm: &mut Vm, window: usize, argc: u8) -> Option<Packed> {
    let (target, this, first, _second) = match argc {
        2 => {
            let &[t, this, first] = vm.regs.get(window + 1..window + 4)? else {
                return None;
            };
            (t, this, first, Value::UNDEFINED)
        }
        1 => {
            let &[t, this] = vm.regs.get(window + 1..window + 3)? else {
                return None;
            };
            (t, this, Value::UNDEFINED, Value::UNDEFINED)
        }
        3 => {
            let &[t, this, first, second] = vm.regs.get(window + 1..window + 5)? else {
                return None;
            };
            (t, this, first, second)
        }
        _ => return None,
    };
    let target_id = target.as_object()?;
    let &[payload, word] = vm.heap.cells.get(target_id.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::NativeFn as u64 {
        return None;
    }
    let target_sc = (payload >> 32) as u32;
    if target_sc == Shortcut::HAS_OWN_PROPERTY.0 {
        let found = plain_object::has_own(vm, this, first)?;
        return Some(Packed::from_bits(bool_value(found).to_bits()));
    }
    if target_sc == Shortcut::OBJ_TO_STRING.0 {
        let val = super::to_string::object_to_string(vm, this);
        return (!val.is_empty()).then(|| Packed::from_bits(val.to_bits()));
    }
    if Shortcut::is_leaf(target_sc) {
        let packed_sc = u32::from(argc - 1) | (target_sc << 8);
        let val = super::super::call_leaf_slot(vm, (window + 1) as u32, packed_sc);
        return (!val.is_empty()).then(|| Packed::from_bits(val.to_bits()));
    }
    if Shortcut::is_map(target_sc) {
        let packed_sc = u32::from(argc - 1) | (target_sc << 8);
        let val = super::super::call_map_slot(vm, (window + 1) as u32, packed_sc);
        return (!val.is_empty()).then(|| Packed::from_bits(val.to_bits()));
    }
    None
}

#[inline(always)]
fn global_num_pred(vm: &Vm, is_nan: bool, first: Value) -> HotOutcome {
    let number = if first.is_undefined() {
        f64::NAN
    } else if first.is_i32() || first.is_bool() || first.is_null() {
        0.0
    } else if first.is_f64() {
        first.as_f64_unchecked()
    } else if let Some(id) = first.as_string() {
        vm.heap.strings.with_text(id, number_ops::string_to_number)
    } else {
        return HotOutcome::Fallback;
    };
    let result = if is_nan {
        number.is_nan()
    } else {
        number.is_finite()
    };
    HotOutcome::Done(Packed::from_bits(bool_value(result).to_bits()))
}

#[inline(always)]
fn run_hot_direct(vm: &mut Vm, window: usize, argc: u8, sc: u32) -> HotOutcome {
    match Shortcut(sc) {
        Shortcut::CHAR_CODE_AT => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            let (Some(id), Some(index)) = (this.as_string(), first.as_i32()) else {
                return HotOutcome::Fallback;
            };
            let val = unit_at_fallback(vm, id, index as u32)
                .map_or(Value::from_f64(f64::NAN), |u| Value::from_i32(i32::from(u)));
            HotOutcome::Done(Packed::from_bits(val.to_bits()))
        }
        Shortcut::CHAR_AT
        | Shortcut::CODE_POINT_AT
        | Shortcut::FROM_CHAR_CODE
        | Shortcut::DATE_GET_FULL_YEAR
        | Shortcut::DATE_GET_MONTH
        | Shortcut::DATE_GET_DATE
        | Shortcut::DATE_GET_DAY
        | Shortcut::DATE_GET_HOURS
        | Shortcut::DATE_GET_MINUTES
        | Shortcut::DATE_GET_SECONDS
        | Shortcut::DATE_GET_MILLISECONDS => HotOutcome::Rest,
        Shortcut::PUSH if argc != 1 => HotOutcome::Rest,
        _ => {
            let packed_sc = u32::from(argc) | (sc << 8);
            let val = if sc & SHORTCUT_MAP == 0 {
                super::super::call_leaf_slot(vm, window as u32, packed_sc)
            } else {
                super::super::call_map_slot(vm, window as u32, packed_sc)
            };
            done_or_fallback(val)
        }
    }
}

#[cfg(not(feature = "local-math-cold"))]
#[inline(always)]
fn math_unary_host(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: usize,
    first: Value,
    site_bits: u64,
) -> u64 {
    let resume_pc = (site_bits >> 32) as u32;
    let Some(frame) = vm.frames.last_mut() else {
        return Value::EMPTY.to_bits();
    };
    frame.set_pc(resume_pc);
    let Some(name) = crate::builtins::math::unary_name(index) else {
        return Value::EMPTY.to_bits();
    };
    let Some(result) = host.host_call_builtin(vm, "Math", name, Value::UNDEFINED, &[first]) else {
        return Value::EMPTY.to_bits();
    };
    match result {
        Ok(value) => value.to_bits(),
        Err(error) => {
            let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
            Packed::from_call(super::super::fail_call(vm, instr_pc, error)).to_bits()
        }
    }
}

/// Dispatches unary `Math` shortcuts `MATH_ACOS..=MATH_SIGN` for numeric first arguments.
/// Keeps non-leaf math and host calls out of `call_leaf_slot` so leaf shortcuts stay spill-free.
#[inline(never)]
fn math_unary_hot(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, site_bits: u64, win_sc: u64) -> u64 {
    let window = win_sc as u32 as usize;
    let sc = (win_sc >> 32) as u32;
    let argc = (site_bits >> 8) as u8;
    let Some(first) = read_arg1(vm, window, argc) else {
        return Value::EMPTY.to_bits();
    };
    let Some(exact) = first.as_f64() else {
        return Value::EMPTY.to_bits();
    };
    if sc == Shortcut::MATH_FROUND.0 {
        return number(math_ops::fround(exact)).to_bits();
    }
    if sc == Shortcut::MATH_SIGN.0 {
        return number(math_ops::sign(exact)).to_bits();
    }
    let index = (sc - Shortcut::MATH_ACOS.0) as usize;
    #[cfg(feature = "local-math-cold")]
    {
        let _ = (host, site_bits);
        let out = match Shortcut(sc) {
            Shortcut::MATH_SIN => math_ops::sin(exact),
            Shortcut::MATH_COS => math_ops::cos(exact),
            _ => crate::builtins::math::eval_unary_local(index, exact),
        };
        number(out).to_bits()
    }
    #[cfg(not(feature = "local-math-cold"))]
    {
        let _ = exact;
        math_unary_host(vm, host, index, first, site_bits)
    }
}

/// Calls an unmarked stateless built-in directly from the caller's window.
/// Returns one word (`Value::EMPTY` on fallback), so that its caller needs no stack frame.
#[inline(never)]
fn run_general_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
    win_sc: u64,
) -> u64 {
    let Some(id) = callee.as_object() else {
        return Value::EMPTY.to_bits();
    };
    let Some(native) = super::Native::find(vm, id) else {
        return Value::EMPTY.to_bits();
    };
    let argc = (site_bits >> 8) as u8;
    if native.forwards() || native.has_state || usize::from(argc) > super::FAST_ARGS {
        return Value::EMPTY.to_bits();
    }
    let window = win_sc as u32 as usize;
    let Some(entry) = vm.natives.get(native.index as usize).copied() else {
        return Value::EMPTY.to_bits();
    };
    let resume_pc = (site_bits >> 32) as u32;
    let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
    let caller_base = window - usize::from(site_bits as u8);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    super::super::set_reg(vm, window, callee);
    vm.safe_point(host);
    let (this, first, second) = super::read_operands(vm, window, argc);
    let extra = window + 4;
    let get = |at: usize| vm.regs.get(at).copied().unwrap_or_default();
    let few = [first, second, get(extra), get(extra + 1)];
    match entry.invoke(vm, host, this, &few[..usize::from(argc)]) {
        Ok(value) => value.to_bits(),
        Err(error) => {
            let site = super::super::CallSite {
                caller_base,
                a: site_bits as u8,
                argc,
                instr_pc,
                resume_pc,
            };
            Packed::from_call(super::failed(vm, host, native, site, error)).to_bits()
        }
    }
}

/// Handles the hottest non-leaf shortcuts directly before `read_operands_fast`.
/// Returns `Rest` to stay one-hop in `call_known_slot` for all remaining shortcuts.
#[inline(always)]
pub(in crate::vm::call) fn run_hot(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
    win_sc: u64,
) -> HotOutcome {
    let sc = (win_sc >> 32) as u32;
    if sc == 0 {
        let bits = run_general_native(vm, host, callee, site_bits, win_sc);
        return if bits != Value::EMPTY.to_bits() {
            HotOutcome::Done(Packed::from_bits(bits))
        } else {
            HotOutcome::Fallback
        };
    }
    if sc == Shortcut::DATE_NOW.0 {
        let val = number(date_math::time_clip(host.now_ms()));
        return HotOutcome::Done(Packed::from_bits(val.to_bits()));
    }
    let window = win_sc as u32 as usize;
    let argc = (site_bits >> 8) as u8;
    if sc & SHORTCUT_DIRECT != 0 {
        return run_hot_direct(vm, window, argc, sc);
    }
    if sc.wrapping_sub(Shortcut::MATH_ACOS.0) <= (Shortcut::MATH_SIGN.0 - Shortcut::MATH_ACOS.0) {
        let bits = math_unary_hot(vm, host, site_bits, win_sc);
        return if bits != Value::EMPTY.to_bits() {
            HotOutcome::Done(Packed::from_bits(bits))
        } else {
            HotOutcome::Fallback
        };
    }
    match Shortcut(sc) {
        Shortcut::FN_CALL | Shortcut::FN_CALL_NATIVE => match call_forward_hot(vm, window, argc) {
            Some(packed) => HotOutcome::Done(packed),
            None => HotOutcome::Rest,
        },
        Shortcut::INDEX_OF if argc == 1 => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            done_or_fallback(search_shortcut_fwd(vm, this, first, IndexEqMode::StrictEq))
        }
        Shortcut::INCLUDES if argc == 1 => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            done_or_fallback(search_shortcut_fwd(
                vm,
                this,
                first,
                IndexEqMode::SameValueZero,
            ))
        }
        Shortcut::GLOBAL_IS_NAN => global_num_pred(vm, true, arg_or_undef(vm, window, argc)),
        Shortcut::GLOBAL_IS_FINITE => global_num_pred(vm, false, arg_or_undef(vm, window, argc)),
        Shortcut::PARSE_INT => {
            let Some(first) = read_arg1(vm, window, argc) else {
                return HotOutcome::Done(Packed::from_bits(Value::from_f64(f64::NAN).to_bits()));
            };
            let second = if argc >= 2 {
                vm.regs.get(window + 3).copied().unwrap_or(Value::UNDEFINED)
            } else {
                Value::UNDEFINED
            };
            let val = super::parse::parse_int_leaf(vm, argc, first, second);
            if !val.is_empty() {
                HotOutcome::Done(Packed::from_bits(val.to_bits()))
            } else {
                done_or_fallback(super::parse::parse_int_shortcut(vm, argc, first, second))
            }
        }
        Shortcut::OBJECT_ASSIGN => {
            if argc != 2 {
                return HotOutcome::Fallback;
            }
            let Some((first, second)) = read_args2(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            if let (Some(dest), Some(from)) = (first.as_object(), second.as_object())
                && crate::builtins::object::copy::assign_empty_plain(vm, dest, from)
            {
                HotOutcome::Done(Packed::from_bits(first.to_bits()))
            } else {
                HotOutcome::Fallback
            }
        }
        Shortcut::PROMISE_THEN | Shortcut::PROMISE_CATCH | Shortcut::PROMISE_RESOLVE => {
            let Some((this, first, second)) = read_this_args2(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            let bits = crate::builtins::promise::call_shortcut(
                vm,
                host,
                sc - Shortcut::PROMISE_THEN.0,
                this,
                first,
                second,
            );
            done_or_fallback(Value(bits))
        }
        Shortcut(75) | Shortcut(76) => {
            let is_map = sc == Shortcut::round(Method::FOR_EACH_ENTRY).0;
            if crate::builtins::collections::empty_foreach_shortcut(vm, window, argc, is_map) {
                HotOutcome::Done(Packed::from_bits(Value::UNDEFINED.to_bits()))
            } else {
                HotOutcome::Rest
            }
        }
        Shortcut(110) => {
            let array = crate::vm::array_from_direct_shortcut(vm, window, argc);
            if !array.is_empty() {
                HotOutcome::Done(Packed::from_bits(array.to_bits()))
            } else {
                HotOutcome::Rest
            }
        }
        _ => HotOutcome::Rest,
    }
}

/// Runs mutating and map shortcuts `0xC0..=0xD4` without host or frame-site parameters.
/// Keeps collection calls off `call_known_slot`'s large frame while preserving one-hop speed.
#[inline(always)]
pub(in crate::vm::call) fn run_map(vm: &mut Vm, window: u32, argc_sc: u32) -> Value {
    let window = window as usize;
    let argc = argc_sc as u8;
    let sc = argc_sc >> 8;
    match Shortcut(sc) {
        Shortcut::MAP_GET => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some(map) = payload_of(vm, this, ObjectKind::Map) else {
                return Value::EMPTY;
            };
            keyed::map_get(vm, map, arg_or_undef(vm, window, argc))
        }
        Shortcut::MAP_HAS => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some(map) = payload_of(vm, this, ObjectKind::Map) else {
                return Value::EMPTY;
            };
            bool_value(keyed::map_has(vm, map, arg_or_undef(vm, window, argc)))
        }
        Shortcut::MAP_SET => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some((id, map)) = object_payload_of(vm, this, ObjectKind::Map) else {
                return Value::EMPTY;
            };
            let (first, second) = args2_or_undef(vm, window, argc);
            keyed::map_store_obj(vm, id, map, first, second);
            this
        }
        Shortcut::SET_HAS => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some(set) = payload_of(vm, this, ObjectKind::Set) else {
                return Value::EMPTY;
            };
            bool_value(keyed::set_has(vm, set, arg_or_undef(vm, window, argc)))
        }
        Shortcut::SET_ADD => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some((id, set)) = object_payload_of(vm, this, ObjectKind::Set) else {
                return Value::EMPTY;
            };
            let first = arg_or_undef(vm, window, argc);
            keyed::set_add_obj(vm, id, set, first);
            this
        }
        Shortcut::WEAK_MAP_GET | Shortcut::WEAK_MAP_HAS => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            weak::weak_map_shortcut(vm, this, first, sc == Shortcut::WEAK_MAP_HAS.0)
        }
        Shortcut::WEAK_SET_HAS => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            weak::weak_set_shortcut(vm, this, first)
        }
        Shortcut::WEAK_SET_ADD => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            weak::weak_set_add_shortcut(vm, this, first)
        }
        Shortcut::PUSH if argc == 1 => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            let Some(array) = this.as_object() else {
                return Value::EMPTY;
            };
            push_array_element(vm, array, first)
        }
        Shortcut::POP => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            let Some(array) = this.as_object() else {
                return Value::EMPTY;
            };
            pop_array_element(vm, array)
        }
        Shortcut::HAS_OWN_PROPERTY => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            plain_object::has_own(vm, this, first).map_or(Value::EMPTY, bool_value)
        }
        Shortcut::HAS_OWN => {
            let Some((first, second)) = read_args2(vm, window, argc) else {
                return Value::EMPTY;
            };
            plain_object::has_own(vm, first, second).map_or(Value::EMPTY, bool_value)
        }
        Shortcut::STRING_SPLIT => {
            crate::builtins::string::extra::split_shortcut_window(vm, window, argc)
        }
        Shortcut::OBJECT_KEYS => {
            let Some(id) = read_arg1(vm, window, argc).and_then(Value::as_object) else {
                return Value::EMPTY;
            };
            crate::builtins::object::copy::copy_cached_keys(vm, id)
        }
        Shortcut::OBJECT_ENTRIES => {
            let Some(id) = read_arg1(vm, window, argc).and_then(Value::as_object) else {
                return Value::EMPTY;
            };
            crate::builtins::object::copy::entries_shortcut(vm, id)
        }
        Shortcut::ARRAY_SLICE => {
            let Some((this, first, second)) = read_this_args2(vm, window, argc) else {
                return Value::EMPTY;
            };
            crate::builtins::array::concat::slice_fast(vm, this, first, second)
        }
        Shortcut::ARRAY_CONCAT if argc == 1 => {
            let Some((this, other)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            crate::builtins::array::concat::concat_fast(vm, this, other)
        }
        Shortcut::JSON_PARSE if argc == 1 => {
            let Some(id) = read_arg1(vm, window, argc).and_then(Value::as_string) else {
                return Value::EMPTY;
            };
            crate::builtins::json::json_parse_shortcut(vm, id)
        }
        Shortcut::DATE_SET_TIME if argc == 1 => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return Value::EMPTY;
            };
            super::date_string::date_set_time(vm, this, first)
        }
        Shortcut::BIND => {
            let Some((this, first, second)) = read_this_args2(vm, window, argc) else {
                return Value::EMPTY;
            };
            crate::builtins::function::bind_plain_closure(vm, window, argc, this, first, second)
        }
        Shortcut::MAP_KEYS_ITER | Shortcut::MAP_VALUES_ITER | Shortcut::MAP_ENTRIES_ITER => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            crate::builtins::collections::map_iterator_shortcut(
                vm,
                this,
                sc - Shortcut::MAP_KEYS_ITER.0,
            )
        }
        Shortcut::SET_VALUES_ITER | Shortcut::SET_ENTRIES_ITER => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            crate::builtins::collections::set_iterator_shortcut(
                vm,
                this,
                sc - Shortcut::SET_VALUES_ITER.0,
            )
        }
        Shortcut::MAP_ITER_NEXT => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            crate::builtins::collections::iter_next_shortcut(vm, this, true)
        }
        Shortcut::SET_ITER_NEXT => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            crate::builtins::collections::iter_next_shortcut(vm, this, false)
        }
        Shortcut::ARRAY_ITER_NEXT => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            crate::builtins::array::array_iter_next_shortcut(vm, this)
        }
        Shortcut::ARRAY_VALUES_ITER => {
            let Some(&this) = vm.regs.get(window + 1) else {
                return Value::EMPTY;
            };
            crate::builtins::array::array_values_iter_shortcut(vm, this)
        }
        _ => Value::EMPTY,
    }
}

/// Handles `Rest` shortcuts after `run_hot` without a second Wasm call boundary.
/// Keeps the full shortcut tail one-hop inside `call_known_slot`.
#[inline(always)]
pub(in crate::vm::call) fn run_rest(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
    win_sc: u64,
) -> Packed {
    let window = win_sc as u32 as usize;
    let mut arg_window = window;
    let mut shortcut = Shortcut((win_sc >> 32) as u32);
    let mut eff_site = site_bits;
    if shortcut == Shortcut::FN_CALL || shortcut == Shortcut::FN_CALL_NATIVE {
        if let Some((target_sc, shifted)) =
            super::super::forward::try_unwrap_shortcut(vm, callee, window, site_bits)
        {
            shortcut = target_sc;
            arg_window = window + 1;
            eff_site = shifted;
        } else {
            return super::super::known::call_known_fallback(vm, host, callee, site_bits);
        }
    }
    if shortcut.0 >= 2 {
        let packed = super::run_shortcut(vm, host, shortcut, window, arg_window, eff_site);
        if packed != Value::EMPTY.to_bits() {
            return Packed::from_bits(packed);
        }
    }
    super::super::known::call_known_fallback(vm, host, callee, site_bits)
}
