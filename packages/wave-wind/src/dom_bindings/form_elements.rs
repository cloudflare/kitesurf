// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTMLButtonElement, HTMLFormElement, shared reflection helpers and SVG rect ctor bindings.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::events::TargetKey;
use crate::state::{with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::event_target::dispatch_event_on;
use super::forms::{control_check_validity, form_controls, form_validate, nearest_form};
use super::helpers::{
    arg, arg_i32, arg_str, arg_webidl_u32, attr_exists, attr_reflect_get, attr_string, element_tag,
    node_list_value, remove_attr_raw, resolve_url_attr, set_attr_raw, set_prop, str_of, str_value,
    this_node, throw_dom_exception, wrap_node, wrap_opt,
};
use super::html_element::{input_type_of, parse_html_integer};
use super::macros::{attr_string_getter, attr_string_setter};
use super::named_props::sync_named_after_attr;
use super::select::{select_apply_selected_index, select_options};

pub(super) const REFERRER_POLICY_KEYWORDS: &[&str] = &[
    "no-referrer",
    "no-referrer-when-downgrade",
    "same-origin",
    "origin",
    "strict-origin",
    "origin-when-cross-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

pub(super) const LINK_AS_KEYWORDS: &[&str] = &[
    "fetch",
    "audio",
    "audioworklet",
    "document",
    "embed",
    "font",
    "frame",
    "iframe",
    "image",
    "json",
    "manifest",
    "object",
    "paintworklet",
    "report",
    "script",
    "serviceworker",
    "sharedworker",
    "style",
    "track",
    "video",
    "webidentity",
    "worker",
    "xslt",
];

pub(super) const FETCH_PRIORITY_KEYWORDS: &[&str] = &["high", "low", "auto"];
pub(super) const LOADING_KEYWORDS: &[&str] = &["eager", "lazy"];
pub(super) const DECODING_KEYWORDS: &[&str] = &["sync", "async", "auto"];
pub(super) const INPUT_MODE_KEYWORDS: &[&str] = &[
    "none", "text", "decimal", "numeric", "tel", "search", "email", "url",
];
pub(super) const ENTER_KEY_HINT_KEYWORDS: &[&str] =
    &["enter", "done", "go", "next", "previous", "search", "send"];
pub(super) const FORM_ENCTYPE_KEYWORDS: &[&str] = &[
    "application/x-www-form-urlencoded",
    "multipart/form-data",
    "text/plain",
];
pub(super) const FORM_METHOD_KEYWORDS: &[&str] = &["get", "post", "dialog"];
pub(super) const TABLE_SCOPE_KEYWORDS: &[&str] = &["row", "col", "rowgroup", "colgroup"];
pub(super) const TRACK_KIND_KEYWORDS: &[&str] = &[
    "subtitles",
    "captions",
    "descriptions",
    "chapters",
    "metadata",
];

pub(super) fn string_attr_get(vm: &mut Vm, node: NodeId, attr: &str) -> Value {
    attr_reflect_get(vm, node, attr)
}

pub(super) fn enum_attr_get(
    vm: &mut Vm,
    node: NodeId,
    attr: &str,
    keywords: &[&str],
    missing: &str,
    invalid: &str,
) -> Value {
    let Some(raw) = attr_string(vm, node, attr) else {
        return str_value(vm, missing);
    };
    let lower = raw.to_ascii_lowercase();
    if keywords.contains(&lower.as_str()) {
        str_value(vm, &lower)
    } else {
        str_value(vm, invalid)
    }
}

pub(super) fn enum_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    args: &[Value],
) {
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, attr, &value);
}

pub(super) fn url_attr_get(vm: &mut Vm, node: NodeId, attr: &str) -> Value {
    let Some(raw) = attr_string(vm, node, attr) else {
        return str_value(vm, "");
    };
    let resolved = with_state(|s| s.resolve_url(&raw))
        .map(|url| url.to_string())
        .unwrap_or(raw);
    str_value(vm, &resolved)
}

pub(super) fn url_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    args: &[Value],
) {
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, attr, &value);
}

pub(super) fn null_empty_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    args: &[Value],
) {
    if arg(args, 0).is_null() {
        set_attr_raw(vm, node, attr, "");
    } else {
        let value = arg_str(vm, host, args, 0);
        set_attr_raw(vm, node, attr, &value);
    }
}

fn nonneg_attr_value(vm: &Vm, node: NodeId, attr: &str) -> Option<i32> {
    let raw = attr_string(vm, node, attr)?;
    let n = parse_html_integer(&raw)?;
    if n < 0 || n > i64::from(i32::MAX) {
        return None;
    }
    Some(n as i32)
}

pub(super) fn unsigned_long_attr_get(vm: &mut Vm, node: NodeId, attr: &str, def: i32) -> Value {
    Value::from_i32(nonneg_attr_value(vm, node, attr).unwrap_or(def))
}

