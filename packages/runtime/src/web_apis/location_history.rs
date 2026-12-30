// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `location` and `history` objects, navigation helpers and prototype installers.

use url::Url;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, define_own_property, get_element};

use crate::state::{
    SameDocNavRecord, install_accessor, install_ctor, install_data, install_method, make_js_array,
    make_proto, type_error, with_state, with_state_mut,
};
use crate::strings::intern_js_str;

use super::helpers::{
    arg, arg_string, array_len, get_hidden, get_prop_named, global_object_id, illegal_constructor,
    is_array_value, json_parse, new_object_with_proto, set_hidden, set_prop_named, str_value,
    this_obj, value_to_number, value_to_string,
};
use super::event_init::create_event_obj;
use super::event_dispatch::dispatch_window_event_value;
use super::dom_exception::throw_dom_exception;

// ---------------------------------------------------------------------------
// location and history
// ---------------------------------------------------------------------------

pub(super) fn dispatch_hashchange(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    old_url: &str,
    new_url: &str,
) -> Result<(), JsError> {
    let event = create_event_obj(vm, host, "HashChangeEvent", "hashchange", false, false);
    if event.is_object() {
        let old_val = str_value(vm, old_url);
        let new_val = str_value(vm, new_url);
        let _ = set_prop_named(vm, host, event, "oldURL", old_val);
        let _ = set_prop_named(vm, host, event, "newURL", new_val);
        let _ = dispatch_window_event_value(vm, host, event);
    }
    Ok(())
}

pub(super) fn location_href_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let text = with_state(|s| s.url.to_string());
    Ok(str_value(vm, &text))
}

fn record_hash_navigation(old_url: &str, new_url: &Url) {
    with_state_mut(|s| {
        s.url = new_url.clone();
        s.history_stack.truncate(s.history_index + 1);
        s.history_stack.push((new_url.to_string(), Value::NULL));
        s.history_index = s.history_stack.len() - 1;
        s.same_doc_navigations.push(SameDocNavRecord {
            url: new_url.to_string(),
            previous_url: old_url.to_owned(),
            navigation_type: "fragment",
            kind: "hash",
            history_handling: None,
            history_delta: None,
        });
    });
}

fn ensure_top_navigation_allowed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<(), JsError> {
    let is_self = this.is_undefined()
        || with_state(|s| {
            this.as_object()
                .is_some_and(|obj| Some(obj) == s.location_obj || Some(obj) == s.window_obj)
        });
    if is_self || with_state(|s| s.sandbox.top_navigation) {
        return Ok(());
    }
    let message = "Failed to set the 'href' property on 'Location': The current window does not have permission to navigate the target frame.";
    Err(throw_dom_exception(vm, host, "SecurityError", message))
}

pub(super) fn location_href_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    ensure_top_navigation_allowed(vm, host, this)?;
    let input = arg_string(vm, host, args, 0)?;
    let resolved = with_state(|s| s.resolve_url(&input));
    let Some(new_url) = resolved else {
        return Err(throw_dom_exception(vm, host, "SyntaxError", "Invalid URL"));
    };
    let old_url = with_state(|s| s.url.clone());
    let mut old_no_frag = old_url.clone();
    old_no_frag.set_fragment(None);
    let mut new_no_frag = new_url.clone();
    new_no_frag.set_fragment(None);
    if old_no_frag == new_no_frag && old_url != new_url {
        record_hash_navigation(old_url.as_str(), &new_url);
        dispatch_hashchange(vm, host, old_url.as_str(), new_url.as_str())?;
        return Ok(Value::UNDEFINED);
    }
    if old_url != new_url {
        with_state_mut(|s| {
            s.url = new_url.clone();
            s.same_doc_navigations.push(SameDocNavRecord {
                url: new_url.to_string(),
                previous_url: old_url.to_string(),
                navigation_type: "other",
                kind: "navigate",
                history_handling: None,
                history_delta: None,
            });
        });
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn location_string_getter(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
    f: fn(&Url) -> String,
) -> Result<Value, JsError> {
    let text = with_state(|s| f(&s.url));
    Ok(str_value(vm, &text))
}

pub(super) fn location_protocol_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| format!("{}:", u.scheme()))
}

pub(super) fn location_host_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| match u.host_str() {
        Some(h) => match u.port() {
            Some(p) => format!("{h}:{p}"),
            None => h.to_owned(),
        },
        None => String::new(),
    })
}

pub(super) fn location_hostname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.host_str().unwrap_or("").to_owned()
    })
}

pub(super) fn location_port_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.port().map(|p| p.to_string()).unwrap_or_default()
    })
}

pub(super) fn location_pathname_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| u.path().to_owned())
}

