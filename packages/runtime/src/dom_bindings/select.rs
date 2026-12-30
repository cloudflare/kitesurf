// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Select and option element prototype bindings.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{make_dom_rect, with_state};
use crate::traits::{WaveElement, WaveNode};

use super::forms::{control_check_validity, nearest_form};
use super::helpers::{
    arg, attr_exists, attr_reflect_get, attr_string, element_tag, parent_of, set_attr_raw, str_of,
    str_value, this_node, wrap_opt,
};
use super::macros::{attr_string_getter, attr_string_setter};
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

attr_string_getter!(select_name_get, "name");
attr_string_setter!(select_name_set, "name");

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
