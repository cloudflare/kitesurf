// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! EventTarget listener bookkeeping and capture/target/bubble event dispatch.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;
use wind::Atom;
use crate::events::{EventRegistry, TargetKey, event_category_bit, invoke_listener};
use crate::state::{
    WaveWindState, install_accessor, install_ctor, install_method, make_js_array, type_error,
    with_state, with_state_mut,
};
use crate::traits::WaveElement;

use super::helpers::{
    arg, arg_str, bool_of, get_internal, get_prop, get_prop_bool, global_proto, set_internal,
    set_prop, str_of, wrap_node,
};
use super::install::DomProtos;

pub(super) fn target_key_for(vm: &Vm, this: Value) -> Option<TargetKey> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        return Some(TargetKey::Node(node));
    }
    let id = this.as_object()?;
    if vm.global_object == Some(id) {
        return Some(TargetKey::Window);
    }
    Some(TargetKey::Object(id))
}

pub(super) fn listener_options(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
) -> (bool, bool, bool, Value) {
    if value.is_object() {
        let capture = get_prop_bool(vm, host, value, "capture");
        let once = get_prop_bool(vm, host, value, "once");
        let passive = get_prop_bool(vm, host, value, "passive");
        let signal = get_prop(vm, host, value, "signal").unwrap_or(Value::UNDEFINED);
        (capture, once, passive, signal)
    } else {
        (bool_of(vm, value), false, false, Value::UNDEFINED)
    }
}

pub(super) fn et_add_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_str(vm, host, args, 0);
    if event_type.is_empty() {
        return Ok(Value::UNDEFINED);
    }
    let callback = arg(args, 1);
    if callback.is_nullish() {
        return Ok(Value::UNDEFINED);
    }
    if !callback.is_object() && !wind::vm::is_callable(vm, callback) {
        return Ok(Value::UNDEFINED);
    }
    let options = arg(args, 2);
    let (capture, once, passive, signal) = listener_options(vm, host, options);
    if signal.is_object() && get_prop_bool(vm, host, signal, "aborted") {
        return Ok(Value::UNDEFINED);
    }
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events
            .add_listener(key, atom, &event_type, callback, capture, once, passive);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn et_remove_event_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::UNDEFINED);
    };
    let event_type = arg_str(vm, host, args, 0);
    let callback = arg(args, 1);
    let options = arg(args, 2);
    let capture = if options.is_object() {
        get_prop_bool(vm, host, options, "capture")
    } else {
        bool_of(vm, options)
    };
    let atom = vm.intern(&event_type);
    with_state_mut(|s| {
        s.events.remove_listener(key, atom, callback, capture);
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn et_dispatch_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let event = arg(args, 0);
    if !event.is_object() {
        return Err(type_error(
            "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
        ));
    }
    let Some(key) = target_key_for(vm, this) else {
        return Ok(Value::TRUE);
    };
    let ok = dispatch_event_on(vm, host, key, this, event)?;
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}

pub(super) fn event_flag(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
    names: &[&str],
) -> bool {
    for name in names {
        let v = if name.starts_with("__ks") {
            get_internal(vm, host, event, name)
        } else {
            get_prop(vm, host, event, name).ok()
        };
        if let Some(v) = v
            && !v.is_undefined()
            && bool_of(vm, v)
        {
            return true;
        }
    }
    false
}

pub(super) fn event_stop_propagation(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "_stopPropagation",
            "__stopPropagation",
            "__ks_stopPropagation",
            "cancelBubble",
        ],
    )
}

pub(super) fn event_stop_immediate(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "_stopImmediatePropagation",
            "__stopImmediatePropagation",
            "__ks_stopImmediatePropagation",
        ],
    )
}

pub(super) fn event_default_prevented(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
) -> bool {
    event_flag(
        vm,
        host,
        event,
        &[
            "defaultPrevented",
            "_defaultPrevented",
            "__defaultPrevented",
            "__ks_defaultPrevented",
        ],
    )
}

