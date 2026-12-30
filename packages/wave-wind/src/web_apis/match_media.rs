// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Media query parsing, evaluation and `matchMedia` / `MediaQueryList` bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{Vm, is_callable};

use crate::events::TargetKey;
use crate::state::{install_ctor, install_method, make_proto, with_state, with_state_mut};

use super::helpers::{
    arg, arg_string, bool_val, define_prop, define_str_prop, global_object_id, illegal_constructor,
    new_object_with_proto, proto_of_global, this_obj,
};

// ---------------------------------------------------------------------------
// matchMedia and MediaQueryList
// ---------------------------------------------------------------------------

pub(super) fn parse_media_px(text: &str) -> Option<f32> {
    let t = text.trim();
    if let Some(v) = t.strip_suffix("px") {
        v.trim().parse::<f32>().ok()
    } else if let Some(v) = t.strip_suffix("rem") {
        v.trim().parse::<f32>().ok().map(|n| n * 16.0)
    } else if let Some(v) = t.strip_suffix("em") {
        v.trim().parse::<f32>().ok().map(|n| n * 16.0)
    } else if t == "0" {
        Some(0.0)
    } else {
        t.parse::<f32>().ok()
    }
}

pub(super) fn parse_ratio(text: &str) -> Option<f32> {
    let mut parts = text.split('/');
    let a = parts.next()?.trim().parse::<f32>().ok()?;
    let b = match parts.next() {
        Some(v) => v.trim().parse::<f32>().ok()?,
        None => 1.0,
    };
    if b == 0.0 { None } else { Some(a / b) }
}

pub(super) fn eval_media_feature(feature: &str, value: &str, width: f32, height: f32) -> bool {
    match feature {
        "min-width" => parse_media_px(value).is_some_and(|v| width >= v),
        "max-width" => parse_media_px(value).is_some_and(|v| width <= v),
        "width" => parse_media_px(value).is_some_and(|v| (width - v).abs() <= 0.5),
        "min-height" => parse_media_px(value).is_some_and(|v| height >= v),
        "max-height" => parse_media_px(value).is_some_and(|v| height <= v),
        "height" => parse_media_px(value).is_some_and(|v| (height - v).abs() <= 0.5),
        "orientation" => match value {
            "landscape" => width >= height,
            "portrait" => height > width,
            _ => false,
        },
        "prefers-color-scheme" => value == "light",
        "prefers-reduced-motion" => value == "no-preference",
        "prefers-contrast" => value == "no-preference",
        "hover" | "any-hover" => value == "hover",
        "pointer" | "any-pointer" => value == "fine",
        "color" | "min-color" => value
            .parse::<f32>()
            .map(|v| v > 0.0)
            .unwrap_or(value == "1"),
        "monochrome" => value.parse::<f32>().map(|v| v == 0.0).unwrap_or(true),
        "aspect-ratio" => {
            parse_ratio(value).is_some_and(|r| height > 0.0 && ((width / height) - r).abs() < 0.01)
        }
        "min-aspect-ratio" => {
            parse_ratio(value).is_some_and(|r| height > 0.0 && (width / height) >= r - 0.01)
        }
        "max-aspect-ratio" => {
            parse_ratio(value).is_some_and(|r| height > 0.0 && (width / height) <= r + 0.01)
        }
        "min-resolution" => value
            .trim_end_matches("dppx")
            .trim()
            .parse::<f32>()
            .map(|v| v <= 1.0)
            .unwrap_or(false),
        "max-resolution" => value
            .trim_end_matches("dppx")
            .trim()
            .parse::<f32>()
            .map(|v| v >= 1.0)
            .unwrap_or(false),
        "resolution" => value
            .trim_end_matches("dppx")
            .trim()
            .parse::<f32>()
            .map(|v| (v - 1.0).abs() < 0.01)
            .unwrap_or(false),
        _ => false,
    }
}

pub(super) fn eval_media_token(token: &str, width: f32, height: f32) -> bool {
    let t = token.trim().to_ascii_lowercase();
    if t.is_empty() {
        return true;
    }
    if t == "all" || t == "screen" {
        return true;
    }
    if t == "print" {
        return false;
    }
    if let Some(inner) = t.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        let inner = inner.trim();
        if let Some((feature, value)) = inner.split_once(':') {
            return eval_media_feature(feature.trim(), value.trim(), width, height);
        }
        return match inner {
            "color" | "hover" | "pointer" | "any-hover" | "any-pointer" => true,
            "monochrome" => true,
            "width" => width > 0.0,
            "height" => height > 0.0,
            _ => false,
        };
    }
    false
}

pub(super) fn evaluate_media_query(query: &str, width: f32, height: f32) -> bool {
    for part in query.split(',') {
        let mut text = part.trim().to_ascii_lowercase();
        let mut negate = false;
        if text.starts_with("not ") {
            negate = true;
            text = text[4..].trim().to_owned();
        } else if text.starts_with("only ") {
            text = text[5..].trim().to_owned();
        }
        let mut result = true;
        for token in text.split(" and ") {
            if !eval_media_token(token, width, height) {
                result = false;
                break;
            }
        }
        if negate {
            result = !result;
        }
        if result {
            return true;
        }
    }
    false
}

pub(super) fn mql_add_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    if callback.is_object() || is_callable(vm, callback) {
        let atom = vm.intern("change");
        with_state_mut(|s| {
            s.events.add_listener(
                TargetKey::Object(obj),
                atom,
                "change",
                callback,
                false,
                false,
                false,
            );
        });
    }
    let _ = host;
    Ok(Value::UNDEFINED)
}

pub(super) fn mql_remove_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let callback = arg(args, 0);
    let atom = vm.intern("change");
    with_state_mut(|s| {
        s.events
            .remove_listener(TargetKey::Object(obj), atom, callback, false);
    });
    let _ = host;
    Ok(Value::UNDEFINED)
}

pub(super) fn match_media(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let query = arg_string(vm, host, args, 0)?;
    let (width, height) = with_state(|s| {
        let vp = s.page.doc.viewport();
        (vp.width, vp.height)
    });
    let matches = evaluate_media_query(&query, width, height);
    let proto = proto_of_global(vm, host, "MediaQueryList")?;
    let obj = new_object_with_proto(vm, proto);
    define_str_prop(vm, host, obj, "media", &query);
    define_prop(vm, host, obj, "matches", bool_val(matches));
    define_prop(vm, host, obj, "onchange", Value::NULL);
    Ok(Value::from_object(obj))
}

pub(super) fn install_match_media(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let parent = with_state(|s| s.protos.event_target);
    let proto = make_proto(vm, parent);
    with_state_mut(|s| s.protos.media_query_list = Some(proto));
    install_ctor(vm, host, "MediaQueryList", proto, illegal_constructor);
    install_method(vm, host, proto, "addListener", mql_add_listener);
    install_method(vm, host, proto, "removeListener", mql_remove_listener);
    let global = global_object_id(vm);
    install_method(vm, host, global, "matchMedia", match_media);
}
