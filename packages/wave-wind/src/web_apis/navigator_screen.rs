// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `navigator`, `clipboard` and `screen` bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_js_array, make_proto,
    type_error, with_state,
};

use super::helpers::{
    arg_string, bool_val, define_prop, define_str_prop, global_object_id, illegal_constructor,
    new_object_with_proto, promise_resolve, str_value, viewport_size,
};

// ---------------------------------------------------------------------------
// navigator and screen
// ---------------------------------------------------------------------------

macro_rules! const_str_getter {
    ($name:ident, $value:expr) => {
        fn $name(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(str_value(vm, $value))
        }
    };
}

macro_rules! const_bool_getter {
    ($name:ident, $value:expr) => {
        fn $name(
            _vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(bool_val($value))
        }
    };
}

macro_rules! const_num_getter {
    ($name:ident, $value:expr) => {
        fn $name(
            _vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::from_number($value))
        }
    };
}

const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";

fn effective_user_agent() -> String {
    with_state(|s| {
        if s.user_agent.is_empty() || s.user_agent == "Kitesurf/0.0.1" {
            DEFAULT_USER_AGENT.to_owned()
        } else {
            s.user_agent.clone()
        }
    })
}

pub(super) fn nav_user_agent_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = effective_user_agent();
    Ok(str_value(vm, &text))
}

pub(super) fn nav_app_version_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = effective_user_agent();
    Ok(str_value(vm, &text))
}

pub(super) fn nav_languages_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let lang = str_value(vm, "en-US");
    let en = str_value(vm, "en");
    Ok(make_js_array(vm, host, &[lang, en], None))
}

pub(super) fn nav_send_beacon(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let url = arg_string(vm, host, args, 0)?;
    if with_state(|s| s.resolve_url(&url)).is_none() {
        return Err(type_error(
            "Failed to execute 'sendBeacon' on 'Navigator': Invalid URL",
        ));
    }
    Ok(Value::FALSE)
}

const_str_getter!(nav_language_getter, "en-US");
const_str_getter!(nav_platform_getter, "Cloudflare Workers");
const_str_getter!(nav_vendor_getter, "Google Inc.");
const_str_getter!(nav_app_name_getter, "Kitesurf");
const_bool_getter!(nav_online_getter, true);
const_bool_getter!(nav_cookie_enabled_getter, true);
const_bool_getter!(nav_webdriver_getter, true);
const_num_getter!(nav_hardware_concurrency_getter, 8.0);
const_num_getter!(nav_device_memory_getter, 8.0);
const_num_getter!(nav_max_touch_points_getter, 0.0);

pub(super) fn clipboard_write_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    promise_resolve(vm, host, Value::UNDEFINED)
}

pub(super) fn clipboard_read_text(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let empty = str_value(vm, "");
    promise_resolve(vm, host, empty)
}

pub(super) fn install_navigator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Navigator", proto, illegal_constructor);
    install_accessor(
        vm,
        host,
        proto,
        "userAgent",
        Some(nav_user_agent_getter),
        None,
    );
    install_accessor(vm, host, proto, "language", Some(nav_language_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "languages",
        Some(nav_languages_getter),
        None,
    );
    install_accessor(vm, host, proto, "platform", Some(nav_platform_getter), None);
    install_accessor(vm, host, proto, "vendor", Some(nav_vendor_getter), None);
    install_accessor(vm, host, proto, "appName", Some(nav_app_name_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "appVersion",
        Some(nav_app_version_getter),
        None,
    );
    install_accessor(vm, host, proto, "onLine", Some(nav_online_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "cookieEnabled",
        Some(nav_cookie_enabled_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "webdriver",
        Some(nav_webdriver_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "hardwareConcurrency",
        Some(nav_hardware_concurrency_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "deviceMemory",
        Some(nav_device_memory_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "maxTouchPoints",
        Some(nav_max_touch_points_getter),
        None,
    );
    install_method(vm, host, proto, "sendBeacon", nav_send_beacon);
    let navigator = new_object_with_proto(vm, Some(proto));
    let clipboard = new_object_with_proto(vm, None);
    install_method(vm, host, clipboard, "writeText", clipboard_write_text);
    install_method(vm, host, clipboard, "readText", clipboard_read_text);
    define_prop(
        vm,
        host,
        navigator,
        "clipboard",
        Value::from_object(clipboard),
    );
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "navigator",
        Value::from_object(navigator),
        true,
        true,
        true,
    );
}

pub(super) fn screen_width_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (w, _) = viewport_size();
    Ok(Value::from_number(w))
}

pub(super) fn screen_height_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, h) = viewport_size();
    Ok(Value::from_number(h))
}

pub(super) fn screen_orientation_lock(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    promise_resolve(vm, host, Value::UNDEFINED)
}

pub(super) fn screen_orientation_unlock(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn install_screen(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Screen", proto, illegal_constructor);
    install_accessor(vm, host, proto, "width", Some(screen_width_getter), None);
    install_accessor(vm, host, proto, "height", Some(screen_height_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "availWidth",
        Some(screen_width_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "availHeight",
        Some(screen_height_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "colorDepth",
        Some(const_num_getter_24),
        None,
    );
    install_accessor(
        vm,
        host,
        proto,
        "pixelDepth",
        Some(const_num_getter_24),
        None,
    );
    let screen = new_object_with_proto(vm, Some(proto));
    let orientation = new_object_with_proto(vm, None);
    define_prop(vm, host, orientation, "angle", Value::from_i32(0));
    define_str_prop(vm, host, orientation, "type", "landscape-primary");
    install_method(vm, host, orientation, "lock", screen_orientation_lock);
    install_method(vm, host, orientation, "unlock", screen_orientation_unlock);
    define_prop(
        vm,
        host,
        screen,
        "orientation",
        Value::from_object(orientation),
    );
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "screen",
        Value::from_object(screen),
        true,
        true,
        true,
    );
}

pub(super) fn const_num_getter_24(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(24))
}