pub(super) fn event_type_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> String {
    match get_prop(vm, host, event, "type") {
        Ok(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

pub(super) fn event_bubbles(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, event: Value) -> bool {
    match get_prop(vm, host, event, "bubbles") {
        Ok(v) if !v.is_undefined() => bool_of(vm, v),
        _ => false,
    }
}

pub(super) fn target_key_value(vm: &mut Vm, key: TargetKey) -> Value {
    match key {
        TargetKey::Window => vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object),
        TargetKey::Node(node) => wrap_node(vm, node),
        TargetKey::Object(id) => Value::from_object(id),
    }
}

pub(super) fn set_event_field(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    event: Value,
    name: &str,
    value: Value,
) {
    if name.starts_with("__ks") {
        set_internal(vm, host, event, name, value);
        return;
    }
    let _ = set_prop(vm, host, event, name, value);
}

/// Dispatches `event_val` on `target_val` with full capture -> target -> bubble propagation.
/// Returns `Ok(true)` when the event was not canceled, `Ok(false)` when `preventDefault` won.
pub fn dispatch_event_on(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target_key: TargetKey,
    target_val: Value,
    event_val: Value,
) -> Result<bool, JsError> {
    if !event_val.is_object() {
        return Err(type_error("dispatchEvent requires an Event object"));
    }
    let event_type = event_type_string(vm, host, event_val);
    let bubbles = event_bubbles(vm, host, event_val);
    let atom = vm.intern(&event_type);
    let cat_bit = event_category_bit(&event_type);

    let path = with_state(|s| EventRegistry::build_path(&s.page.doc, target_key));

    let previous_event = with_state(|s| s.events.current_event);
    with_state_mut(|s| s.events.current_event = event_val);

    set_event_field(vm, host, event_val, "target", target_val);
    set_event_field(vm, host, event_val, "srcElement", target_val);
    {
        let mut path_values = Vec::with_capacity(path.len());
        for &key in &path {
            path_values.push(target_key_value(vm, key));
        }
        let path_array = make_js_array(vm, host, &path_values, None);
        set_event_field(vm, host, event_val, "__ks_path", path_array);
    }

    let mut stop_immediate = false;

    // Capture phase: outermost ancestor down to the target's parent.
    if path.len() > 1 && !event_stop_propagation(vm, host, event_val) {
        for &key in path.iter().skip(1).rev() {
            if event_stop_propagation(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            set_event_field(vm, host, event_val, "currentTarget", current);
            set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(1));
            let listeners =
                with_state_mut(|s| s.events.take_matching(key, atom, cat_bit, true, false));
            for listener in listeners {
                if event_stop_immediate(vm, host, event_val) {
                    stop_immediate = true;
                    break;
                }
                if let Err(err) = invoke_listener(vm, host, listener, current, event_val) {
                    with_state_mut(|s| s.errors.push(format!("{err:?}")));
                }
            }
            if stop_immediate {
                break;
            }
        }
    }

    // At-target phase.
    if !stop_immediate {
        let current = target_val;
        set_event_field(vm, host, event_val, "currentTarget", current);
        set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(2));
        let on_name = format!("on{event_type}");
        let pre_handler = get_prop(vm, host, target_val, &on_name)
            .ok()
            .filter(|h| wind::vm::is_callable(vm, *h));
        let listeners = with_state_mut(|s| {
            s.events
                .take_matching(target_key, atom, cat_bit, false, true)
        });
        for listener in &listeners {
            if event_stop_immediate(vm, host, event_val) {
                stop_immediate = true;
                break;
            }
            if let Err(err) = invoke_listener(vm, host, *listener, current, event_val) {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
        if !stop_immediate {
            // Own `on<type>` handler properties (e.g. `window.onload = fn`) are not registered
            // through `addEventListener`; snapshot before the loop so a handler reassigned during
            // dispatch is not invoked on the same event.
            if let Some(handler) = pre_handler
                && !listeners.contains(&handler)
                && let Err(err) = invoke_listener(vm, host, handler, target_val, event_val)
            {
                with_state_mut(|s| s.errors.push(format!("{err:?}")));
            }
        }
    }

    // Bubble phase: parent up to Window.
    if bubbles && !stop_immediate && !event_stop_propagation(vm, host, event_val) {
        for &key in path.iter().skip(1) {
            if event_stop_propagation(vm, host, event_val) {
                break;
            }
            let current = target_key_value(vm, key);
            set_event_field(vm, host, event_val, "currentTarget", current);
            set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(3));
            let listeners =
                with_state_mut(|s| s.events.take_matching(key, atom, cat_bit, false, false));
            for listener in listeners {
                if event_stop_immediate(vm, host, event_val) {
                    stop_immediate = true;
                    break;
                }
                if let Err(err) = invoke_listener(vm, host, listener, current, event_val) {
                    with_state_mut(|s| s.errors.push(format!("{err:?}")));
                }
            }
            if stop_immediate {
                break;
            }
        }
    }

    set_event_field(vm, host, event_val, "currentTarget", Value::NULL);
    set_event_field(vm, host, event_val, "eventPhase", Value::from_i32(0));

    with_state_mut(|s| s.events.current_event = previous_event);

    Ok(!event_default_prevented(vm, host, event_val))
}

pub(super) fn et_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let proto = with_state(|s| s.protos.event_target);
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = proto.or(_vm.intrinsics.object_proto);
    let id = _vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    Ok(Value::from_object(id))
}

pub(super) fn dispatch_simple_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    let event =
        crate::web_apis::create_event_obj(vm, host, "Event", event_type, bubbles, cancelable);
    let target_val = wrap_node(vm, node);
    dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event).unwrap_or(true)
}

fn is_shadowed_host_node(node: NodeId) -> bool {
    with_state(|s| {
        let is_host = s.page.local_name(node).is_some_and(|name| {
            let tag: &str = name.as_ref();
            tag == "body" || tag == "frameset"
        });
        is_host && s.page.namespace(node).is_some_and(|ns| ns.is_html())
    })
}