fn positive_attr_value(vm: &Vm, node: NodeId, attr: &str) -> Option<i32> {
    let raw = attr_string(vm, node, attr)?;
    let n = parse_html_integer(&raw)?;
    if n < 1 || n > i64::from(i32::MAX) {
        return None;
    }
    Some(n as i32)
}

pub(super) fn limited_positive_fallback_u32_attr_get(
    vm: &mut Vm,
    node: NodeId,
    attr: &str,
    def: i32,
) -> Value {
    Value::from_i32(positive_attr_value(vm, node, attr).unwrap_or(def))
}

pub(super) fn limited_positive_fallback_u32_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    def: i32,
    args: &[Value],
) {
    let u = arg_webidl_u32(vm, host, args, 0);
    let n = if u >= 1 && u <= i32::MAX as u32 {
        u as i32
    } else {
        def
    };
    set_attr_raw(vm, node, attr, &n.to_string());
}

pub(super) fn long_attr_get(vm: &mut Vm, node: NodeId, attr: &str, def: i32) -> Value {
    let value = attr_string(vm, node, attr)
        .and_then(|raw| parse_html_integer(&raw))
        .filter(|n| *n >= i64::from(i32::MIN) && *n <= i64::from(i32::MAX))
        .map(|n| n as i32)
        .unwrap_or(def);
    Value::from_i32(value)
}

pub(super) fn long_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    args: &[Value],
) {
    let n = arg_i32(vm, host, args, 0);
    set_attr_raw(vm, node, attr, &n.to_string());
}

pub(super) fn unsigned_long_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    def: i32,
    args: &[Value],
) {
    let u = arg_webidl_u32(vm, host, args, 0);
    let n = if u > i32::MAX as u32 { def } else { u as i32 };
    set_attr_raw(vm, node, attr, &n.to_string());
}

pub(super) fn clamped_long_attr_get(
    vm: &mut Vm,
    node: NodeId,
    attr: &str,
    min: i32,
    max: i32,
    def: i32,
) -> Value {
    let Some(raw) = attr_string(vm, node, attr) else {
        return Value::from_i32(def);
    };
    let Some(n) = parse_html_integer(&raw) else {
        return Value::from_i32(def);
    };
    let value = if n < i64::from(min) {
        def
    } else if n > i64::from(max) {
        max
    } else {
        n as i32
    };
    Value::from_i32(value)
}

pub(super) fn clamped_long_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    attr: &str,
    def: i32,
    args: &[Value],
) {
    let u = arg_webidl_u32(vm, host, args, 0);
    let n = if u > i32::MAX as u32 { def } else { u as i32 };
    set_attr_raw(vm, node, attr, &n.to_string());
}

pub(super) fn limited_positive_u32_attr_get(
    vm: &mut Vm,
    node: NodeId,
    attr: &str,
    def: i32,
) -> Value {
    let value = attr_string(vm, node, attr)
        .and_then(|raw| parse_html_integer(&raw))
        .filter(|n| *n > 0 && *n <= i64::from(i32::MAX))
        .map(|n| n as i32)
        .unwrap_or(def);
    Value::from_i32(value)
}

pub(super) fn limited_positive_u32_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    prop: &str,
    attr: &str,
    def: i32,
    args: &[Value],
) -> Result<Value, JsError> {
    let u = arg_webidl_u32(vm, host, args, 0);
    if u == 0 {
        let message = format!(
            "Failed to set the '{prop}' property: The value provided is 0, which is not a valid positive integer."
        );
        return Err(throw_dom_exception(vm, host, "IndexSizeError", &message));
    }
    let n = if u > i32::MAX as u32 { def } else { u as i32 };
    set_attr_raw(vm, node, attr, &n.to_string());
    Ok(Value::UNDEFINED)
}

pub(super) fn cross_origin_attr_get(vm: &mut Vm, node: NodeId) -> Value {
    let Some(raw) = attr_string(vm, node, "crossorigin") else {
        return Value::NULL;
    };
    if raw.eq_ignore_ascii_case("use-credentials") {
        str_value(vm, "use-credentials")
    } else {
        str_value(vm, "anonymous")
    }
}

pub(super) fn cross_origin_attr_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    args: &[Value],
) {
    if arg(args, 0).is_nullish() {
        remove_attr_raw(vm, node, "crossorigin");
        return;
    }
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "crossorigin", &value);
}

