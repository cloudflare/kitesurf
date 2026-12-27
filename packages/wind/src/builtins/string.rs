// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `String` builtins, Annex B HTML wrappers, and URI globals.

pub(crate) mod extra;
pub(crate) mod replace;
pub(crate) mod search;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::boxed_string::make_string_wrapper;
use crate::builtins::number::{
    BOX_TAG_STRING, boxed_string_id, is_construct_call, mark_boxed_prototype, new_target_prototype,
};
use crate::builtins::object::define_data;
use crate::error::ErrorKind;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::meta::{self, MethodSpec};
use super::number_ops;
use super::string_ops::{self, NormalizationForm, is_lead, is_trail};
use super::{FALSE, Host, R, TRUE, arg, ctor, err, method, to_i32, to_num, to_str, with_roots};
use crate::host::HostHooks;

/// Well-known `Symbol.iterator` handle used by the string iterator method.
pub const SYMBOL_ITERATOR: SymbolId = crate::builtins::symbol::SYMBOL_ITERATOR;

pub(super) fn require_coercible(this: Value) -> R<Value> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "String method called on null or undefined",
        ));
    }
    Ok(this)
}

pub(crate) fn this_string_id(vm: &mut Vm, host: Host<'_>, this: Value) -> R<StringId> {
    let this = require_coercible(this)?;
    if let Some(id) = this.as_string() {
        return Ok(id);
    }
    to_str(vm, host, this)
}

/// Runs `f` with `value` as a string. A string value is held by the caller's register or root
/// frame, and a static string needs no root, so only a dynamic string made here is rooted.
fn with_string<T>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    receiver: bool,
    f: impl FnOnce(&mut Vm, &mut dyn HostHooks<Vm>, StringId) -> R<T>,
) -> R<T> {
    if let Some(id) = value.as_string() {
        return f(vm, host, id);
    }
    if receiver && value.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "String method called on null or undefined",
        ));
    }
    let id = to_str(vm, host, value)?;
    if !id.is_gc_managed() {
        return f(vm, host, id);
    }
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_string(id));
        f(vm, &mut *host, id)
    })
}

pub(crate) fn to_integer_or_infinity(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    if let Some(int) = value.as_i32() {
        return Ok(f64::from(int));
    }
    if value.is_undefined() {
        return Ok(0.0);
    }
    Ok(number_ops::to_integer_or_infinity(to_num(vm, host, value)?))
}
pub(crate) fn to_length(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let number = to_integer_or_infinity(vm, host, value)?;
    if number <= 0.0 {
        return Ok(0.0);
    }
    Ok(number.min(MAX_SAFE))
}
pub(crate) fn clamp_len(index: f64, len: usize) -> usize {
    if index <= 0.0 {
        0
    } else if index >= len as f64 {
        len
    } else {
        index as usize
    }
}
fn relative_index(index: f64, len: usize) -> f64 {
    if index < 0.0 {
        len as f64 + index
    } else {
        index
    }
}