fn shadowed_handler_event(attr_name: &str) -> Option<&'static str> {
    let lower = attr_name.to_ascii_lowercase();
    match lower.as_str() {
        "onafterprint" => Some("afterprint"),
        "onbeforeprint" => Some("beforeprint"),
        "onbeforeunload" => Some("beforeunload"),
        "onblur" => Some("blur"),
        "onerror" => Some("error"),
        "onfocus" => Some("focus"),
        "onhashchange" => Some("hashchange"),
        "onlanguagechange" => Some("languagechange"),
        "onload" => Some("load"),
        "onmessage" => Some("message"),
        "onmessageerror" => Some("messageerror"),
        "onoffline" => Some("offline"),
        "ononline" => Some("online"),
        "onpagehide" => Some("pagehide"),
        "onpagereveal" => Some("pagereveal"),
        "onpageshow" => Some("pageshow"),
        "onpageswap" => Some("pageswap"),
        "onpopstate" => Some("popstate"),
        "onrejectionhandled" => Some("rejectionhandled"),
        "onresize" => Some("resize"),
        "onscroll" => Some("scroll"),
        "onstorage" => Some("storage"),
        "onunhandledrejection" => Some("unhandledrejection"),
        "onunload" => Some("unload"),
        _ => None,
    }
}

fn body_attr_value(node: NodeId, attr: &str) -> Option<String> {
    with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr))
            .map(|(_, value)| value.to_owned())
    })
}

fn install_compiled_window_handler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    body: &str,
) {
    let source = format!("(function(event){{{body}}})");
    if let Ok(func) = vm.eval_source(&source, host) {
        with_state_mut(|s| s.events.set_inline_handler(TargetKey::Window, atom, func));
    }
}

fn ensure_shadowed_handler_from_attr(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    atom: Atom,
) {
    let existing = with_state(|s| s.events.get_inline_handler(TargetKey::Window, atom));
    if !existing.is_nullish() {
        return;
    }
    let Some(body) = body_attr_value(node, attr) else {
        return;
    };
    install_compiled_window_handler(vm, host, atom, &body);
}

pub(super) fn sync_shadowed_handler_attr(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr_name: &str,
    body: &str,
) {
    if !is_shadowed_host_node(node) {
        return;
    }
    let Some(event) = shadowed_handler_event(attr_name) else {
        return;
    };
    let atom = vm.intern(event);
    install_compiled_window_handler(vm, host, atom, body);
}

macro_rules! shadowed_handler_pair {
    ($get:ident, $set:ident, $event:literal, $attr:literal) => {
        fn $get(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            if let Some(node) = WaveWindState::unwrap_node(vm, this) {
                ensure_shadowed_handler_from_attr(vm, host, node, $attr, atom);
            }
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
            let value = arg(args, 0);
            let handler = if wind::vm::is_callable(vm, value) {
                value
            } else {
                Value::NULL
            };
            with_state_mut(|s| {
                s.events
                    .set_inline_handler(TargetKey::Window, atom, handler)
            });
            Ok(Value::UNDEFINED)
        }
    };
}

macro_rules! window_handler_pair {
    ($get:ident, $set:ident, $event:literal) => {
        fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            let key = target_key_for(vm, this).unwrap_or(TargetKey::Window);
            Ok(with_state(|s| s.events.get_inline_handler(key, atom)))
        }
        fn $set(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let atom = vm.intern($event);
            let key = target_key_for(vm, this).unwrap_or(TargetKey::Window);
            let value = arg(args, 0);
            let handler = if wind::vm::is_callable(vm, value) {
                value
            } else {
                Value::NULL
            };
            with_state_mut(|s| s.events.set_inline_handler(key, atom, handler));
            Ok(Value::UNDEFINED)
        }
    };
}

