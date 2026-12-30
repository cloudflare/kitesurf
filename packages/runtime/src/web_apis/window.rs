// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Window global properties, scroll helpers, event handlers and installer.

use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{NativeFnPtr, Vm, is_callable, set_property};
use wind::HostHandle;

use crate::binding_macros::{FromJs, IntoJs};
use crate::events::TargetKey;
use crate::idl::BindingContext;
use crate::idl::types::{
    DeferredRequestInit, RequestInit, ScrollBehavior, ScrollToOptions, StructuredSerializeOptions,
    WindowScrollIdl,
};
use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_proto, with_state,
    with_state_mut,
};
use crate::traits::WaveDocument;

use super::helpers::{
    arg, arg_string, bool_val, get_global_prop, get_prop_bool, get_prop_named, global_object_id,
    global_object_value, global_value, new_object_with_proto, promise_reject, promise_resolve,
    set_prop_named, str_value, to_bool, value_to_number, value_to_string, viewport_size,
};
use super::event_init::create_event_obj;
use super::event_dispatch::{dispatch_event_override, dispatch_window_event_value};
use super::messaging::post_window_message;
use super::timers::{
    cancel_animation_frame, cancel_idle_callback, clear_timer, queue_microtask_native,
    request_animation_frame, request_idle_callback, set_interval, set_timeout,
};
use super::selection::get_selection;
use super::dom_exception::throw_dom_exception;
use super::encoding::{atob_native, btoa_native, structured_clone_native};

// ---------------------------------------------------------------------------
// Window global wiring
// ---------------------------------------------------------------------------

/// Host handle of the lazy `WindowProperties` object; keep in sync with cssom::host_traps.
const WINDOW_NAMED_PROPS_HANDLE: u32 = 0xFFFF_FF01;

fn window_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(ErrorKind::TypeError, "Illegal constructor"))
}

/// Builds `window -> Window.prototype -> WindowProperties -> EventTarget.prototype`.
fn install_window_prototype_chain(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: ObjectId) {
    let event_target = with_state(|s| s.protos.event_target)
        .or(vm.intrinsics.object_proto)
        .expect("Object.prototype");
    let base = vm.enter_roots();
    let named_props = vm.alloc_host_object(HostHandle::new(WINDOW_NAMED_PROPS_HANDLE), false);
    let Some(named_id) = named_props.as_object() else {
        vm.exit_roots(base);
        return;
    };
    vm.root_temp(named_props);
    let mut header = vm.heap.header(named_id);
    header.proto = Some(event_target);
    vm.heap.set_header(named_id, &header);
    let window_proto = make_proto(vm, Some(named_id));
    vm.root_temp(Value::from_object(window_proto));
    let _ = install_ctor(vm, host, "Window", window_proto, window_ctor);
    let mut global_header = vm.heap.header(global);
    global_header.proto = Some(window_proto);
    vm.heap.set_header(global, &global_header);
    vm.heap.shapes.bump_proto_for_object(global);
    vm.exit_roots(base);
}

pub(super) fn window_document_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = with_state_mut(|s| {
        let root = s.page.document_root();
        s.wrap_node(vm, root)
    });
    Ok(value)
}

pub(super) fn window_inner_width_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (w, _) = viewport_size();
    Ok(Value::from_number(w))
}

pub(super) fn window_inner_height_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let (_, h) = viewport_size();
    Ok(Value::from_number(h))
}

pub(super) fn window_device_pixel_ratio_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(1))
}

pub(super) fn window_scroll_x_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(with_state(|s| s.scroll_x)))
}

pub(super) fn window_scroll_y_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_number(with_state(|s| s.scroll_y)))
}

pub(super) fn window_origin_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let origin = with_state(|s| s.url.origin().ascii_serialization());
    Ok(str_value(vm, &origin))
}

pub(super) fn window_origin_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let global = global_object_id(vm);
    install_data(vm, host, global, "origin", arg(args, 0), true, true, true);
    Ok(Value::UNDEFINED)
}

pub(super) fn window_name_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = get_global_prop(vm, host, "__ks_window_name")?;
    if value.is_undefined() {
        Ok(str_value(vm, ""))
    } else {
        Ok(value)
    }
}

pub(super) fn window_name_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let text = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &text);
    let global = global_object_id(vm);
    let atom = vm.intern("__ks_window_name");
    let _ = set_property(vm, host, Value::from_object(global), atom, value, false);
    Ok(Value::UNDEFINED)
}

pub(super) fn window_closed_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}

pub(super) fn window_null_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::NULL)
}

pub(super) fn window_zero_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_i32(0))
}

pub(super) fn window_event_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(with_state(|s| s.events.current_event))
}

fn type_error_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    message: &str,
) -> Result<Value, JsError> {
    let ctor = global_value(vm, "TypeError");
    let msg = str_value(vm, message);
    if ctor.is_object() {
        return vm.construct_value_with_target(host, ctor, &[msg], ctor);
    }
    Ok(msg)
}

fn scroll_rejected(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    message: &str,
) -> Result<Value, JsError> {
    let reason = type_error_value(vm, host, message)?;
    promise_reject(vm, host, reason)
}

fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

pub(super) fn apply_window_scroll(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    relative: bool,
) -> Result<Value, JsError> {
    let (mut x, mut y) = with_state(|s| (s.scroll_x, s.scroll_y));
    if args.is_empty() {
        return promise_resolve(vm, host, Value::UNDEFINED);
    }
    if args.len() == 1 {
        let first = args[0];
        if first.is_nullish() {
            return promise_resolve(vm, host, Value::UNDEFINED);
        }
        let options = match ScrollToOptions::from_js(vm, host, first) {
            Ok(options) => options,
            Err(error) => {
                let message = if error.message.as_str() == "invalid ScrollBehavior value" {
                    "The provided value is not of type 'ScrollBehavior'."
                } else {
                    "The provided value is not of type 'ScrollToOptions'."
                };
                return scroll_rejected(vm, host, message);
            }
        };
        // The engine commits scroll offsets immediately for every ScrollBehavior variant.
        let _behavior: ScrollBehavior = options.behavior;
        if let Some(left) = options.left {
            let n = finite_or_zero(left);
            x = if relative { x + n } else { n };
        }
        if let Some(top) = options.top {
            let n = finite_or_zero(top);
            y = if relative { y + n } else { n };
        }
    } else {
        let nx = finite_or_zero(value_to_number(vm, host, args[0]).unwrap_or(f64::NAN));
        let ny = finite_or_zero(value_to_number(vm, host, args[1]).unwrap_or(f64::NAN));
        x = if relative { x + nx } else { nx };
        y = if relative { y + ny } else { ny };
    }
    with_state_mut(|s| {
        s.scroll_x = x.max(0.0);
        s.scroll_y = y.max(0.0);
    });
    promise_resolve(vm, host, Value::UNDEFINED)
}