fn clamp_relative(index: f64, len: usize) -> usize {
    clamp_len(relative_index(index, len), len)
}
fn resolve_index(index: f64, len: usize) -> Option<usize> {
    let shifted = relative_index(index, len);
    resolve_unit_index(shifted, len)
}
fn resolve_unit_index(index: f64, len: usize) -> Option<usize> {
    (0.0..len as f64).contains(&index).then_some(index as usize)
}
/// Strings are far shorter than 2^31, so a negative index becomes one past the end.
/// Loops over text pass a string and an integer nearly every time.
fn unit_index(this: Value, args: &[Value]) -> Option<(StringId, u32)> {
    Some((this.as_string()?, arg(args, 0).as_i32()? as u32))
}
fn reject_regexp(vm: &mut Vm, host: Host<'_>, value: Value) -> R<()> {
    if super::regexp::is_regexp(vm, host, value)? {
        return Err(err(ErrorKind::TypeError, "argument must not be a RegExp"));
    }
    Ok(())
}
fn s_from_chars(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    if let &[value] = args {
        let unit = to_i32(vm, host, value)? as u16;
        return Ok(Value::from_string(vm.heap.strings.unit_text(unit)));
    }
    let mut units: SmallVec<[u16; 32]> = SmallVec::with_capacity(args.len());
    for &value in args {
        units.push(to_i32(vm, host, value)? as u16);
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}
fn s_from_cp(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let mut units: SmallVec<[u16; 32]> = SmallVec::with_capacity(args.len());
    for &value in args {
        let number = to_num(vm, host, value)?;
        let valid =
            number.is_finite() && number.fract() == 0.0 && (0.0..=1_114_111.0).contains(&number);
        if !valid {
            return Err(err(
                ErrorKind::RangeError,
                &format!(
                    "Invalid code point {}",
                    number_ops::number_to_string(number, 10)
                ),
            ));
        }
        let code = number as u32;
        if code <= 0xFFFF {
            units.push(code as u16);
        } else {
            let low = code - 0x1_0000;
            units.push(0xD800 + (low >> 10) as u16);
            units.push(0xDC00 + (low & 0x3FF) as u16);
        }
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}
#[optimize(size)]
fn s_raw(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let template = arg(args, 0);
    if !template.is_object() {
        return Err(err(ErrorKind::TypeError, "template must be an object"));
    }
    let raw_atom = vm.atoms.intern("raw");
    let raw = crate::vm::get_property(vm, host, template, raw_atom)?;
    if raw.is_nullish() || (!raw.is_object() && !raw.is_string()) {
        return Err(err(ErrorKind::TypeError, "raw must be an object"));
    }
    with_roots(vm, |vm| {
        vm.root_temp(raw);
        let length_atom = Atom::LENGTH;
        let length_value = crate::vm::get_property(vm, &mut *host, raw, length_atom)?;
        let length = vm.with_root(length_value, |vm| to_length(vm, &mut *host, length_value))?;
        if length > u32::MAX as f64 {
            return Err(err(ErrorKind::RangeError, "raw length too large"));
        }
        let count = length as usize;
        let substitutions = args.len().saturating_sub(1);
        let mut out = Vec::new();
        for index in 0..count {
            let key = Value::from_number(index as f64);
            let segment = crate::vm::get_element(vm, &mut *host, raw, key)?;
            let id = vm.with_root(segment, |vm| to_str(vm, &mut *host, segment))?;
            vm.charge_work(crate::vm::ELEMENT_ACCESS_WORK + u64::from(vm.heap.strings.len(id)))?;
            out.extend_from_slice(&vm.heap.strings.code_units(id));
            if index + 1 == count {
                break;
            }
            if index < substitutions {
                let id = to_str(vm, &mut *host, args[index + 1])?;
                vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
                out.extend_from_slice(&vm.heap.strings.code_units(id));
            }
        }
        Ok(Value::from_string(vm.heap.strings.intern_utf16(&out)))
    })
}
fn s_at(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let Some(at) = resolve_index(index, len) else {
            return Ok(Value::UNDEFINED);
        };
        let piece = vm.heap.strings.slice(id, at as u32, 1);
        Ok(Value::from_string(piece))
    })
}

fn s_char_at(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if let Some((id, index)) = unit_index(this, args) {
        return Ok(Value::from_string(vm.heap.strings.slice(id, index, 1)));
    }
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let Some(at) = resolve_unit_index(index, len) else {
            return Ok(Value::from_string(StringId::EMPTY));
        };
        let piece = vm.heap.strings.slice(id, at as u32, 1);
        Ok(Value::from_string(piece))
    })
}
fn char_code(vm: &mut Vm, id: StringId, index: u32) -> Value {
    match vm.heap.string_unit_at(id, index) {
        Some(unit) => Value::from_i32(i32::from(unit)),
        None => Value::from_f64(f64::NAN),
    }
}
fn s_char_code(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    if let Some((id, index)) = unit_index(this, args) {
        return Ok(char_code(vm, id, index));
    }
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let Some(at) = resolve_unit_index(index, len) else {
            return Ok(Value::from_f64(f64::NAN));
        };
        Ok(char_code(vm, id, at as u32))
    })
}