shadowed_handler_pair!(
    ks_ev_onafterprint_get,
    ks_ev_onafterprint_set,
    "afterprint",
    "onafterprint"
);
shadowed_handler_pair!(
    ks_ev_onbeforeprint_get,
    ks_ev_onbeforeprint_set,
    "beforeprint",
    "onbeforeprint"
);
shadowed_handler_pair!(
    ks_ev_onbeforeunload_get,
    ks_ev_onbeforeunload_set,
    "beforeunload",
    "onbeforeunload"
);
shadowed_handler_pair!(ks_ev_onblur_get, ks_ev_onblur_set, "blur", "onblur");
shadowed_handler_pair!(ks_ev_onerror_get, ks_ev_onerror_set, "error", "onerror");
shadowed_handler_pair!(ks_ev_onfocus_get, ks_ev_onfocus_set, "focus", "onfocus");
shadowed_handler_pair!(
    ks_ev_onhashchange_get,
    ks_ev_onhashchange_set,
    "hashchange",
    "onhashchange"
);
shadowed_handler_pair!(
    ks_ev_onlanguagechange_get,
    ks_ev_onlanguagechange_set,
    "languagechange",
    "onlanguagechange"
);
shadowed_handler_pair!(ks_ev_onload_get, ks_ev_onload_set, "load", "onload");
shadowed_handler_pair!(
    ks_ev_onmessage_get,
    ks_ev_onmessage_set,
    "message",
    "onmessage"
);
shadowed_handler_pair!(
    ks_ev_onmessageerror_get,
    ks_ev_onmessageerror_set,
    "messageerror",
    "onmessageerror"
);
shadowed_handler_pair!(
    ks_ev_onoffline_get,
    ks_ev_onoffline_set,
    "offline",
    "onoffline"
);
shadowed_handler_pair!(ks_ev_ononline_get, ks_ev_ononline_set, "online", "ononline");
shadowed_handler_pair!(
    ks_ev_onpagehide_get,
    ks_ev_onpagehide_set,
    "pagehide",
    "onpagehide"
);
shadowed_handler_pair!(
    ks_ev_onpagereveal_get,
    ks_ev_onpagereveal_set,
    "pagereveal",
    "onpagereveal"
);
shadowed_handler_pair!(
    ks_ev_onpageshow_get,
    ks_ev_onpageshow_set,
    "pageshow",
    "onpageshow"
);
shadowed_handler_pair!(
    ks_ev_onpageswap_get,
    ks_ev_onpageswap_set,
    "pageswap",
    "onpageswap"
);
shadowed_handler_pair!(
    ks_ev_onpopstate_get,
    ks_ev_onpopstate_set,
    "popstate",
    "onpopstate"
);
shadowed_handler_pair!(
    ks_ev_onrejectionhandled_get,
    ks_ev_onrejectionhandled_set,
    "rejectionhandled",
    "onrejectionhandled"
);
shadowed_handler_pair!(ks_ev_onresize_get, ks_ev_onresize_set, "resize", "onresize");
shadowed_handler_pair!(ks_ev_onscroll_get, ks_ev_onscroll_set, "scroll", "onscroll");
shadowed_handler_pair!(
    ks_ev_onstorage_get,
    ks_ev_onstorage_set,
    "storage",
    "onstorage"
);
shadowed_handler_pair!(
    ks_ev_onunhandledrejection_get,
    ks_ev_onunhandledrejection_set,
    "unhandledrejection",
    "onunhandledrejection"
);
shadowed_handler_pair!(ks_ev_onunload_get, ks_ev_onunload_set, "unload", "onunload");