fn prime_initial_style_for_load() {
    let needs = with_state(|s| {
        if s.ready_state == "complete" || s.page.layout_runs != 0 {
            return false;
        }
        let Some(el) = s.page.document_element() else {
            return false;
        };
        s.page.doc.with_computed_style(el, |_| ()).is_none()
    });
    if !needs {
        return;
    }
    let has_sheets = with_state_mut(|s| {
        s.page.doc.settle_style_elements();
        s.page.doc.has_style_elements()
    });
    if has_sheets {
        with_state_mut(|s| s.page.doc.resolve_styles());
    }
}

pub(super) fn window_scroll_to(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let binding = WindowScrollBinding::new(vm, host);
    <WindowScrollBinding as WindowScrollIdl>::scrollTo(&binding, args)
}

pub(super) fn window_scroll_by(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let binding = WindowScrollBinding::new(vm, host);
    <WindowScrollBinding as WindowScrollIdl>::scrollBy(&binding, args)
}

pub(super) fn window_add_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event_type = arg_string(vm, host, args, 0)?;
    if event_type == "load" {
        prime_initial_style_for_load();
    }
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive) = if options.is_object() {
        (
            get_prop_bool(vm, host, options, "capture"),
            get_prop_bool(vm, host, options, "once"),
            get_prop_bool(vm, host, options, "passive"),
        )
    } else {
        (to_bool(vm, options), false, false)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.add_listener(
            TargetKey::Window,
            atom,
            &event_type,
            callback,
            capture,
            once,
            passive,
        );
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn window_remove_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event_type = arg_string(vm, host, args, 0)?;
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        to_bool(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events
            .remove_listener(TargetKey::Window, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn window_dispatch_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = if this.is_object() {
        this
    } else {
        global_object_value(vm)
    };
    dispatch_event_override(vm, host, target, args)
}

pub(super) fn window_report_error(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let error = arg(args, 0);
    let message = value_to_string(vm, host, error).unwrap_or_default();
    with_state_mut(|s| s.errors.push(message.clone()));
    let event = create_event_obj(vm, host, "ErrorEvent", "error", false, true);
    if event.is_object() {
        let message_val = str_value(vm, &message);
        let _ = set_prop_named(vm, host, event, "message", message_val);
        let _ = set_prop_named(vm, host, event, "error", error);
        let _ = dispatch_window_event_value(vm, host, event);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn window_post_message(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    post_window_message(vm, host, this, args)
}

pub(super) fn window_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

fn window_find(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::FALSE)
}

pub(super) fn window_is_secure_context_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let secure = with_state(|s| {
        let url = &s.url;
        url.scheme() == "https"
            || url.as_str() == "about:blank"
            || matches!(url.host_str(), Some("localhost" | "127.0.0.1"))
    });
    Ok(bool_val(secure))
}

pub(super) fn window_client_information_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    get_global_prop(vm, host, "navigator")
}

fn install_bar_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, global: ObjectId, name: &str) {
    let bar = new_object_with_proto(vm, None);
    install_data(vm, host, bar, "visible", Value::TRUE, true, true, true);
    install_data(
        vm,
        host,
        global,
        name,
        Value::from_object(bar),
        true,
        true,
        true,
    );
}

pub(super) fn window_get_selection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(get_selection(vm, host))
}

pub(super) fn window_alert(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !with_state(|s| s.sandbox.modals) {
        return Ok(Value::UNDEFINED);
    }
    // No dialog backend; Chrome headless dismisses dialogs without a visible result.
    Ok(Value::UNDEFINED)
}

pub(super) fn window_confirm(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !with_state(|s| s.sandbox.modals) {
        return Ok(Value::FALSE);
    }
    Ok(Value::FALSE)
}

pub(super) fn window_prompt(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if !with_state(|s| s.sandbox.modals) {
        return Ok(Value::NULL);
    }
    Ok(Value::NULL)
}

fn popup_close(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if this.is_object() {
        let _ = set_prop_named(vm, host, this, "closed", Value::TRUE);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn window_open(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if !with_state(|s| s.sandbox.popups) {
        return Ok(Value::NULL);
    }
    let url = if arg(args, 0).is_undefined() {
        String::new()
    } else {
        arg_string(vm, host, args, 0)?
    };
    let Some(resolved) = with_state(|s| s.resolve_url(&url)).map(|u| u.to_string()) else {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    };
    let popup = new_object_with_proto(vm, None);
    install_data(vm, host, popup, "closed", Value::FALSE, true, true, true);
    let opener = global_object_value(vm);
    install_data(vm, host, popup, "opener", opener, true, true, true);
    let location = new_object_with_proto(vm, None);
    let href = str_value(vm, &resolved);
    install_data(vm, host, location, "href", href, true, true, true);
    let location_val = Value::from_object(location);
    install_data(vm, host, popup, "location", location_val, true, true, true);
    install_method(vm, host, popup, "close", popup_close);
    install_method(vm, host, popup, "focus", window_noop);
    install_method(vm, host, popup, "blur", window_noop);
    install_method(vm, host, popup, "postMessage", window_noop);
    Ok(Value::from_object(popup))
}

macro_rules! window_on_handler_pair {
    ($get:ident, $set:ident, $event:literal) => {
        fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            Ok(with_state(|s| {
                s.events.get_inline_handler(TargetKey::Window, atom)
            }))
        }
        fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            _this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            let handler = arg(args, 0);
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Window, atom, handler)
            });
            Ok(Value::UNDEFINED)
        }
    };
}