pub(super) fn location_search_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.query().map(|q| format!("?{q}")).unwrap_or_default()
    })
}

pub(super) fn location_hash_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| {
        u.fragment().map(|f| format!("#{f}")).unwrap_or_default()
    })
}

pub(super) fn location_origin_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_string_getter(vm, host, this, args, |u| u.origin().ascii_serialization())
}

pub(super) fn location_hash_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    ensure_top_navigation_allowed(vm, host, this)?;
    let input = arg_string(vm, host, args, 0)?;
    let old_url = with_state(|s| s.url.clone());
    let mut new_url = old_url.clone();
    let fragment = input.strip_prefix('#').unwrap_or(&input);
    if fragment.is_empty() {
        new_url.set_fragment(None);
    } else {
        new_url.set_fragment(Some(fragment));
    }
    if old_url != new_url {
        record_hash_navigation(old_url.as_str(), &new_url);
        dispatch_hashchange(vm, host, old_url.as_str(), new_url.as_str())?;
    }
    Ok(Value::UNDEFINED)
}

fn record_location_navigation(old_url: &str, new_url: &Url) {
    with_state_mut(|s| {
        s.url = new_url.clone();
        s.same_doc_navigations.push(SameDocNavRecord {
            url: new_url.to_string(),
            previous_url: old_url.to_owned(),
            navigation_type: "other",
            kind: "navigate",
            history_handling: None,
            history_delta: None,
        });
    });
}

pub(super) fn location_pathname_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    ensure_top_navigation_allowed(vm, host, this)?;
    let input = arg_string(vm, host, args, 0)?;
    let old_url = with_state(|s| s.url.clone());
    let mut new_url = old_url.clone();
    new_url.set_path(&input);
    if new_url != old_url {
        record_location_navigation(old_url.as_str(), &new_url);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn location_search_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    ensure_top_navigation_allowed(vm, host, this)?;
    let input = arg_string(vm, host, args, 0)?;
    let old_url = with_state(|s| s.url.clone());
    let mut new_url = old_url.clone();
    let query = input.strip_prefix('?').unwrap_or(&input);
    if query.is_empty() {
        new_url.set_query(None);
    } else {
        new_url.set_query(Some(query));
    }
    if new_url != old_url {
        record_location_navigation(old_url.as_str(), &new_url);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn location_assign(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_href_setter(vm, host, this, args)
}

pub(super) fn location_reload(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn location_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_href_getter(vm, host, this, args)
}

pub(super) fn location_ancestor_origins(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_js_array(vm, host, &[], None))
}

pub(super) fn install_location(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "Location", proto, illegal_constructor);
    install_accessor(
        vm,
        host,
        proto,
        "href",
        Some(location_href_getter),
        Some(location_href_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "protocol",
        Some(location_protocol_getter),
        None,
    );
    install_accessor(vm, host, proto, "host", Some(location_host_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "hostname",
        Some(location_hostname_getter),
        None,
    );
    install_accessor(vm, host, proto, "port", Some(location_port_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "pathname",
        Some(location_pathname_getter),
        Some(location_pathname_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "search",
        Some(location_search_getter),
        Some(location_search_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "hash",
        Some(location_hash_getter),
        Some(location_hash_setter),
    );
    install_accessor(
        vm,
        host,
        proto,
        "origin",
        Some(location_origin_getter),
        None,
    );
    install_method(vm, host, proto, "assign", location_assign);
    install_method(vm, host, proto, "replace", location_assign);
    install_method(vm, host, proto, "reload", location_reload);
    install_method(vm, host, proto, "toString", location_to_string);
    install_accessor(
        vm,
        host,
        proto,
        "ancestorOrigins",
        Some(location_ancestor_origins),
        None,
    );
    let obj = new_object_with_proto(vm, Some(proto));
    with_state_mut(|s| s.location_obj = Some(obj));
    let global = global_object_id(vm);
    let getter = {
        let __a = vm.intern("get location");
        vm.register_native(__a, location_global_getter)
    };
    let setter = {
        let __a = vm.intern("set location");
        vm.register_native(__a, location_global_setter)
    };
    let key = intern_js_str(vm, "location");
    let desc = PropDesc {
        value: None,
        writable: None,
        get: Some(getter),
        set: Some(setter),
        enumerable: Some(true),
        configurable: Some(true),
    };
    let _ = define_own_property(vm, host, Value::from_object(global), key, &desc);
}

pub(super) fn location_global_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(with_state(|s| s.location_obj)
        .map(Value::from_object)
        .unwrap_or(Value::NULL))
}

pub(super) fn location_global_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    location_href_setter(vm, host, Value::UNDEFINED, args)
}

// history

pub(super) fn history_length_getter(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::from_u32(with_state(|s| {
        let length = s
            .history_length_override
            .unwrap_or(s.history_before + s.history_stack.len() + s.history_after);
        length as u32
    })))
}

pub(super) fn history_state_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let value = with_state(|s| {
        s.history_stack
            .get(s.history_index)
            .map(|entry| entry.1)
            .unwrap_or(Value::NULL)
    });
    let _ = host;
    let _ = vm;
    Ok(value)
}

pub(super) fn history_scroll_restoration_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_scroll_restoration")?;
    if value.is_undefined() {
        Ok(str_value(vm, "auto"))
    } else {
        Ok(value)
    }
}

