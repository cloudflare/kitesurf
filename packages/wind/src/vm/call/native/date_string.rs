// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::builtins::date::cache as date_cache;
use crate::builtins::string_ops;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::string::Text;
use crate::value::Value;
use crate::vm::Vm;

#[inline(never)]
pub(super) fn string_case(vm: &mut Vm, this: Value, to_upper: bool) -> Value {
    let Some(id) = this.as_string() else {
        return Value::EMPTY;
    };
    let Some(Text::Latin1(bytes)) = vm.heap.strings.text(id) else {
        return Value::EMPTY;
    };
    let Some(mapped) = string_ops::case_ascii_short(bytes, to_upper) else {
        return Value::EMPTY;
    };
    if vm.charge_work(bytes.len() as u64).is_err() {
        return Value::EMPTY;
    }
    let result = match mapped {
        None => id,
        Some((buf, len)) => vm.heap.strings.alloc_short_ascii(buf, len),
    };
    Value::from_string(result)
}

#[inline(never)]
pub(super) fn string_replace(vm: &mut Vm, this: Value, search: Value, with: Value) -> Value {
    let (Some(this), Some(search), Some(with)) =
        (this.as_string(), search.as_string(), with.as_string())
    else {
        return Value::EMPTY;
    };
    let ids = [this, search, with];
    let Some((result, work)) =
        crate::builtins::string::replace::replace_first(&mut vm.heap.strings, ids)
    else {
        return Value::EMPTY;
    };
    if vm.charge_work(work).is_err() {
        return Value::EMPTY;
    }
    Value::from_string(result)
}

#[inline]
pub(super) fn date_time(vm: &Vm, this: Value) -> Option<f64> {
    let id = this.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Date).then(|| f64::from_bits(header.payload))
}

#[inline]
fn date_local_parts(
    vm: &Vm,
    host: &dyn HostHooks<Vm>,
    this: Value,
) -> Option<Option<date_cache::DateParts>> {
    let t = date_time(vm, this)?;
    if !t.is_finite() {
        return Some(None);
    }
    let local = t + f64::from(host.local_tz_offset_ms(t));
    Some(local.is_finite().then(|| date_cache::parts(local as i64)))
}

/// Reads a local calendar component from a `Date`, returning `Value::EMPTY` on fallback.
/// Outlined so `DateParts` does not reserve stack space in `call_known`.
#[inline(never)]
pub(super) fn date_local_field(
    vm: &Vm,
    host: &dyn HostHooks<Vm>,
    field: u32,
    this: Value,
) -> Value {
    let Some(parts) = date_local_parts(vm, host, this) else {
        return Value::EMPTY;
    };
    let Some(parts) = parts else {
        return Value::from_f64(f64::NAN);
    };
    let value = match field {
        0 => parts.year,
        1 => i32::from(parts.month),
        2 => i32::from(parts.date),
        3 => i32::from(parts.week_day),
        4 => i32::from(parts.hours),
        5 => i32::from(parts.minutes),
        6 => i32::from(parts.seconds),
        _ => i32::from(parts.millis),
    };
    Value::from_i32(value)
}
