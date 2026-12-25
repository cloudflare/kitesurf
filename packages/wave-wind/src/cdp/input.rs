// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CDP input event dispatch (mouse, keyboard and text editing).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use markup5ever::LocalName;
use style::properties::{PropertyDeclarationId, PropertyId};
use wave_dom::NodeId;
use wave_dom::element::FormControlState;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{StateGuard, WaveWindHost, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

use super::dispatch::{opt_bool, opt_f64, opt_i64, opt_str, require_str};
use super::dom::local_name_string;
use super::json::{CdpError, CdpResult, Json, json_obj};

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

thread_local! {
    static PRESSED_KEYS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn key_identity(code: &str, key: &str) -> String {
    if code.is_empty() {
        key.to_owned()
    } else {
        code.to_owned()
    }
}

fn note_key_down(identity: &str) -> bool {
    if identity.is_empty() {
        return false;
    }
    PRESSED_KEYS.with(|pressed| {
        let mut pressed = pressed.borrow_mut();
        !pressed.insert(identity.to_owned())
    })
}

fn note_key_up(identity: &str) {
    if identity.is_empty() {
        return;
    }
    PRESSED_KEYS.with(|pressed| {
        pressed.borrow_mut().remove(identity);
    });
}

fn keyboard_location(code: &str, requested: i32) -> i32 {
    if matches!(requested, 1..=3) {
        return requested;
    }
    if matches!(code, "ShiftLeft" | "ControlLeft" | "AltLeft" | "MetaLeft") {
        return 1;
    }
    if matches!(
        code,
        "ShiftRight" | "ControlRight" | "AltRight" | "MetaRight"
    ) {
        return 2;
    }
    if code.starts_with("Numpad") {
        return 3;
    }
    0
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

fn hit_test_node(page: &mut WavePage, x: f64, y: f64) -> NodeId {
    if let Some(mut node) = page.element_from_point(x as f32, y as f32) {
        loop {
            if page.node_type(node) == 1 {
                if local_name_string(page, node) == "svg"
                    && page.namespace(node).is_some_and(|ns| ns.is_svg())
                    && let Some(child) =
                        super::dom::svg_descendant_at_point(page, node, x as f32, y as f32)
                {
                    return child;
                }
                return node;
            }
            match page.parent_node(node) {
                Some(parent) => node = parent,
                None => break,
            }
        }
    }
    page.body_element()
        .or_else(|| page.document_element())
        .unwrap_or_else(|| page.document_root())
}

fn parse_tabindex(page: &WavePage, node: NodeId) -> Option<i32> {
    let (_, value) = page.get_attribute(node, &LocalName::from("tabindex"))?;
    value.trim().parse::<i32>().ok()
}

fn computed_style_string(page: &WavePage, node: NodeId, prop: &str) -> Option<String> {
    let id = PropertyId::parse_enabled_for_all_content(prop).ok()?;
    let longhand = id.longhand_id()?;
    page.doc.with_computed_style(node, |cv| {
        cv.computed_value_to_string(PropertyDeclarationId::Longhand(longhand))
    })
}

fn is_visible_for_focus(page: &WavePage, node: NodeId) -> bool {
    let hidden_display = computed_style_string(page, node, "display")
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("none"));
    if hidden_display {
        return false;
    }
    let hidden_visibility = computed_style_string(page, node, "visibility").is_some_and(|value| {
        let value = value.trim();
        value.eq_ignore_ascii_case("hidden") || value.eq_ignore_ascii_case("collapse")
    });
    !hidden_visibility
}

fn is_focusable(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 || !is_visible_for_focus(page, node) {
        return false;
    }
    let tag = local_name_string(page, node);
    let natural = match tag.as_str() {
        "input" => input_type_of(page, node) != "hidden" && !is_disabled(page, node),
        "textarea" | "select" | "button" => !is_disabled(page, node),
        "a" | "area" => page.has_attribute(node, &LocalName::from("href")),
        "iframe" => true,
        _ => false,
    };
    if natural {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable"))
        && !value.eq_ignore_ascii_case("false")
    {
        return true;
    }
    parse_tabindex(page, node).is_some()
}

fn is_editable(page: &WavePage, node: NodeId) -> bool {
    let tag = local_name_string(page, node);
    if matches!(tag.as_str(), "input" | "textarea") {
        return true;
    }
    if let Some((_, value)) = page.get_attribute(node, &LocalName::from("contenteditable")) {
        return !value.eq_ignore_ascii_case("false");
    }
    false
}

fn dispatch_mouse_event_custom(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    data: &MouseEventData,
    bubbles: bool,
    cancelable: bool,
) -> bool {
    ensure_inline_handlers_for_event(vm, host, target, event_type);
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "MouseEvent", event_type, bubbles, cancelable);
    set_event_num(vm, host, event, "clientX", data.x);
    set_event_num(vm, host, event, "clientY", data.y);
    set_event_num(vm, host, event, "pageX", data.x);
    set_event_num(vm, host, event, "pageY", data.y);
    set_event_num(vm, host, event, "screenX", data.x);
    set_event_num(vm, host, event, "screenY", data.y);
    set_event_num(vm, host, event, "offsetX", data.offset_x);
    set_event_num(vm, host, event, "offsetY", data.offset_y);
    set_event_num(vm, host, event, "x", data.x);
    set_event_num(vm, host, event, "y", data.y);
    set_event_int(vm, host, event, "button", data.button);
    set_event_int(vm, host, event, "buttons", data.buttons);
    set_event_int(vm, host, event, "detail", data.click_count);
    set_modifier_keys(vm, host, event, data.modifiers);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn dispatch_mouse_event_on(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    data: &MouseEventData,
) -> bool {
    dispatch_mouse_event_custom(vm, host, target, event_type, data, true, true)
}

fn pointer_pressure(pointer_type: &str, buttons: i32) -> f64 {
    if pointer_type == "pointerdown" || buttons != 0 {
        0.5
    } else {
        0.0
    }
}

fn dispatch_pointer_event_on(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    pointer_type: &str,
    data: &MouseEventData,
) -> bool {
    ensure_inline_handlers_for_event(vm, host, target, pointer_type);
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "PointerEvent", pointer_type, true, true);
    set_event_num(vm, host, event, "clientX", data.x);
    set_event_num(vm, host, event, "clientY", data.y);
    set_event_num(vm, host, event, "pageX", data.x);
    set_event_num(vm, host, event, "pageY", data.y);
    set_event_num(vm, host, event, "screenX", data.x);
    set_event_num(vm, host, event, "screenY", data.y);
    set_event_num(vm, host, event, "offsetX", data.offset_x);
    set_event_num(vm, host, event, "offsetY", data.offset_y);
    set_event_num(vm, host, event, "x", data.x);
    set_event_num(vm, host, event, "y", data.y);
    let buttons = if pointer_type == "pointerup" {
        0
    } else {
        data.buttons
    };
    set_event_int(vm, host, event, "button", data.button);
    set_event_int(vm, host, event, "buttons", buttons);
    set_event_int(vm, host, event, "detail", 0);
    set_modifier_keys(vm, host, event, data.modifiers);
    set_event_int(vm, host, event, "pointerId", 1);
    set_event_str(vm, host, event, "pointerType", "mouse");
    set_event_bool(vm, host, event, "isPrimary", true);
    let pressure = pointer_pressure(pointer_type, buttons);
    set_event_num(vm, host, event, "pressure", pressure);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn ensure_keyboard_event_location_constants(vm: &mut Vm, host: &mut WaveWindHost) {
    let Some(global) = vm.global_object else {
        return;
    };
    let global_val = Value::from_object(global);
    let Some(ctor) = js_prop(vm, host, global_val, "KeyboardEvent") else {
        return;
    };
    let defined = js_prop(vm, host, ctor, "DOM_KEY_LOCATION_STANDARD")
        .is_some_and(|value| !value.is_undefined());
    if defined {
        return;
    }
    set_event_int(vm, host, ctor, "DOM_KEY_LOCATION_STANDARD", 0);
    set_event_int(vm, host, ctor, "DOM_KEY_LOCATION_LEFT", 1);
    set_event_int(vm, host, ctor, "DOM_KEY_LOCATION_RIGHT", 2);
    set_event_int(vm, host, ctor, "DOM_KEY_LOCATION_NUMPAD", 3);
}

fn dispatch_keyboard_event_on(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    event_type: &str,
    data: &KeyboardEventData<'_>,
) -> bool {
    ensure_inline_handlers_for_event(vm, host, target, event_type);
    ensure_keyboard_event_location_constants(vm, host);
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "KeyboardEvent", event_type, true, true);
    set_event_str(vm, host, event, "key", data.key);
    set_event_str(vm, host, event, "code", data.code);
    set_event_int(vm, host, event, "keyCode", data.key_code);
    set_event_int(vm, host, event, "which", data.key_code);
    set_event_int(vm, host, event, "charCode", data.char_code);
    set_event_int(vm, host, event, "location", data.location);
    set_event_bool(vm, host, event, "repeat", data.repeat);
    if let Some(text) = data.text {
        set_event_str(vm, host, event, "text", text);
    }
    set_modifier_keys(vm, host, event, data.modifiers);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn dispatch_input_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &str,
    input_type: &str,
) {
    ensure_inline_handlers_for_event(vm, host, target, "input");
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event = crate::web_apis::create_event_obj(vm, host, "InputEvent", "input", true, false);
    set_event_bool(vm, host, event, "composed", true);
    set_event_str(vm, host, event, "data", data);
    set_event_str(vm, host, event, "inputType", input_type);
    let _ = crate::dom_bindings::dispatch_event_on(
        vm,
        host,
        TargetKey::Node(target),
        target_val,
        event,
    );
}

struct TextControlState {
    units: Vec<u16>,
    anchor: usize,
    caret: usize,
}

fn read_text_control(page: &mut WavePage, node: NodeId) -> Option<TextControlState> {
    let _ = page.doc.ensure_form_control_state(node);
    let (value, selection) = match page.doc.form_control_state(node)? {
        FormControlState::TextInput {
            value, selection, ..
        }
        | FormControlState::TextArea {
            value, selection, ..
        } => (value, *selection),
        _ => return None,
    };
    let units: Vec<u16> = value.encode_utf16().collect();
    let len = units.len();
    Some(TextControlState {
        units,
        anchor: selection.0.min(len),
        caret: selection.1.min(len),
    })
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn line_boundary(units: &[u16], caret: usize, forward: bool) -> usize {
    if forward {
        units
            .iter()
            .skip(caret)
            .position(|&unit| unit == u16::from(b'\n'))
            .map(|offset| caret + offset)
            .unwrap_or(units.len())
    } else {
        units[..caret]
            .iter()
            .rposition(|&unit| unit == u16::from(b'\n'))
            .map(|index| index + 1)
            .unwrap_or(0)
    }
}

fn js_prop(vm: &mut Vm, host: &mut WaveWindHost, obj: Value, name: &str) -> Option<Value> {
    let atom = vm.intern(name);
    wind::vm::get_property(vm, host, obj, atom).ok()
}

fn call_js_method(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    obj: Value,
    name: &str,
    args: &[Value],
) -> Option<Value> {
    let func = js_prop(vm, host, obj, name)?;
    if !wind::vm::is_callable(vm, func) {
        return None;
    }
    vm.call_value(func, obj, args, host).ok()
}

fn contenteditable_target(host: &WaveWindHost, target: NodeId) -> bool {
    let state = host.state.borrow();
    let page = &state.page;
    let tag = local_name_string(page, target);
    tag != "input" && tag != "textarea" && is_editable(page, target)
}

fn append_text_in_target(host: &mut WaveWindHost, target: NodeId, text: &str) -> bool {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    if !is_editable(page, target) {
        return false;
    }
    let current = page.text_content(target);
    page.set_text_content(target, &format!("{current}{text}"));
    true
}

fn insert_text_in_contenteditable(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    text: &str,
) -> bool {
    let selection = crate::web_apis::get_selection(vm, host);
    let count = js_prop(vm, host, selection, "rangeCount")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if count <= 0.0 {
        return append_text_in_target(host, target, text);
    }
    let Some(range) = call_js_method(vm, host, selection, "getRangeAt", &[Value::from_i32(0)])
    else {
        return append_text_in_target(host, target, text);
    };
    let inside = js_prop(vm, host, range, "commonAncestorContainer")
        .and_then(|v| crate::state::WaveWindState::unwrap_node(vm, v))
        .is_some_and(|node| with_state(|s| node == target || s.page.contains(target, node)));
    if !inside {
        return append_text_in_target(host, target, text);
    }
    let _ = call_js_method(vm, host, range, "deleteContents", &[]);
    let text_node = with_state_mut(|s| s.page.create_text_node(text));
    let node_val = {
        let mut state = host.state.borrow_mut();
        state.wrap_node(vm, text_node)
    };
    call_js_method(vm, host, range, "insertNode", &[node_val]).is_some()
}

fn dispatch_text_input_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &str,
) -> bool {
    ensure_inline_handlers_for_event(vm, host, target, "textInput");
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event = crate::web_apis::create_event_obj(vm, host, "TextEvent", "textInput", true, true);
    set_event_str(vm, host, event, "data", data);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

fn insert_text_at_target(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId, text: &str) -> bool {
    let changed = if contenteditable_target(host, target) {
        insert_text_in_contenteditable(vm, host, target, text)
    } else {
        insert_text_in_target(host, target, text)
    };
    if changed {
        dispatch_input_event(vm, host, target, text, "insertText");
    }
    changed
}

fn normalize_insert_text(tag: &str, text: &str) -> String {
    if tag == "textarea" {
        return text.replace("\r\n", "\n").replace('\r', "\n");
    }
    text.chars()
        .filter(|&ch| ch != '\r' && ch != '\n')
        .collect()
}

fn insert_text_in_target(host: &mut WaveWindHost, target: NodeId, text: &str) -> bool {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    if !is_editable(page, target) {
        return false;
    }
    let tag = local_name_string(page, target);
    if tag != "input" && tag != "textarea" {
        let current = page.text_content(target);
        page.set_text_content(target, &format!("{current}{text}"));
        return true;
    }
    let text = normalize_insert_text(&tag, text);
    let Some(mut control) = read_text_control(page, target) else {
        return false;
    };
    let start = control.anchor.min(control.caret);
    let end = control.anchor.max(control.caret);
    let inserted: Vec<u16> = text.encode_utf16().collect();
    if start == end && inserted.is_empty() {
        return false;
    }
    let inserted_len = inserted.len();
    control.units.splice(start..end, inserted);
    let next = String::from_utf16_lossy(&control.units);
    page.set_input_value(target, &next);
    let caret = start + inserted_len;
    page.doc.set_text_input_selection(target, caret, caret);
    true
}

enum CaretMove {
    Left,
    Right,
    Home,
    End,
}

fn caret_destination(
    control: &TextControlState,
    movement: CaretMove,
    multiline: bool,
    extend: bool,
) -> (usize, usize) {
    let len = control.units.len();
    let (anchor, caret) = (control.anchor, control.caret);
    match movement {
        CaretMove::Left if extend => (anchor, caret.saturating_sub(1)),
        CaretMove::Left => {
            let next = if anchor != caret {
                anchor.min(caret)
            } else {
                caret.saturating_sub(1)
            };
            (next, next)
        }
        CaretMove::Right if extend => (anchor, (caret + 1).min(len)),
        CaretMove::Right => {
            let next = if anchor != caret {
                anchor.max(caret)
            } else {
                (caret + 1).min(len)
            };
            (next, next)
        }
        CaretMove::Home => {
            let target = if multiline {
                line_boundary(&control.units, caret, false)
            } else {
                0
            };
            if extend {
                (anchor, target)
            } else {
                (target, target)
            }
        }
        CaretMove::End => {
            let target = if multiline {
                line_boundary(&control.units, caret, true)
            } else {
                len
            };
            if extend {
                (anchor, target)
            } else {
                (target, target)
            }
        }
    }
}

fn move_text_caret(
    host: &mut WaveWindHost,
    target: NodeId,
    movement: CaretMove,
    extend: bool,
) -> bool {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    let tag = local_name_string(page, target);
    if tag != "input" && tag != "textarea" {
        return false;
    }
    let Some(control) = read_text_control(page, target) else {
        return false;
    };
    let (anchor, caret) = caret_destination(&control, movement, tag == "textarea", extend);
    page.doc.set_text_input_selection(target, anchor, caret)
}

fn select_all_text_control(host: &mut WaveWindHost, target: NodeId) -> bool {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    let tag = local_name_string(page, target);
    if tag != "input" && tag != "textarea" {
        return false;
    }
    let Some(control) = read_text_control(page, target) else {
        return false;
    };
    let len = control.units.len();
    page.doc.set_text_input_selection(target, 0, len)
}

fn delete_text_at_target(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    backward: bool,
) -> bool {
    let changed = delete_text_in_target(host, target, backward);
    if changed {
        let input_type = if backward {
            "deleteContentBackward"
        } else {
            "deleteContentForward"
        };
        dispatch_input_event(vm, host, target, "", input_type);
    }
    changed
}

fn delete_text_in_target(host: &mut WaveWindHost, target: NodeId, backward: bool) -> bool {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    if !is_editable(page, target) {
        return false;
    }
    let tag = local_name_string(page, target);
    if tag == "input" || tag == "textarea" {
        return delete_in_text_control(page, target, backward);
    }
    if !backward {
        return false;
    }
    let current = page.text_content(target);
    let mut chars: Vec<char> = current.chars().collect();
    if chars.pop().is_none() {
        return false;
    }
    let next: String = chars.into_iter().collect();
    page.set_text_content(target, &next);
    true
}

fn delete_in_text_control(page: &mut WavePage, target: NodeId, backward: bool) -> bool {
    let Some(mut control) = read_text_control(page, target) else {
        return false;
    };
    let len = control.units.len();
    let start = control.anchor.min(control.caret);
    let end = control.anchor.max(control.caret);
    let caret = if start < end {
        control.units.drain(start..end);
        start
    } else if backward {
        if start == 0 {
            return false;
        }
        control.units.remove(start - 1);
        start - 1
    } else {
        if start >= len {
            return false;
        }
        control.units.remove(start);
        start
    };
    let next = String::from_utf16_lossy(&control.units);
    page.set_input_value(target, &next);
    page.doc.set_text_input_selection(target, caret, caret);
    true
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

fn activate_click_default(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId) -> NavOutcome {
    if let Some(outcome) = activate_submit_click(vm, host, target) {
        return outcome;
    }
    activate_anchor_click(vm, host, target).unwrap_or_default()
}

fn checkable_click_state(host: &WaveWindHost, target: NodeId) -> Option<(bool, bool)> {
    let state = host.state.borrow();
    let page = &state.page;
    let input_type = input_type_of(page, target);
    let is_checkbox = input_type == "checkbox";
    let is_radio = input_type == "radio";
    if (!is_checkbox && !is_radio) || is_disabled(page, target) {
        return None;
    }
    Some((is_checkbox, page.input_checked(target)))
}

fn is_disabled(page: &WavePage, node: NodeId) -> bool {
    page.has_attribute(node, &LocalName::from("disabled"))
}

fn is_interactive_control(page: &WavePage, node: NodeId) -> bool {
    matches!(
        local_name_string(page, node).as_str(),
        "input"
            | "button"
            | "select"
            | "textarea"
            | "a"
            | "option"
            | "meter"
            | "output"
            | "progress"
    )
}

fn is_labelable_control(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    match local_name_string(page, node).as_str() {
        "input" => input_type_of(page, node) != "hidden",
        "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
        _ => false,
    }
}

fn label_control(page: &WavePage, label: NodeId) -> Option<NodeId> {
    if let Some((_, id)) = page.get_attribute(label, &LocalName::from("for")) {
        let id = id.trim();
        if !id.is_empty() {
            return page
                .get_element_by_id(id)
                .filter(|&node| is_labelable_control(page, node));
        }
    }
    for tag in [
        "input", "button", "select", "textarea", "meter", "output", "progress",
    ] {
        if let Some(control) = page
            .get_elements_by_tag_name(label, tag)
            .into_iter()
            .find(|&node| is_labelable_control(page, node))
        {
            return Some(control);
        }
    }
    None
}

fn label_ancestor(page: &WavePage, target: NodeId) -> Option<NodeId> {
    let mut current = Some(target);
    while let Some(node) = current {
        if page.node_type(node) == 1 && local_name_string(page, node) == "label" {
            return Some(node);
        }
        current = page.parent_node(node);
    }
    None
}

fn label_activation_target(page: &WavePage, target: NodeId) -> Option<NodeId> {
    if is_interactive_control(page, target) {
        return None;
    }
    let control = label_control(page, label_ancestor(page, target)?)?;
    (!is_disabled(page, control)).then_some(control)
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

fn collect_form_entries(page: &WavePage, form: NodeId) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for tag in ["input", "textarea", "select"] {
        let nodes = page.get_elements_by_tag_name(form, tag);
        for node in nodes {
            if page.has_attribute(node, &LocalName::from("disabled")) {
                continue;
            }
            let Some(name) = attr_text(page, node, "name") else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            if let Some(value) = field_value(page, node, tag) {
                entries.push((name, value));
            }
        }
    }
    entries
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
    let query = encode_urlencoded(&entries);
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

fn find_anchor(page: &WavePage, target: NodeId) -> Option<NodeId> {
    let mut current = Some(target);
    while let Some(node) = current {
        if page.node_type(node) == 1
            && local_name_string(page, node) == "a"
            && page.has_attribute(node, &LocalName::from("href"))
        {
            return Some(node);
        }
        current = page.parent_node(node);
    }
    None
}

fn link_referrer_policy(page: &WavePage, anchor: NodeId) -> Option<String> {
    let rel = attr_text(page, anchor, "rel")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if rel
        .split_ascii_whitespace()
        .any(|token| token == "noreferrer")
    {
        return Some("no-referrer".to_owned());
    }
    let policy = attr_text(page, anchor, "referrerpolicy")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if policy.is_empty() {
        None
    } else {
        Some(policy)
    }
}

fn set_location_hash(vm: &mut Vm, host: &mut WaveWindHost, hash: &str) {
    let location = crate::state::with_state(|s| s.location_obj);
    let Some(obj) = location else {
        return;
    };
    let atom = vm.intern("hash");
    let value = crate::strings::intern_js_str(vm, hash);
    let _ = wind::vm::set_property(vm, host, Value::from_object(obj), atom, value, false);
}

fn activate_anchor_click(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
) -> Option<NavOutcome> {
    let (anchor, href) = {
        let state = host.state.borrow();
        let anchor = find_anchor(&state.page, target)?;
        let href = attr_text(&state.page, anchor, "href")?;
        (anchor, href)
    };
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    let (old_url, resolved) = {
        let state = host.state.borrow();
        let resolved = state.resolve_url(href)?;
        (state.url.clone(), resolved)
    };
    if resolved.scheme() == "javascript" {
        return None;
    }
    let mut old_base = old_url.clone();
    old_base.set_fragment(None);
    let mut new_base = resolved.clone();
    new_base.set_fragment(None);
    if old_base == new_base {
        let hash = resolved
            .fragment()
            .map(|fragment| format!("#{fragment}"))
            .unwrap_or_default();
        set_location_hash(vm, host, &hash);
        return Some(NavOutcome {
            hash_navigate_to: Some(resolved.to_string()),
            ..Default::default()
        });
    }
    let policy = {
        let state = host.state.borrow();
        link_referrer_policy(&state.page, anchor)
    };
    Some(NavOutcome {
        navigate_to: Some(resolved.to_string()),
        navigate_referrer_policy: policy,
        ..Default::default()
    })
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

fn toggle_click_target(
    host: &mut WaveWindHost,
    target: NodeId,
    is_checkbox: bool,
    was_checked: bool,
) {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    if is_checkbox {
        page.set_input_checked(target, !was_checked);
    } else {
        page.set_input_checked(target, true);
    }
}

fn uncheck_radio_group(host: &mut WaveWindHost, target: NodeId) {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    if input_type_of(page, target) != "radio" {
        return;
    }
    let name = page
        .get_attribute(target, &LocalName::from("name"))
        .map(|(_, value)| value.to_owned());
    if let Some(name) = name
        && !name.is_empty()
    {
        uncheck_other_radios(page, target, &name);
    }
}

fn uncheck_other_radios(page: &mut WavePage, target: NodeId, name: &str) {
    let root = page.get_root_node(target);
    for other in page.get_elements_by_tag_name(root, "input") {
        if other != target && radio_matches(page, other, name) {
            page.set_input_checked(other, false);
        }
    }
}

fn radio_matches(page: &WavePage, node: NodeId, name: &str) -> bool {
    let other_name = page
        .get_attribute(node, &LocalName::from("name"))
        .map(|(_, value)| value.to_owned());
    let other_type = page
        .get_attribute(node, &LocalName::from("type"))
        .map(|(_, value)| value.to_owned());
    other_name.as_deref() == Some(name)
        && other_type.is_some_and(|value| value.eq_ignore_ascii_case("radio"))
        && page.input_checked(node)
}

fn mouse_button_index(button: &str) -> i32 {
    match button {
        "left" => 0,
        "middle" => 1,
        "right" => 2,
        "back" => 3,
        "forward" => 4,
        "none" | "" => 0,
        other => other.parse::<i32>().unwrap_or(0),
    }
}

fn resolve_mouse_buttons(event_type: &str, button: i32, params: &Json) -> i32 {
    if let Some(value) = opt_i64(params, "buttons") {
        return value as i32;
    }
    if event_type != "mousePressed" {
        return 0;
    }
    match button {
        0 => 1,
        1 => 4,
        2 => 2,
        other => 1i32 << other.clamp(0, 30),
    }
}

fn resolve_mouse_target(engine: &mut crate::WaveWindEngine, x: f64, y: f64) -> (NodeId, f64, f64) {
    let mut state = engine.state.borrow_mut();
    let scroll_x = state.scroll_x as f32;
    let scroll_y = state.scroll_y as f32;
    let page = &mut state.page;
    page.layout.set_page_scroll(scroll_x, scroll_y);
    let target = hit_test_node(page, x, y);
    let rect = super::dom::client_rect_for_node(page, target);
    let offset_x = x - f64::from(rect.x);
    let offset_y = y - f64::from(rect.y);
    (target, offset_x, offset_y)
}

fn dispatch_focus_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    node: NodeId,
    event_type: &str,
    bubbles: bool,
    related: Option<NodeId>,
) {
    ensure_inline_handlers_for_event(vm, host, node, event_type);
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, node));
    let event =
        crate::web_apis::create_event_obj(vm, host, "FocusEvent", event_type, bubbles, false);
    let related_val = match related {
        Some(other) => crate::state::with_state_mut(|state| state.wrap_node(vm, other)),
        None => Value::NULL,
    };
    set_event_prop(vm, host, event, "relatedTarget", related_val);
    let _ =
        crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(node), target_val, event);
}

fn focus_element(vm: &mut Vm, host: &mut WaveWindHost, target: NodeId) -> bool {
    let (old, focusable) = {
        let state = host.state.borrow();
        let page = &state.page;
        (page.doc.get_focussed_node_id(), is_focusable(page, target))
    };
    if !focusable || old == Some(target) {
        return false;
    }
    if let Some(old) = old {
        dispatch_focus_event(vm, host, old, "blur", false, Some(target));
        dispatch_focus_event(vm, host, old, "focusout", true, Some(target));
    }
    let changed = {
        let mut state = host.state.borrow_mut();
        state.page.doc.set_focus_to(target)
    };
    if changed {
        dispatch_focus_event(vm, host, target, "focus", false, old);
        dispatch_focus_event(vm, host, target, "focusin", true, old);
    }
    changed
}

fn tabbable_nodes(page: &WavePage) -> Vec<NodeId> {
    let root = page.document_root();
    let nodes = page.get_elements_by_tag_name(root, "*");
    let mut entries = Vec::new();
    for (index, node) in nodes.into_iter().enumerate() {
        if !is_focusable(page, node) {
            continue;
        }
        let tabindex = parse_tabindex(page, node).unwrap_or(0);
        if tabindex < 0 {
            continue;
        }
        entries.push((tabindex, index, node));
    }
    entries.sort_by_key(|&(tabindex, index, _)| {
        let group = if tabindex > 0 { 0 } else { 1 };
        (group, if tabindex > 0 { tabindex } else { 0 }, index)
    });
    entries.into_iter().map(|(_, _, node)| node).collect()
}

fn traverse_focus(vm: &mut Vm, host: &mut WaveWindHost, backward: bool) -> bool {
    let (list, current) = {
        let state = host.state.borrow();
        let page = &state.page;
        (tabbable_nodes(page), page.doc.get_focussed_node_id())
    };
    if list.is_empty() {
        return false;
    }
    let position = current.and_then(|node| list.iter().position(|&candidate| candidate == node));
    let next_index = match (position, backward) {
        (Some(index), true) => (index + list.len() - 1) % list.len(),
        (Some(index), false) => (index + 1) % list.len(),
        (None, true) => list.len() - 1,
        (None, false) => 0,
    };
    focus_element(vm, host, list[next_index])
}

fn select_all_on_triple_click(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    click_count: i32,
) {
    if click_count < 3 {
        return;
    }
    let (tag, input_type) = {
        let state = host.state.borrow();
        let page = &state.page;
        (local_name_string(page, target), input_type_of(page, target))
    };
    if tag == "textarea" || (tag == "input" && is_text_input_type(&input_type)) {
        let mut state = host.state.borrow_mut();
        let page = &mut state.page;
        let len = utf16_len(&page.input_value(target));
        page.doc.set_text_input_selection(target, 0, len);
        return;
    }
    let has_text = {
        let state = host.state.borrow();
        !state.page.text_content(target).trim().is_empty()
    };
    if !has_text {
        return;
    }
    let selection = crate::web_apis::get_selection(vm, host);
    let atom = vm.intern("selectAllChildren");
    let Ok(func) = wind::vm::get_property(vm, host, selection, atom) else {
        return;
    };
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let _ = vm.call_value(func, selection, &[target_val], host);
}

fn click_target(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &MouseEventData,
) -> NavOutcome {
    let click_data = MouseEventData {
        buttons: 0,
        ..*data
    };
    let checkable = checkable_click_state(host, target);
    if let Some((is_checkbox, was_checked)) = checkable {
        toggle_click_target(host, target, is_checkbox, was_checked);
    }
    let not_canceled = dispatch_mouse_event_on(vm, host, target, "click", &click_data);
    if !not_canceled {
        if let Some((_, was_checked)) = checkable {
            let mut state = host.state.borrow_mut();
            state.page.set_input_checked(target, was_checked);
        }
        return NavOutcome {
            default_prevented: true,
            ..Default::default()
        };
    }
    if let Some((is_checkbox, _)) = checkable {
        if !is_checkbox {
            uncheck_radio_group(host, target);
        }
        let _ = dispatch_simple_event(vm, host, target, "input", true, false);
        let _ = dispatch_simple_event(vm, host, target, "change", true, false);
        return NavOutcome::default();
    }
    select_all_on_triple_click(vm, host, target, data.click_count);
    let control = {
        let state = host.state.borrow();
        label_activation_target(&state.page, target)
    };
    if let Some(control) = control {
        return click_target(vm, host, control, data);
    }
    activate_click_default(vm, host, target)
}

fn dispatch_wheel(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &MouseEventData,
    params: &Json,
) -> NavOutcome {
    ensure_inline_handlers_for_event(vm, host, target, "wheel");
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event = crate::web_apis::create_event_obj(vm, host, "WheelEvent", "wheel", true, true);
    set_event_num(vm, host, event, "clientX", data.x);
    set_event_num(vm, host, event, "clientY", data.y);
    set_event_num(vm, host, event, "pageX", data.x);
    set_event_num(vm, host, event, "pageY", data.y);
    set_event_int(vm, host, event, "button", data.button);
    set_event_int(vm, host, event, "buttons", data.buttons);
    set_event_int(vm, host, event, "detail", data.click_count);
    set_modifier_keys(vm, host, event, data.modifiers);
    let delta_x = opt_f64(params, "deltaX").unwrap_or(0.0);
    let delta_y = opt_f64(params, "deltaY").unwrap_or(0.0);
    let delta_z = opt_f64(params, "deltaZ").unwrap_or(0.0);
    let delta_mode = opt_i64(params, "deltaMode").unwrap_or(0) as i32;
    set_event_num(vm, host, event, "deltaX", delta_x);
    set_event_num(vm, host, event, "deltaY", delta_y);
    set_event_num(vm, host, event, "deltaZ", delta_z);
    set_event_int(vm, host, event, "deltaMode", delta_mode);
    let not_canceled = crate::dom_bindings::dispatch_event_on(
        vm,
        host,
        TargetKey::Node(target),
        target_val,
        event,
    )
    .unwrap_or(true);
    if !not_canceled {
        return NavOutcome {
            default_prevented: true,
            ..Default::default()
        };
    }
    let scale = if delta_mode == 1 { 16.0 } else { 1.0 };
    let dx = delta_x * scale;
    let dy = delta_y * scale;
    let mut state = host.state.borrow_mut();
    let x = (state.scroll_x + dx).max(0.0);
    let y = (state.scroll_y + dy).max(0.0);
    state.scroll_x = x;
    state.scroll_y = y;
    state.page.layout.set_page_scroll(x as f32, y as f32);
    state.page.mark_mutated();
    NavOutcome::default()
}

fn dispatch_mouse_action(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &MouseEventData,
    event_type: &str,
    suppress_click: bool,
) -> Result<NavOutcome, CdpError> {
    let mut outcome = NavOutcome::default();
    match event_type {
        "mousePressed" => {
            let _ = dispatch_pointer_event_on(vm, host, target, "pointerdown", data);
            let _ = dispatch_mouse_event_on(vm, host, target, "mousedown", data);
        }
        "mouseReleased" => {
            let _ = dispatch_pointer_event_on(vm, host, target, "pointerup", data);
            let _ = dispatch_mouse_event_on(vm, host, target, "mouseup", data);
            if !suppress_click && data.button == 0 {
                outcome = click_target(vm, host, target, data);
            }
        }
        "mouseMoved" => {
            let _ = dispatch_pointer_event_on(vm, host, target, "pointermove", data);
            let _ = dispatch_mouse_event_on(vm, host, target, "mousemove", data);
        }
        "click" => {
            outcome = click_target(vm, host, target, data);
        }
        "dblclick" | "auxclick" | "contextmenu" => {
            let not_canceled = dispatch_mouse_event_on(vm, host, target, event_type, data);
            outcome.default_prevented = !not_canceled;
        }
        other => {
            return Err(CdpError::new(
                -32602,
                format!("Unsupported mouse event type: {other}"),
            ));
        }
    }
    Ok(outcome)
}

fn update_hover_target(
    engine: &mut crate::WaveWindEngine,
    event_type: &str,
    target: NodeId,
) -> Option<Option<NodeId>> {
    if event_type != "mouseMoved" {
        return None;
    }
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let old = page.doc.get_hover_node_id();
    if old == Some(target) {
        return None;
    }
    let style_changed = page.doc.set_hover_node(Some(target));
    page.layout_dirty |= style_changed;
    page.mark_mutated();
    Some(old)
}

fn dispatch_hover_events(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    old: Option<NodeId>,
    target: NodeId,
    data: &MouseEventData,
) {
    if let Some(old) = old
        && crate::state::with_state(|state| state.page.doc.links(old).is_some())
    {
        let _ = dispatch_mouse_event_custom(vm, host, old, "mouseout", data, true, true);
        let _ = dispatch_mouse_event_custom(vm, host, old, "mouseleave", data, false, false);
    }
    let _ = dispatch_mouse_event_custom(vm, host, target, "mouseover", data, true, true);
    let _ = dispatch_mouse_event_custom(vm, host, target, "mouseenter", data, false, false);
}

pub(super) fn cdp_input_dispatch_mouse_event(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let event_type = require_str(params, "type")?;
    let x = opt_f64(params, "x")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: x"))?;
    let y = opt_f64(params, "y")
        .ok_or_else(|| CdpError::new(-32602, "Missing or invalid parameter: y"))?;
    let button = mouse_button_index(opt_str(params, "button").unwrap_or("left"));
    let click_count = opt_i64(params, "clickCount").unwrap_or(1) as i32;
    let modifiers = opt_i64(params, "modifiers").unwrap_or(0) as i32;
    let buttons = resolve_mouse_buttons(event_type, button, params);
    let suppress_click = opt_bool(params, "suppressClick").unwrap_or(false);
    let (target, offset_x, offset_y) = resolve_mouse_target(engine, x, y);
    let hover_transition = update_hover_target(engine, event_type, target);
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let data = MouseEventData {
        x,
        y,
        offset_x,
        offset_y,
        button,
        buttons,
        click_count,
        modifiers,
    };
    if let Some(old) = hover_transition {
        dispatch_hover_events(&mut engine.realm.vm, &mut host, old, target, &data);
    }
    if event_type == "mousePressed" {
        let _ = focus_element(&mut engine.realm.vm, &mut host, target);
    }
    let vm = &mut engine.realm.vm;
    let outcome = if event_type == "mouseWheel" {
        dispatch_wheel(vm, &mut host, target, &data, params)
    } else {
        dispatch_mouse_action(vm, &mut host, target, &data, event_type, suppress_click)?
    };
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    Ok(outcome.to_json())
}

fn is_textarea_target(host: &WaveWindHost, target: NodeId) -> bool {
    let state = host.state.borrow();
    local_name_string(&state.page, target) == "textarea"
}

fn is_button_target(host: &WaveWindHost, target: NodeId) -> bool {
    let state = host.state.borrow();
    let page = &state.page;
    local_name_string(page, target) == "button" && !is_disabled(page, target)
}

fn activate_button_click(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    modifiers: i32,
) -> bool {
    if !is_button_target(host, target) {
        return false;
    }
    let data = MouseEventData {
        x: 0.0,
        y: 0.0,
        offset_x: 0.0,
        offset_y: 0.0,
        button: 0,
        buttons: 0,
        click_count: 1,
        modifiers,
    };
    let _ = click_target(vm, host, target, &data);
    true
}

fn type_character(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &KeyboardEventData<'_>,
    text: &str,
) -> bool {
    let char_code = text.chars().next().map(|ch| ch as i32).unwrap_or(0);
    let press = KeyboardEventData {
        text: Some(text),
        char_code,
        ..*data
    };
    if !dispatch_keyboard_event_on(vm, host, target, "keypress", &press) {
        return false;
    }
    if !dispatch_text_input_event(vm, host, target, text) {
        return false;
    }
    insert_text_at_target(vm, host, target, text)
}

fn handle_enter_key(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &KeyboardEventData<'_>,
) -> NavOutcome {
    let textarea = is_textarea_target(host, target);
    let text = data.text.filter(|text| !text.is_empty()).unwrap_or("\r");
    let press = KeyboardEventData {
        text: Some(text),
        char_code: text.chars().next().map(|ch| ch as i32).unwrap_or(13),
        ..*data
    };
    if !dispatch_keyboard_event_on(vm, host, target, "keypress", &press) {
        return NavOutcome::default();
    }
    if textarea {
        if dispatch_text_input_event(vm, host, target, text) {
            let _ = insert_text_at_target(vm, host, target, text);
        }
        return NavOutcome::default();
    }
    if is_text_input_target(host, target) {
        return submit_form_on_enter(vm, host, target);
    }
    NavOutcome::default()
}

fn dispatch_key_down_default(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &KeyboardEventData<'_>,
) -> NavOutcome {
    let key = data.key;
    let code = data.code;
    let shift = data.modifiers & 8 != 0;
    if key == "Tab" || code == "Tab" {
        let _ = traverse_focus(vm, host, shift);
        return NavOutcome::default();
    }
    if key == "Backspace" || code == "Backspace" {
        let _ = delete_text_at_target(vm, host, target, true);
        return NavOutcome::default();
    }
    if key == "Delete" || code == "Delete" {
        let _ = delete_text_at_target(vm, host, target, false);
        return NavOutcome::default();
    }
    let movement = match (key, code) {
        ("ArrowLeft", _) | (_, "ArrowLeft") => Some(CaretMove::Left),
        ("ArrowRight", _) | (_, "ArrowRight") => Some(CaretMove::Right),
        ("Home", _) | (_, "Home") => Some(CaretMove::Home),
        ("End", _) | (_, "End") => Some(CaretMove::End),
        _ => None,
    };
    if let Some(movement) = movement {
        let _ = move_text_caret(host, target, movement, shift);
        return NavOutcome::default();
    }
    let select_all =
        (data.modifiers & (2 | 4)) != 0 && (key.eq_ignore_ascii_case("a") || code == "KeyA");
    if select_all {
        let _ = select_all_text_control(host, target);
        return NavOutcome::default();
    }
    let is_enter = key == "Enter" || code == "Enter" || key == "\n" || key == "\r";
    if is_enter {
        if activate_button_click(vm, host, target, data.modifiers) {
            return NavOutcome::default();
        }
        return handle_enter_key(vm, host, target, data);
    }
    if (key == " " || code == "Space") && activate_button_click(vm, host, target, data.modifiers) {
        return NavOutcome::default();
    }
    let text = data.text.unwrap_or("");
    if text.is_empty() {
        return NavOutcome::default();
    }
    let _ = type_character(vm, host, target, data, text);
    NavOutcome::default()
}

fn dispatch_char_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &KeyboardEventData<'_>,
) {
    let text = data.text.unwrap_or("");
    let effective_text = if text.is_empty() { data.key } else { text };
    if effective_text.is_empty() {
        return;
    }
    let is_line_break = effective_text == "\r" || effective_text == "\n";
    if is_line_break && is_text_input_target(host, target) {
        return;
    }
    let _ = type_character(vm, host, target, data, effective_text);
}

pub(super) fn cdp_input_dispatch_key_event(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let event_type = require_str(params, "type")?;
    let key = opt_str(params, "key").unwrap_or("");
    let code = opt_str(params, "code").unwrap_or("");
    let text = opt_str(params, "text")
        .or_else(|| opt_str(params, "unmodifiedText"))
        .unwrap_or("");
    let modifiers = opt_i64(params, "modifiers").unwrap_or(0) as i32;
    let requested_location = opt_i64(params, "location").unwrap_or(0) as i32;
    let location = keyboard_location(code, requested_location);
    let key_code = opt_i64(params, "windowsVirtualKeyCode")
        .or_else(|| opt_i64(params, "nativeVirtualKeyCode"))
        .map(|value| value as i32)
        .unwrap_or_else(|| key.chars().next().map(|ch| ch as i32).unwrap_or(0));
    let char_code = text.chars().next().map(|ch| ch as i32).unwrap_or(0);
    let identity = key_identity(code, key);
    let repeat = if matches!(event_type, "keyDown" | "rawKeyDown") {
        note_key_down(&identity)
    } else {
        false
    };
    let target = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        page.active_element()
            .or_else(|| page.body_element())
            .or_else(|| page.document_element())
            .unwrap_or_else(|| page.document_root())
    };
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    let data = KeyboardEventData {
        key,
        code,
        text: Some(text),
        key_code,
        char_code,
        modifiers,
        location,
        repeat,
    };
    let mut outcome = NavOutcome::default();
    match event_type {
        "keyDown" | "rawKeyDown" => {
            let down = KeyboardEventData {
                char_code: 0,
                ..data
            };
            let not_canceled = dispatch_keyboard_event_on(vm, &mut host, target, "keydown", &down);
            if not_canceled {
                outcome = dispatch_key_down_default(vm, &mut host, target, &data);
            } else {
                outcome.default_prevented = true;
            }
        }
        "char" => dispatch_char_event(vm, &mut host, target, &data),
        "keyUp" => {
            note_key_up(&identity);
            let up = KeyboardEventData {
                text: None,
                char_code: 0,
                repeat: false,
                ..data
            };
            let _ = dispatch_keyboard_event_on(vm, &mut host, target, "keyup", &up);
        }
        other => {
            return Err(CdpError::new(
                -32602,
                format!("Unsupported key event type: {other}"),
            ));
        }
    }
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    Ok(outcome.to_json())
}

pub(super) fn input_insert_text(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let text = require_str(params, "text")?;
    let target = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        page.active_element()
            .or_else(|| page.body_element())
            .or_else(|| page.document_element())
            .unwrap_or_else(|| page.document_root())
    };
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    let _ = insert_text_at_target(vm, &mut host, target, text);
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    Ok(json_obj(Vec::new()))
}