fn s_cp_at(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let Some(at) = resolve_unit_index(index, len) else {
            return Ok(Value::UNDEFINED);
        };
        let Some(first) = vm.heap.string_unit_at(id, at as u32) else {
            return Ok(Value::UNDEFINED);
        };
        if is_lead(first)
            && at + 1 < len
            && let Some(second) = vm.heap.string_unit_at(id, at as u32 + 1)
            && is_trail(second)
        {
            let code =
                0x1_0000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
            return Ok(Value::from_number(f64::from(code)));
        }
        Ok(Value::from_i32(i32::from(first)))
    })
}

fn s_concat(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let mut id = this_string_id(vm, host, this)?;
    for &value in args {
        let part = match vm.heap.strings.primitive_text(value) {
            Some(part) => part,
            None => vm.with_root(Value::from_string(id), |vm| to_str(vm, host, value))?,
        };
        id = vm.heap.strings.concat(id, part)?;
    }
    Ok(Value::from_string(id))
}
fn string_search(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let search_value = arg(args, 0);
        reject_regexp(vm, host, search_value)?;
        with_string(vm, host, search_value, false, |vm, host, search| {
            let len = vm.heap.strings.len(id) as usize;
            let position = if magic == 2 && arg(args, 1).is_undefined() {
                len as f64
            } else {
                to_integer_or_infinity(vm, host, arg(args, 1))?
            };
            let position = clamp_len(position, len);
            let found = match magic {
                1 => string_ops::starts_with(&mut vm.heap, id, search, position as i64),
                2 => string_ops::ends_with(&mut vm.heap, id, search, position as i64),
                _ => search_forward(vm, id, search, position)?.is_some(),
            };
            Ok(if found { TRUE } else { FALSE })
        })
    })
}
pub(crate) fn search_forward(
    vm: &mut Vm,
    id: StringId,
    search: StringId,
    start: usize,
) -> R<Option<usize>> {
    let found = string_ops::index_of(&mut vm.heap, id, search, start as i64);
    let end = found.map_or(vm.heap.strings.len(id) as usize, |index| {
        index + vm.heap.strings.len(search) as usize
    });
    vm.charge_work(end.saturating_sub(start) as u64)?;
    Ok(found)
}
fn s_index_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        with_string(vm, host, arg(args, 0), false, |vm, host, search| {
            let len = vm.heap.strings.len(id) as usize;
            let position = to_integer_or_infinity(vm, host, arg(args, 1))?;
            let found = search_forward(vm, id, search, clamp_len(position, len))?;
            Ok(Value::from_i32(found.map_or(-1, |index| index as i32)))
        })
    })
}

fn s_last_of(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        with_string(vm, host, arg(args, 0), false, |vm, host, search| {
            let len = vm.heap.strings.len(id) as usize;
            let position = if args.len() > 1 && !arg(args, 1).is_undefined() {
                let number = to_num(vm, host, args[1])?;
                if number.is_nan() {
                    len as f64
                } else if number.is_infinite() {
                    if number > 0.0 { len as f64 } else { 0.0 }
                } else {
                    clamp_len(number.trunc(), len) as f64
                }
            } else {
                len as f64
            };
            let found = string_ops::last_index_of(&mut vm.heap, id, search, position as i64);
            let end = (position as usize).saturating_add(vm.heap.strings.len(search) as usize);
            vm.charge_work(len.min(end).saturating_sub(found.unwrap_or(0)) as u64)?;
            Ok(Value::from_i32(found.map_or(-1, |index| index as i32)))
        })
    })
}

fn s_slice(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let start = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let end = if arg(args, 1).is_undefined() {
            len as f64
        } else {
            to_integer_or_infinity(vm, host, arg(args, 1))?
        };
        let start = clamp_relative(start, len);
        let end = clamp_relative(end, len);
        let piece = string_ops::slice(&mut vm.heap, id, start as i64, Some(end as i64));
        Ok(Value::from_string(piece))
    })
}