window_handler_pair!(ks_ev_onabort_get, ks_ev_onabort_set, "abort");
window_handler_pair!(ks_ev_onauxclick_get, ks_ev_onauxclick_set, "auxclick");
window_handler_pair!(
    ks_ev_onbeforeinput_get,
    ks_ev_onbeforeinput_set,
    "beforeinput"
);
window_handler_pair!(
    ks_ev_onbeforematch_get,
    ks_ev_onbeforematch_set,
    "beforematch"
);
window_handler_pair!(
    ks_ev_onbeforetoggle_get,
    ks_ev_onbeforetoggle_set,
    "beforetoggle"
);
window_handler_pair!(ks_ev_oncancel_get, ks_ev_oncancel_set, "cancel");
window_handler_pair!(ks_ev_oncanplay_get, ks_ev_oncanplay_set, "canplay");
window_handler_pair!(
    ks_ev_oncanplaythrough_get,
    ks_ev_oncanplaythrough_set,
    "canplaythrough"
);
window_handler_pair!(ks_ev_onchange_get, ks_ev_onchange_set, "change");
window_handler_pair!(ks_ev_onclick_get, ks_ev_onclick_set, "click");
window_handler_pair!(ks_ev_onclose_get, ks_ev_onclose_set, "close");
window_handler_pair!(ks_ev_oncommand_get, ks_ev_oncommand_set, "command");
window_handler_pair!(
    ks_ev_oncontextlost_get,
    ks_ev_oncontextlost_set,
    "contextlost"
);
window_handler_pair!(
    ks_ev_oncontextmenu_get,
    ks_ev_oncontextmenu_set,
    "contextmenu"
);
window_handler_pair!(
    ks_ev_oncontextrestored_get,
    ks_ev_oncontextrestored_set,
    "contextrestored"
);
window_handler_pair!(ks_ev_oncopy_get, ks_ev_oncopy_set, "copy");
window_handler_pair!(ks_ev_oncuechange_get, ks_ev_oncuechange_set, "cuechange");
window_handler_pair!(ks_ev_oncut_get, ks_ev_oncut_set, "cut");
window_handler_pair!(ks_ev_ondblclick_get, ks_ev_ondblclick_set, "dblclick");
window_handler_pair!(ks_ev_ondrag_get, ks_ev_ondrag_set, "drag");
window_handler_pair!(ks_ev_ondragend_get, ks_ev_ondragend_set, "dragend");
window_handler_pair!(ks_ev_ondragenter_get, ks_ev_ondragenter_set, "dragenter");
window_handler_pair!(ks_ev_ondragleave_get, ks_ev_ondragleave_set, "dragleave");
window_handler_pair!(ks_ev_ondragover_get, ks_ev_ondragover_set, "dragover");
window_handler_pair!(ks_ev_ondragstart_get, ks_ev_ondragstart_set, "dragstart");
window_handler_pair!(ks_ev_ondrop_get, ks_ev_ondrop_set, "drop");
window_handler_pair!(
    ks_ev_ondurationchange_get,
    ks_ev_ondurationchange_set,
    "durationchange"
);
window_handler_pair!(ks_ev_onemptied_get, ks_ev_onemptied_set, "emptied");
window_handler_pair!(ks_ev_onended_get, ks_ev_onended_set, "ended");
window_handler_pair!(ks_ev_onformdata_get, ks_ev_onformdata_set, "formdata");
window_handler_pair!(ks_ev_oninput_get, ks_ev_oninput_set, "input");
window_handler_pair!(ks_ev_oninvalid_get, ks_ev_oninvalid_set, "invalid");
window_handler_pair!(ks_ev_onkeydown_get, ks_ev_onkeydown_set, "keydown");
window_handler_pair!(ks_ev_onkeypress_get, ks_ev_onkeypress_set, "keypress");
window_handler_pair!(ks_ev_onkeyup_get, ks_ev_onkeyup_set, "keyup");
window_handler_pair!(ks_ev_onloadeddata_get, ks_ev_onloadeddata_set, "loadeddata");
window_handler_pair!(
    ks_ev_onloadedmetadata_get,
    ks_ev_onloadedmetadata_set,
    "loadedmetadata"
);
window_handler_pair!(ks_ev_onloadstart_get, ks_ev_onloadstart_set, "loadstart");
window_handler_pair!(ks_ev_onmousedown_get, ks_ev_onmousedown_set, "mousedown");
window_handler_pair!(ks_ev_onmouseenter_get, ks_ev_onmouseenter_set, "mouseenter");
window_handler_pair!(ks_ev_onmouseleave_get, ks_ev_onmouseleave_set, "mouseleave");
window_handler_pair!(ks_ev_onmousemove_get, ks_ev_onmousemove_set, "mousemove");
window_handler_pair!(ks_ev_onmouseout_get, ks_ev_onmouseout_set, "mouseout");
window_handler_pair!(ks_ev_onmouseover_get, ks_ev_onmouseover_set, "mouseover");
window_handler_pair!(ks_ev_onmouseup_get, ks_ev_onmouseup_set, "mouseup");
window_handler_pair!(ks_ev_onpaste_get, ks_ev_onpaste_set, "paste");
window_handler_pair!(ks_ev_onpause_get, ks_ev_onpause_set, "pause");
window_handler_pair!(ks_ev_onplay_get, ks_ev_onplay_set, "play");
window_handler_pair!(ks_ev_onplaying_get, ks_ev_onplaying_set, "playing");
window_handler_pair!(ks_ev_onprogress_get, ks_ev_onprogress_set, "progress");
window_handler_pair!(ks_ev_onratechange_get, ks_ev_onratechange_set, "ratechange");
window_handler_pair!(ks_ev_onreset_get, ks_ev_onreset_set, "reset");
window_handler_pair!(ks_ev_onscrollend_get, ks_ev_onscrollend_set, "scrollend");
window_handler_pair!(
    ks_ev_onsecuritypolicyviolation_get,
    ks_ev_onsecuritypolicyviolation_set,
    "securitypolicyviolation"
);
window_handler_pair!(ks_ev_onseeked_get, ks_ev_onseeked_set, "seeked");
window_handler_pair!(ks_ev_onseeking_get, ks_ev_onseeking_set, "seeking");
window_handler_pair!(ks_ev_onselect_get, ks_ev_onselect_set, "select");
window_handler_pair!(ks_ev_onslotchange_get, ks_ev_onslotchange_set, "slotchange");
window_handler_pair!(ks_ev_onstalled_get, ks_ev_onstalled_set, "stalled");
window_handler_pair!(ks_ev_onsubmit_get, ks_ev_onsubmit_set, "submit");
window_handler_pair!(ks_ev_onsuspend_get, ks_ev_onsuspend_set, "suspend");
window_handler_pair!(ks_ev_ontimeupdate_get, ks_ev_ontimeupdate_set, "timeupdate");
window_handler_pair!(ks_ev_ontoggle_get, ks_ev_ontoggle_set, "toggle");
window_handler_pair!(
    ks_ev_onvolumechange_get,
    ks_ev_onvolumechange_set,
    "volumechange"
);
window_handler_pair!(ks_ev_onwaiting_get, ks_ev_onwaiting_set, "waiting");
window_handler_pair!(
    ks_ev_onwebkitanimationend_get,
    ks_ev_onwebkitanimationend_set,
    "webkitanimationend"
);
window_handler_pair!(
    ks_ev_onwebkitanimationiteration_get,
    ks_ev_onwebkitanimationiteration_set,
    "webkitanimationiteration"
);
window_handler_pair!(
    ks_ev_onwebkitanimationstart_get,
    ks_ev_onwebkitanimationstart_set,
    "webkitanimationstart"
);
window_handler_pair!(
    ks_ev_onwebkittransitionend_get,
    ks_ev_onwebkittransitionend_set,
    "webkittransitionend"
);
window_handler_pair!(ks_ev_onwheel_get, ks_ev_onwheel_set, "wheel");

macro_rules! install_handler_pairs {
    ($vm:expr, $host:expr, $proto:expr, $($name:literal => ($get:ident, $set:ident)),* $(,)?) => {
        $(
            install_accessor(
                $vm,
                $host,
                $proto,
                $name,
                Some($get as wind::vm::NativeFnPtr),
                Some($set as wind::vm::NativeFnPtr),
            );
        )*
    };
}

