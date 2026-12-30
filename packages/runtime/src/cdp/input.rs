// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CDP input event dispatch (mouse, keyboard and text editing).

mod caret;
mod focus;
mod keyboard;
mod mouse;

pub(super) use keyboard::{cdp_input_dispatch_key_event, input_insert_text};
pub(super) use mouse::cdp_input_dispatch_mouse_event;

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::WaveWindHost;
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::dom::local_name_string;
use super::json::{Json, json_obj};

#[derive(Clone, Copy)]
struct MouseEventData {
    x: f64,
    y: f64,
    offset_x: f64,
    offset_y: f64,
    button: i32,
    buttons: i32,
    click_count: i32,
    modifiers: i32,
}

#[derive(Default)]
struct NavOutcome {
    default_prevented: bool,
    navigate_to: Option<String>,
    hash_navigate_to: Option<String>,
    navigate_referrer_policy: Option<String>,
    navigate_post: Option<PostNav>,
}

struct PostNav {
    url: String,
    post_data: String,
    post_content_type: String,
}

fn opt_json_string(value: &Option<String>) -> Json {
    match value {
        Some(text) => Json::String(text.clone()),
        None => Json::Null,
    }
}

fn post_nav_json(post: &Option<PostNav>) -> Json {
    match post {
        Some(post) => json_obj(vec![
            ("url", Json::String(post.url.clone())),
            ("postData", Json::String(post.post_data.clone())),
            (
                "postContentType",
                Json::String(post.post_content_type.clone()),
            ),
        ]),
        None => Json::Null,
    }
}

impl NavOutcome {
    fn to_json(&self) -> Json {
        let mut pairs = vec![
            ("defaultPrevented", Json::Bool(self.default_prevented)),
            ("navigateTo", opt_json_string(&self.navigate_to)),
            ("hashNavigateTo", opt_json_string(&self.hash_navigate_to)),
            ("navigatePost", post_nav_json(&self.navigate_post)),
        ];
        if let Some(policy) = &self.navigate_referrer_policy {
            pairs.push(("navigateReferrerPolicy", Json::String(policy.clone())));
        }
        json_obj(pairs)
    }
}

#[derive(Clone, Copy)]
struct KeyboardEventData<'a> {
    key: &'a str,
    code: &'a str,
    text: Option<&'a str>,
    key_code: i32,
    char_code: i32,
    modifiers: i32,
    location: i32,
    repeat: bool,
}

fn js_bool(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}

fn set_event_prop(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: Value) {
    let atom = vm.intern(name);
    let _ = wind::vm::set_property(vm, host, obj, atom, value, false);
}

fn set_event_num(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: f64) {
    set_event_prop(vm, host, obj, name, Value::from_number(value));
}

fn set_event_int(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: i32) {
    set_event_prop(vm, host, obj, name, Value::from_i32(value));
}

fn set_event_bool(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: bool) {
    set_event_prop(vm, host, obj, name, js_bool(value));
}

fn set_event_str(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str, value: &str) {
    let value = crate::strings::intern_js_str(vm, value);
    set_event_prop(vm, host, obj, name, value);
}

fn set_modifier_keys(vm: &mut Vm, host: &mut WaveWindHost, event: Value, modifiers: i32) {
    set_event_bool(vm, host, event, "ctrlKey", modifiers & 2 != 0);
    set_event_bool(vm, host, event, "shiftKey", modifiers & 8 != 0);
    set_event_bool(vm, host, event, "altKey", modifiers & 1 != 0);
    set_event_bool(vm, host, event, "metaKey", modifiers & 4 != 0);
}

fn ensure_inline_handler_from_attr(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
) {
    let key = TargetKey::Node(node);
    let atom = vm.intern(event_type);
    let existing = crate::state::with_state(|s| s.events.get_inline_handler(key, atom));
    if !existing.is_nullish() {
        return;
    }
    let attr_name = format!("on{event_type}");
    let body = crate::state::with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from(attr_name.as_str()))
            .map(|(_, value)| value.to_owned())
    });
    let Some(body) = body else {
        return;
    };
    let source = format!("(function(event){{{body}}})");
    if let Ok(func) = vm.eval_source(&source, host) {
        crate::state::with_state_mut(|s| s.events.set_inline_handler(key, atom, func));
    }
}

pub(super) fn ensure_inline_handlers_for_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
) {
    let nodes = crate::state::with_state(|s| {
        let page = &s.page;
        let mut nodes = Vec::new();
        let mut current = Some(target);
        while let Some(node) = current {
            if page.node_type(node) == 1 {
                nodes.push(node);
            }
            current = page.parent_node(node);
        }
        nodes
    });
    for node in nodes {
        ensure_inline_handler_from_attr(vm, host, node, event_type);
    }
}

fn dispatch_simple_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    ensure_inline_handlers_for_event(vm, host, target, event_type);
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "Event", event_type, bubbles, cancelable);
    if event_type == "input" {
        set_event_bool(vm, host, event, "composed", true);
    }
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn input_type_of(page: &WavePage, target: NodeId) -> String {
    let tag = local_name_string(page, target);
    if tag != "input" {
        return String::new();
    }
    page.get_attribute(target, &LocalName::from("type"))
        .map(|(_, value)| value.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "text".to_owned())
}

