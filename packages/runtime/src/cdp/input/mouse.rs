// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Mouse, pointer, hover and click dispatch.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use markup5ever::LocalName;
use wave_dom::NodeId;
use wave_dom::flat_tree::flat_parent;
use wave_layout::geometry::PhysicalPoint;
use wind::value::Value;
use wind::vm::Vm;

use crate::dom_bindings::set_text_input_selection_utf16;
use crate::events::TargetKey;
use crate::state::{StateGuard, TextDragSelection, WaveWindHost, WaveWindState};
use crate::traits::{WaveDocument, WaveElement, WaveGeometry, WaveNode, WavePage};

use super::super::dispatch::{opt_bool, opt_f64, opt_i64, opt_str, require_str};
use super::super::dom::{client_rect_for_node, local_name_string};
use super::super::json::{CdpError, CdpResult, Json};
use super::caret::utf16_len;
use super::focus::focus_element;
use super::{
    MouseEventData, NavOutcome, activate_submit_click, attr_text, dispatch_simple_event,
    ensure_inline_handlers_for_event, input_type_of, is_disabled, is_text_input_type,
    set_event_bool, set_event_int, set_event_num, set_event_str, set_modifier_keys,
};

thread_local! {
    static MOUSE_DOWN_TARGET: RefCell<Option<NodeId>> = const { RefCell::new(None) };
    static MOUSE_MOVE_DELTA: Cell<(f64, f64)> = const { Cell::new((0.0, 0.0)) };
}

fn set_mouse_down_target(target: Option<NodeId>) {
    MOUSE_DOWN_TARGET.with(|slot| *slot.borrow_mut() = target);
}

fn set_mouse_move_delta(dx: f64, dy: f64) {
    MOUSE_MOVE_DELTA.with(|slot| slot.set((dx, dy)));
}

fn mouse_event_movement(event_type: &str) -> (f64, f64) {
    if matches!(event_type, "mousemove" | "pointermove") {
        MOUSE_MOVE_DELTA.with(|slot| slot.get())
    } else {
        (0.0, 0.0)
    }
}

fn take_mouse_down_target() -> Option<NodeId> {
    MOUSE_DOWN_TARGET.with(|slot| slot.borrow_mut().take())
}

fn tree_root(page: &WavePage, node: NodeId) -> NodeId {
    let mut cur = node;
    while let Some(parent) = page.parent_node(cur) {
        if page.node_type(parent) == 11 {
            return parent;
        }
        cur = parent;
    }
    cur
}

fn labelable_control(page: &WavePage, node: NodeId) -> bool {
    if page.node_type(node) != 1 {
        return false;
    }
    match local_name_string(page, node).as_str() {
        "input" => input_type_of(page, node) != "hidden",
        "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
        _ => false,
    }
}

