// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMA-262 `String` builtins, Annex B HTML wrappers, and URI globals.

mod extra;
pub(crate) mod replace;

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::boxed_string::make_string_wrapper;
use crate::builtins::number::{
    BOX_TAG_STRING, boxed_string_id, is_construct_call, mark_boxed_prototype, new_target_prototype,
};
use crate::builtins::object::define_data;
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::number_ops;
use super::string_ops::{self, NormalizationForm};
use super::{FALSE, R, TRUE, arg, ctor, err, method, to_num, to_str};

/// Well-known `Symbol.iterator` handle used by the string iterator method.
pub const SYMBOL_ITERATOR: SymbolId = crate::builtins::symbol::SYMBOL_ITERATOR;

fn is_lead(unit: u16) -> bool {
    unit & 0xFC00 == 0xD800
}

fn is_trail(unit: u16) -> bool {
    unit & 0xFC00 == 0xDC00
}

pub(crate) fn this_string_id(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> R<StringId> {
    if this.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "String method called on null or undefined",
        ));
    }
    if let Some(id) = this.as_string() {
        return Ok(id);
    }
    to_str(vm, host, this)
}

pub(crate) fn to_integer_or_infinity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> R<f64> {
    if let Some(int) = value.as_i32() {
        return Ok(f64::from(int));
    }
    if value.is_undefined() {
        return Ok(0.0);
    }
    let number = to_num(vm, host, value)?;
    if number.is_nan() {
        Ok(0.0)
    } else if number.is_infinite() {
        Ok(number)
    } else {
        Ok(number.trunc())
    }
}

pub(crate) fn to_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let number = if let Some(int) = value.as_i32() {
        f64::from(int)
    } else {
        to_num(vm, host, value)?
    };
    if number.is_nan() || number <= 0.0 {
        return Ok(0.0);
    }
    if number.is_infinite() {
        return Ok(MAX_SAFE);
    }
    Ok(number.trunc().min(MAX_SAFE))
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

fn clamp_relative(index: f64, len: usize) -> usize {
    let shifted = if index < 0.0 {
        len as f64 + index
    } else {
        index
    };
    clamp_len(shifted, len)
}

fn resolve_index(index: f64, len: usize) -> Option<usize> {
    let shifted = if index < 0.0 {
        len as f64 + index
    } else {
        index
    };
    (0.0..len as f64)
        .contains(&shifted)
        .then_some(shifted as usize)
}

fn resolve_unit_index(index: f64, len: usize) -> Option<usize> {
    (0.0..len as f64).contains(&index).then_some(index as usize)
}

/// Strings are far shorter than 2^31, so a negative index becomes one past the end.
/// Loops over text pass a string and an integer nearly every time.
fn unit_index(this: Value, args: &[Value]) -> Option<(StringId, u32)> {
    Some((this.as_string()?, arg(args, 0).as_i32()? as u32))
}