fn is_disabled(page: &WavePage, node: NodeId) -> bool {
    page.has_attribute(node, &LocalName::from("disabled"))
}

fn is_submit_control(page: &WavePage, node: NodeId) -> bool {
    let tag = local_name_string(page, node);
    if tag == "button" {
        let ty = page
            .get_attribute(node, &LocalName::from("type"))
            .map(|(_, value)| value.trim().to_ascii_lowercase())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "submit".to_owned());
        return ty == "submit";
    }
    tag == "input" && input_type_of(page, node) == "submit"
}

fn find_submit_control(page: &WavePage, target: NodeId) -> Option<NodeId> {
    let mut current = Some(target);
    while let Some(node) = current {
        if page.node_type(node) == 1 && is_submit_control(page, node) {
            return Some(node);
        }
        current = page.parent_node(node);
    }
    None
}

fn find_owning_form(page: &WavePage, node: NodeId) -> Option<NodeId> {
    if let Some((_, id)) = page.get_attribute(node, &LocalName::from("form")) {
        let id = id.trim();
        if !id.is_empty() {
            return page
                .get_element_by_id(id)
                .filter(|&form| local_name_string(page, form) == "form");
        }
    }
    let mut current = page.parent_node(node);
    while let Some(parent) = current {
        if local_name_string(page, parent) == "form" {
            return Some(parent);
        }
        current = page.parent_node(parent);
    }
    None
}

fn form_passes_validation(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    form: NodeId,
    submitter: Option<NodeId>,
) -> bool {
    let skip = {
        let state = host.state.borrow();
        let page = &state.page;
        page.has_attribute(form, &LocalName::from("novalidate"))
            || submitter
                .is_some_and(|node| page.has_attribute(node, &LocalName::from("formnovalidate")))
    };
    if skip {
        return true;
    }
    let form_val = crate::state::with_state_mut(|state| state.wrap_node(vm, form));
    let atom = vm.intern("checkValidity");
    let Ok(func) = wind::vm::get_property(vm, host, form_val, atom) else {
        return true;
    };
    match vm.call_value(func, form_val, &[], host) {
        Ok(result) => result.as_bool().unwrap_or(true),
        Err(_) => true,
    }
}

fn attr_text(page: &WavePage, node: NodeId, name: &str) -> Option<String> {
    page.get_attribute(node, &LocalName::from(name))
        .map(|(_, value)| value.to_owned())
}

fn form_attr_text(
    page: &WavePage,
    form: NodeId,
    submitter: Option<NodeId>,
    submitter_attr: &str,
    form_attr: &str,
) -> Option<String> {
    if let Some(node) = submitter
        && let Some(value) = attr_text(page, node, submitter_attr)
        && !value.trim().is_empty()
    {
        return Some(value.trim().to_owned());
    }
    attr_text(page, form, form_attr).map(|value| value.trim().to_owned())
}

fn select_field_value(page: &WavePage, node: NodeId) -> Option<String> {
    let options = page.get_elements_by_tag_name(node, "option");
    let chosen = options
        .iter()
        .find(|&&option| page.has_attribute(option, &LocalName::from("selected")))
        .copied()
        .or_else(|| options.first().copied())?;
    match attr_text(page, chosen, "value") {
        Some(value) => Some(value),
        None => Some(page.text_content(chosen)),
    }
}

fn input_field_value(page: &WavePage, node: NodeId) -> Option<String> {
    let ty = attr_text(page, node, "type")
        .unwrap_or_else(|| "text".to_owned())
        .to_ascii_lowercase();
    if matches!(
        ty.as_str(),
        "submit" | "button" | "reset" | "image" | "file"
    ) {
        return None;
    }
    if (ty == "checkbox" || ty == "radio") && !page.input_checked(node) {
        return None;
    }
    Some(page.input_value(node))
}

fn field_value(page: &WavePage, node: NodeId, tag: &str) -> Option<String> {
    match tag {
        "input" => input_field_value(page, node),
        "textarea" => Some(page.input_value(node)),
        "select" => select_field_value(page, node),
        _ => None,
    }
}

pub(crate) fn collect_form_entries(page: &WavePage, form: NodeId) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for node in page.get_elements_by_tag_name(form, "*") {
        let tag = local_name_string(page, node);
        if !matches!(tag.as_str(), "input" | "textarea" | "select") {
            continue;
        }
        if page.has_attribute(node, &LocalName::from("disabled")) {
            continue;
        }
        let Some(name) = attr_text(page, node, "name") else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        if let Some(value) = field_value(page, node, &tag) {
            entries.push((name, value));
        }
    }
    entries
}

pub(crate) fn form_encoding(page: &WavePage, form: NodeId) -> &'static encoding_rs::Encoding {
    if let Some(charset) = attr_text(page, form, "accept-charset") {
        for token in charset.split_ascii_whitespace() {
            if let Some(enc) = encoding_rs::Encoding::for_label(token.as_bytes()) {
                return enc.output_encoding();
            }
        }
    }
    crate::web_apis::encoding::current_document_encoding().output_encoding()
}