pub(super) fn history_scroll_restoration_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let text = arg_string(vm, host, args, 0)?;
    let value = str_value(vm, &text);
    set_hidden(vm, host, obj, "__ks_scroll_restoration", value)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn history_target_url(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Option<(String, Url)>, JsError> {
    let value = arg(args, 2);
    if value.is_undefined() || value.is_null() {
        return Ok(None);
    }
    let raw = value_to_string(vm, host, value)?;
    let resolved = with_state(|s| s.resolve_url(&raw));
    match resolved {
        Some(url) => Ok(Some((url.to_string(), url))),
        None => Err(type_error("Invalid URL")),
    }
}

pub(super) fn history_push_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let state_value = arg(args, 0);
    let target = history_target_url(vm, host, args)?;
    with_state_mut(|s| {
        let previous_url = s.url.to_string();
        s.history_stack.truncate(s.history_index + 1);
        let url_string = match &target {
            Some((text, _)) => text.clone(),
            None => s.url.to_string(),
        };
        s.history_stack.push((url_string, state_value));
        s.history_index = s.history_stack.len() - 1;
        if let Some((_, url)) = &target {
            s.url = url.clone();
        }
        if let Some(length) = s.history_length_override {
            s.history_length_override = Some(length + 1);
        }
        s.same_doc_navigations.push(SameDocNavRecord {
            url: s.url.to_string(),
            previous_url,
            navigation_type: "historyApi",
            kind: "pushState",
            history_handling: None,
            history_delta: None,
        });
    });
    Ok(Value::UNDEFINED)
}

pub(super) fn history_replace_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let state_value = arg(args, 0);
    let target = history_target_url(vm, host, args)?;
    with_state_mut(|s| {
        let previous_url = s.url.to_string();
        let url_string = match &target {
            Some((text, _)) => text.clone(),
            None => s.url.to_string(),
        };
        if let Some(entry) = s.history_stack.get_mut(s.history_index) {
            entry.0 = url_string;
            entry.1 = state_value;
        }
        if let Some((_, url)) = &target {
            s.url = url.clone();
        }
        if s.url.to_string() != previous_url {
            s.same_doc_navigations.push(SameDocNavRecord {
                url: s.url.to_string(),
                previous_url,
                navigation_type: "historyApi",
                kind: "replaceState",
                history_handling: None,
                history_delta: None,
            });
        }
    });
    Ok(Value::UNDEFINED)
}

fn hash_part_differs(old_url: &str, new_url: &str) -> bool {
    if old_url == new_url {
        return false;
    }
    let old = Url::parse(old_url).ok();
    let new = Url::parse(new_url).ok();
    match (old, new) {
        (Some(mut old), Some(mut new)) => {
            old.set_fragment(None);
            new.set_fragment(None);
            old == new
        }
        _ => false,
    }
}