fn reject_regexp(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<()> {
    if extra::is_regexp(vm, host, value)? {
        return Err(err(ErrorKind::TypeError, "argument must not be a RegExp"));
    }
    Ok(())
}

fn to_uint16(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<u16> {
    let int = match value.as_i32() {
        Some(int) => int,
        None => number_ops::to_int32(to_num(vm, host, value)?),
    };
    Ok(int as u16)
}

fn s_from_chars(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if let &[value] = args {
        let unit = to_uint16(vm, host, value)?;
        return Ok(Value::from_string(vm.heap.strings.unit_text(unit)));
    }
    let mut units: SmallVec<[u16; 16]> = SmallVec::with_capacity(args.len());
    for &value in args {
        units.push(to_uint16(vm, host, value)?);
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
}

fn s_from_cp(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let mut units = Vec::with_capacity(args.len());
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

fn s_raw(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let template = arg(args, 0);
    if !template.is_object() {
        return Err(err(ErrorKind::TypeError, "template must be an object"));
    }
    let raw_atom = vm.atoms.intern("raw");
    let raw = crate::vm::get_property(vm, host, template, raw_atom)?;
    if raw.is_nullish() || (!raw.is_object() && !raw.is_string()) {
        return Err(err(ErrorKind::TypeError, "raw must be an object"));
    }
    let length_atom = Atom::LENGTH;
    let length_value = crate::vm::get_property(vm, host, raw, length_atom)?;
    let length = to_length(vm, host, length_value)?;
    if length > u32::MAX as f64 {
        return Err(err(ErrorKind::RangeError, "raw length too large"));
    }
    let count = length as usize;
    let substitutions = args.len().saturating_sub(1);
    let mut out = Vec::new();
    for index in 0..count {
        let key = Value::from_number(index as f64);
        let segment = crate::vm::get_element(vm, host, raw, key)?;
        let id = to_str(vm, host, segment)?;
        vm.charge_work(crate::vm::ELEMENT_ACCESS_WORK + u64::from(vm.heap.strings.len(id)))?;
        out.extend_from_slice(&vm.heap.strings.code_units(id));
        if index + 1 == count {
            break;
        }
        if index < substitutions {
            let id = to_str(vm, host, args[index + 1])?;
            vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
            out.extend_from_slice(&vm.heap.strings.code_units(id));
        }
    }
    Ok(Value::from_string(vm.heap.strings.intern_utf16(&out)))
}

fn s_at(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let len = vm.heap.strings.len(id) as usize;
    let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
    let Some(at) = resolve_index(index, len) else {
        return Ok(Value::UNDEFINED);
    };
    let piece = vm.heap.strings.slice(id, at as u32, 1);
    Ok(Value::from_string(piece))
}

fn s_char_at(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if let Some((id, index)) = unit_index(this, args) {
        return Ok(Value::from_string(vm.heap.strings.slice(id, index, 1)));
    }
    let id = this_string_id(vm, host, this)?;
    let len = vm.heap.strings.len(id) as usize;
    let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
    let Some(at) = resolve_unit_index(index, len) else {
        return Ok(Value::from_string(StringId::EMPTY));
    };
    let piece = vm.heap.strings.slice(id, at as u32, 1);
    Ok(Value::from_string(piece))
}

fn char_code(vm: &mut Vm, id: StringId, index: u32) -> Value {
    match vm.heap.strings.unit_at(id, index) {
        Some(unit) => Value::from_i32(i32::from(unit)),
        None => Value::from_f64(f64::NAN),
    }
}

fn s_char_code(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if let Some((id, index)) = unit_index(this, args) {
        return Ok(char_code(vm, id, index));
    }
    let id = this_string_id(vm, host, this)?;
    let len = vm.heap.strings.len(id) as usize;
    let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
    let Some(at) = resolve_unit_index(index, len) else {
        return Ok(Value::from_f64(f64::NAN));
    };
    Ok(char_code(vm, id, at as u32))
}

fn s_cp_at(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let len = vm.heap.strings.len(id) as usize;
    let index = to_integer_or_infinity(vm, host, arg(args, 0))?;
    let Some(at) = resolve_unit_index(index, len) else {
        return Ok(Value::UNDEFINED);
    };
    let Some(first) = vm.heap.strings.unit_at(id, at as u32) else {
        return Ok(Value::UNDEFINED);
    };
    if is_lead(first)
        && at + 1 < len
        && let Some(second) = vm.heap.strings.unit_at(id, at as u32 + 1)
        && is_trail(second)
    {
        let code = 0x1_0000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00);
        return Ok(Value::from_number(f64::from(code)));
    }
    Ok(Value::from_i32(i32::from(first)))
}

fn s_concat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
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

fn s_ends(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let search_value = arg(args, 0);
    reject_regexp(vm, host, search_value)?;
    let search = to_str(vm, host, search_value)?;
    let len = vm.heap.strings.len(id) as usize;
    let end = if arg(args, 1).is_undefined() {
        len as f64
    } else {
        to_integer_or_infinity(vm, host, arg(args, 1))?
    };
    let found = string_ops::ends_with(&mut vm.heap, id, search, clamp_len(end, len) as i64);
    Ok(if found { TRUE } else { FALSE })
}

fn s_starts(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let search_value = arg(args, 0);
    reject_regexp(vm, host, search_value)?;
    let search = to_str(vm, host, search_value)?;
    let len = vm.heap.strings.len(id) as usize;
    let position = to_integer_or_infinity(vm, host, arg(args, 1))?;
    let found = string_ops::starts_with(&mut vm.heap, id, search, clamp_len(position, len) as i64);
    Ok(if found { TRUE } else { FALSE })
}

fn s_includes(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let search_value = arg(args, 0);
    reject_regexp(vm, host, search_value)?;
    let search = to_str(vm, host, search_value)?;
    let len = vm.heap.strings.len(id) as usize;
    let position = to_integer_or_infinity(vm, host, arg(args, 1))?;
    let found = search_forward(vm, id, search, clamp_len(position, len))?;
    Ok(if found.is_some() { TRUE } else { FALSE })
}

fn search_forward(vm: &mut Vm, id: StringId, search: StringId, start: usize) -> R<Option<usize>> {
    let found = string_ops::index_of(&mut vm.heap, id, search, start as i64);
    let end = found.map_or(vm.heap.strings.len(id) as usize, |index| {
        index + vm.heap.strings.len(search) as usize
    });
    vm.charge_work(end.saturating_sub(start) as u64)?;
    Ok(found)
}

fn s_index_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let search = to_str(vm, host, arg(args, 0))?;
    let len = vm.heap.strings.len(id) as usize;
    let position = to_integer_or_infinity(vm, host, arg(args, 1))?;
    let found = search_forward(vm, id, search, clamp_len(position, len))?;
    Ok(Value::from_i32(found.map_or(-1, |index| index as i32)))
}

fn s_last_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let search = to_str(vm, host, arg(args, 0))?;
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
}

fn s_slice(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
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
}

fn s_substring(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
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
}

#[cfg(feature = "annex-b")]
fn s_substr(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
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
}

fn s_well(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let well = string_ops::is_well_formed(&vm.heap, id);
    Ok(if well { TRUE } else { FALSE })
}

fn s_to_well(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let fixed = string_ops::to_well_formed(&mut vm.heap, id);
    Ok(Value::from_string(fixed))
}

fn s_locale(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let that = to_str(vm, host, arg(args, 0))?;
    let id = string_ops::normalize(&mut vm.heap, id, NormalizationForm::Nfc);
    let that = string_ops::normalize(&mut vm.heap, that, NormalizationForm::Nfc);
    let left = vm.heap.strings.code_units(id);
    let right = vm.heap.strings.code_units(that);
    let order = match left.cmp(&right) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    };
    Ok(Value::from_i32(order))
}

