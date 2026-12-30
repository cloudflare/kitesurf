// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Caret movement and text editing for inputs, textareas and contenteditable.

use wave_dom::NodeId;
use wave_dom::element::FormControlState;
use wind::value::Value;
use wind::vm::Vm;

use crate::dom_bindings::{byte_to_utf16, set_text_input_selection_utf16};
use crate::state::{WaveWindHost, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::super::dom::local_name_string;
use super::focus::is_editable;
use super::keyboard::dispatch_input_event;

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
        anchor: byte_to_utf16(value, selection.0).min(len),
        caret: byte_to_utf16(value, selection.1).min(len),
    })
}

pub(super) fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn is_high(unit: u16) -> bool {
    unit & 0xFC00 == 0xD800
}

fn is_low(unit: u16) -> bool {
    unit & 0xFC00 == 0xDC00
}

fn step_forward(units: &[u16], at: usize) -> usize {
    if at >= units.len() {
        return at;
    }
    if is_high(units[at]) && at + 1 < units.len() && is_low(units[at + 1]) {
        at + 2
    } else {
        at + 1
    }
}

fn step_back(units: &[u16], at: usize) -> usize {
    if at == 0 {
        return 0;
    }
    if at >= 2 && is_low(units[at - 1]) && is_high(units[at - 2]) {
        at - 2
    } else {
        at - 1
    }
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

pub(super) fn js_prop(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    obj: Value,
    name: &str,
) -> Option<Value> {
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

pub(super) fn insert_text_at_target(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    text: &str,
) -> bool {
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
    set_text_input_selection_utf16(page, target, caret, caret);
    true
}

pub(super) enum CaretMove {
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
        CaretMove::Left if extend => (anchor, step_back(&control.units, caret)),
        CaretMove::Left => {
            let next = if anchor != caret {
                anchor.min(caret)
            } else {
                step_back(&control.units, caret)
            };
            (next, next)
        }
        CaretMove::Right if extend => (anchor, step_forward(&control.units, caret)),
        CaretMove::Right => {
            let next = if anchor != caret {
                anchor.max(caret)
            } else {
                step_forward(&control.units, caret)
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

pub(super) fn move_text_caret(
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
    set_text_input_selection_utf16(page, target, anchor, caret)
}

pub(super) fn select_all_text_control(host: &mut WaveWindHost, target: NodeId) -> bool {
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
    set_text_input_selection_utf16(page, target, 0, len)
}

pub(super) fn delete_text_at_target(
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
        let step = if start >= 2
            && is_low(control.units[start - 1])
            && is_high(control.units[start - 2])
        {
            2
        } else {
            1
        };
        control.units.drain(start - step..start);
        start - step
    } else {
        if start >= len {
            return false;
        }
        let step =
            if start + 1 < len && is_high(control.units[start]) && is_low(control.units[start + 1])
            {
                2
            } else {
                1
            };
        control.units.drain(start..start + step);
        start
    };
    let next = String::from_utf16_lossy(&control.units);
    page.set_input_value(target, &next);
    set_text_input_selection_utf16(page, target, caret, caret);
    true
}
