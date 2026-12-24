// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared form-control helpers plus input, textarea, select and option bindings.

use wave_dom::element::FormControlState;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::helpers::{
    arg, arg_bool, arg_i32, arg_str, arg_u32, attr_bool, attr_exists, attr_reflect_get,
    attr_string, element_tag, get_internal, node_list_value, parent_of, set_attr_raw,
    set_bool_attr, set_internal, str_of, str_value, this_node, wrap_node, wrap_opt,
};
use super::html_element::{input_type_of, uncheck_other_radios};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::named_props::sync_named_after_attr;

pub(super) fn nearest_form(vm: &mut Vm, node: NodeId) -> Option<NodeId> {
    if let Some(id) = attr_string(vm, node, "form") {
        let root = with_state(|s| s.page.document_root());
        if let Some(form) = with_state(|s| s.page.doc.get_element_by_id(&id))
            && element_tag(vm, form) == "form"
        {
            let _ = root;
            return Some(form);
        }
    }
    let mut cur = parent_of(vm, node);
    while let Some(n) = cur {
        if element_tag(vm, n) == "form" {
            return Some(n);
        }
        cur = parent_of(vm, n);
    }
    None
}

pub(super) fn labels_for(vm: &mut Vm, node: NodeId) -> Vec<NodeId> {
    let id = attr_string(vm, node, "id").unwrap_or_default();
    let root = with_state(|s| s.page.document_root());
    let labels = with_state(|s| s.page.get_elements_by_tag_name(root, "label"));
    let mut out = Vec::new();
    for label in labels {
        let is_for =
            !id.is_empty() && attr_string(vm, label, "for").as_deref() == Some(id.as_str());
        let contains = with_state(|s| s.page.contains(label, node));
        if is_for || contains {
            out.push(label);
        }
    }
    out
}

pub(super) fn input_selection(_vm: &Vm, node: NodeId) -> Option<(usize, usize)> {
    with_state(|s| match s.page.doc.form_control_state(node) {
        Some(
            FormControlState::TextInput { selection, .. }
            | FormControlState::TextArea { selection, .. },
        ) => Some(*selection),
        _ => None,
    })
}

pub(super) fn input_set_selection(_vm: &mut Vm, node: NodeId, start: i32, end: i32) {
    let start = start.max(0) as usize;
    let end = end.max(0) as usize;
    with_state_mut(|s| {
        s.page.doc.set_text_input_selection(node, start, end);
    });
}

pub(super) fn control_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> String {
    let value = wrap_node(vm, node);
    match get_internal(vm, host, value, "__ks_custom_validity") {
        Some(v) if !v.is_undefined() => str_of(vm, host, v),
        _ => String::new(),
    }
}

pub(super) fn set_control_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    message: &str,
) {
    let value = wrap_node(vm, node);
    let msg_val = str_value(vm, message);
    set_internal(vm, host, value, "__ks_custom_validity", msg_val);
}

pub(super) fn number_to_string_value(n: f64) -> String {
    if !n.is_finite() {
        return String::new();
    }
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

pub(super) fn control_value(_vm: &Vm, node: NodeId) -> String {
    with_state(|s| match s.page.doc.form_control_state(node) {
        Some(FormControlState::Range { value, .. }) => number_to_string_value(*value),
        _ => s.page.input_value(node),
    })
}

pub(super) fn control_is_required(vm: &Vm, node: NodeId) -> bool {
    attr_exists(vm, node, "required")
}

pub(super) fn control_check_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) -> bool {
    if !control_custom_validity(vm, host, node).is_empty() {
        return false;
    }
    if !control_is_required(vm, node) {
        return true;
    }
    let tag = element_tag(vm, node);
    match tag.as_str() {
        "input" => {
            let ty = input_type_of(vm, node);
            if ty == "checkbox" || ty == "radio" {
                with_state(|s| s.page.input_checked(node))
            } else {
                !control_value(vm, node).is_empty()
            }
        }
        "textarea" | "select" => !control_value(vm, node).is_empty(),
        _ => true,
    }
}

