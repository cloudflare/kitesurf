// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form state snapshots and user-driven control value updates.

use std::rc::Rc;

use markup5ever::LocalName;
use wave_dom::NodeId;
use wave_dom::element::FormControlState;
use wind::value::Value;
use wind::vm::Vm;

use crate::events::TargetKey;
use crate::state::{StateGuard, WaveWindHost};
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::super::dispatch::opt_bool;
use super::super::dom::local_name_string;
use super::super::input::ensure_inline_handlers_for_event;
use super::super::json::{CdpResult, Json, json_obj};
use super::{
    NO_USER_VALUE, attr_string, element_value, has_attr, input_type_of, js_string_or_empty,
    js_string_value, node_id_param, read_stamp_json,
};

struct FormStateJson {
    values: Vec<Json>,
    checked: Vec<Json>,
    selected: Vec<Json>,
}

fn bool_pair(raw: u32, value: bool) -> Json {
    Json::Array(vec![Json::Number(f64::from(raw)), Json::Bool(value)])
}

pub(crate) fn cdp_form_state_snapshot(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let include_stamp = opt_bool(params, "includeReadStamp").unwrap_or(false);
    let mut state = engine.state.borrow_mut();
    let before = state.page.dom_ops;
    let snapshot = collect_form_state(&mut state.page);
    let after = state.page.dom_ops;
    let mut fields = vec![
        ("values", Json::Array(snapshot.values)),
        ("checked", Json::Array(snapshot.checked)),
        ("selected", Json::Array(snapshot.selected)),
    ];
    if include_stamp {
        fields.push(("readStamp", read_stamp_json(before, after, true)));
    }
    Ok(json_obj(fields))
}

fn collect_form_state(page: &mut WavePage) -> FormStateJson {
    let mut out = FormStateJson {
        values: Vec::new(),
        checked: Vec::new(),
        selected: Vec::new(),
    };
    let root = page.document_root();
    let controls = page
        .query_selector_all(root, "input,textarea,select")
        .unwrap_or_default();
    for node in controls {
        collect_one_control(page, node, &mut out);
    }
    out
}

fn collect_one_control(page: &mut WavePage, node: NodeId, out: &mut FormStateJson) {
    let tag = local_name_string(page, node).to_ascii_lowercase();
    if tag == "input" {
        let input_type = input_type_of(page, node);
        if input_type == "checkbox" || input_type == "radio" {
            out.checked
                .push(bool_pair(node.raw(), page.input_checked(node)));
            return;
        }
    }
    if tag == "select" {
        collect_select_options_state(page, node, out);
    }
    let value = element_value(page, node);
    out.values.push(Json::Array(vec![
        Json::Number(f64::from(node.raw())),
        Json::String(value),
    ]));
}

fn collect_select_options_state(page: &WavePage, select: NodeId, out: &mut FormStateJson) {
    let options = page.get_elements_by_tag_name(select, "option");
    let multiple = has_attr(page, select, "multiple");
    let selected_index = if multiple {
        -1
    } else {
        select_current_index(page, select, &options)
    };
    for (index, option) in options.iter().enumerate() {
        let selected = if multiple {
            has_attr(page, *option, "selected")
        } else {
            index as i32 == selected_index
        };
        out.selected.push(bool_pair(option.raw(), selected));
    }
}

// ---------------------------------------------------------------------------
// setControlValueAsUser
// ---------------------------------------------------------------------------

struct ControlReply {
    changed: bool,
    value: String,
    error: Option<&'static str>,
}

fn control_reply_json(changed: bool, value: Option<String>, error: Option<&str>) -> Json {
    let mut fields = vec![("changed", Json::Bool(changed))];
    if let Some(value) = value {
        fields.push(("value", Json::String(value)));
    }
    if let Some(error) = error {
        fields.push(("error", Json::String(error.to_owned())));
    }
    json_obj(fields)
}