fn s_substring(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let start = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let end = if arg(args, 1).is_undefined() {
            len as f64
        } else {
            to_integer_or_infinity(vm, host, arg(args, 1))?
        };
        let start = clamp_len(start, len);
        let end = clamp_len(end, len);
        let piece = string_ops::substring(&mut vm.heap, id, start as i64, Some(end as i64));
        Ok(Value::from_string(piece))
    })
}
#[cfg(feature = "annex-b")]
#[optimize(size)]
fn s_substr(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let len = vm.heap.strings.len(id) as usize;
        let raw_start = to_integer_or_infinity(vm, host, arg(args, 0))?;
        let start = if raw_start < 0.0 {
            (len as f64 + raw_start).clamp(0.0, len as f64)
        } else {
            raw_start.min(len as f64)
        };
        let start = start as usize;
        let remaining = len.saturating_sub(start);
        let length = if args.len() > 1 && !arg(args, 1).is_undefined() {
            let raw_length = to_integer_or_infinity(vm, host, args[1])?;
            if raw_length <= 0.0 {
                0
            } else {
                raw_length.min(remaining as f64) as usize
            }
        } else {
            remaining
        };
        let piece = string_ops::substr(&mut vm.heap, id, start as i64, Some(length as i64));
        Ok(Value::from_string(piece))
    })
}

fn s_well(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let well = string_ops::is_well_formed(&vm.heap, id);
    Ok(if well { TRUE } else { FALSE })
}
fn s_to_well(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let fixed = string_ops::to_well_formed(&mut vm.heap, id);
    Ok(Value::from_string(fixed))
}
#[cfg(feature = "local-unicode-normalize")]
#[optimize(size)]
fn local_locale_order(vm: &mut Vm, left: StringId, right: StringId) -> R<i32> {
    if left == right {
        return Ok(0);
    }
    let left_id = if vm.heap.strings.is_ascii(left) {
        left
    } else {
        string_ops::normalize(&mut vm.heap, left, NormalizationForm::Nfc)?
    };
    let right_id = if vm.heap.strings.is_ascii(right) {
        right
    } else {
        string_ops::normalize(&mut vm.heap, right, NormalizationForm::Nfc)?
    };
    Ok(match vm.heap.strings.compare(left_id, right_id) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    })
}

#[optimize(size)]
fn s_locale(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        with_string(vm, host, arg(args, 0), false, |vm, _host, that| {
            #[cfg(feature = "local-unicode-normalize")]
            let order = local_locale_order(vm, id, that)?;
            #[cfg(not(feature = "local-unicode-normalize"))]
            let order = {
                let call_args = [Value::from_string(that)];
                if let Some(result) = _host.host_call_builtin(
                    vm,
                    "String",
                    "localeCompare",
                    Value::from_string(id),
                    &call_args,
                ) {
                    return result;
                }
                match vm.heap.strings.compare(id, that) {
                    core::cmp::Ordering::Less => -1,
                    core::cmp::Ordering::Equal => 0,
                    core::cmp::Ordering::Greater => 1,
                }
            };
            Ok(Value::from_i32(order))
        })
    })
}

#[optimize(size)]
fn s_norm(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let form_id = if arg(args, 0).is_undefined() {
            vm.heap.strings.intern_latin1(b"NFC")
        } else {
            to_str(vm, host, arg(args, 0))?
        };
        let name = vm.heap.strings.to_rust_string_lossy(form_id);
        let form = match name.as_str() {
            "NFC" => NormalizationForm::Nfc,
            "NFD" => NormalizationForm::Nfd,
            "NFKC" => NormalizationForm::Nfkc,
            "NFKD" => NormalizationForm::Nfkd,
            _ => {
                return Err(err(
                    ErrorKind::RangeError,
                    "The normalization form should be one of NFC, NFD, NFKC, NFKD.",
                ));
            }
        };
        if vm.heap.strings.is_ascii(id) {
            return Ok(Value::from_string(id));
        }
        #[cfg(feature = "local-unicode-normalize")]
        {
            Ok(Value::from_string(string_ops::normalize(
                &mut vm.heap,
                id,
                form,
            )?))
        }
        #[cfg(not(feature = "local-unicode-normalize"))]
        {
            let _ = form;
            let call_args = [Value::from_string(form_id)];
            with_roots(vm, |vm| {
                vm.root_temp(call_args[0]);
                host.host_call_builtin(
                    vm,
                    "String",
                    "normalize",
                    Value::from_string(id),
                    &call_args,
                )
                .unwrap_or_else(|| {
                    Err(err(
                        ErrorKind::TypeError,
                        "String.prototype.normalize requires a host",
                    ))
                })
            })
        }
    })
}

