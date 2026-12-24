// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Select and option element prototype bindings.

use markup5ever::LocalName;
use wave_dom::element::FormControlState;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, make_dom_rect, with_state, with_state_mut};
use crate::traits::{WaveElement, WaveNode};

use super::forms::{control_check_validity, nearest_form};
use super::mutation::dom_insert_before;
use super::helpers::{
    arg, arg_bool, arg_i32, arg_str, attr_bool, attr_exists, attr_reflect_get, attr_string,
    element_tag, node_list_value, parent_of, remove_attr_raw, set_attr_raw, set_bool_attr, str_of,
    str_value, this_node, wrap_opt,
};
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::named_props::sync_named_after_attr;

// Select / Option helpers
pub(super) fn select_options(_vm: &mut Vm, select: NodeId) -> Vec<NodeId> {
    with_state(|s| s.page.get_elements_by_tag_name(select, "option"))
}

pub(super) fn option_value_string(vm: &Vm, option: NodeId) -> String {
    if let Some(value) = attr_string(vm, option, "value") {
        return value;
    }
    with_state(|s| s.page.text_content(option))
}

pub(super) fn select_selected_index_for(vm: &mut Vm, select: NodeId, options: &[NodeId]) -> i32 {
    for (i, &opt) in options.iter().enumerate() {
        if attr_exists(vm, opt, "selected") {
            return i as i32;
        }
    }
    let state_index = with_state(|s| match s.page.doc.form_control_state(select) {
        Some(FormControlState::Select { selected_index, .. }) => *selected_index,
        _ => None,
    });
    if let Some(idx) = state_index
        && idx < options.len()
    {
        return idx as i32;
    }
    let multiple = attr_exists(vm, select, "multiple");
    if !multiple && !options.is_empty() {
        0
    } else {
        -1
    }
}

pub(super) fn select_apply_selected_index(
    _vm: &mut Vm,
    select: NodeId,
    options: &[NodeId],
    index: i32,
) {
    let target = if index >= 0 && (index as usize) < options.len() {
        Some(index as usize)
    } else {
        None
    };
    let mut label = String::new();
    if let Some(i) = target {
        label = with_state(|s| s.page.text_content(options[i]));
    }
    for (i, &opt) in options.iter().enumerate() {
        let should = target == Some(i);
        let local = LocalName::from("selected");
        with_state_mut(|s| {
            if should {
                s.page.set_attribute(opt, local, "");
            } else {
                s.page.remove_attribute(opt, &LocalName::from("selected"));
            }
        });
    }
    let updated = with_state_mut(|s| {
        if let Some(FormControlState::Select {
            selected_index,
            label: live_label,
        }) = s.page.doc.form_control_state_mut(select)
        {
            *selected_index = target;
            *live_label = label.clone();
            true
        } else {
            false
        }
    });
    if !updated {
        with_state_mut(|s| {
            s.page.doc.set_select_label(select, Some(&label));
        });
    }
}

pub(super) fn select_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    let index = select_selected_index_for(vm, node, &options);
    if index < 0 || (index as usize) >= options.len() {
        return Ok(str_value(vm, ""));
    }
    let value = option_value_string(vm, options[index as usize]);
    Ok(str_value(vm, &value))
}

pub(super) fn select_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let wanted = arg_str(vm, host, args, 0);
    let options = select_options(vm, node);
    let mut found = -1;
    for (i, &opt) in options.iter().enumerate() {
        if option_value_string(vm, opt) == wanted {
            found = i as i32;
            break;
        }
    }
    if attr_exists(vm, node, "multiple") {
        for (i, &opt) in options.iter().enumerate() {
            let local = LocalName::from("selected");
            let should = i as i32 == found;
            with_state_mut(|s| {
                if should {
                    s.page.set_attribute(opt, local, "");
                } else {
                    s.page.remove_attribute(opt, &LocalName::from("selected"));
                }
            });
        }
        let label = if found >= 0 {
            with_state(|s| s.page.text_content(options[found as usize]))
        } else {
            String::new()
        };
        with_state_mut(|s| {
            if let Some(FormControlState::Select {
                selected_index,
                label: live_label,
            }) = s.page.doc.form_control_state_mut(node)
            {
                *selected_index = (found >= 0).then_some(found as usize);
                *live_label = label;
            }
        });
    } else {
        select_apply_selected_index(vm, node, &options, found);
    }
    Ok(Value::UNDEFINED)
}

bool_attr_getter!(select_disabled_get, "disabled");
bool_attr_setter!(select_disabled_set, "disabled");
bool_attr_getter!(select_required_get, "required");
bool_attr_setter!(select_required_set, "required");
bool_attr_getter!(select_multiple_get, "multiple");
bool_attr_setter!(select_multiple_set, "multiple");
attr_string_getter!(select_name_get, "name");
attr_string_setter!(select_name_set, "name");

pub(super) fn select_options_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    Ok(node_list_value(vm, host, options, true))
}

pub(super) fn select_selected_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    let index = select_selected_index_for(vm, node, &options);
    Ok(Value::from_i32(index))
}