pub(super) fn history_go_delta(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    delta: i64,
) -> Result<Value, JsError> {
    if delta == 0 {
        return Ok(Value::UNDEFINED);
    }
    let moved = with_state_mut(|s| {
        let len = s.history_stack.len() as i64;
        let target = s.history_index as i64 + delta;
        if target < 0 || target >= len {
            if let Ok(delta32) = i32::try_from(delta) {
                s.pending_history_traversals.push(delta32);
            }
            return None;
        }
        let previous_url = s.url.to_string();
        s.history_index = target as usize;
        let entry = s.history_stack.get(s.history_index).cloned();
        if let Some((ref url_text, _)) = entry
            && let Ok(url) = Url::parse(url_text)
        {
            s.url = url;
        }
        let new_url = s.url.to_string();
        s.same_doc_navigations.push(SameDocNavRecord {
            url: new_url,
            previous_url: previous_url.clone(),
            navigation_type: "fragment",
            kind: "traverse",
            history_handling: None,
            history_delta: i32::try_from(delta).ok(),
        });
        Some((entry, previous_url))
    });
    if let Some((Some((_, state_value)), previous_url)) = moved {
        let new_url = with_state(|s| s.url.to_string());
        let event = create_event_obj(vm, host, "PopStateEvent", "popstate", false, false);
        if event.is_object() {
            let _ = set_prop_named(vm, host, event, "state", state_value);
            let _ = dispatch_window_event_value(vm, host, event);
        }
        if hash_part_differs(&previous_url, &new_url) {
            dispatch_hashchange(vm, host, previous_url.as_str(), new_url.as_str())?;
        }
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn history_go(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let delta = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    history_go_delta(vm, host, delta as i64)
}

pub(super) fn history_back(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    history_go_delta(vm, host, -1)
}

pub(super) fn history_forward(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    history_go_delta(vm, host, 1)
}

fn ks_seed_history(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let entries = arg(args, 0);
    let index = value_to_number(vm, host, arg(args, 1))
        .unwrap_or(0.0)
        .max(0.0) as usize;
    let before = value_to_number(vm, host, arg(args, 2))
        .unwrap_or(0.0)
        .max(0.0) as usize;
    let after = value_to_number(vm, host, arg(args, 3))
        .unwrap_or(0.0)
        .max(0.0) as usize;
    let mut stack: Vec<(String, Value)> = Vec::new();
    if is_array_value(vm, host, entries) {
        let len = array_len(vm, host, entries);
        for i in 0..len {
            let item = get_element(vm, host, entries, Value::from_i32(i as i32))?;
            let url = get_prop_named(vm, host, item, "url")
                .ok()
                .and_then(|v| value_to_string(vm, host, v).ok())
                .unwrap_or_default();
            let state_value = get_prop_named(vm, host, item, "state")
                .ok()
                .and_then(|v| {
                    if v.is_string() {
                        let text = value_to_string(vm, host, v).ok()?;
                        json_parse(vm, host, &text).ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(Value::NULL);
            stack.push((url, state_value));
        }
    }
    with_state_mut(|s| {
        if !stack.is_empty() {
            let last = stack.len() - 1;
            s.history_index = index.min(last);
            s.history_stack = stack;
            if let Ok(url) = Url::parse(&s.history_stack[s.history_index].0) {
                s.url = url;
            }
        }
        s.history_before = before;
        s.history_after = after;
        s.init_scripts
            .retain(|script| !script.starts_with("if (typeof __ksSeedHistory ==="));
    });
    Ok(Value::UNDEFINED)
}

fn ks_traverse_history(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let delta = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0) as i64;
    let url = arg_string(vm, host, args, 1)?;
    if delta == 0 {
        return Ok(Value::FALSE);
    }
    let matches = with_state(|s| {
        let target = s.history_index as i64 + delta;
        if target < 0 || target >= s.history_stack.len() as i64 {
            return false;
        }
        s.history_stack
            .get(target as usize)
            .is_some_and(|(entry_url, _)| entry_url == &url)
    });
    if !matches {
        return Ok(Value::FALSE);
    }
    history_go_delta(vm, host, delta)?;
    Ok(Value::TRUE)
}

fn ks_set_history_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let length = value_to_number(vm, host, arg(args, 0)).unwrap_or(0.0);
    with_state_mut(|s| {
        s.history_length_override = Some(length.max(0.0) as usize);
    });
    Ok(Value::UNDEFINED)
}

fn install_history_hook(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    global: ObjectId,
    name: &str,
    func: wind::vm::NativeFnPtr,
) {
    let atom = vm.intern(name);
    let value = vm.register_native(atom, func);
    install_data(vm, host, global, name, value, true, false, true);
}

pub(super) fn install_history(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    install_ctor(vm, host, "History", proto, illegal_constructor);
    install_accessor(vm, host, proto, "length", Some(history_length_getter), None);
    install_accessor(vm, host, proto, "state", Some(history_state_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "scrollRestoration",
        Some(history_scroll_restoration_getter),
        Some(history_scroll_restoration_setter),
    );
    install_method(vm, host, proto, "pushState", history_push_state);
    install_method(vm, host, proto, "replaceState", history_replace_state);
    install_method(vm, host, proto, "go", history_go);
    install_method(vm, host, proto, "back", history_back);
    install_method(vm, host, proto, "forward", history_forward);
    let obj = new_object_with_proto(vm, Some(proto));
    with_state_mut(|s| s.history_obj = Some(obj));
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "history",
        Value::from_object(obj),
        true,
        true,
        true,
    );
    install_history_hook(vm, host, global, "__ksSeedHistory", ks_seed_history);
    install_history_hook(vm, host, global, "__ksTraverseHistory", ks_traverse_history);
    install_history_hook(
        vm,
        host,
        global,
        "__ksSetHistoryLength",
        ks_set_history_length,
    );
}
