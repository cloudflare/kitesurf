// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Keyboard event dispatch and default text editing actions.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use wave_dom::NodeId;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{StateGuard, WaveWindHost};
use crate::traits::WaveDocument;

use super::super::dispatch::{opt_i64, opt_str, require_str};
use super::super::dom::local_name_string;
use super::super::json::{CdpError, CdpResult, Json, json_obj};
use super::caret::{
    CaretMove, delete_text_at_target, insert_text_at_target, js_prop, move_text_caret,
    select_all_text_control,
};
use super::focus::traverse_focus;
use super::mouse::click_target;
use super::{
    KeyboardEventData, MouseEventData, NavOutcome, ensure_inline_handlers_for_event, is_disabled,
    is_text_input_target, set_event_bool, set_event_int, set_event_str, set_modifier_keys,
    submit_form_on_enter,
};

thread_local! {
    static PRESSED_KEYS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static CANCELED_KEY_DOWNS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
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

fn note_key_down_canceled(identity: &str, canceled: bool) {
    if identity.is_empty() {
        return;
    }
    CANCELED_KEY_DOWNS.with(|canceled_keys| {
        let mut canceled_keys = canceled_keys.borrow_mut();
        if canceled {
            canceled_keys.insert(identity.to_owned());
        } else {
            canceled_keys.remove(identity);
        }
    });
}

fn key_down_is_canceled(identity: &str) -> bool {
    if identity.is_empty() {
        return false;
    }
    CANCELED_KEY_DOWNS.with(|canceled_keys| canceled_keys.borrow().contains(identity))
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
    set_event_bool(vm, host, event, "composed", true);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
}

pub(super) fn dispatch_input_event(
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

fn dispatch_before_input_event(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &str,
    input_type: &str,
) -> bool {
    ensure_inline_handlers_for_event(vm, host, target, "beforeinput");
    let target_val = crate::state::with_state_mut(|state| state.wrap_node(vm, target));
    let event =
        crate::web_apis::create_event_obj(vm, host, "InputEvent", "beforeinput", true, true);
    set_event_bool(vm, host, event, "composed", true);
    set_event_str(vm, host, event, "data", data);
    set_event_str(vm, host, event, "inputType", input_type);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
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
    set_event_bool(vm, host, event, "composed", true);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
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
    if !dispatch_before_input_event(vm, host, target, text, "insertText") {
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

pub(crate) fn cdp_input_dispatch_key_event(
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
        page.doc
            .get_focussed_node_id()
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
            note_key_down_canceled(&identity, !not_canceled);
            if not_canceled {
                outcome = dispatch_key_down_default(vm, &mut host, target, &data);
            } else {
                outcome.default_prevented = true;
            }
        }
        "char" => {
            if !key_down_is_canceled(&identity) {
                dispatch_char_event(vm, &mut host, target, &data);
            }
        }
        "keyUp" => {
            note_key_up(&identity);
            note_key_down_canceled(&identity, false);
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

pub(crate) fn input_insert_text(engine: &mut crate::WaveWindEngine, params: &Json) -> CdpResult {
    let text = require_str(params, "text")?;
    let target = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        page.doc
            .get_focussed_node_id()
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