#[optimize(size)]
fn s_pad(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], at_start: bool) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let target = to_length(vm, host, arg(args, 0))? as i64;
        if target <= i64::from(vm.heap.strings.len(id)) {
            return Ok(Value::from_string(id));
        }
        let value = arg(args, 1);
        let fill = if value.is_undefined() {
            vm.heap.strings.intern_latin1(b" ")
        } else if let Some(id) = value.as_string() {
            id
        } else {
            to_str(vm, host, value)?
        };
        if target <= i64::from(u32::MAX) && !vm.heap.strings.is_empty(fill) {
            vm.charge_work(target as u64)?;
        }
        let result = if at_start {
            string_ops::pad_start(&mut vm.heap, id, target, fill)?
        } else {
            string_ops::pad_end(&mut vm.heap, id, target, fill)?
        };
        Ok(Value::from_string(result))
    })
}

fn s_pad_start(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    s_pad(vm, host, this, args, true)
}

fn s_pad_end(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    s_pad(vm, host, this, args, false)
}

#[optimize(size)]
fn s_repeat(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_string(vm, host, this, true, |vm, host, id| {
        let count = to_integer_or_infinity(vm, host, arg(args, 0))?;
        if count < 0.0 || count == f64::INFINITY {
            return Err(err(
                ErrorKind::RangeError,
                &format!(
                    "Invalid count value: {}",
                    number_ops::number_to_string(count, 10)
                ),
            ));
        }
        let size = u64::from(vm.heap.strings.len(id)).saturating_mul(count as u64);
        if size <= u64::from(u32::MAX) {
            vm.charge_work(size)?;
        }
        let result = string_ops::repeat(&mut vm.heap, id, count as i64)?;
        Ok(Value::from_string(result))
    })
}

fn s_lower(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
    let result = string_ops::to_lower_case(&mut vm.heap, id)?;
    Ok(Value::from_string(result))
}
fn s_upper(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
    let result = string_ops::to_upper_case(&mut vm.heap, id)?;
    Ok(Value::from_string(result))
}
fn string_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let constructing = is_construct_call(vm, this, string_ctor);
    if !constructing {
        if args.is_empty() {
            return Ok(Value::from_string(StringId::EMPTY));
        }
        if let Some(symbol) = args[0].as_symbol() {
            return super::symbol::descriptive_string(vm, symbol);
        }
        if let Some(id) = vm.heap.strings.primitive_text(args[0]) {
            return Ok(Value::from_string(id));
        }
        return Ok(Value::from_string(to_str(vm, host, args[0])?));
    }
    if args.is_empty() {
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.string_proto)?;
        return make_string_wrapper(vm, proto, StringId::EMPTY);
    }
    if args[0].as_symbol().is_some() {
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert a Symbol value to a string",
        ));
    }
    with_string(vm, host, args[0], false, |vm, host, id| {
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.string_proto)?;
        make_string_wrapper(vm, proto, id)
    })
}
fn s_string(vm: &mut Vm, _host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    if let Some(id) = this.as_string() {
        return Ok(Value::from_string(id));
    }
    let id = boxed_string_id(vm, this).ok_or_else(|| {
        err(
            ErrorKind::TypeError,
            "String.prototype.toString requires a String",
        )
    })?;
    Ok(Value::from_string(id))
}

fn s_trim_all(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    Ok(Value::from_string(string_ops::trim(&mut vm.heap, id)))
}
fn s_trim_start(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    Ok(Value::from_string(string_ops::trim_start(&mut vm.heap, id)))
}

fn s_trim_end(vm: &mut Vm, host: Host<'_>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    Ok(Value::from_string(string_ops::trim_end(&mut vm.heap, id)))
}