fn s_norm(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let form = if arg(args, 0).is_undefined() {
        "NFC".to_owned()
    } else {
        let form_id = to_str(vm, host, arg(args, 0))?;
        vm.heap.strings.to_rust_string_lossy(form_id)
    };
    let form = match form.as_str() {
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
    let result = string_ops::normalize(&mut vm.heap, id, form);
    Ok(Value::from_string(result))
}

fn s_pad(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    at_start: bool,
) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let target = to_length(vm, host, arg(args, 0))? as i64;
    let fill = if arg(args, 1).is_undefined() {
        vm.heap.strings.intern_latin1(b" ")
    } else {
        to_str(vm, host, arg(args, 1))?
    };
    if target > i64::from(vm.heap.strings.len(id))
        && target <= i64::from(u32::MAX)
        && !vm.heap.strings.is_empty(fill)
    {
        vm.charge_work(target as u64)?;
    }
    let result = if at_start {
        string_ops::pad_start(&mut vm.heap, id, target, fill)?
    } else {
        string_ops::pad_end(&mut vm.heap, id, target, fill)?
    };
    Ok(Value::from_string(result))
}

fn s_pad_start(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    s_pad(vm, host, this, args, true)
}

fn s_pad_end(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    s_pad(vm, host, this, args, false)
}

fn s_repeat(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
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
}

fn s_lower(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
    let result = string_ops::to_lower_case(&mut vm.heap, id);
    Ok(Value::from_string(result))
}

fn s_upper(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    vm.charge_work(u64::from(vm.heap.strings.len(id)))?;
    let result = string_ops::to_upper_case(&mut vm.heap, id);
    Ok(Value::from_string(result))
}

fn string_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let constructing = is_construct_call(vm, this, string_ctor);
    let id = if args.is_empty() {
        StringId::EMPTY
    } else if let Some(symbol) = args[0].as_symbol() {
        if !constructing {
            return super::symbol::descriptive_string(vm, symbol);
        }
        return Err(err(
            ErrorKind::TypeError,
            "Cannot convert a Symbol value to a string",
        ));
    } else {
        to_str(vm, host, args[0])?
    };
    if constructing {
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.string_proto)?;
        return make_string_wrapper(vm, proto, id);
    }
    Ok(Value::from_string(id))
}

