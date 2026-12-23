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
pub(super) fn string_case(vm: &mut Vm, this: Value, to_upper: bool) -> Option<Value> {
    let id = this.as_string()?;
    let Text::Latin1(bytes) = vm.heap.strings.text(id)? else {
        return None;
    };
    let mapped = string_ops::case_ascii_short(bytes, to_upper)?;
    vm.charge_work(bytes.len() as u64).ok()?;
    let result = match mapped {
        None => id,
        Some((buf, len)) => vm.heap.strings.alloc_short_ascii(buf, len),
    };
    Some(Value::from_string(result))
}

#[inline(never)]
pub(super) fn string_replace(
    vm: &mut Vm,
    this: Value,
    search: Value,
    with: Value,
) -> Option<Value> {
    let ids = [this.as_string()?, search.as_string()?, with.as_string()?];
    let (result, work) =
        crate::builtins::string::replace::replace_first(&mut vm.heap.strings, ids)?;
    vm.charge_work(work).ok()?;
    Some(Value::from_string(result))
}

#[inline]
pub(super) fn date_time(vm: &Vm, this: Value) -> Option<f64> {
    let id = this.as_object()?;
    let header = vm.heap.header(id);
    (header.kind == ObjectKind::Date).then(|| f64::from_bits(header.payload))
}

#[inline]
pub(super) fn date_local_parts(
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