pub(crate) fn cdp_set_control_value_as_user(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let Some(node) = node_id_param(params, "nodeId") else {
        return Ok(control_reply_json(false, None, Some("bad nodeId")));
    };
    let null_value = Json::Null;
    let value = params.get("value").unwrap_or(&null_value);
    let reply = {
        let mut state = engine.state.borrow_mut();
        let page = &mut state.page;
        if page.doc.links(node).is_none() {
            return Ok(control_reply_json(false, None, Some("no such node")));
        }
        apply_control_value_as_user(page, node, value)
    };
    if reply.changed && reply.error.is_none() {
        dispatch_user_control_events(engine, node);
    }
    Ok(control_reply_json(
        reply.changed,
        Some(reply.value),
        reply.error,
    ))
}

fn apply_control_value_as_user(page: &mut WavePage, node: NodeId, value: &Json) -> ControlReply {
    let tag = local_name_string(page, node).to_ascii_lowercase();
    let input_type = if tag == "input" {
        input_type_of(page, node)
    } else {
        String::new()
    };
    let toggle = tag == "input" && (input_type == "checkbox" || input_type == "radio");
    let entry = tag == "textarea"
        || (tag == "input" && !toggle && !NO_USER_VALUE.contains(&input_type.as_str()));
    if tag != "select" && !toggle && !entry {
        return control_error(page, node, "not a form control a user can set");
    }
    if is_disabled_in_form_context(page, node) {
        return control_error(page, node, "control is disabled");
    }
    if entry && has_attr(page, node, "readonly") {
        return control_error(page, node, "control is read-only");
    }
    if tag == "select" {
        return apply_select_value(page, node, value);
    }
    if toggle {
        return apply_toggle_value(page, node, &input_type, value);
    }
    apply_entry_value(page, node, &input_type, value)
}

fn control_error(page: &WavePage, node: NodeId, message: &'static str) -> ControlReply {
    ControlReply {
        changed: false,
        value: element_value(page, node),
        error: Some(message),
    }
}