const PROTO_METHODS: &[MethodSpec] = &[
    MethodSpec::direct("at", s_at),
    MethodSpec::direct("charAt", s_char_at),
    MethodSpec::direct("charCodeAt", s_char_code),
    MethodSpec::direct("codePointAt", s_cp_at),
    MethodSpec::direct("concat", s_concat),
    MethodSpec::magic("endsWith", string_search, 2),
    MethodSpec::magic("startsWith", string_search, 1),
    MethodSpec::magic("includes", string_search, 3),
    MethodSpec::direct("indexOf", s_index_of),
    MethodSpec::direct("lastIndexOf", s_last_of),
    MethodSpec::direct("isWellFormed", s_well),
    MethodSpec::direct("toWellFormed", s_to_well),
    MethodSpec::direct("localeCompare", s_locale),
    MethodSpec::direct("normalize", s_norm),
    MethodSpec::direct("padStart", s_pad_start),
    MethodSpec::direct("padEnd", s_pad_end),
    MethodSpec::direct("repeat", s_repeat),
    MethodSpec::direct("slice", s_slice),
    MethodSpec::direct("substring", s_substring),
    MethodSpec::direct("toLowerCase", s_lower),
    MethodSpec::direct("toLocaleLowerCase", s_lower),
    MethodSpec::direct("toUpperCase", s_upper),
    MethodSpec::direct("toLocaleUpperCase", s_upper),
    MethodSpec::direct("toString", s_string),
    MethodSpec::direct("valueOf", s_string),
    MethodSpec::direct("trim", s_trim_all),
    MethodSpec::direct("trimStart", s_trim_start),
    MethodSpec::direct("trimEnd", s_trim_end),
    #[cfg(feature = "annex-b")]
    MethodSpec::direct("substr", s_substr),
];
/// Installs ECMA-262 `String`, Annex B HTML, and global URI builtins.
#[optimize(size)]
#[inline(never)]
pub fn install_string_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let Some(string_proto) = intrinsics.string_proto.or(vm.intrinsics.string_proto) else {
        return;
    };
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let proto = Value::from_object(string_proto);
    vm.root_temp(proto);
    let string_ctor = ctor(vm, &mut host, "String", string_ctor, Some(string_proto));
    vm.root_temp(string_ctor);
    for &(name, func) in &[
        ("fromCharCode", s_from_chars as NativeFnPtr),
        ("fromCodePoint", s_from_cp as NativeFnPtr),
        ("raw", s_raw as NativeFnPtr),
    ] {
        method(vm, &mut host, string_ctor, name, func);
    }
    meta::install_methods(vm, &mut host, proto, PROTO_METHODS);
    let method_flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    for (source, alias) in [("trimStart", "trimLeft"), ("trimEnd", "trimRight")] {
        let source_atom = vm.atoms.intern(source);
        if let Ok(value) = crate::vm::get_property(vm, &mut host, proto, source_atom) {
            let atom = vm.atoms.intern(alias);
            let _ = define_data(vm, string_proto, atom, value, method_flags);
        }
    }
    let _ = define_data(
        vm,
        string_proto,
        Atom::CONSTRUCTOR,
        string_ctor,
        method_flags,
    );
    let prototype_atom = Atom::PROTOTYPE;
    if let Some(ctor_id) = string_ctor.as_object() {
        let _ = define_data(vm, ctor_id, prototype_atom, proto, PropertyFlags::NONE);
    }

    #[cfg(feature = "annex-b")]
    annex::install(vm, &mut host, proto);
    extra::install_extra(vm, &mut host, proto);
    let _ = define_data(
        vm,
        string_proto,
        Atom::LENGTH,
        Value::from_i32(0),
        PropertyFlags::NONE,
    );
    mark_boxed_prototype(
        vm,
        string_proto,
        BOX_TAG_STRING,
        Value::from_string(StringId::EMPTY),
    );
    vm.exit_roots(base);
}
#[cfg(feature = "annex-b")]
mod annex;
pub(crate) type Starts = SmallVec<[u32; 8]>;

/// The positions of non-overlapping matches; an empty pattern yields every position lazily.
pub(crate) struct MatchStarts {
    kind: MatchStartsKind,
}

enum MatchStartsKind {
    Starts { starts: Starts, index: usize },
    Empty { next: u64, end: u64, left: usize },
}