macro_rules! enum_attr_pair {
    ($get:ident, $set:ident, $attr:literal, $keywords:expr, $missing:literal, $invalid:literal) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::enum_attr_get(
                vm, node, $attr, $keywords, $missing, $invalid,
            ))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::enum_attr_set(vm, host, node, $attr, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use enum_attr_pair;

macro_rules! url_attr_pair {
    ($get:ident, $set:ident, $attr:literal) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::url_attr_get(vm, node, $attr))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::url_attr_set(vm, host, node, $attr, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use url_attr_pair;

macro_rules! null_empty_attr_pair {
    ($get:ident, $set:ident, $attr:literal) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::string_attr_get(vm, node, $attr))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::null_empty_attr_set(vm, host, node, $attr, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use null_empty_attr_pair;

macro_rules! unsigned_long_attr_pair {
    ($get:ident, $set:ident, $attr:literal, $def:expr) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::unsigned_long_attr_get(
                vm, node, $attr, $def,
            ))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::unsigned_long_attr_set(vm, host, node, $attr, $def, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use unsigned_long_attr_pair;

macro_rules! clamped_long_attr_pair {
    ($get:ident, $set:ident, $attr:literal, $min:expr, $max:expr, $def:expr) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::clamped_long_attr_get(
                vm, node, $attr, $min, $max, $def,
            ))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::clamped_long_attr_set(vm, host, node, $attr, $def, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use clamped_long_attr_pair;

macro_rules! long_attr_pair {
    ($get:ident, $set:ident, $attr:literal, $def:expr) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::long_attr_get(vm, node, $attr, $def))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::long_attr_set(vm, host, node, $attr, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use long_attr_pair;

macro_rules! limited_positive_u32_attr_pair {
    ($get:ident, $set:ident, $prop:literal, $attr:literal, $def:expr) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::limited_positive_u32_attr_get(
                vm, node, $attr, $def,
            ))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::limited_positive_u32_attr_set(
                vm, host, node, $prop, $attr, $def, args,
            )
        }
    };
}
pub(super) use limited_positive_u32_attr_pair;

macro_rules! cross_origin_attr_pair {
    ($get:ident, $set:ident) => {
        pub(super) fn $get(
            vm: &mut Vm,
            _host: &mut dyn HostHooks<Vm>,
            this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            Ok(super::form_elements::cross_origin_attr_get(vm, node))
        }
        pub(super) fn $set(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            let node = this_node(vm, this)?;
            super::form_elements::cross_origin_attr_set(vm, host, node, args);
            Ok(Value::UNDEFINED)
        }
    };
}
pub(super) use cross_origin_attr_pair;

pub(super) fn button_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = attr_string(vm, node, "type")
        .map(|t| t.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "submit".to_owned());
    Ok(str_value(vm, &ty))
}
pub(super) fn button_type_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = arg_str(vm, host, args, 0).to_ascii_lowercase();
    set_attr_raw(vm, node, "type", &ty);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(button_name_get, "name");
attr_string_setter!(button_name_set, "name");
attr_string_setter!(button_form_action_set, "formaction");
enum_attr_pair!(
    button_form_method_get,
    button_form_method_set,
    "formmethod",
    FORM_METHOD_KEYWORDS,
    "",
    "get"
);
enum_attr_pair!(
    button_form_enctype_get,
    button_form_enctype_set,
    "formenctype",
    FORM_ENCTYPE_KEYWORDS,
    "",
    "application/x-www-form-urlencoded"
);
pub(super) fn button_form_action_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let action = resolve_url_attr(vm, node, "formaction");
    let action = if action.is_empty() {
        with_state(|s| s.url.to_string())
    } else {
        action
    };
    Ok(str_value(vm, &action))
}
pub(super) fn button_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}
pub(super) fn button_check_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if control_check_validity(vm, host, node) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn form_action_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let action = resolve_url_attr(vm, node, "action");
    let action = if action.is_empty() {
        with_state(|s| s.url.to_string())
    } else {
        action
    };
    Ok(str_value(vm, &action))
}
pub(super) fn form_action_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    set_attr_raw(vm, node, "action", &value);
    Ok(Value::UNDEFINED)
}
enum_attr_pair!(
    form_method_get,
    form_method_set,
    "method",
    FORM_METHOD_KEYWORDS,
    "get",
    "get"
);
enum_attr_pair!(
    form_enctype_get,
    form_enctype_set,
    "enctype",
    FORM_ENCTYPE_KEYWORDS,
    "application/x-www-form-urlencoded",
    "application/x-www-form-urlencoded"
);
enum_attr_pair!(
    form_autocomplete_get,
    form_autocomplete_set,
    "autocomplete",
    &["on", "off"],
    "on",
    "on"
);
attr_string_getter!(form_name_get, "name");
attr_string_setter!(form_name_set, "name");
attr_string_getter!(form_accept_charset_get, "accept-charset");
attr_string_setter!(form_accept_charset_set, "accept-charset");

pub(super) fn form_elements_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let controls = form_controls(vm, node);
    Ok(node_list_value(vm, host, controls, true))
}