pub(super) fn form_controls(vm: &mut Vm, form: NodeId) -> Vec<NodeId> {
    let all = with_state(|s| s.page.get_elements_by_tag_name(form, "*"));
    let mut out = Vec::new();
    for node in all {
        let tag = element_tag(vm, node);
        if matches!(
            tag.as_str(),
            "input" | "select" | "textarea" | "button" | "fieldset" | "output" | "object"
        ) {
            out.push(node);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// HTMLInputElement / HTMLTextAreaElement / HTMLSelectElement / HTMLOptionElement
// ---------------------------------------------------------------------------

pub(super) fn input_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = control_value(vm, node);
    Ok(str_value(vm, &value))
}

pub(super) fn input_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    if input_type_of(vm, node) == "range" {
        if let Ok(n) = value.trim().parse::<f64>() {
            with_state_mut(|s| {
                s.page.doc.set_range_input_value(node, n);
            });
        }
    } else {
        with_state_mut(|s| s.page.set_input_value(node, &value));
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn input_default_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(attr_reflect_get(vm, node, "value"))
}
pub(super) fn input_default_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    set_attr_raw(vm, node, "value", &value);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_checked_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = with_state(|s| s.page.input_checked(node));
    Ok(if checked { Value::TRUE } else { Value::FALSE })
}

pub(super) fn input_checked_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let checked = arg_bool(vm, args, 0);
    with_state_mut(|s| s.page.set_input_checked(node, checked));
    if checked && input_type_of(vm, node) == "radio" {
        uncheck_other_radios(vm, node);
    }
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(input_default_checked_get, "checked");
bool_attr_setter!(input_default_checked_set, "checked");
bool_attr_getter!(input_disabled_get, "disabled");
bool_attr_setter!(input_disabled_set, "disabled");
bool_attr_getter!(input_required_get, "required");
bool_attr_setter!(input_required_set, "required");
bool_attr_getter!(input_read_only_get, "readonly");
bool_attr_setter!(input_read_only_set, "readonly");
bool_attr_getter!(input_multiple_get, "multiple");
bool_attr_setter!(input_multiple_set, "multiple");
attr_string_getter!(input_name_get, "name");
attr_string_setter!(input_name_set, "name");
attr_string_getter!(input_placeholder_get, "placeholder");
attr_string_setter!(input_placeholder_set, "placeholder");
attr_string_getter!(input_autocomplete_get, "autocomplete");
attr_string_setter!(input_autocomplete_set, "autocomplete");
attr_string_getter!(input_min_get, "min");
attr_string_setter!(input_min_set, "min");
attr_string_getter!(input_max_get, "max");
attr_string_setter!(input_max_set, "max");
attr_string_getter!(input_step_get, "step");
attr_string_setter!(input_step_set, "step");
attr_string_getter!(input_pattern_get, "pattern");
attr_string_setter!(input_pattern_set, "pattern");
attr_string_getter!(input_accept_get, "accept");
attr_string_setter!(input_accept_set, "accept");

pub(super) fn input_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = input_type_of(vm, node);
    Ok(str_value(vm, &ty))
}
pub(super) fn input_type_set(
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

pub(super) fn selection_start_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    match input_selection(vm, node) {
        Some((a, b)) => Ok(Value::from_u32(a.min(b) as u32)),
        None => Ok(Value::NULL),
    }
}
pub(super) fn selection_end_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    match input_selection(vm, node) {
        Some((a, b)) => Ok(Value::from_u32(a.max(b) as u32)),
        None => Ok(Value::NULL),
    }
}
pub(super) fn selection_start_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let start = arg_i32(vm, host, args, 0);
    let end = input_selection(vm, node)
        .map(|(_, b)| b as i32)
        .unwrap_or(start);
    input_set_selection(vm, node, start, end);
    Ok(Value::UNDEFINED)
}
pub(super) fn selection_end_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let end = arg_i32(vm, host, args, 0);
    let start = input_selection(vm, node)
        .map(|(a, _)| a as i32)
        .unwrap_or(0);
    input_set_selection(vm, node, start, end);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}

pub(super) fn input_labels_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let labels = labels_for(vm, node);
    Ok(node_list_value(vm, host, labels, false))
}

pub(super) fn input_set_selection_range(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let start = arg_i32(vm, host, args, 0);
    let end = if args.get(1).is_some_and(|v| !v.is_undefined()) {
        arg_i32(vm, host, args, 1)
    } else {
        start
    };
    input_set_selection(vm, node, start, end);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_select(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let len = control_value(vm, node).len() as i32;
    input_set_selection(vm, node, 0, len);
    Ok(Value::UNDEFINED)
}

pub(super) fn input_check_validity(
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

pub(super) fn input_set_custom_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let message = arg_str(vm, host, args, 0);
    set_control_custom_validity(vm, host, node, &message);
    Ok(Value::UNDEFINED)
}

// TextArea
pub(super) fn textarea_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = control_value(vm, node);
    Ok(str_value(vm, &value))
}
pub(super) fn textarea_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_input_value(node, &value));
    Ok(Value::UNDEFINED)
}
pub(super) fn textarea_default_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
pub(super) fn textarea_default_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = str_of(vm, host, arg(args, 0));
    with_state_mut(|s| s.page.set_text_content(node, &text));
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(textarea_disabled_get, "disabled");
bool_attr_setter!(textarea_disabled_set, "disabled");
bool_attr_getter!(textarea_required_get, "required");
bool_attr_setter!(textarea_required_set, "required");
bool_attr_getter!(textarea_read_only_get, "readonly");
bool_attr_setter!(textarea_read_only_set, "readonly");
attr_string_getter!(textarea_name_get, "name");
attr_string_setter!(textarea_name_set, "name");
attr_string_getter!(textarea_placeholder_get, "placeholder");
attr_string_setter!(textarea_placeholder_set, "placeholder");

pub(super) fn textarea_rows_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let rows = attr_string(vm, node, "rows")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(2);
    Ok(Value::from_i32(rows))
}
pub(super) fn textarea_rows_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "rows", &n.to_string());
    Ok(Value::UNDEFINED)
}
pub(super) fn textarea_cols_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let cols = attr_string(vm, node, "cols")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(20);
    Ok(Value::from_i32(cols))
}
pub(super) fn textarea_cols_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let n = arg_u32(vm, host, args, 0);
    set_attr_raw(vm, node, "cols", &n.to_string());
    Ok(Value::UNDEFINED)
}