fn label_control_for(page: &WavePage, label: NodeId) -> Option<NodeId> {
    if let Some((_, raw_for)) = page.get_attribute(label, &LocalName::from("for")) {
        let id = raw_for.trim();
        if id.is_empty() {
            return None;
        }
        let root = tree_root(page, label);
        return page
            .get_elements_by_tag_name(root, "*")
            .into_iter()
            .find(|&node| {
                node != label
                    && page
                        .get_attribute(node, &LocalName::from("id"))
                        .is_some_and(|(_, value)| value == id)
                    && labelable_control(page, node)
            });
    }
    page.get_elements_by_tag_name(label, "*")
        .into_iter()
        .find(|&node| labelable_control(page, node))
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

fn label_activation_target(page: &WavePage, target: NodeId) -> Option<NodeId> {
    if is_interactive_control(page, target) {
        return None;
    }
    let mut label = None;
    let mut current = Some(target);
    while let Some(node) = current {
        if page.node_type(node) == 1 && local_name_string(page, node) == "label" {
            label = Some(node);
            break;
        }
        current = page.parent_node(node);
    }
    let control = label_control_for(page, label?)?;
    (!is_disabled(page, control)).then_some(control)
}

fn hit_test_node(page: &mut WavePage, x: f64, y: f64) -> NodeId {
    page.doc.flush_slot_assignments();
    page.ensure_layout();
    let hits = page.layout.hit_test_stack(PhysicalPoint {
        x: x as f32,
        y: y as f32,
    });
    for hit in hits {
        let Some(start) = hit.node_id else {
            continue;
        };
        let mut node = start;
        loop {
            if page.node_type(node) == 1 {
                let tag = local_name_string(page, node);
                if tag == "slot"
                    && let Some(parent) = flat_parent(&page.doc, node)
                {
                    node = parent;
                    continue;
                }
                if tag == "svg"
                    && page.namespace(node).is_some_and(|ns| ns.is_svg())
                    && let Some(child) =
                        super::super::dom::svg_descendant_at_point(page, node, x as f32, y as f32)
                {
                    return child;
                }
                return node;
            }
            match flat_parent(&page.doc, node).or_else(|| page.parent_node(node)) {
                Some(parent) => node = parent,
                None => break,
            }
        }
    }
    page.body_element()
        .or_else(|| page.document_element())
        .unwrap_or_else(|| page.document_root())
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
    let is_pointer = matches!(event_type, "click" | "auxclick" | "contextmenu");
    let kind = if is_pointer {
        "PointerEvent"
    } else {
        "MouseEvent"
    };
    let event = crate::web_apis::create_event_obj(vm, host, kind, event_type, bubbles, cancelable);
    let cx = data.x.floor();
    let cy = data.y.floor();
    set_event_num(vm, host, event, "clientX", cx);
    set_event_num(vm, host, event, "clientY", cy);
    set_event_num(vm, host, event, "pageX", cx);
    set_event_num(vm, host, event, "pageY", cy);
    set_event_num(vm, host, event, "screenX", cx);
    set_event_num(vm, host, event, "screenY", cy);
    set_event_num(vm, host, event, "offsetX", data.offset_x.floor());
    set_event_num(vm, host, event, "offsetY", data.offset_y.floor());
    set_event_num(vm, host, event, "x", cx);
    set_event_num(vm, host, event, "y", cy);
    let (movement_x, movement_y) = mouse_event_movement(event_type);
    set_event_num(vm, host, event, "movementX", movement_x);
    set_event_num(vm, host, event, "movementY", movement_y);
    set_event_int(vm, host, event, "button", data.button);
    set_event_int(vm, host, event, "buttons", data.buttons);
    set_event_int(vm, host, event, "detail", data.click_count);
    set_modifier_keys(vm, host, event, data.modifiers);
    if is_pointer {
        set_event_int(vm, host, event, "pointerId", 1);
        set_event_str(vm, host, event, "pointerType", "mouse");
        set_event_bool(vm, host, event, "isPrimary", true);
        let pressure = pointer_pressure("click", data.buttons);
        set_event_num(vm, host, event, "pressure", pressure);
    }
    if bubbles {
        set_event_bool(vm, host, event, "composed", true);
    }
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
    let cx = data.x.floor();
    let cy = data.y.floor();
    set_event_num(vm, host, event, "clientX", cx);
    set_event_num(vm, host, event, "clientY", cy);
    set_event_num(vm, host, event, "pageX", cx);
    set_event_num(vm, host, event, "pageY", cy);
    set_event_num(vm, host, event, "screenX", cx);
    set_event_num(vm, host, event, "screenY", cy);
    set_event_num(vm, host, event, "offsetX", data.offset_x.floor());
    set_event_num(vm, host, event, "offsetY", data.offset_y.floor());
    set_event_num(vm, host, event, "x", cx);
    set_event_num(vm, host, event, "y", cy);
    let (movement_x, movement_y) = mouse_event_movement(pointer_type);
    set_event_num(vm, host, event, "movementX", movement_x);
    set_event_num(vm, host, event, "movementY", movement_y);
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
    set_event_bool(vm, host, event, "composed", true);
    crate::dom_bindings::dispatch_event_on(vm, host, TargetKey::Node(target), target_val, event)
        .unwrap_or(true)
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
    let root = tree_root(page, target);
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

fn hit_test_target(state: &mut WaveWindState, x: f64, y: f64) -> (NodeId, f64, f64) {
    let scroll_x = state.scroll_x as f32;
    let scroll_y = state.scroll_y as f32;
    let page = &mut state.page;
    page.layout.set_page_scroll(scroll_x, scroll_y);
    let target = hit_test_node(page, x, y);
    let rect = client_rect_for_node(page, target);
    let offset_x = x - f64::from(rect.x);
    let offset_y = y - f64::from(rect.y);
    (target, offset_x, offset_y)
}

fn resolve_mouse_target(engine: &mut crate::WaveWindEngine, x: f64, y: f64) -> (NodeId, f64, f64) {
    let mut state = engine.state.borrow_mut();
    hit_test_target(&mut state, x, y)
}

fn hit_test_with_host(host: &WaveWindHost, x: f64, y: f64) -> (NodeId, f64, f64) {
    let mut state = host.state.borrow_mut();
    hit_test_target(&mut state, x, y)
}

fn node_offsets(host: &WaveWindHost, target: NodeId, x: f64, y: f64) -> (f64, f64) {
    let mut state = host.state.borrow_mut();
    let rect = client_rect_for_node(&mut state.page, target);
    (x - f64::from(rect.x), y - f64::from(rect.y))
}

fn node_connected(host: &WaveWindHost, node: NodeId) -> bool {
    host.state.borrow().page.is_connected(node)
}

fn ancestor_chain(host: &WaveWindHost, node: NodeId) -> Vec<NodeId> {
    let state = host.state.borrow();
    let page = &state.page;
    let mut chain = Vec::new();
    let mut current = Some(node);
    while let Some(node) = current {
        chain.push(node);
        current = flat_parent(&page.doc, node).or_else(|| page.parent_node(node));
    }
    chain
}

fn first_connected(host: &WaveWindHost, chain: &[NodeId]) -> Option<NodeId> {
    let state = host.state.borrow();
    chain
        .iter()
        .copied()
        .find(|&node| state.page.is_connected(node))
}

fn nearest_common_ancestor(page: &WavePage, a: NodeId, b: NodeId) -> Option<NodeId> {
    if !page.is_connected(a) || !page.is_connected(b) {
        return None;
    }
    let mut ancestors = Vec::new();
    let mut current = Some(a);
    while let Some(node) = current {
        ancestors.push(node);
        current = flat_parent(&page.doc, node).or_else(|| page.parent_node(node));
    }
    let mut current = Some(b);
    while let Some(node) = current {
        if ancestors.contains(&node) {
            return Some(node);
        }
        current = flat_parent(&page.doc, node).or_else(|| page.parent_node(node));
    }
    None
}

fn mouse_click_target(
    host: &WaveWindHost,
    down_target: Option<NodeId>,
    up_target: NodeId,
) -> NodeId {
    let Some(down) = down_target else {
        return up_target;
    };
    let state = host.state.borrow();
    nearest_common_ancestor(&state.page, down, up_target).unwrap_or(up_target)
}

fn text_control_len(page: &mut WavePage, node: NodeId) -> Option<usize> {
    let tag = local_name_string(page, node);
    let is_text =
        tag == "textarea" || (tag == "input" && is_text_input_type(&input_type_of(page, node)));
    if !is_text {
        return None;
    }
    let _ = page.doc.ensure_form_control_state(node);
    Some(utf16_len(&page.input_value(node)))
}

fn text_control_offset_at(page: &mut WavePage, node: NodeId, x: f64, y: f64) -> Option<usize> {
    let len = text_control_len(page, node)?;
    let rect = client_rect_for_node(page, node);
    let left = f64::from(rect.x);
    let top = f64::from(rect.y);
    let right = left + f64::from(rect.width);
    let bottom = top + f64::from(rect.height);
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return Some(if x < left || y < top { 0 } else { len });
    }
    if y <= top {
        return Some(0);
    }
    if y >= bottom {
        return Some(len);
    }
    let tag = local_name_string(page, node);
    let value = page.input_value(node);
    let row = if tag == "textarea" {
        ((y - top - 2.0) / 16.0).floor().max(0.0) as usize
    } else {
        0
    };
    let mut line_start = 0usize;
    let mut line_end = utf16_len(&value);
    if tag == "textarea" {
        let mut seen = 0usize;
        for (index, line) in value.split('\n').enumerate() {
            let line_len = utf16_len(line);
            if index == row {
                line_start = seen;
                line_end = seen + line_len;
                break;
            }
            seen += line_len + 1;
        }
        if row > 0 && line_start == 0 && line_end == utf16_len(&value) {
            line_start = len;
            line_end = len;
        }
    }
    if x <= left {
        return Some(line_start);
    }
    if x >= right {
        return Some(line_end);
    }
    let col = ((x - left - 2.0) / 8.0).floor().max(0.0) as usize;
    Some((line_start + col).min(line_end))
}

fn begin_text_drag(host: &mut WaveWindHost, target: NodeId, x: f64, y: f64) {
    let mut state = host.state.borrow_mut();
    let page = &mut state.page;
    let Some(offset) = text_control_offset_at(page, target, x, y) else {
        state.text_drag_selection = None;
        return;
    };
    set_text_input_selection_utf16(page, target, offset, offset);
    state.text_drag_selection = Some(TextDragSelection {
        node: target,
        anchor: offset,
    });
}

fn update_text_drag(host: &mut WaveWindHost, x: f64, y: f64) {
    let mut state = host.state.borrow_mut();
    let Some(drag) = state.text_drag_selection else {
        return;
    };
    let page = &mut state.page;
    let Some(caret) = text_control_offset_at(page, drag.node, x, y) else {
        state.text_drag_selection = None;
        return;
    };
    set_text_input_selection_utf16(page, drag.node, drag.anchor, caret);
}

fn end_text_drag(host: &mut WaveWindHost, x: f64, y: f64) {
    update_text_drag(host, x, y);
    host.state.borrow_mut().text_drag_selection = None;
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
        set_text_input_selection_utf16(page, target, 0, len);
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

pub(super) fn click_target(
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
    set_event_bool(vm, host, event, "composed", true);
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
    let changed = {
        let mut state = host.state.borrow_mut();
        state.page.ensure_layout();
        let vp = state.page.doc.viewport();
        let vw = f64::from(vp.width);
        let vh = f64::from(vp.height);
        let (max_x, max_y) = state
            .page
            .document_element()
            .and_then(|root| state.page.scroll_metrics(root))
            .map(|m| {
                (
                    (f64::from(m.scroll_width) - vw).max(0.0),
                    (f64::from(m.scroll_height) - vh).max(0.0),
                )
            })
            .unwrap_or((0.0, 0.0));
        let x = (state.scroll_x + dx).clamp(0.0, max_x);
        let y = (state.scroll_y + dy).clamp(0.0, max_y);
        let moved = (x - state.scroll_x).abs() > 0.01 || (y - state.scroll_y).abs() > 0.01;
        state.scroll_x = x;
        state.scroll_y = y;
        state.page.layout.set_page_scroll(x as f32, y as f32);
        if moved {
            state.page.mark_mutated();
        }
        moved
    };
    if changed {
        let doc_root = host.state.borrow().page.document_root();
        let doc_target = host.state.borrow_mut().wrap_node(vm, doc_root);
        let scroll_ev = crate::web_apis::create_event_obj(vm, host, "Event", "scroll", true, false);
        let _ = crate::dom_bindings::dispatch_event_on(
            vm,
            host,
            TargetKey::Node(doc_root),
            doc_target,
            scroll_ev,
        );
    }
    NavOutcome::default()
}

fn dispatch_mouse_action(
    vm: &mut Vm,
    host: &mut WaveWindHost,
    target: NodeId,
    data: &MouseEventData,
    event_type: &str,
    suppress_click: bool,
    down_target: Option<NodeId>,
) -> Result<NavOutcome, CdpError> {
    let mut outcome = NavOutcome::default();
    match event_type {
        "mousePressed" => {
            let _ = dispatch_pointer_event_on(vm, host, target, "pointerdown", data);
            let _ = dispatch_mouse_event_on(vm, host, target, "mousedown", data);
        }
        "mouseReleased" => {
            let click_node = if !suppress_click && data.button == 0 {
                mouse_click_target(host, down_target, target)
            } else {
                target
            };
            let _ = dispatch_pointer_event_on(vm, host, target, "pointerup", data);
            let _ = dispatch_mouse_event_on(vm, host, target, "mouseup", data);
            if !suppress_click && data.button == 0 {
                outcome = click_target(vm, host, click_node, data);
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

fn hover_target_in_page(page: &mut WavePage, target: NodeId) -> Option<Option<NodeId>> {
    let old = page.hover_node;
    if old == Some(target) {
        return None;
    }
    let style_changed = page.doc.set_hover_node(Some(target));
    page.hover_node = Some(target);
    page.layout_dirty |= style_changed;
    page.mark_mutated();
    Some(old)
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
    hover_target_in_page(&mut state.page, target)
}

fn update_hover_in_host(host: &WaveWindHost, target: NodeId) -> Option<Option<NodeId>> {
    let mut state = host.state.borrow_mut();
    hover_target_in_page(&mut state.page, target)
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
        let _ = dispatch_mouse_event_custom(vm, host, old, "pointerout", data, true, true);
        let _ = dispatch_mouse_event_custom(vm, host, old, "pointerleave", data, false, false);
        let _ = dispatch_mouse_event_custom(vm, host, old, "mouseout", data, true, true);
        let _ = dispatch_mouse_event_custom(vm, host, old, "mouseleave", data, false, false);
    }
    let _ = dispatch_mouse_event_custom(vm, host, target, "pointerover", data, true, true);
    let _ = dispatch_mouse_event_custom(vm, host, target, "pointerenter", data, false, false);
    let _ = dispatch_mouse_event_custom(vm, host, target, "mouseover", data, true, true);
    let _ = dispatch_mouse_event_custom(vm, host, target, "mouseenter", data, false, false);
}

pub(crate) fn cdp_input_dispatch_mouse_event(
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
    let (mut target, offset_x, offset_y) = resolve_mouse_target(engine, x, y);
    let move_delta = {
        let mut state = engine.state.borrow_mut();
        let prev = state.last_mouse_pos.replace((x, y));
        if event_type == "mouseMoved" {
            prev.map_or((0.0, 0.0), |(px, py)| (x - px, y - py))
        } else {
            (0.0, 0.0)
        }
    };
    set_mouse_move_delta(move_delta.0, move_delta.1);
    let hover_transition = update_hover_target(engine, event_type, target);
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let mut data = MouseEventData {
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
        let fallback = ancestor_chain(&host, target);
        dispatch_hover_events(&mut engine.realm.vm, &mut host, old, target, &data);
        if event_type == "mouseMoved"
            && !node_connected(&host, target)
            && let Some(next) = first_connected(&host, &fallback)
        {
            target = next;
            let (ox, oy) = node_offsets(&host, target, x, y);
            data.offset_x = ox;
            data.offset_y = oy;
        }
    }
    if event_type == "mousePressed" {
        set_mouse_down_target((button == 0).then_some(target));
        let _ = focus_element(&mut engine.realm.vm, &mut host, target);
        if button == 0 {
            begin_text_drag(&mut host, target, x, y);
        }
    } else if event_type == "mouseMoved" {
        update_text_drag(&mut host, x, y);
    } else if event_type == "mouseReleased" && button == 0 {
        end_text_drag(&mut host, x, y);
    }
    let down_target = if event_type == "mouseReleased" {
        take_mouse_down_target()
    } else {
        None
    };
    let vm = &mut engine.realm.vm;
    let outcome = if event_type == "mouseWheel" {
        dispatch_wheel(vm, &mut host, target, &data, params)
    } else {
        dispatch_mouse_action(
            vm,
            &mut host,
            target,
            &data,
            event_type,
            suppress_click,
            down_target,
        )?
    };
    if event_type == "mousePressed" && !node_connected(&host, target) {
        let (next_target, next_ox, next_oy) = hit_test_with_host(&host, x, y);
        if let Some(old) = update_hover_in_host(&host, next_target) {
            let hover_data = MouseEventData {
                offset_x: next_ox,
                offset_y: next_oy,
                ..data
            };
            dispatch_hover_events(vm, &mut host, old, next_target, &hover_data);
        }
    }
    let _ = crate::web_apis::drain_timers_and_microtasks(vm, &mut host, 256, false, 0.0);
    set_mouse_move_delta(0.0, 0.0);
    Ok(outcome.to_json())
}