pub(super) fn dispatch_form_event(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    form: NodeId,
    event_type: &str,
) -> bool {
    let event = crate::web_apis::create_event_obj(vm, host, "Event", event_type, true, true);
    let target_val = wrap_node(vm, form);
    dispatch_event_on(vm, host, TargetKey::Node(form), target_val, event).unwrap_or(true)
}

fn find_target_iframe(vm: &Vm, target: &str) -> Option<NodeId> {
    if target.is_empty() {
        return None;
    }
    let iframes: Vec<NodeId> = with_state(|s| {
        s.page
            .get_elements_by_tag_name(s.page.document_root(), "iframe")
            .into_iter()
            .filter(|&iframe| s.page.is_connected(iframe))
            .collect()
    });
    for &iframe in &iframes {
        if attr_string(vm, iframe, "name").as_deref() == Some(target) {
            return Some(iframe);
        }
    }
    iframes
        .iter()
        .find(|&&iframe| attr_string(vm, iframe, "id").as_deref() == Some(target))
        .copied()
}

fn submit_form_to_iframe(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    form: NodeId,
    iframe: NodeId,
) -> bool {
    let method = attr_string(vm, form, "method")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let action = attr_string(vm, form, "action").unwrap_or_default();
    let (entries, enc, url) = with_state(|s| {
        let entries = crate::cdp::input::collect_form_entries(&s.page, form);
        let enc = crate::cdp::input::form_encoding(&s.page, form);
        let base = if action.is_empty() {
            s.url.to_string()
        } else {
            action
        };
        let url = s.resolve_url(&base);
        (entries, enc, url)
    });
    let Some(mut url) = url else {
        return false;
    };
    if method.is_empty() || method == "get" {
        let query = crate::cdp::input::encode_urlencoded_with_encoding(&entries, enc);
        if query.is_empty() {
            url.set_query(None);
        } else {
            url.set_query(Some(&query));
        }
    }
    super::iframe::navigate_iframe_to_url(vm, host, iframe, url.as_str());
    true
}

pub(super) fn form_submit(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let target = attr_string(vm, node, "target").unwrap_or_default();
    if let Some(iframe) = find_target_iframe(vm, &target)
        && submit_form_to_iframe(vm, host, node, iframe)
    {
        return Ok(Value::UNDEFINED);
    }
    let _ = dispatch_form_event(vm, host, node, "submit");
    Ok(Value::UNDEFINED)
}

pub(super) fn form_request_submit(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let submitter = arg(args, 0);
    let event = crate::web_apis::create_event_obj(vm, host, "SubmitEvent", "submit", true, true);
    if submitter.is_object() {
        let _ = set_prop(vm, host, event, "submitter", submitter);
    }
    let target_val = wrap_node(vm, node);
    let _ = dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
    Ok(Value::UNDEFINED)
}

fn reset_select_control(vm: &mut Vm, control: NodeId) {
    let options = select_options(vm, control);
    let multiple = attr_exists(vm, control, "multiple");
    if multiple {
        for &opt in &options {
            let selected = attr_exists(vm, opt, "selected");
            if selected {
                let local = LocalName::from("selected");
                with_state_mut(|s| {
                    s.page.set_attribute(opt, local, "");
                });
            } else {
                remove_attr_raw(vm, opt, "selected");
            }
        }
    } else {
        let mut index = -1;
        for (i, &opt) in options.iter().enumerate() {
            if attr_exists(vm, opt, "selected") {
                index = i as i32;
                break;
            }
        }
        if index < 0 && !options.is_empty() {
            index = 0;
        }
        select_apply_selected_index(vm, control, &options, index);
    }
}

pub(super) fn reset_form_controls(vm: &mut Vm, form: NodeId) {
    let controls = form_controls(vm, form);
    for control in controls {
        let tag = element_tag(vm, control);
        match tag.as_str() {
            "input" => {
                let ty = input_type_of(vm, control);
                if ty == "checkbox" || ty == "radio" {
                    let default_checked = attr_exists(vm, control, "checked");
                    with_state_mut(|s| s.page.set_input_checked(control, default_checked));
                } else {
                    let default_value = attr_string(vm, control, "value").unwrap_or_default();
                    with_state_mut(|s| s.page.set_input_value(control, &default_value));
                }
            }
            "textarea" => {
                let default_value = with_state(|s| s.page.text_content(control));
                with_state_mut(|s| s.page.set_input_value(control, &default_value));
            }
            "select" => reset_select_control(vm, control),
            _ => {}
        }
    }
}

pub(super) fn form_reset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let not_canceled = dispatch_form_event(vm, host, node, "reset");
    if not_canceled {
        reset_form_controls(vm, node);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn form_check_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ok = form_validate(vm, host, node);
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}