fn this_string_value(vm: &Vm, this: Value) -> R<StringId> {
    if let Some(id) = this.as_string() {
        return Ok(id);
    }
    boxed_string_id(vm, this).ok_or_else(|| {
        err(
            ErrorKind::TypeError,
            "String.prototype.toString requires a String",
        )
    })
}

fn s_string(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    let id = this_string_value(vm, this)?;
    Ok(Value::from_string(id))
}

fn s_trim(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    start: bool,
    end: bool,
) -> R<Value> {
    let id = this_string_id(vm, host, this)?;
    let result = match (start, end) {
        (true, true) => string_ops::trim(&mut vm.heap, id),
        (true, false) => string_ops::trim_start(&mut vm.heap, id),
        (false, true) => string_ops::trim_end(&mut vm.heap, id),
        (false, false) => id,
    };
    Ok(Value::from_string(result))
}

fn s_trim_all(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    s_trim(vm, host, this, true, true)
}

fn s_trim_start(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    s_trim(vm, host, this, true, false)
}

fn s_trim_end(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, _a: &[Value]) -> R<Value> {
    s_trim(vm, host, this, false, true)
}

const PROTO_METHODS: &[(&str, NativeFnPtr)] = &[
    ("at", s_at),
    ("charAt", s_char_at),
    ("charCodeAt", s_char_code),
    ("codePointAt", s_cp_at),
    ("concat", s_concat),
    ("endsWith", s_ends),
    ("startsWith", s_starts),
    ("includes", s_includes),
    ("indexOf", s_index_of),
    ("lastIndexOf", s_last_of),
    ("isWellFormed", s_well),
    ("toWellFormed", s_to_well),
    ("localeCompare", s_locale),
    ("normalize", s_norm),
    ("padStart", s_pad_start),
    ("padEnd", s_pad_end),
    ("repeat", s_repeat),
    ("slice", s_slice),
    ("substring", s_substring),
    ("toLowerCase", s_lower),
    ("toLocaleLowerCase", s_lower),
    ("toUpperCase", s_upper),
    ("toLocaleUpperCase", s_upper),
    ("toString", s_string),
    ("valueOf", s_string),
    ("trim", s_trim_all),
    ("trimStart", s_trim_start),
    ("trimEnd", s_trim_end),
    #[cfg(feature = "annex-b")]
    ("substr", s_substr),
];

pub(super) fn install_static_and_core(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    string_ctor: Value,
    string_proto: ObjectId,
) {
    let proto = Value::from_object(string_proto);
    for &(name, func) in &[
        ("fromCharCode", s_from_chars as NativeFnPtr),
        ("fromCodePoint", s_from_cp as NativeFnPtr),
        ("raw", s_raw as NativeFnPtr),
    ] {
        method(vm, host, string_ctor, name, func);
    }
    for &(name, func) in PROTO_METHODS {
        method(vm, host, proto, name, func);
    }
    let method_flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    let trim_start_atom = vm.atoms.intern("trimStart");
    if let Ok(trim_start) = crate::vm::get_property(vm, host, proto, trim_start_atom) {
        let atom = vm.atoms.intern("trimLeft");
        let _ = define_data(vm, string_proto, atom, trim_start, method_flags);
    }
    let trim_end_atom = vm.atoms.intern("trimEnd");
    if let Ok(trim_end) = crate::vm::get_property(vm, host, proto, trim_end_atom) {
        let atom = vm.atoms.intern("trimRight");
        let _ = define_data(vm, string_proto, atom, trim_end, method_flags);
    }
    let constructor_atom = Atom::CONSTRUCTOR;
    let _ = define_data(
        vm,
        string_proto,
        constructor_atom,
        string_ctor,
        method_flags,
    );
    let prototype_atom = Atom::PROTOTYPE;
    if let Some(ctor_id) = string_ctor.as_object() {
        let _ = define_data(vm, ctor_id, prototype_atom, proto, PropertyFlags::NONE);
    }
}