fn apply_toggle_value(
    page: &mut WavePage,
    node: NodeId,
    input_type: &str,
    value: &Json,
) -> ControlReply {
    let current = page.input_checked(node);
    let want = if input_type == "checkbox" {
        matches!(value, Json::Bool(true))
    } else {
        page.input_value(node) == js_string_value(value)
    };
    if current == want {
        return ControlReply {
            changed: false,
            value: element_value(page, node),
            error: None,
        };
    }
    page.set_input_checked(node, want);
    if want && input_type == "radio" {
        uncheck_other_radios(page, node);
    }
    page.doc.refresh_form_validity();
    ControlReply {
        changed: true,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_entry_value(
    page: &mut WavePage,
    node: NodeId,
    input_type: &str,
    value: &Json,
) -> ControlReply {
    let want = js_string_or_empty(value);
    let current = element_value(page, node);
    if current == want {
        return ControlReply {
            changed: false,
            value: current,
            error: None,
        };
    }
    if input_type == "range" {
        let number = sanitize_range_value(page, node, &want);
        page.doc.set_range_input_value(node, number);
    } else {
        page.set_input_value(node, &want);
    }
    page.doc.refresh_form_validity();
    ControlReply {
        changed: true,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_select_value(page: &mut WavePage, node: NodeId, value: &Json) -> ControlReply {
    let options = page.get_elements_by_tag_name(node, "option");
    let multiple = has_attr(page, node, "multiple");
    let wanted = select_wanted_values(value, multiple);
    let offered: Vec<String> = {
        let page_ref: &WavePage = page;
        options
            .iter()
            .filter(|&&option| option_enabled(page_ref, option))
            .map(|&option| option_value(page_ref, option))
            .collect()
    };
    if !wanted.iter().all(|want| offered.contains(want)) {
        return ControlReply {
            changed: false,
            value: element_value(page, node),
            error: Some("no such option"),
        };
    }
    if multiple && matches!(value, Json::Array(_)) {
        return apply_select_multiple(page, node, &options, &wanted);
    }
    apply_select_single(page, node, &options, multiple, &wanted[0])
}

fn select_wanted_values(value: &Json, multiple: bool) -> Vec<String> {
    if multiple && let Json::Array(items) = value {
        return items.iter().map(js_string_value).collect();
    }
    vec![js_string_or_empty(value)]
}

fn apply_select_multiple(
    page: &mut WavePage,
    node: NodeId,
    options: &[NodeId],
    wanted: &[String],
) -> ControlReply {
    let mut changed = false;
    for &option in options {
        let current_value = option_value(page, option);
        let want = wanted.contains(&current_value);
        if has_attr(page, option, "selected") != want {
            set_selected_attr(page, option, want);
            changed = true;
        }
    }
    if changed {
        let selected_index = options
            .iter()
            .position(|&option| has_attr(page, option, "selected"));
        let label = selected_index
            .map(|index| page.text_content(options[index]))
            .unwrap_or_default();
        update_select_state(page, node, selected_index, label);
        page.doc.refresh_form_validity();
    }
    ControlReply {
        changed,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_select_single(
    page: &mut WavePage,
    node: NodeId,
    options: &[NodeId],
    multiple: bool,
    target: &str,
) -> ControlReply {
    let mut target_index: i32 = -1;
    for (index, &option) in options.iter().enumerate() {
        if option_enabled(page, option) && option_value(page, option) == target {
            target_index = index as i32;
            break;
        }
    }
    if multiple {
        return apply_select_scalar_multiple(page, node, options, target_index);
    }
    let current = select_current_index(page, node, options);
    if current == target_index {
        return ControlReply {
            changed: false,
            value: element_value(page, node),
            error: None,
        };
    }
    for (index, &option) in options.iter().enumerate() {
        set_selected_attr(page, option, index as i32 == target_index);
    }
    let selected_index = (target_index >= 0).then_some(target_index as usize);
    let label = selected_index
        .map(|index| page.text_content(options[index]))
        .unwrap_or_default();
    update_select_state(page, node, selected_index, label);
    page.doc.refresh_form_validity();
    ControlReply {
        changed: true,
        value: element_value(page, node),
        error: None,
    }
}

fn apply_select_scalar_multiple(
    page: &mut WavePage,
    node: NodeId,
    options: &[NodeId],
    target_index: i32,
) -> ControlReply {
    let mut changed = false;
    for (index, &option) in options.iter().enumerate() {
        let want = index as i32 == target_index;
        if has_attr(page, option, "selected") != want {
            set_selected_attr(page, option, want);
            changed = true;
        }
    }
    if changed {
        let selected_index = (target_index >= 0).then_some(target_index as usize);
        let label = selected_index
            .map(|index| page.text_content(options[index]))
            .unwrap_or_default();
        update_select_state(page, node, selected_index, label);
        page.doc.refresh_form_validity();
    }
    ControlReply {
        changed,
        value: element_value(page, node),
        error: None,
    }
}

fn update_select_state(
    page: &mut WavePage,
    select: NodeId,
    selected_index: Option<usize>,
    label: String,
) {
    let updated = match page.doc.form_control_state_mut(select) {
        Some(FormControlState::Select {
            selected_index: slot,
            label: live_label,
        }) => {
            *slot = selected_index;
            *live_label = label.clone();
            true
        }
        _ => false,
    };
    if !updated {
        page.doc.set_select_label(select, Some(&label));
    }
}

fn set_selected_attr(page: &mut WavePage, option: NodeId, selected: bool) {
    let local = LocalName::from("selected");
    if selected {
        page.set_attribute(option, local, "");
    } else {
        page.remove_attribute(option, &local);
    }
}

fn option_enabled(page: &WavePage, option: NodeId) -> bool {
    if has_attr(page, option, "disabled") {
        return false;
    }
    let mut current = page.parent_node(option);
    while let Some(parent) = current {
        let name = local_name_string(page, parent).to_ascii_lowercase();
        if name == "select" {
            return true;
        }
        if name == "optgroup" && has_attr(page, parent, "disabled") {
            return false;
        }
        current = page.parent_node(parent);
    }
    true
}

pub(super) fn option_value(page: &WavePage, option: NodeId) -> String {
    match page.get_attribute(option, &LocalName::from("value")) {
        Some((_, value)) => value.to_owned(),
        None => page.text_content(option),
    }
}

pub(super) fn select_current_index(page: &WavePage, select: NodeId, options: &[NodeId]) -> i32 {
    for (index, &option) in options.iter().enumerate() {
        if has_attr(page, option, "selected") {
            return index as i32;
        }
    }
    let state_index = match page.doc.form_control_state(select) {
        Some(FormControlState::Select { selected_index, .. }) => *selected_index,
        _ => None,
    };
    if let Some(index) = state_index
        && index < options.len()
    {
        return index as i32;
    }
    if !has_attr(page, select, "multiple") && !options.is_empty() {
        0
    } else {
        -1
    }
}

fn sanitize_range_value(page: &WavePage, node: NodeId, raw: &str) -> f64 {
    let number = |attr: &str, fallback: f64| {
        attr_string(page, node, attr)
            .and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite())
            .unwrap_or(fallback)
    };
    let min = number("min", 0.0);
    let max = number("max", 100.0).max(min);
    let mut value = raw
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .unwrap_or((min + max) / 2.0)
        .clamp(min, max);
    let step_any =
        attr_string(page, node, "step").is_some_and(|s| s.trim().eq_ignore_ascii_case("any"));
    if !step_any {
        let step = number("step", 1.0);
        let step = if step > 0.0 { step } else { 1.0 };
        value = (min + ((value - min) / step).round() * step).clamp(min, max);
    }
    value
}

fn is_disabled_in_form_context(page: &WavePage, node: NodeId) -> bool {
    if has_attr(page, node, "disabled") {
        return true;
    }
    let mut current = page.parent_node(node);
    while let Some(parent) = current {
        let name = local_name_string(page, parent).to_ascii_lowercase();
        if name == "fieldset" && has_attr(page, parent, "disabled") {
            let exempt =
                first_legend_child(page, parent).is_some_and(|legend| page.contains(legend, node));
            if !exempt {
                return true;
            }
        }
        current = page.parent_node(parent);
    }
    false
}

fn first_legend_child(page: &WavePage, fieldset: NodeId) -> Option<NodeId> {
    page.element_children(fieldset)
        .into_iter()
        .find(|&child| local_name_string(page, child).eq_ignore_ascii_case("legend"))
}

fn uncheck_other_radios(page: &mut WavePage, node: NodeId) {
    let Some(name) = attr_string(page, node, "name") else {
        return;
    };
    if name.is_empty() {
        return;
    }
    let root = page.get_root_node(node);
    let candidates = page.get_elements_by_tag_name(root, "input");
    for candidate in candidates {
        if candidate == node || input_type_of(page, candidate) != "radio" {
            continue;
        }
        if attr_string(page, candidate, "name").as_deref() != Some(name.as_str()) {
            continue;
        }
        if page.input_checked(candidate) {
            page.set_input_checked(candidate, false);
        }
    }
}

fn mark_event_composed(vm: &mut Vm, host: &mut WaveWindHost, event: Value) {
    let atom = vm.intern("composed");
    let _ = wind::vm::set_property(vm, host, event, atom, Value::TRUE, false);
}

fn dispatch_user_control_events(engine: &mut crate::WaveWindEngine, node: NodeId) {
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let vm = &mut engine.realm.vm;
    ensure_inline_handlers_for_event(vm, &mut host, node, "input");
    let target_val = host.state.borrow_mut().wrap_node(vm, node);
    let input_event =
        crate::web_apis::create_event_obj(vm, &mut host, "InputEvent", "input", true, false);
    mark_event_composed(vm, &mut host, input_event);
    let _ = crate::dom_bindings::dispatch_event_on(
        vm,
        &mut host,
        TargetKey::Node(node),
        target_val,
        input_event,
    );
    ensure_inline_handlers_for_event(vm, &mut host, node, "change");
    let target_val = host.state.borrow_mut().wrap_node(vm, node);
    let change_event =
        crate::web_apis::create_event_obj(vm, &mut host, "Event", "change", true, false);
    let _ = crate::dom_bindings::dispatch_event_on(
        vm,
        &mut host,
        TargetKey::Node(node),
        target_val,
        change_event,
    );
}
