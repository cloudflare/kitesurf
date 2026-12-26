// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-call leaf shortcuts and fast direct-return dispatch for the hottest built-ins.
//! Keeps `call_leaf_slot` free of calls and avoids extra hops on every other shortcut.

use crate::builtins::array_ops::{IndexEqMode, search_shortcut_fwd};
use crate::builtins::collections::{keyed, weak};
use crate::builtins::{date_math, math_ops};
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::string::{BUFFER_PARENT, JsStringData};
use crate::value::{StringId, Value};

use super::super::super::fast_ops::push_array_element;
use super::super::super::packed::Packed;
use super::super::super::{Vm, plain_object};
use super::{Shortcut, bool_value, number, object_payload_of, payload_of, unit_at_fallback};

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

/// Runs pure zero-call shortcuts `2..=11` directly from the caller's register window.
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
                return number(exact.sqrt());
            }
            if first.is_i32() {
                return first;
            }
            if !first.is_f64() {
                return Value::EMPTY;
            }
            let exact = first.as_f64_unchecked();
            let out = match Shortcut(sc) {
                Shortcut::FLOOR => exact.floor(),
                Shortcut::CEIL => exact.ceil(),
                Shortcut::TRUNC => exact.trunc(),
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
        Shortcut::CHAR_CODE_AT => {
            if argc == 0 {
                return Value::EMPTY;
            }
            let Some(&[this, first]) = vm.regs.get(window + 1..window + 3) else {
                return Value::EMPTY;
            };
            let (Some(id), Some(index)) = (this.as_string(), first.as_i32()) else {
                return Value::EMPTY;
            };
            let Some(unit) = unit_at_leaf(vm, id, index) else {
                return Value::EMPTY;
            };
            unit.map_or(Value::from_f64(f64::NAN), |u| Value::from_i32(i32::from(u)))
        }
        _ => Value::EMPTY,
    }
}

#[inline(always)]
fn call_forward_hot(vm: &mut Vm, callee: Value, window: usize, argc: u8) -> Option<Packed> {
    if callee.as_object() != vm.intrinsics.function_call {
        return None;
    }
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
    if target_sc.wrapping_sub(2) <= 9 {
        let packed_sc = u32::from(argc - 1) | (target_sc << 8);
        let val = super::super::call_leaf_slot(vm, (window + 1) as u32, packed_sc);
        return (!val.is_empty()).then(|| Packed::from_bits(val.to_bits()));
    }
    if target_sc.wrapping_sub(22) <= 6 {
        let packed_sc = u32::from(argc - 1) | (target_sc << 8);
        let val = super::super::call_map_slot(vm, (window + 1) as u32, packed_sc);
        return (!val.is_empty()).then(|| Packed::from_bits(val.to_bits()));
    }
    None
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
        return HotOutcome::Fallback;
    }
    if sc == Shortcut::DATE_NOW.0 {
        let val = number(date_math::time_clip(host.now_ms()));
        return HotOutcome::Done(Packed::from_bits(val.to_bits()));
    }
    let window = win_sc as u32 as usize;
    let argc = (site_bits >> 8) as u8;
    match Shortcut(sc) {
        Shortcut::FORWARD => match call_forward_hot(vm, callee, window, argc) {
            Some(packed) => HotOutcome::Done(packed),
            None => HotOutcome::Rest,
        },
        Shortcut::FLOOR
        | Shortcut::CEIL
        | Shortcut::TRUNC
        | Shortcut::ROUND
        | Shortcut::ABS
        | Shortcut::SQRT
        | Shortcut::MIN
        | Shortcut::MAX
        | Shortcut::IMUL => {
            let val = super::super::call_leaf_slot(vm, window as u32, u32::from(argc) | (sc << 8));
            done_or_fallback(val)
        }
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
        Shortcut::HAS_OWN_PROPERTY => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            match plain_object::has_own(vm, this, first) {
                Some(found) => HotOutcome::Done(Packed::from_bits(bool_value(found).to_bits())),
                None => HotOutcome::Fallback,
            }
        }
        Shortcut::HAS_OWN => {
            let Some((first, second)) = read_args2(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            match plain_object::has_own(vm, first, second) {
                Some(found) => HotOutcome::Done(Packed::from_bits(bool_value(found).to_bits())),
                None => HotOutcome::Fallback,
            }
        }
        Shortcut::PUSH if argc == 1 => {
            let Some((this, first)) = read_this_arg1(vm, window, argc) else {
                return HotOutcome::Fallback;
            };
            let Some(array) = this.as_object() else {
                return HotOutcome::Fallback;
            };
            done_or_fallback(push_array_element(vm, array, first))
        }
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
        Shortcut::MAP_GET
        | Shortcut::MAP_HAS
        | Shortcut::MAP_SET
        | Shortcut::SET_HAS
        | Shortcut::SET_ADD
        | Shortcut::WEAK_MAP_GET
        | Shortcut::WEAK_MAP_HAS => {
            let val = super::super::call_map_slot(vm, window as u32, u32::from(argc) | (sc << 8));
            done_or_fallback(val)
        }
        Shortcut::OBJECT_ASSIGN if argc == 2 => {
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
        _ => HotOutcome::Rest,
    }
}

/// Runs Map, Set, and WeakMap shortcuts `22..=28` without host or frame-site parameters.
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
    if shortcut == Shortcut::FORWARD
        && let Some((target_sc, shifted)) =
            super::super::forward::try_unwrap_shortcut(vm, callee, window, site_bits)
    {
        shortcut = target_sc;
        arg_window = window + 1;
        eff_site = shifted;
    }
    if shortcut.0 >= 2 {
        let packed = super::run_shortcut(vm, host, shortcut, window, arg_window, eff_site);
        if packed != Value::EMPTY.to_bits() {
            return Packed::from_bits(packed);
        }
    }
    super::super::known::call_known_fallback(vm, host, callee, site_bits)
}