window_on_handler_pair!(win_onload_get, win_onload_set, "load");
window_on_handler_pair!(win_onerror_get, win_onerror_set, "error");
window_on_handler_pair!(win_onhashchange_get, win_onhashchange_set, "hashchange");
window_on_handler_pair!(win_onpopstate_get, win_onpopstate_set, "popstate");
window_on_handler_pair!(win_onmessage_get, win_onmessage_set, "message");
window_on_handler_pair!(
    win_onmessageerror_get,
    win_onmessageerror_set,
    "messageerror"
);
window_on_handler_pair!(win_onresize_get, win_onresize_set, "resize");
window_on_handler_pair!(win_onscroll_get, win_onscroll_set, "scroll");
window_on_handler_pair!(
    win_onbeforeunload_get,
    win_onbeforeunload_set,
    "beforeunload"
);
window_on_handler_pair!(win_onunload_get, win_onunload_set, "unload");
window_on_handler_pair!(win_onpageshow_get, win_onpageshow_set, "pageshow");
window_on_handler_pair!(win_onpagehide_get, win_onpagehide_set, "pagehide");
window_on_handler_pair!(win_onfocus_get, win_onfocus_set, "focus");
window_on_handler_pair!(win_onblur_get, win_onblur_set, "blur");
window_on_handler_pair!(win_onstorage_get, win_onstorage_set, "storage");
window_on_handler_pair!(win_ononline_get, win_ononline_set, "online");
window_on_handler_pair!(win_onoffline_get, win_onoffline_set, "offline");
window_on_handler_pair!(
    win_onrejectionhandled_get,
    win_onrejectionhandled_set,
    "rejectionhandled"
);
window_on_handler_pair!(
    win_onunhandledrejection_get,
    win_onunhandledrejection_set,
    "unhandledrejection"
);

fn install_named_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: ObjectId,
    name: &str,
    func: NativeFnPtr,
    length: i32,
) {
    let atom = vm.intern(name);
    let function = vm.register_native(atom, func);
    if let Some(id) = function.as_object() {
        let name_val = str_value(vm, name);
        install_data(vm, host, id, "name", name_val, false, false, true);
        install_data(
            vm,
            host,
            id,
            "length",
            Value::from_i32(length),
            false,
            false,
            true,
        );
    }
    install_data(vm, host, target, name, function, true, false, true);
}