fn install_shadowed_pairs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_handler_pairs!(
        vm, host, proto,
        "onafterprint" => (ks_ev_onafterprint_get, ks_ev_onafterprint_set),
        "onbeforeprint" => (ks_ev_onbeforeprint_get, ks_ev_onbeforeprint_set),
        "onbeforeunload" => (ks_ev_onbeforeunload_get, ks_ev_onbeforeunload_set),
        "onblur" => (ks_ev_onblur_get, ks_ev_onblur_set),
        "onerror" => (ks_ev_onerror_get, ks_ev_onerror_set),
        "onfocus" => (ks_ev_onfocus_get, ks_ev_onfocus_set),
        "onhashchange" => (ks_ev_onhashchange_get, ks_ev_onhashchange_set),
        "onlanguagechange" => (ks_ev_onlanguagechange_get, ks_ev_onlanguagechange_set),
        "onload" => (ks_ev_onload_get, ks_ev_onload_set),
        "onmessage" => (ks_ev_onmessage_get, ks_ev_onmessage_set),
        "onmessageerror" => (ks_ev_onmessageerror_get, ks_ev_onmessageerror_set),
        "onoffline" => (ks_ev_onoffline_get, ks_ev_onoffline_set),
        "ononline" => (ks_ev_ononline_get, ks_ev_ononline_set),
        "onpagehide" => (ks_ev_onpagehide_get, ks_ev_onpagehide_set),
        "onpagereveal" => (ks_ev_onpagereveal_get, ks_ev_onpagereveal_set),
        "onpageshow" => (ks_ev_onpageshow_get, ks_ev_onpageshow_set),
        "onpageswap" => (ks_ev_onpageswap_get, ks_ev_onpageswap_set),
        "onpopstate" => (ks_ev_onpopstate_get, ks_ev_onpopstate_set),
        "onrejectionhandled" => (ks_ev_onrejectionhandled_get, ks_ev_onrejectionhandled_set),
        "onresize" => (ks_ev_onresize_get, ks_ev_onresize_set),
        "onscroll" => (ks_ev_onscroll_get, ks_ev_onscroll_set),
        "onstorage" => (ks_ev_onstorage_get, ks_ev_onstorage_set),
        "onunhandledrejection" => (ks_ev_onunhandledrejection_get, ks_ev_onunhandledrejection_set),
        "onunload" => (ks_ev_onunload_get, ks_ev_onunload_set),
    );
}