pub(super) fn select_selected_index_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let index = arg_i32(vm, host, args, 0);
    let options = select_options(vm, node);
    select_apply_selected_index(vm, node, &options, index);
    Ok(Value::UNDEFINED)
}

pub(super) fn select_selected_options_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = select_options(vm, node);
    let mut selected = Vec::new();
    if attr_exists(vm, node, "multiple") {
        for &opt in &options {
            if attr_exists(vm, opt, "selected") {
                selected.push(opt);
            }
        }
    } else {
        let idx = select_selected_index_for(vm, node, &options);
        if idx >= 0 && (idx as usize) < options.len() {
            selected.push(options[idx as usize]);
        }
    }
    Ok(node_list_value(vm, host, selected, false))
}

pub(super) fn select_type_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = if attr_exists(vm, node, "multiple") {
        "select-multiple"
    } else {
        "select-one"
    };
    Ok(str_value(vm, ty))
}

pub(super) fn select_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = nearest_form(vm, node);
    Ok(wrap_opt(vm, form))
}

pub(super) fn select_check_validity(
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

pub(super) fn select_add(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let element_val = arg(args, 0);
    let Some(element) = WaveWindState::unwrap_node(vm, element_val) else {
        return Ok(Value::UNDEFINED);
    };
    let before = arg(args, 1);
    let reference = if before.is_nullish() {
        None
    } else if before.is_number() {
        let options = select_options(vm, node);
        let idx = before.as_f64().map(|n| n as i32).unwrap_or(-1);
        if idx >= 0 && (idx as usize) < options.len() {
            Some(options[idx as usize])
        } else {
            None
        }
    } else {
        WaveWindState::unwrap_node(vm, before)
            .filter(|&ref_node| parent_of(vm, ref_node) == Some(node))
    };
    let _ = dom_insert_before(vm, host, node, element, reference);
    Ok(Value::UNDEFINED)
}

pub(super) fn option_value_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = option_value_string(vm, node);
    Ok(str_value(vm, &value))
}
pub(super) fn option_value_set(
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
pub(super) fn option_text_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}
pub(super) fn option_text_set(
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
bool_attr_getter!(option_disabled_get, "disabled");
bool_attr_setter!(option_disabled_set, "disabled");
bool_attr_getter!(option_default_selected_get, "selected");
bool_attr_setter!(option_default_selected_set, "selected");
attr_string_setter!(option_label_set, "label");

fn collapse_ascii_whitespace(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn option_label_string(vm: &mut Vm, node: NodeId) -> String {
    if let Some(label) = attr_string(vm, node, "label")
        && !label.is_empty()
    {
        return label;
    }
    let text = with_state(|s| s.page.text_content(node));
    collapse_ascii_whitespace(&text)
}

pub(super) fn option_label_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let label = option_label_string(vm, node);
    Ok(str_value(vm, &label))
}

pub(super) fn option_owner_select(vm: &mut Vm, node: NodeId) -> Option<NodeId> {
    let mut cur = parent_of(vm, node);
    while let Some(n) = cur {
        if element_tag(vm, n) == "select" {
            return Some(n);
        }
        cur = parent_of(vm, n);
    }
    None
}

pub(super) fn option_selected_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(select) = option_owner_select(vm, node) {
        let options = select_options(vm, select);
        if attr_exists(vm, select, "multiple") {
            let selected = attr_exists(vm, node, "selected");
            return Ok(if selected { Value::TRUE } else { Value::FALSE });
        }
        let idx = select_selected_index_for(vm, select, &options);
        let my_idx = options.iter().position(|&o| o == node).map(|i| i as i32);
        let selected = my_idx.is_some_and(|i| i == idx);
        return Ok(if selected { Value::TRUE } else { Value::FALSE });
    }
    Ok(if attr_exists(vm, node, "selected") {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn option_selected_set(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selected = arg_bool(vm, args, 0);
    if let Some(select) = option_owner_select(vm, node) {
        let options = select_options(vm, select);
        if attr_exists(vm, select, "multiple") {
            set_bool_attr(vm, node, "selected", selected);
        } else if selected {
            if let Some(idx) = options.iter().position(|&o| o == node) {
                select_apply_selected_index(vm, select, &options, idx as i32);
            }
        } else {
            remove_attr_raw(vm, node, "selected");
        }
    } else {
        set_bool_attr(vm, node, "selected", selected);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn option_index_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(select) = option_owner_select(vm, node) {
        let options = select_options(vm, select);
        if let Some(idx) = options.iter().position(|&o| o == node) {
            return Ok(Value::from_u32(idx as u32));
        }
    }
    Ok(Value::from_i32(0))
}

pub(super) fn option_form_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let form = option_owner_select(vm, node).and_then(|s| nearest_form(vm, s));
    Ok(wrap_opt(vm, form))
}

pub(super) fn svg_create_svg_rect(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(make_dom_rect(vm, host, 0.0, 0.0, 0.0, 0.0))
}