pub(super) fn install_window(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let global = global_object_id(vm);
    with_state_mut(|s| {
        s.window_obj = Some(global);
        s.reset_window_named_names();
    });
    let global_val = Value::from_object(global);
    for name in ["window", "self", "top", "parent", "frames"] {
        install_data(vm, host, global, name, global_val, true, true, true);
    }
    for (name, get, set) in [
        (
            "onload",
            win_onload_get as NativeFnPtr,
            win_onload_set as NativeFnPtr,
        ),
        ("onerror", win_onerror_get, win_onerror_set),
        ("onhashchange", win_onhashchange_get, win_onhashchange_set),
        ("onpopstate", win_onpopstate_get, win_onpopstate_set),
        ("onmessage", win_onmessage_get, win_onmessage_set),
        (
            "onmessageerror",
            win_onmessageerror_get,
            win_onmessageerror_set,
        ),
        ("onresize", win_onresize_get, win_onresize_set),
        ("onscroll", win_onscroll_get, win_onscroll_set),
        (
            "onbeforeunload",
            win_onbeforeunload_get,
            win_onbeforeunload_set,
        ),
        ("onunload", win_onunload_get, win_onunload_set),
        ("onpageshow", win_onpageshow_get, win_onpageshow_set),
        ("onpagehide", win_onpagehide_get, win_onpagehide_set),
        ("onfocus", win_onfocus_get, win_onfocus_set),
        ("onblur", win_onblur_get, win_onblur_set),
        ("onstorage", win_onstorage_get, win_onstorage_set),
        ("ononline", win_ononline_get, win_ononline_set),
        ("onoffline", win_onoffline_get, win_onoffline_set),
        (
            "onrejectionhandled",
            win_onrejectionhandled_get,
            win_onrejectionhandled_set,
        ),
        (
            "onunhandledrejection",
            win_onunhandledrejection_get,
            win_onunhandledrejection_set,
        ),
    ] {
        install_accessor(vm, host, global, name, Some(get), Some(set));
    }
    install_accessor(
        vm,
        host,
        global,
        "document",
        Some(window_document_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "innerWidth",
        Some(window_inner_width_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "outerWidth",
        Some(window_inner_width_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "innerHeight",
        Some(window_inner_height_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "outerHeight",
        Some(window_inner_height_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "devicePixelRatio",
        Some(window_device_pixel_ratio_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "scrollX",
        Some(window_scroll_x_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "scrollY",
        Some(window_scroll_y_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "pageXOffset",
        Some(window_scroll_x_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "pageYOffset",
        Some(window_scroll_y_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "origin",
        Some(window_origin_getter),
        Some(window_origin_setter),
    );
    install_accessor(
        vm,
        host,
        global,
        "name",
        Some(window_name_getter),
        Some(window_name_setter),
    );
    install_accessor(vm, host, global, "closed", Some(window_closed_getter), None);
    install_accessor(vm, host, global, "opener", Some(window_null_getter), None);
    install_accessor(
        vm,
        host,
        global,
        "frameElement",
        Some(window_null_getter),
        None,
    );
    install_accessor(vm, host, global, "length", Some(window_zero_getter), None);
    install_accessor(vm, host, global, "event", Some(window_event_getter), None);
    install_named_method(vm, host, global, "scroll", window_scroll_to, 0);
    install_named_method(vm, host, global, "scrollTo", window_scroll_to, 0);
    install_named_method(vm, host, global, "scrollBy", window_scroll_by, 0);

    let existing_add = get_global_prop(vm, host, "addEventListener").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_add) {
        install_method(
            vm,
            host,
            global,
            "addEventListener",
            window_add_event_listener,
        );
    }
    let existing_remove =
        get_global_prop(vm, host, "removeEventListener").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_remove) {
        install_method(
            vm,
            host,
            global,
            "removeEventListener",
            window_remove_event_listener,
        );
    }
    let existing_dispatch = get_global_prop(vm, host, "dispatchEvent").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_dispatch) {
        install_method(vm, host, global, "dispatchEvent", window_dispatch_event);
    }

    install_method(vm, host, global, "reportError", window_report_error);
    install_method(vm, host, global, "postMessage", window_post_message);
    install_method(vm, host, global, "alert", window_alert);
    install_method(vm, host, global, "confirm", window_confirm);
    install_method(vm, host, global, "prompt", window_prompt);
    install_method(vm, host, global, "focus", window_noop);
    install_method(vm, host, global, "blur", window_noop);
    install_method(vm, host, global, "print", window_noop);
    install_method(vm, host, global, "stop", window_noop);
    install_method(vm, host, global, "close", window_noop);
    install_method(vm, host, global, "open", window_open);
    install_method(vm, host, global, "getSelection", window_get_selection);

    install_method(vm, host, global, "setTimeout", set_timeout);
    install_method(vm, host, global, "clearTimeout", clear_timer);
    install_method(vm, host, global, "setInterval", set_interval);
    install_method(vm, host, global, "clearInterval", clear_timer);
    install_method(
        vm,
        host,
        global,
        "requestAnimationFrame",
        request_animation_frame,
    );
    install_method(
        vm,
        host,
        global,
        "cancelAnimationFrame",
        cancel_animation_frame,
    );
    install_method(
        vm,
        host,
        global,
        "requestIdleCallback",
        request_idle_callback,
    );
    install_method(vm, host, global, "cancelIdleCallback", cancel_idle_callback);
    let existing_microtask =
        get_global_prop(vm, host, "queueMicrotask").unwrap_or(Value::UNDEFINED);
    if !is_callable(vm, existing_microtask) {
        install_method(vm, host, global, "queueMicrotask", queue_microtask_native);
    }
    install_method(vm, host, global, "btoa", btoa_native);
    install_method(vm, host, global, "atob", atob_native);
    install_method(vm, host, global, "structuredClone", structured_clone_native);
    install_accessor(
        vm,
        host,
        global,
        "isSecureContext",
        Some(window_is_secure_context_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        global,
        "clientInformation",
        Some(window_client_information_getter),
        None,
    );
    install_data(
        vm,
        host,
        global,
        "originAgentCluster",
        Value::TRUE,
        true,
        true,
        true,
    );
    let status_value = str_value(vm, "");
    install_data(vm, host, global, "status", status_value, true, true, true);
    let external_id = new_object_with_proto(vm, None);
    install_data(
        vm,
        host,
        global,
        "external",
        Value::from_object(external_id),
        true,
        true,
        true,
    );
    for name in [
        "locationbar",
        "menubar",
        "personalbar",
        "scrollbars",
        "statusbar",
        "toolbar",
    ] {
        install_bar_prop(vm, host, global, name);
    }
    for name in ["screenX", "screenY", "screenLeft", "screenTop"] {
        install_data(vm, host, global, name, Value::from_i32(0), true, true, true);
    }
    for name in ["moveTo", "moveBy", "resizeTo", "resizeBy"] {
        install_named_method(vm, host, global, name, window_noop, 2);
    }
    for name in ["captureEvents", "releaseEvents"] {
        install_named_method(vm, host, global, name, window_noop, 0);
    }
    install_named_method(vm, host, global, "find", window_find, 0);
    install_window_prototype_chain(vm, host, global);
}

// ---------------------------------------------------------------------------
// Generated `WindowScrollIdl` trait binding
// ---------------------------------------------------------------------------

struct WindowScrollBinding<'a> {
    ctx: BindingContext<'a>,
}

impl<'a> WindowScrollBinding<'a> {
    fn new(vm: &'a mut Vm, host: &'a mut dyn HostHooks<Vm>) -> Self {
        Self {
            ctx: BindingContext::new(vm, host),
        }
    }

    fn get_global(&self, name: &str) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| get_global_prop(vm, host, name))
    }

    fn get_global_typed<T: FromJs>(&self, name: &str) -> Result<T, JsError> {
        self.ctx.with(|vm, host| {
            let value = get_global_prop(vm, host, name)?;
            T::from_js(vm, host, value)
        })
    }

    fn set_global(&self, name: &str, value: Value) -> Result<(), JsError> {
        self.ctx.with(|vm, host| {
            let global = global_object_value(vm);
            let atom = vm.intern(name);
            let _ = set_property(vm, host, global, atom, value, false)?;
            Ok(())
        })
    }

    fn call_global(&self, name: &str, args: &[Value]) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| {
            let global = global_object_value(vm);
            let func = get_prop_named(vm, host, global, name)?;
            if !is_callable(vm, func) {
                return Ok(Value::UNDEFINED);
            }
            vm.call_value(func, global, args, host)
        })
    }

    fn value_of<T: IntoJs>(&self, value: T) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| value.into_js(vm, host))
    }

    fn decode_js_value<T: FromJs>(&self, value: Value) -> Result<T, JsError> {
        self.ctx.with(|vm, host| T::from_js(vm, host, value))
    }

    fn optional_string_value(&self, value: Option<String>) -> Result<Value, JsError> {
        match value {
            Some(text) => self.value_of(text),
            None => Ok(Value::UNDEFINED),
        }
    }

    fn inline_handler(&self, event: &str) -> Result<Option<Value>, JsError> {
        self.ctx.with(|vm, _host| {
            let atom = vm.intern(event);
            let value = with_state(|s| s.events.get_inline_handler(TargetKey::Window, atom));
            Ok(optional_value(value))
        })
    }

    fn set_inline_handler(&self, event: &str, value: Option<Value>) -> Result<(), JsError> {
        self.ctx.with(|vm, _host| {
            let atom = vm.intern(event);
            let handler = value.unwrap_or(Value::NULL);
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Window, atom, handler);
            });
            Ok(())
        })
    }
}