impl MatchStarts {
    pub(crate) fn from_starts(starts: Starts) -> Self {
        Self {
            kind: MatchStartsKind::Starts { starts, index: 0 },
        }
    }

    pub(crate) fn none() -> Self {
        Self::from_starts(Starts::new())
    }

    pub(crate) fn positions(len: u32, limit: usize) -> Self {
        Self {
            kind: MatchStartsKind::Empty {
                next: 0,
                end: u64::from(len) + 1,
                left: limit,
            },
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.kind {
            MatchStartsKind::Starts { starts, index } => starts.len().saturating_sub(*index),
            MatchStartsKind::Empty { next, end, left } => {
                (*left).min((*end).saturating_sub(*next) as usize)
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Iterator for MatchStarts {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        match &mut self.kind {
            MatchStartsKind::Starts { starts, index } => {
                let value = *starts.get(*index)?;
                *index += 1;
                Some(value)
            }
            MatchStartsKind::Empty { next, end, left } => {
                if *left == 0 || *next >= *end {
                    return None;
                }
                let value = *next as u32;
                *next += 1;
                *left -= 1;
                Some(value)
            }
        }
    }
}

#[cfg(test)]
pub(super) mod test_util {
    use crate::error::{ErrorKind, JsError};
    use crate::realm::Realm;
    use crate::value::{StringId, Value};
    use crate::vm::Vm;

    pub struct TestEnv {
        pub vm: Vm,
        pub host: crate::DefaultHost,
    }

    impl TestEnv {
        pub fn new() -> Self {
            let mut realm = Realm::new().expect("realm");
            let mut vm = realm.vm.clone();
            super::install_string_builtins(&mut vm, &mut realm.intrinsics);
            Self {
                vm,
                host: crate::DefaultHost,
            }
        }

        pub fn eval(&mut self, source: &str) -> Result<Value, JsError> {
            self.vm.eval_source(source, &mut self.host)
        }

        pub fn text(&mut self, source: &str) -> String {
            let value = self
                .eval(source)
                .unwrap_or_else(|e| panic!("{source}: {e}"));
            if let Some(id) = value.as_string() {
                return self.vm.heap.strings.to_rust_string_lossy(id);
            }
            let host = &mut self.host;
            let value = crate::vm::ops::to_string_value_with_host(&mut self.vm, host, value)
                .unwrap_or_else(|e| panic!("{source}: {e}"));
            let id = value.as_string().unwrap_or(StringId::EMPTY);
            self.vm.heap.strings.to_rust_string_lossy(id)
        }

        pub fn cases(&mut self, cases: &[(&str, &str)]) {
            for &(source, expected) in cases {
                assert_eq!(self.text(source), expected, "{source}");
            }
        }
    }

    pub fn err_kind(source: &str) -> ErrorKind {
        match TestEnv::new().eval(source) {
            Ok(_) => panic!("expected error for {source}"),
            Err(error) => error.kind,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::{TestEnv, err_kind};
    use crate::error::ErrorKind;

    #[test]
    fn construction_latin1_and_surrogate_code_units() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("String.fromCharCode(65, 233, 0xD800).charCodeAt(2)", "55296"),
            ("String.fromCodePoint(0x1F600, 65)", "😀A"),
            (
                "String.fromCodePoint(0xD800).length + ':' + String.fromCodePoint(0xD800).charCodeAt(0)",
                "1:55296",
            ),
            (
                "String.fromCodePoint(0xDFFF).codePointAt(0) + ':' + String.fromCodePoint(0x10FFFF).codePointAt(0)",
                "57343:1114111",
            ),
            (
                "String.fromCodePoint(0xD83D, 0xDE00).length + ':' + String.fromCodePoint(0xD83D, 0xDE00).codePointAt(0)",
                "2:128512",
            ),
            ("String.fromCodePoint(0, -0).length", "2"),
            ("String.raw({ raw: ['a', 'b'] }, 1)", "a1b"),
            ("'café'.toUpperCase() + '  x\\u00A0'.trim()", "CAFÉx"),
            ("'a😀b'.length", "4"),
            ("'a😀b'.codePointAt(1)", "128512"),
            ("'a😀b'.charAt(1) + 'a😀b'.charAt(2)", "😀"),
            ("String.fromCharCode(0x61, 0xD800).toWellFormed().charCodeAt(1)", "65533"),
        ]);
        assert_eq!(err_kind("String.fromCodePoint(-1)"), ErrorKind::RangeError);
        assert_eq!(
            err_kind("String.fromCodePoint(0x110000)"),
            ErrorKind::RangeError
        );
        assert_eq!(err_kind("String.fromCodePoint(1.5)"), ErrorKind::RangeError);
        assert_eq!(err_kind("String.fromCodePoint(NaN)"), ErrorKind::RangeError);
        assert_eq!(
            err_kind("String.fromCodePoint(Infinity)"),
            ErrorKind::RangeError
        );
    }

    #[cfg(feature = "local-unicode-normalize")]
    #[cfg(feature = "local-unicode-normalize")]
    #[test]
    fn locale_compare_orders_ascii_and_normalizes_non_ascii() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("'abc'.localeCompare('abc')", "0"),
            ("'a'.localeCompare('b')", "-1"),
            ("'b'.localeCompare('a')", "1"),
            ("'A'.localeCompare('a') !== 0", "true"),
            ("'a'.localeCompare('A') === -'A'.localeCompare('a')", "true"),
            ("'\\u00e9'.localeCompare('e\\u0301')", "0"),
            ("'z'.localeCompare('\\u00e9') !== 0", "true"),
            (
                "'z'.localeCompare('\\u00e9') === -'\\u00e9'.localeCompare('z')",
                "true",
            ),
        ]);
    }

