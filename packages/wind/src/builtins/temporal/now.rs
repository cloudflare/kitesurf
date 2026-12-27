// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `Temporal.Now` builtin.

use temporal_rs::host::{HostClock, HostHooks as TemporalHostHooks, HostTimeZone};
use temporal_rs::now::Now;
use temporal_rs::provider::TimeZoneProvider;
use temporal_rs::unix_time::EpochNanoseconds;
use temporal_rs::{TemporalResult, TimeZone};

use crate::builtins::{R, arg, fresh_object, sval};
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::convert::{
    new_date, new_datetime, new_instant, new_time, new_zoned, to_time_zone_identifier,
};
use super::{METHOD_FLAGS, add_method_len};

struct ClockHost<'a> {
    host: &'a dyn HostHooks<Vm>,
}

impl HostClock for ClockHost<'_> {
    fn get_host_epoch_nanoseconds(&self) -> TemporalResult<EpochNanoseconds> {
        let ms = self.host.now_ms();
        let ns = if ms.is_finite() {
            (ms * 1_000_000.0).trunc() as i128
        } else {
            0
        };
        Ok(EpochNanoseconds::from(ns))
    }
}

impl HostTimeZone for ClockHost<'_> {
    #[optimize(size)]
    fn get_host_time_zone(
        &self,
        _provider: &(impl TimeZoneProvider + ?Sized),
    ) -> TemporalResult<TimeZone> {
        let offset_ms = self.host.local_tz_offset_ms(self.host.now_ms());
        if offset_ms == 0 {
            return Ok(TimeZone::utc());
        }
        let total = i64::from(offset_ms) / 1_000;
        let sign = if total < 0 { '-' } else { '+' };
        let abs = total.abs();
        let hours = abs / 3_600;
        let minutes = (abs % 3_600) / 60;
        let seconds = abs % 60;
        let text = if seconds == 0 {
            format!("{sign}{hours:02}:{minutes:02}")
        } else {
            format!("{sign}{hours:02}:{minutes:02}:{seconds:02}")
        };
        TimeZone::try_from_identifier_str(&text)
    }
}

impl TemporalHostHooks for ClockHost<'_> {}

fn now_for<'a>(host: &'a dyn HostHooks<Vm>) -> Now<ClockHost<'a>> {
    Now::new(ClockHost { host })
}

#[optimize(size)]
fn now_instant(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    let instant = now_for(host)
        .instant()
        .map_err(super::error::temporal_error)?;
    new_instant(vm, &instant)
}

#[optimize(size)]
fn now_time_zone_id(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    let time_zone = now_for(host)
        .time_zone()
        .map_err(super::error::temporal_error)?;
    let id = time_zone
        .identifier()
        .map_err(super::error::temporal_error)?;
    Ok(sval(vm, &id))
}

#[optimize(size)]
fn optional_time_zone(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> R<Option<TimeZone>> {
    let value = arg(args, 0);
    if value.is_undefined() {
        return Ok(None);
    }
    Ok(Some(to_time_zone_identifier(vm, host, value)?))
}

#[optimize(size)]
fn now_zoned_date_time_iso(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let time_zone = optional_time_zone(vm, host, args)?;
    let zdt = now_for(host)
        .zoned_date_time_iso(time_zone)
        .map_err(super::error::temporal_error)?;
    new_zoned(vm, &zdt)
}

#[optimize(size)]
fn now_plain_date_time_iso(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let time_zone = optional_time_zone(vm, host, args)?;
    let dt = now_for(host)
        .plain_date_time_iso(time_zone)
        .map_err(super::error::temporal_error)?;
    new_datetime(vm, &dt)
}

#[optimize(size)]
fn now_plain_date_iso(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let time_zone = optional_time_zone(vm, host, args)?;
    let date = now_for(host)
        .plain_date_iso(time_zone)
        .map_err(super::error::temporal_error)?;
    new_date(vm, &date)
}

#[optimize(size)]
fn now_plain_time_iso(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let time_zone = optional_time_zone(vm, host, args)?;
    let time = now_for(host)
        .plain_time_iso(time_zone)
        .map_err(super::error::temporal_error)?;
    new_time(vm, &time)
}

#[inline(never)]
#[optimize(size)]
pub(crate) fn install_now(vm: &mut Vm, temporal: ObjectId) {
    let base = vm.enter_roots();
    let now = fresh_object(
        vm,
        ObjectKind::Ordinary,
        SlabClass::Class3,
        ShapeId::EMPTY,
        vm.intrinsics.object_proto,
    );
    let value = Value::from_object(now);
    vm.root_temp(value);
    let tag = sval(vm, "Temporal.Now");
    vm.root_temp(tag);
    let _ = crate::builtins::object::define_data(
        vm,
        now,
        crate::atom::Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG),
        tag,
        PropertyFlags::CONFIGURABLE,
    );
    for (name, func) in [
        ("timeZoneId", now_time_zone_id as crate::vm::NativeFnPtr),
        ("instant", now_instant),
        ("plainDateTimeISO", now_plain_date_time_iso),
        ("zonedDateTimeISO", now_zoned_date_time_iso),
        ("plainDateISO", now_plain_date_iso),
        ("plainTimeISO", now_plain_time_iso),
    ] {
        add_method_len(vm, now, name, func, 0);
    }
    let atom = vm.atoms.intern("Now");
    let _ = crate::builtins::object::define_data(vm, temporal, atom, value, METHOD_FLAGS);
    vm.exit_roots(base);
}