fn optional_value(value: Value) -> Option<Value> {
    if value.is_nullish() {
        None
    } else {
        Some(value)
    }
}

fn request_init_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    init: &RequestInit,
) -> Result<Value, JsError> {
    let obj = new_object_with_proto(vm, None);
    let value = Value::from_object(obj);
    if let Some(method) = init.method.as_deref() {
        let method_value = str_value(vm, method);
        set_prop_named(vm, host, value, "method", method_value)?;
    }
    if let Some(headers) = init.headers {
        set_prop_named(vm, host, value, "headers", headers)?;
    }
    if let Some(body) = init.body {
        set_prop_named(vm, host, value, "body", body)?;
    }
    if let Some(referrer) = init.referrer.as_deref() {
        let referrer_value = str_value(vm, referrer);
        set_prop_named(vm, host, value, "referrer", referrer_value)?;
    }
    if let Some(referrer_policy) = init.referrerPolicy {
        set_prop_named(vm, host, value, "referrerPolicy", referrer_policy)?;
    }
    if let Some(mode) = init.mode {
        let js = mode.into_js(vm, host)?;
        set_prop_named(vm, host, value, "mode", js)?;
    }
    if let Some(credentials) = init.credentials {
        let js = credentials.into_js(vm, host)?;
        set_prop_named(vm, host, value, "credentials", js)?;
    }
    if let Some(cache) = init.cache {
        let js = cache.into_js(vm, host)?;
        set_prop_named(vm, host, value, "cache", js)?;
    }
    if let Some(redirect) = init.redirect {
        let js = redirect.into_js(vm, host)?;
        set_prop_named(vm, host, value, "redirect", js)?;
    }
    if let Some(integrity) = init.integrity.as_deref() {
        let integrity_value = str_value(vm, integrity);
        set_prop_named(vm, host, value, "integrity", integrity_value)?;
    }
    if let Some(keepalive) = init.keepalive {
        let js = if keepalive { Value::TRUE } else { Value::FALSE };
        set_prop_named(vm, host, value, "keepalive", js)?;
    }
    if let Some(signal) = init.signal {
        set_prop_named(vm, host, value, "signal", signal)?;
    }
    if let Some(duplex) = init.duplex {
        let js = duplex.into_js(vm, host)?;
        set_prop_named(vm, host, value, "duplex", js)?;
    }
    if let Some(priority) = init.priority {
        let js = priority.into_js(vm, host)?;
        set_prop_named(vm, host, value, "priority", js)?;
    }
    if let Some(window) = init.window {
        set_prop_named(vm, host, value, "window", window)?;
    }
    Ok(value)
}

macro_rules! window_idl_handlers {
    ($($getter:ident => $setter:ident => $event:literal),* $(,)?) => {
        $(
            fn $getter(&self) -> Result<Option<Value>, JsError> {
                self.inline_handler($event)
            }

            fn $setter(&self, value: Option<Value>) -> Result<(), JsError> {
                self.set_inline_handler($event, value)
            }
        )*
    };
}