fn install_global_pairs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, proto: ObjectId) {
    install_handler_pairs!(
        vm, host, proto,
        "onabort" => (ks_ev_onabort_get, ks_ev_onabort_set),
        "onauxclick" => (ks_ev_onauxclick_get, ks_ev_onauxclick_set),
        "onbeforeinput" => (ks_ev_onbeforeinput_get, ks_ev_onbeforeinput_set),
        "onbeforematch" => (ks_ev_onbeforematch_get, ks_ev_onbeforematch_set),
        "onbeforetoggle" => (ks_ev_onbeforetoggle_get, ks_ev_onbeforetoggle_set),
        "oncancel" => (ks_ev_oncancel_get, ks_ev_oncancel_set),
        "oncanplay" => (ks_ev_oncanplay_get, ks_ev_oncanplay_set),
        "oncanplaythrough" => (ks_ev_oncanplaythrough_get, ks_ev_oncanplaythrough_set),
        "onchange" => (ks_ev_onchange_get, ks_ev_onchange_set),
        "onclick" => (ks_ev_onclick_get, ks_ev_onclick_set),
        "onclose" => (ks_ev_onclose_get, ks_ev_onclose_set),
        "oncommand" => (ks_ev_oncommand_get, ks_ev_oncommand_set),
        "oncontextlost" => (ks_ev_oncontextlost_get, ks_ev_oncontextlost_set),
        "oncontextmenu" => (ks_ev_oncontextmenu_get, ks_ev_oncontextmenu_set),
        "oncontextrestored" => (ks_ev_oncontextrestored_get, ks_ev_oncontextrestored_set),
        "oncopy" => (ks_ev_oncopy_get, ks_ev_oncopy_set),
        "oncuechange" => (ks_ev_oncuechange_get, ks_ev_oncuechange_set),
        "oncut" => (ks_ev_oncut_get, ks_ev_oncut_set),
        "ondblclick" => (ks_ev_ondblclick_get, ks_ev_ondblclick_set),
        "ondrag" => (ks_ev_ondrag_get, ks_ev_ondrag_set),
        "ondragend" => (ks_ev_ondragend_get, ks_ev_ondragend_set),
        "ondragenter" => (ks_ev_ondragenter_get, ks_ev_ondragenter_set),
        "ondragleave" => (ks_ev_ondragleave_get, ks_ev_ondragleave_set),
        "ondragover" => (ks_ev_ondragover_get, ks_ev_ondragover_set),
        "ondragstart" => (ks_ev_ondragstart_get, ks_ev_ondragstart_set),
        "ondrop" => (ks_ev_ondrop_get, ks_ev_ondrop_set),
        "ondurationchange" => (ks_ev_ondurationchange_get, ks_ev_ondurationchange_set),
        "onemptied" => (ks_ev_onemptied_get, ks_ev_onemptied_set),
        "onended" => (ks_ev_onended_get, ks_ev_onended_set),
        "onformdata" => (ks_ev_onformdata_get, ks_ev_onformdata_set),
        "oninput" => (ks_ev_oninput_get, ks_ev_oninput_set),
        "oninvalid" => (ks_ev_oninvalid_get, ks_ev_oninvalid_set),
        "onkeydown" => (ks_ev_onkeydown_get, ks_ev_onkeydown_set),
        "onkeypress" => (ks_ev_onkeypress_get, ks_ev_onkeypress_set),
        "onkeyup" => (ks_ev_onkeyup_get, ks_ev_onkeyup_set),
        "onloadeddata" => (ks_ev_onloadeddata_get, ks_ev_onloadeddata_set),
        "onloadedmetadata" => (ks_ev_onloadedmetadata_get, ks_ev_onloadedmetadata_set),
        "onloadstart" => (ks_ev_onloadstart_get, ks_ev_onloadstart_set),
        "onmousedown" => (ks_ev_onmousedown_get, ks_ev_onmousedown_set),
        "onmouseenter" => (ks_ev_onmouseenter_get, ks_ev_onmouseenter_set),
        "onmouseleave" => (ks_ev_onmouseleave_get, ks_ev_onmouseleave_set),
        "onmousemove" => (ks_ev_onmousemove_get, ks_ev_onmousemove_set),
        "onmouseout" => (ks_ev_onmouseout_get, ks_ev_onmouseout_set),
        "onmouseover" => (ks_ev_onmouseover_get, ks_ev_onmouseover_set),
        "onmouseup" => (ks_ev_onmouseup_get, ks_ev_onmouseup_set),
        "onpaste" => (ks_ev_onpaste_get, ks_ev_onpaste_set),
        "onpause" => (ks_ev_onpause_get, ks_ev_onpause_set),
        "onplay" => (ks_ev_onplay_get, ks_ev_onplay_set),
        "onplaying" => (ks_ev_onplaying_get, ks_ev_onplaying_set),
        "onprogress" => (ks_ev_onprogress_get, ks_ev_onprogress_set),
        "onratechange" => (ks_ev_onratechange_get, ks_ev_onratechange_set),
        "onreset" => (ks_ev_onreset_get, ks_ev_onreset_set),
        "onscrollend" => (ks_ev_onscrollend_get, ks_ev_onscrollend_set),
        "onsecuritypolicyviolation" => (ks_ev_onsecuritypolicyviolation_get, ks_ev_onsecuritypolicyviolation_set),
        "onseeked" => (ks_ev_onseeked_get, ks_ev_onseeked_set),
        "onseeking" => (ks_ev_onseeking_get, ks_ev_onseeking_set),
        "onselect" => (ks_ev_onselect_get, ks_ev_onselect_set),
        "onslotchange" => (ks_ev_onslotchange_get, ks_ev_onslotchange_set),
        "onstalled" => (ks_ev_onstalled_get, ks_ev_onstalled_set),
        "onsubmit" => (ks_ev_onsubmit_get, ks_ev_onsubmit_set),
        "onsuspend" => (ks_ev_onsuspend_get, ks_ev_onsuspend_set),
        "ontimeupdate" => (ks_ev_ontimeupdate_get, ks_ev_ontimeupdate_set),
        "ontoggle" => (ks_ev_ontoggle_get, ks_ev_ontoggle_set),
        "onvolumechange" => (ks_ev_onvolumechange_get, ks_ev_onvolumechange_set),
        "onwaiting" => (ks_ev_onwaiting_get, ks_ev_onwaiting_set),
        "onwebkitanimationend" => (ks_ev_onwebkitanimationend_get, ks_ev_onwebkitanimationend_set),
        "onwebkitanimationiteration" => (ks_ev_onwebkitanimationiteration_get, ks_ev_onwebkitanimationiteration_set),
        "onwebkitanimationstart" => (ks_ev_onwebkitanimationstart_get, ks_ev_onwebkitanimationstart_set),
        "onwebkittransitionend" => (ks_ev_onwebkittransitionend_get, ks_ev_onwebkittransitionend_set),
        "onwheel" => (ks_ev_onwheel_get, ks_ev_onwheel_set),
    );
}

fn install_global_handler_props(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let Some(global) = vm.global_object else {
        return;
    };
    install_shadowed_pairs(vm, host, global);
    install_global_pairs(vm, host, global);
}

fn install_late_event_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    install_global_handler_props(vm, host);
    for name in ["HTMLBodyElement", "HTMLFrameSetElement"] {
        if let Some(proto) = global_proto(vm, host, name) {
            install_shadowed_pairs(vm, host, proto);
            install_global_pairs(vm, host, proto);
        }
    }
    let hooks = crate::state::hooks_object(vm);
    let global = vm
        .global_object
        .map(Value::from_object)
        .unwrap_or(Value::UNDEFINED);
    if let Ok(func) = vm.eval_source(PASSIVE_SHIM_JS, host) {
        let _ = vm.call_value(func, Value::UNDEFINED, &[global, hooks], host);
    }
}