/// Installs ECMA-262 `String`, Annex B HTML, and global URI builtins.
pub fn install_string_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let Some(string_proto) = intrinsics.string_proto.or(vm.intrinsics.string_proto) else {
        return;
    };
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let proto_value = Value::from_object(string_proto);
    vm.root_temp(proto_value);
    let string_ctor = ctor(vm, &mut host, "String", string_ctor, Some(string_proto));
    vm.root_temp(string_ctor);
    install_static_and_core(vm, &mut host, string_ctor, string_proto);
    #[cfg(feature = "annex-b")]
    annex::install(vm, &mut host, proto_value);
    extra::install_extra(vm, &mut host, proto_value);
    let length_atom = Atom::LENGTH;
    let _ = define_data(
        vm,
        string_proto,
        length_atom,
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
mod annex {
    use super::this_string_id;
    use crate::builtins::annex_b_string as ab;
    use crate::builtins::{R, arg, global_fn, method, to_str};
    use crate::builtins::uri;
    use crate::host::HostHooks;
    use crate::value::Value;
    use crate::vm::Vm;

    fn simple(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        wrap: fn(&[u16]) -> Vec<u16>,
    ) -> R<Value> {
        let id = this_string_id(vm, host, this)?;
        let content = vm.heap.strings.code_units(id);
        let units = wrap(&content);
        Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
    }

    fn attr(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        this: Value,
        args: &[Value],
        wrap: fn(&[u16], &[u16]) -> Vec<u16>,
    ) -> R<Value> {
        let id = this_string_id(vm, host, this)?;
        let attribute_id = to_str(vm, host, arg(args, 0))?;
        let content = vm.heap.strings.code_units(id);
        let attribute = vm.heap.strings.code_units(attribute_id);
        let units = wrap(&content, &attribute);
        Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
    }

    fn g_escape(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _t: Value, args: &[Value]) -> R<Value> {
        let id = to_str(vm, host, arg(args, 0))?;
        let result = uri::escape_id(&mut vm.heap, id)?;
        Ok(Value::from_string(result))
    }

    fn g_unescape(
        vm: &mut Vm,
        host: &mut dyn HostHooks<Vm>,
        _t: Value,
        args: &[Value],
    ) -> R<Value> {
        let id = to_str(vm, host, arg(args, 0))?;
        let result = uri::unescape_id(&mut vm.heap, id)?;
        Ok(Value::from_string(result))
    }

    pub(super) fn install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: Value) {
        macro_rules! reg_simple {
            ($vm:ident, $host:ident, $proto:ident, $js:literal, $name:ident, $wrap:path) => {
                fn $name(
                    $vm: &mut Vm,
                    host: &mut dyn HostHooks<Vm>,
                    this: Value,
                    _a: &[Value],
                ) -> R<Value> {
                    simple($vm, host, this, $wrap)
                }
                method($vm, $host, $proto, $js, $name);
            };
        }
        macro_rules! reg_attr {
            ($vm:ident, $host:ident, $proto:ident, $js:literal, $name:ident, $wrap:path) => {
                fn $name(
                    $vm: &mut Vm,
                    host: &mut dyn HostHooks<Vm>,
                    this: Value,
                    args: &[Value],
                ) -> R<Value> {
                    attr($vm, host, this, args, $wrap)
                }
                method($vm, $host, $proto, $js, $name);
            };
        }
        reg_simple!(vm, host, proto, "big", h_big, ab::big);
        reg_simple!(vm, host, proto, "blink", h_blink, ab::blink);
        reg_simple!(vm, host, proto, "bold", h_bold, ab::bold);
        reg_simple!(vm, host, proto, "fixed", h_fixed, ab::fixed);
        reg_simple!(vm, host, proto, "italics", h_italics, ab::italics);
        reg_simple!(vm, host, proto, "small", h_small, ab::small);
        reg_simple!(vm, host, proto, "strike", h_strike, ab::strike);
        reg_simple!(vm, host, proto, "sub", h_sub, ab::sub);
        reg_simple!(vm, host, proto, "sup", h_sup, ab::sup);
        reg_attr!(vm, host, proto, "anchor", h_anchor, ab::anchor);
        reg_attr!(vm, host, proto, "fontcolor", h_fontcolor, ab::fontcolor);
        reg_attr!(vm, host, proto, "fontsize", h_fontsize, ab::fontsize);
        reg_attr!(vm, host, proto, "link", h_link, ab::link);
        let _ = global_fn(vm, "escape", g_escape);
        let _ = global_fn(vm, "unescape", g_unescape);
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
            (
                "String.fromCharCode(65, 233, 0xD800).charCodeAt(2)",
                "55296",
            ),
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
            (
                "String.fromCharCode(0x61, 0xD800).toWellFormed().charCodeAt(1)",
                "65533",
            ),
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
            let outcome = (error.kind, env.vm.fuel, error.message);
            assert_eq!(outcome, exhausted, "{source}");
        }
    }
}