#[allow(non_snake_case)]
impl WindowScrollIdl for WindowScrollBinding<'_> {
    fn window(&self) -> Result<Value, JsError> {
        self.get_global("window")
    }

    fn self_(&self) -> Result<Value, JsError> {
        self.get_global("self")
    }

    fn document(&self) -> Result<Value, JsError> {
        self.get_global("document")
    }

    fn name(&self) -> Result<String, JsError> {
        self.get_global_typed("name")
    }

    fn set_name(&self, value: String) -> Result<(), JsError> {
        let value = self.value_of(value)?;
        self.set_global("name", value)
    }

    fn location(&self) -> Result<Value, JsError> {
        self.get_global("location")
    }

    fn history(&self) -> Result<Value, JsError> {
        self.get_global("history")
    }

    fn navigation(&self) -> Result<Value, JsError> {
        self.get_global("navigation")
    }

    fn customElements(&self) -> Result<Value, JsError> {
        self.get_global("customElements")
    }

    fn locationbar(&self) -> Result<Value, JsError> {
        self.get_global("locationbar")
    }

    fn menubar(&self) -> Result<Value, JsError> {
        self.get_global("menubar")
    }

    fn personalbar(&self) -> Result<Value, JsError> {
        self.get_global("personalbar")
    }

    fn scrollbars(&self) -> Result<Value, JsError> {
        self.get_global("scrollbars")
    }

    fn statusbar(&self) -> Result<Value, JsError> {
        self.get_global("statusbar")
    }

    fn toolbar(&self) -> Result<Value, JsError> {
        self.get_global("toolbar")
    }

    fn status(&self) -> Result<String, JsError> {
        let value = self.get_global("status")?;
        if value.is_undefined() {
            return Ok(String::new());
        }
        self.decode_js_value(value)
    }

    fn set_status(&self, value: String) -> Result<(), JsError> {
        let value = self.value_of(value)?;
        self.set_global("status", value)
    }

    fn close(&self) -> Result<(), JsError> {
        self.call_global("close", &[]).map(|_| ())
    }

    fn closed(&self) -> Result<bool, JsError> {
        self.get_global_typed("closed")
    }

    fn stop(&self) -> Result<(), JsError> {
        self.call_global("stop", &[]).map(|_| ())
    }

    fn focus(&self) -> Result<(), JsError> {
        self.call_global("focus", &[]).map(|_| ())
    }

    fn blur(&self) -> Result<(), JsError> {
        self.call_global("blur", &[]).map(|_| ())
    }

    fn frames(&self) -> Result<Value, JsError> {
        self.get_global("frames")
    }

    fn length(&self) -> Result<u32, JsError> {
        self.get_global_typed("length")
    }

    fn top(&self) -> Result<Option<Value>, JsError> {
        Ok(optional_value(self.get_global("top")?))
    }

    fn opener(&self) -> Result<Value, JsError> {
        self.get_global("opener")
    }

    fn set_opener(&self, value: Value) -> Result<(), JsError> {
        self.set_global("opener", value)
    }

    fn parent(&self) -> Result<Option<Value>, JsError> {
        Ok(optional_value(self.get_global("parent")?))
    }

    fn frameElement(&self) -> Result<Option<Value>, JsError> {
        Ok(optional_value(self.get_global("frameElement")?))
    }

    fn open(
        &self,
        url: Option<String>,
        target: Option<String>,
        features: Option<String>,
    ) -> Result<Option<Value>, JsError> {
        let args = [
            self.optional_string_value(url)?,
            self.optional_string_value(target)?,
            self.optional_string_value(features)?,
        ];
        let value = self.call_global("open", &args)?;
        Ok(optional_value(value))
    }

    fn navigator(&self) -> Result<Value, JsError> {
        self.get_global("navigator")
    }

    fn clientInformation(&self) -> Result<Value, JsError> {
        let value = self.get_global("clientInformation")?;
        if value.is_undefined() {
            self.get_global("navigator")
        } else {
            Ok(value)
        }
    }

    fn originAgentCluster(&self) -> Result<bool, JsError> {
        self.get_global_typed("originAgentCluster")
    }

    fn alert(&self, args: &[Value]) -> Result<Value, JsError> {
        self.call_global("alert", args)
    }

    fn confirm(&self, message: Option<String>) -> Result<bool, JsError> {
        let arg = self.optional_string_value(message)?;
        let value = self.call_global("confirm", &[arg])?;
        self.decode_js_value(value)
    }

    fn prompt(
        &self,
        message: Option<String>,
        r#default: Option<String>,
    ) -> Result<Option<String>, JsError> {
        let args = [
            self.optional_string_value(message)?,
            self.optional_string_value(r#default)?,
        ];
        let value = self.call_global("prompt", &args)?;
        self.decode_js_value(value)
    }

    fn print(&self) -> Result<(), JsError> {
        self.call_global("print", &[]).map(|_| ())
    }

    fn postMessage(&self, args: &[Value]) -> Result<Value, JsError> {
        self.call_global("postMessage", args)
    }

    fn event(&self) -> Result<Value, JsError> {
        self.get_global("event")
    }

    fn captureEvents(&self) -> Result<(), JsError> {
        self.call_global("captureEvents", &[]).map(|_| ())
    }

    fn releaseEvents(&self) -> Result<(), JsError> {
        self.call_global("releaseEvents", &[]).map(|_| ())
    }

    fn external(&self) -> Result<Value, JsError> {
        self.get_global("external")
    }

    fn getComputedStyle(&self, elt: Value, pseudoElt: Option<String>) -> Result<Value, JsError> {
        let pseudo = self.optional_string_value(pseudoElt)?;
        self.call_global("getComputedStyle", &[elt, pseudo])
    }

    fn matchMedia(&self, query: String) -> Result<Value, JsError> {
        let query = self.value_of(query)?;
        self.call_global("matchMedia", &[query])
    }

    fn screen(&self) -> Result<Value, JsError> {
        self.get_global("screen")
    }

    fn visualViewport(&self) -> Result<Option<Value>, JsError> {
        Ok(optional_value(self.get_global("visualViewport")?))
    }

    fn moveTo(&self, x: i32, y: i32) -> Result<(), JsError> {
        self.call_global("moveTo", &[Value::from_i32(x), Value::from_i32(y)])
            .map(|_| ())
    }

    fn moveBy(&self, x: i32, y: i32) -> Result<(), JsError> {
        self.call_global("moveBy", &[Value::from_i32(x), Value::from_i32(y)])
            .map(|_| ())
    }

    fn resizeTo(&self, width: i32, height: i32) -> Result<(), JsError> {
        self.call_global(
            "resizeTo",
            &[Value::from_i32(width), Value::from_i32(height)],
        )
        .map(|_| ())
    }

    fn resizeBy(&self, x: i32, y: i32) -> Result<(), JsError> {
        self.call_global("resizeBy", &[Value::from_i32(x), Value::from_i32(y)])
            .map(|_| ())
    }

    fn innerWidth(&self) -> Result<i32, JsError> {
        self.get_global_typed("innerWidth")
    }

    fn innerHeight(&self) -> Result<i32, JsError> {
        self.get_global_typed("innerHeight")
    }

    fn scrollX(&self) -> Result<f64, JsError> {
        self.get_global_typed("scrollX")
    }

    fn pageXOffset(&self) -> Result<f64, JsError> {
        self.get_global_typed("pageXOffset")
    }

    fn scrollY(&self) -> Result<f64, JsError> {
        self.get_global_typed("scrollY")
    }

    fn pageYOffset(&self) -> Result<f64, JsError> {
        self.get_global_typed("pageYOffset")
    }

    fn scroll(&self, args: &[Value]) -> Result<Value, JsError> {
        self.ctx
            .with(|vm, host| apply_window_scroll(vm, host, args, false))
    }

    fn scrollTo(&self, args: &[Value]) -> Result<Value, JsError> {
        self.ctx
            .with(|vm, host| apply_window_scroll(vm, host, args, false))
    }

    fn scrollBy(&self, args: &[Value]) -> Result<Value, JsError> {
        self.ctx
            .with(|vm, host| apply_window_scroll(vm, host, args, true))
    }

    fn screenX(&self) -> Result<i32, JsError> {
        self.get_global_typed("screenX")
    }

    fn screenLeft(&self) -> Result<i32, JsError> {
        self.get_global_typed("screenLeft")
    }

    fn screenY(&self) -> Result<i32, JsError> {
        self.get_global_typed("screenY")
    }

    fn screenTop(&self) -> Result<i32, JsError> {
        self.get_global_typed("screenTop")
    }

    fn outerWidth(&self) -> Result<i32, JsError> {
        self.get_global_typed("outerWidth")
    }

    fn outerHeight(&self) -> Result<i32, JsError> {
        self.get_global_typed("outerHeight")
    }

    fn devicePixelRatio(&self) -> Result<f64, JsError> {
        self.get_global_typed("devicePixelRatio")
    }

    fn getSelection(&self) -> Result<Option<Value>, JsError> {
        let value = self.call_global("getSelection", &[])?;
        Ok(optional_value(value))
    }

    fn fetchLater(
        &self,
        input: Value,
        _init: Option<DeferredRequestInit>,
    ) -> Result<Value, JsError> {
        self.call_global("fetchLater", &[input])
    }

    window_idl_handlers! {
        onabort => set_onabort => "abort",
        onauxclick => set_onauxclick => "auxclick",
        onbeforeinput => set_onbeforeinput => "beforeinput",
        onbeforematch => set_onbeforematch => "beforematch",
        onbeforetoggle => set_onbeforetoggle => "beforetoggle",
        onblur => set_onblur => "blur",
        oncancel => set_oncancel => "cancel",
        oncanplay => set_oncanplay => "canplay",
        oncanplaythrough => set_oncanplaythrough => "canplaythrough",
        onchange => set_onchange => "change",
        onclick => set_onclick => "click",
        onclose => set_onclose => "close",
        oncommand => set_oncommand => "command",
        oncontextlost => set_oncontextlost => "contextlost",
        oncontextmenu => set_oncontextmenu => "contextmenu",
        oncontextrestored => set_oncontextrestored => "contextrestored",
        oncopy => set_oncopy => "copy",
        oncuechange => set_oncuechange => "cuechange",
        oncut => set_oncut => "cut",
        ondblclick => set_ondblclick => "dblclick",
        ondrag => set_ondrag => "drag",
        ondragend => set_ondragend => "dragend",
        ondragenter => set_ondragenter => "dragenter",
        ondragleave => set_ondragleave => "dragleave",
        ondragover => set_ondragover => "dragover",
        ondragstart => set_ondragstart => "dragstart",
        ondrop => set_ondrop => "drop",
        ondurationchange => set_ondurationchange => "durationchange",
        onemptied => set_onemptied => "emptied",
        onended => set_onended => "ended",
        onerror => set_onerror => "error",
        onfocus => set_onfocus => "focus",
        onformdata => set_onformdata => "formdata",
        oninput => set_oninput => "input",
        oninvalid => set_oninvalid => "invalid",
        onkeydown => set_onkeydown => "keydown",
        onkeypress => set_onkeypress => "keypress",
        onkeyup => set_onkeyup => "keyup",
        onload => set_onload => "load",
        onloadeddata => set_onloadeddata => "loadeddata",
        onloadedmetadata => set_onloadedmetadata => "loadedmetadata",
        onloadstart => set_onloadstart => "loadstart",
        onmousedown => set_onmousedown => "mousedown",
        onmouseenter => set_onmouseenter => "mouseenter",
        onmouseleave => set_onmouseleave => "mouseleave",
        onmousemove => set_onmousemove => "mousemove",
        onmouseout => set_onmouseout => "mouseout",
        onmouseover => set_onmouseover => "mouseover",
        onmouseup => set_onmouseup => "mouseup",
        onpaste => set_onpaste => "paste",
        onpause => set_onpause => "pause",
        onplay => set_onplay => "play",
        onplaying => set_onplaying => "playing",
        onprogress => set_onprogress => "progress",
        onratechange => set_onratechange => "ratechange",
        onreset => set_onreset => "reset",
        onresize => set_onresize => "resize",
        onscroll => set_onscroll => "scroll",
        onscrollend => set_onscrollend => "scrollend",
        onsecuritypolicyviolation => set_onsecuritypolicyviolation => "securitypolicyviolation",
        onseeked => set_onseeked => "seeked",
        onseeking => set_onseeking => "seeking",
        onselect => set_onselect => "select",
        onslotchange => set_onslotchange => "slotchange",
        onstalled => set_onstalled => "stalled",
        onsubmit => set_onsubmit => "submit",
        onsuspend => set_onsuspend => "suspend",
        ontimeupdate => set_ontimeupdate => "timeupdate",
        ontoggle => set_ontoggle => "toggle",
        onvolumechange => set_onvolumechange => "volumechange",
        onwaiting => set_onwaiting => "waiting",
        onwebkitanimationend => set_onwebkitanimationend => "webkitanimationend",
        onwebkitanimationiteration => set_onwebkitanimationiteration => "webkitanimationiteration",
        onwebkitanimationstart => set_onwebkitanimationstart => "webkitanimationstart",
        onwebkittransitionend => set_onwebkittransitionend => "webkittransitionend",
        onwheel => set_onwheel => "wheel",
        ontransitionrun => set_ontransitionrun => "transitionrun",
        ontransitionstart => set_ontransitionstart => "transitionstart",
        ontransitionend => set_ontransitionend => "transitionend",
        ontransitioncancel => set_ontransitioncancel => "transitioncancel",
        onanimationstart => set_onanimationstart => "animationstart",
        onanimationiteration => set_onanimationiteration => "animationiteration",
        onanimationend => set_onanimationend => "animationend",
        onanimationcancel => set_onanimationcancel => "animationcancel",
        onpointerover => set_onpointerover => "pointerover",
        onpointerenter => set_onpointerenter => "pointerenter",
        onpointerdown => set_onpointerdown => "pointerdown",
        onpointermove => set_onpointermove => "pointermove",
        onpointerrawupdate => set_onpointerrawupdate => "pointerrawupdate",
        onpointerup => set_onpointerup => "pointerup",
        onpointercancel => set_onpointercancel => "pointercancel",
        onpointerout => set_onpointerout => "pointerout",
        onpointerleave => set_onpointerleave => "pointerleave",
        ongotpointercapture => set_ongotpointercapture => "gotpointercapture",
        onlostpointercapture => set_onlostpointercapture => "lostpointercapture",
        onselectstart => set_onselectstart => "selectstart",
        onselectionchange => set_onselectionchange => "selectionchange",
        onafterprint => set_onafterprint => "afterprint",
        onbeforeprint => set_onbeforeprint => "beforeprint",
        onbeforeunload => set_onbeforeunload => "beforeunload",
        onhashchange => set_onhashchange => "hashchange",
        onlanguagechange => set_onlanguagechange => "languagechange",
        onmessage => set_onmessage => "message",
        onmessageerror => set_onmessageerror => "messageerror",
        onoffline => set_onoffline => "offline",
        ononline => set_ononline => "online",
        onpagehide => set_onpagehide => "pagehide",
        onpagereveal => set_onpagereveal => "pagereveal",
        onpageshow => set_onpageshow => "pageshow",
        onpageswap => set_onpageswap => "pageswap",
        onpopstate => set_onpopstate => "popstate",
        onrejectionhandled => set_onrejectionhandled => "rejectionhandled",
        onstorage => set_onstorage => "storage",
        onunhandledrejection => set_onunhandledrejection => "unhandledrejection",
        onunload => set_onunload => "unload",
    }

    fn origin(&self) -> Result<String, JsError> {
        self.get_global_typed("origin")
    }

    fn isSecureContext(&self) -> Result<bool, JsError> {
        self.get_global_typed("isSecureContext")
    }

    fn crossOriginIsolated(&self) -> Result<bool, JsError> {
        self.get_global_typed("crossOriginIsolated")
    }

    fn reportError(&self, e: Value) -> Result<(), JsError> {
        self.call_global("reportError", &[e]).map(|_| ())
    }

    fn btoa(&self, data: String) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let input = crate::strings::intern_js_str(vm, &data);
            let value = btoa_native(vm, host, Value::UNDEFINED, &[input])?;
            String::from_js(vm, host, value)
        })
    }

    fn atob(&self, data: String) -> Result<String, JsError> {
        self.ctx.with(|vm, host| {
            let input = crate::strings::intern_js_str(vm, &data);
            let value = atob_native(vm, host, Value::UNDEFINED, &[input])?;
            String::from_js(vm, host, value)
        })
    }

    fn setTimeout(
        &self,
        handler: Value,
        timeout: Option<i32>,
        arguments: &[Value],
    ) -> Result<i32, JsError> {
        let timeout = match timeout {
            Some(ms) => Value::from_i32(ms),
            None => Value::UNDEFINED,
        };
        let mut args = Vec::with_capacity(arguments.len() + 2);
        args.push(handler);
        args.push(timeout);
        args.extend_from_slice(arguments);
        let value = self
            .ctx
            .with(|vm, host| set_timeout(vm, host, Value::UNDEFINED, &args))?;
        self.decode_js_value(value)
    }

    fn clearTimeout(&self, id: Option<i32>) -> Result<(), JsError> {
        let id = match id {
            Some(id) => Value::from_i32(id),
            None => Value::UNDEFINED,
        };
        self.ctx
            .with(|vm, host| clear_timer(vm, host, Value::UNDEFINED, &[id]))
            .map(|_| ())
    }

    fn setInterval(
        &self,
        handler: Value,
        timeout: Option<i32>,
        arguments: &[Value],
    ) -> Result<i32, JsError> {
        let timeout = match timeout {
            Some(ms) => Value::from_i32(ms),
            None => Value::UNDEFINED,
        };
        let mut args = Vec::with_capacity(arguments.len() + 2);
        args.push(handler);
        args.push(timeout);
        args.extend_from_slice(arguments);
        let value = self
            .ctx
            .with(|vm, host| set_interval(vm, host, Value::UNDEFINED, &args))?;
        self.decode_js_value(value)
    }

    fn clearInterval(&self, id: Option<i32>) -> Result<(), JsError> {
        let id = match id {
            Some(id) => Value::from_i32(id),
            None => Value::UNDEFINED,
        };
        self.ctx
            .with(|vm, host| clear_timer(vm, host, Value::UNDEFINED, &[id]))
            .map(|_| ())
    }

    fn queueMicrotask(&self, callback: Value) -> Result<(), JsError> {
        self.ctx
            .with(|vm, host| queue_microtask_native(vm, host, Value::UNDEFINED, &[callback]))
            .map(|_| ())
    }

    fn createImageBitmap(&self, args: &[Value]) -> Result<Value, JsError> {
        self.call_global("createImageBitmap", args)
    }

    fn structuredClone(
        &self,
        value: Value,
        options: Option<StructuredSerializeOptions>,
    ) -> Result<Value, JsError> {
        self.ctx.with(|vm, host| match options {
            Some(options) => {
                let opts = new_object_with_proto(vm, None);
                let opts_value = Value::from_object(opts);
                set_prop_named(vm, host, opts_value, "transfer", options.transfer)?;
                structured_clone_native(vm, host, Value::UNDEFINED, &[value, opts_value])
            }
            None => structured_clone_native(vm, host, Value::UNDEFINED, &[value]),
        })
    }

    fn fetch(&self, input: Value, init: Option<RequestInit>) -> Result<Value, JsError> {
        match init {
            Some(init) => {
                let init_value = self
                    .ctx
                    .with(|vm, host| request_init_value(vm, host, &init))?;
                self.call_global("fetch", &[input, init_value])
            }
            None => self.call_global("fetch", &[input]),
        }
    }

    fn requestAnimationFrame(&self, callback: Value) -> Result<u32, JsError> {
        let value = self
            .ctx
            .with(|vm, host| request_animation_frame(vm, host, Value::UNDEFINED, &[callback]))?;
        self.decode_js_value(value)
    }

    fn cancelAnimationFrame(&self, handle: u32) -> Result<(), JsError> {
        let arg = Value::from_u32(handle);
        self.ctx
            .with(|vm, host| cancel_animation_frame(vm, host, Value::UNDEFINED, &[arg]))
            .map(|_| ())
    }

    fn sessionStorage(&self) -> Result<Value, JsError> {
        self.get_global("sessionStorage")
    }

    fn localStorage(&self) -> Result<Value, JsError> {
        self.get_global("localStorage")
    }
}