const PASSIVE_SHIM_JS: &str = r#"(function(g, ks) {
"use strict";
var slotGet = ks.slotGet, slotSet = ks.slotSet, slotHas = ks.slotHas, slotDelete = ks.slotDelete;
var applyFn = g.Reflect.apply;
var et = g.EventTarget && g.EventTarget.prototype;
var ev = g.Event && g.Event.prototype;
if (!et || !ev) return;
var origAdd = et.addEventListener;
var origRemove = et.removeEventListener;
var origPrevent = ev.preventDefault;
var passiveEvent = null;
if (typeof origPrevent === "function") {
  ev.preventDefault = function() {
    if (this && this === passiveEvent) return;
    return applyFn(origPrevent, this, []);
  };
}
var passiveTypes = { touchstart: true, touchmove: true, wheel: true, mousewheel: true };
var evtMapSeq = 0;
function slotMap(name) {
  return {
    get: function(o) { return slotGet(o, name); },
    set: function(o, v) { slotSet(o, name, v); },
    has: function(o) { return slotHas(o, name); },
    "delete": function(o) { return slotDelete(o, name); }
  };
}
var wrapperStore = slotMap("__ks_evtWrapper");
function isPassiveTarget(target) {
  if (target === g || target === g.window) return true;
  var doc = g.document;
  if (!doc) return false;
  return target === doc || target === doc.documentElement || target === doc.body;
}
function optionsCapture(options) {
  if (options !== null && typeof options === "object") return !!options.capture;
  return !!options;
}
function shouldBePassive(type, target, options) {
  if (!passiveTypes[type]) return false;
  if (!isPassiveTarget(target)) return false;
  if (options !== null && typeof options === "object" && options.passive !== undefined) {
    return !!options.passive;
  }
  return true;
}
function callCallback(callback, self, event) {
  var prev = passiveEvent;
  passiveEvent = event;
  try {
    return applyFn(callback, self, [event]);
  } finally {
    passiveEvent = prev;
  }
}
function keyFor(type, capture) {
  return "$" + type + "|" + (capture ? "1" : "0");
}
function wrapperFor(target, type, callback, capture) {
  var targetMap = wrapperStore.get(target);
  if (!targetMap) {
    targetMap = slotMap("__ks_evtTarget" + (++evtMapSeq));
    wrapperStore.set(target, targetMap);
  }
  var callbackMap = targetMap.get(callback);
  if (!callbackMap) {
    callbackMap = {};
    targetMap.set(callback, callbackMap);
  }
  var key = keyFor(type, capture);
  var wrapper = callbackMap[key];
  if (!wrapper) {
    wrapper = function(event) {
      return callCallback(callback, this, event);
    };
    callbackMap[key] = wrapper;
  }
  return wrapper;
}
function dropWrapper(target, type, callback, capture) {
  var targetMap = wrapperStore.get(target);
  if (!targetMap) return null;
  var callbackMap = targetMap.get(callback);
  if (!callbackMap) return null;
  var key = keyFor(type, capture);
  var wrapper = callbackMap[key];
  delete callbackMap[key];
  return wrapper || null;
}
function makeAdd(origAdd) {
  return function(type, callback, options) {
    if (typeof type === "string" && typeof callback === "function"
        && shouldBePassive(type, this, options)) {
      var wrapper = wrapperFor(this, type, callback, optionsCapture(options));
      return applyFn(origAdd, this, [type, wrapper, options]);
    }
    return applyFn(origAdd, this, [type, callback, options]);
  };
}
function makeRemove(origRemove) {
  return function(type, callback, options) {
    if (typeof type === "string" && typeof callback === "function") {
      var wrapper = dropWrapper(this, type, callback, optionsCapture(options));
      if (wrapper) return applyFn(origRemove, this, [type, wrapper, options]);
    }
    return applyFn(origRemove, this, [type, callback, options]);
  };
}
if (typeof origAdd === "function") {
  et.addEventListener = makeAdd(origAdd);
  if (g.addEventListener && g.addEventListener !== et.addEventListener) {
    g.addEventListener = makeAdd(g.addEventListener);
  }
}
if (typeof origRemove === "function") {
  et.removeEventListener = makeRemove(origRemove);
  if (g.removeEventListener && g.removeEventListener !== et.removeEventListener) {
    g.removeEventListener = makeRemove(g.removeEventListener);
  }
}
})"#;

pub(super) fn install_event_target_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    protos: &DomProtos,
) {
    crate::register_late_install(install_late_event_overrides);
    // ---- EventTarget ----
    install_method(
        vm,
        host,
        protos.event_target,
        "addEventListener",
        et_add_event_listener,
    );
    install_method(
        vm,
        host,
        protos.event_target,
        "removeEventListener",
        et_remove_event_listener,
    );
    install_method(
        vm,
        host,
        protos.event_target,
        "dispatchEvent",
        et_dispatch_event,
    );
    install_ctor(vm, host, "EventTarget", protos.event_target, et_ctor);
}
