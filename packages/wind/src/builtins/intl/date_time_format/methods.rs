// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `DateTimeFormat` prototype methods, bound formatting, and range formatting.

use super::format::{assemble_parts, local_components};
use super::temporal::{check_temporal_range, format_temporal_value, temporal_kind};
use crate::builtins::intl::{
    BRAND_DATE_TIME_FORMAT, Host, ResolvedOptions, alloc_intl_instance, default_proto, get_prop,
    make_bound_function,
};
use crate::builtins::{R, arg, err, with_roots};
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

pub(super) fn format_config_parts(
    vm: &mut Vm,
    host: Host<'_>,
    config: &Config,
    value: Value,
    if let Some(kind) = temporal_kind(vm, value) {
        let (parts, _) = format_temporal_value(vm, config, value, kind)?;
        return Ok(parts);
    }
    let time = date_for_format(vm, host, value)?;
    let parts = local_components(config, time);
    Ok(assemble_parts(config, parts, true))
}
}
fn dtf_format_call(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?;
}
pub(super) fn format_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    make_bound_function(vm, id, dtf_format_call, 1)
}
pub(super) fn format_to_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let parts = format_config_parts(vm, host, &config, arg(args, 0))?;
}
        return out;
    }
    let month_name_pattern = config.date_style.is_empty()
        && config.time_style.is_empty()
        && !config.has_hour
        && config.weekday.is_empty()
        && config.era.is_empty()
        && !config.day.is_empty()
        && !config.year.is_empty()
        && matches!(config.month.as_str(), "short" | "long" | "narrow");
        matches!(
            "weekday" | "era" | "year" | "month" | "day" | "relatedYear" | "yearName"
        )
    });
        matches!(
            "dayPeriod" | "hour" | "minute" | "second" | "fractionalSecond" | "timeZoneName"
        )
    });
    }
}
    let start_value = arg(args, 0);
    let end_value = arg(args, 1);
    if start_value.is_undefined() || end_value.is_undefined() {
    }
    check_temporal_range(vm, host, start_value, end_value)?;
    let first = format_config_parts(vm, host, &config, start_value)?;
    let second = format_config_parts(vm, host, &config, end_value)?;
}
}
pub(super) fn format_range_to_parts(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
) -> R<Value> {
}
pub(super) fn resolved_options(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        let out = ResolvedOptions::new(vm);
        out.text_nonempty(vm, "locale", &config.locale)?;
        out.text_nonempty(vm, "calendar", &config.calendar)?;
        out.text_nonempty(vm, "numberingSystem", &config.numbering_system)?;
        out.text_nonempty(vm, "timeZone", &config.time_zone)?;
        if config.has_hour {
            out.text_nonempty(vm, "hourCycle", &config.hour_cycle)?;
            out.boolean(vm, "hour12", config.hour12)?;
        }
        out.text_nonempty(vm, "weekday", &config.weekday)?;
        out.text_nonempty(vm, "era", &config.era)?;
        out.text_nonempty(vm, "year", &config.year)?;
        out.text_nonempty(vm, "month", &config.month)?;
        out.text_nonempty(vm, "day", &config.day)?;
        out.text_nonempty(vm, "dayPeriod", &config.day_period)?;
        out.text_nonempty(vm, "hour", &config.hour)?;
        out.text_nonempty(vm, "minute", &config.minute)?;
        out.text_nonempty(vm, "second", &config.second)?;
        if config.fractional > 0 {
            out.number(vm, "fractionalSecondDigits", config.fractional)?;
        }
        out.text_nonempty(vm, "timeZoneName", &config.time_zone_name)?;
        out.text_nonempty(vm, "dateStyle", &config.date_style)?;
        out.text_nonempty(vm, "timeStyle", &config.time_style)?;
        Ok(out.finish())
    })
}