fn normalize_line_breaks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                out.push_str("\r\n");
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            '\n' => out.push_str("\r\n"),
            _ => out.push(c),
        }
    }
    out
}

pub(crate) fn encode_urlencoded_with_encoding(
    entries: &[(String, String)],
    enc: &'static encoding_rs::Encoding,
) -> String {
    entries
        .iter()
        .map(|(key, value)| {
            let k = crate::web_apis::encoding::encode_with_encoding_and_percent(
                &normalize_line_breaks(key),
                enc,
                true,
            );
            let v = crate::web_apis::encoding::encode_with_encoding_and_percent(
                &normalize_line_breaks(value),
                enc,
                true,
            );
            format!("{k}={v}")
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn form_urlencode(text: &str) -> String {
    let mut out = String::new();
    for &byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn encode_urlencoded(entries: &[(String, String)]) -> String {
    entries
        .iter()
        .map(|(key, value)| format!("{}={}", form_urlencode(key), form_urlencode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

fn encode_form_body(enctype: &str, entries: &[(String, String)]) -> (String, String) {
    if enctype == "text/plain" {
        let body: String = entries
            .iter()
            .map(|(key, value)| format!("{key}={value}\r\n"))
            .collect();
        return (body, "text/plain".to_owned());
    }
    if enctype == "multipart/form-data" {
        let boundary = "----KitesurfFormBoundary";
        let mut body = String::new();
        for (key, value) in entries {
            body.push_str(&format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            ));
        }
        body.push_str(&format!("--{boundary}--\r\n"));
        let content_type = format!("multipart/form-data; boundary={boundary}");
        return (body, content_type);
    }
    (
        encode_urlencoded(entries),
        "application/x-www-form-urlencoded".to_owned(),
    )
}

fn build_form_submission(
    host: &WaveWindHost,
    form: NodeId,
    submitter: Option<NodeId>,
) -> NavOutcome {
    let state = host.state.borrow();
    let page = &state.page;
    let method = form_attr_text(page, form, submitter, "formmethod", "method")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if method == "dialog" {
        return NavOutcome::default();
    }
    let action = form_attr_text(page, form, submitter, "formaction", "action").unwrap_or_default();
    let base = if action.is_empty() {
        state.url.to_string()
    } else {
        action
    };
    let Some(mut url) = state.resolve_url(&base) else {
        return NavOutcome::default();
    };
    let entries = collect_form_entries(page, form);
    let enc = form_encoding(page, form);
    if method == "post" {
        let enctype = form_attr_text(page, form, submitter, "formenctype", "enctype")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let (post_data, post_content_type) = encode_form_body(&enctype, &entries);
        return NavOutcome {
            navigate_post: Some(PostNav {
                url: url.to_string(),
                post_data,
                post_content_type,
            }),
            ..Default::default()
        };
    }
    let query = encode_urlencoded_with_encoding(&entries, enc);
    if query.is_empty() {
        url.set_query(None);
    } else {
        url.set_query(Some(&query));
    }
    NavOutcome {
        navigate_to: Some(url.to_string()),
        ..Default::default()
    }
}

fn activate_submit_click(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
) -> Option<NavOutcome> {
    let found = {
        let state = host.state.borrow();
        let page = &state.page;
        find_submit_control(page, target).and_then(|submitter| {
            if page.has_attribute(submitter, &LocalName::from("disabled")) {
                return None;
            }
            let form = find_owning_form(page, submitter)?;
            if !page.is_connected(form) {
                return None;
            }
            Some((submitter, form))
        })
    };
    let (submitter, form) = found?;
    if !form_passes_validation(vm, host, form, Some(submitter)) {
        return None;
    }
    let not_canceled = dispatch_simple_event(vm, host, form, "submit", true, true);
    if !not_canceled {
        return Some(NavOutcome::default());
    }
    Some(build_form_submission(host, form, Some(submitter)))
}

fn is_text_input_type(ty: &str) -> bool {
    !matches!(
        ty,
        "button"
            | "submit"
            | "reset"
            | "checkbox"
            | "radio"
            | "hidden"
            | "image"
            | "file"
            | "range"
            | "color"
    )
}

fn is_text_input_target(host: &WaveWindHost, target: NodeId) -> bool {
    let state = host.state.borrow();
    let page = &state.page;
    local_name_string(page, target) == "input" && is_text_input_type(&input_type_of(page, target))
}

fn submit_form_on_enter(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId) -> NavOutcome {
    let form = {
        let state = host.state.borrow();
        let page = &state.page;
        let Some(form) = find_owning_form(page, target) else {
            return NavOutcome::default();
        };
        if !page.is_connected(form) {
            return NavOutcome::default();
        }
        form
    };
    if !form_passes_validation(vm, host, form, None) {
        return NavOutcome::default();
    }
    let not_canceled = dispatch_simple_event(vm, host, form, "submit", true, true);
    if !not_canceled {
        return NavOutcome::default();
    }
    build_form_submission(host, form, None)
}