    #[test]
    fn core_prototype_edges_and_errors() {
        let mut env = TestEnv::new();
        env.cases(&[
            ("'a-b-c'.split('-').join('|')", "a|b|c"),
            ("'abc'.split('').join('|')", "a|b|c"),
            ("'abc'.concat('d', 1)", "abcd1"),
            ("'abcdef'.substr(-3, 2)", "de"),
            ("'  x \\t'.trimStart() + '|'", "x \t|"),
            ("'abc'.startsWith('b', 1)", "true"),
            ("'abc'.charCodeAt(-1) + ''", "NaN"),
        ]);
        assert_eq!(err_kind("'abc'.includes(/b/)"), ErrorKind::TypeError);
        assert_eq!(err_kind("'x'.repeat(-1)"), ErrorKind::RangeError);
    }

    #[test]
    fn slice_views_and_regex_inputs_agree() {
        let mut env = TestEnv::new();
        env.cases(&[
            (
                "var s='abcdef'; [s.slice(1), s.slice(1).slice(1), s.slice(4,5), s.slice(2,3).slice(0,1)].join('|')",
                "bcdef|cdef|e|c",
            ),
            (
                "[/b/.exec('xxabcxx'.slice(2,5))[0], /é/.test('aé'.slice(1)), '😀a'.match(/a/)[0]].join(',')",
                "b,true,a",
            ),
            (
                "var s='a'.repeat(1000); for(var i=0;i<20;i++) s=s.slice(1); s.length",
                "980",
            ),
        ]);
    }

    const LOOPS: &str = crate::vm::FUEL_EXHAUSTED_MESSAGE;

    #[test]
    fn string_kernels_spend_and_exhaust_back_edge_fuel() {
        let mut env = TestEnv::new();
        env.vm.reset_fuel(1_000);
        let source = "var s = 'ab'.repeat(320); \
                      s.toUpperCase().indexOf('C') + s.lastIndexOf('c') + s.padStart(704).length";
        assert_eq!(env.text(source), "702");
        assert_eq!(env.vm.fuel, 898);
        let exhausted = (ErrorKind::InternalError, 0, LOOPS.to_owned());
        for source in [
            "'a'.repeat(100000).replaceAll('a', \"$'\")",
            "String.raw({ raw: { length: 2 ** 32 - 1 } })",
        ] {
            env.vm.reset_fuel(10_000);
            let error = env.eval(source).expect_err(source);
            let outcome = (error.kind, env.vm.fuel, error.into_message());
            assert_eq!(outcome, exhausted, "{source}");
        }
    }
}
