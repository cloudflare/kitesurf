// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTMLButtonElement, HTMLFormElement and SVG rect constructor bindings.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::events::TargetKey;
use crate::state::{with_state, with_state_mut};
use crate::traits::{WaveElement, WaveNode};

use super::event_target::dispatch_event_on;
use super::forms::{control_check_validity, form_controls, form_validate, nearest_form};
use super::helpers::{
    arg, arg_bool, arg_str, attr_bool, attr_exists, attr_reflect_get, attr_string, element_tag,
    node_list_value, remove_attr_raw, resolve_url_attr, set_attr_raw, set_bool_attr, set_prop,
    str_of, str_value, this_node, wrap_node, wrap_opt,
};
use super::html_element::input_type_of;
use super::macros::{attr_string_getter, attr_string_setter, bool_attr_getter, bool_attr_setter};
use super::named_props::sync_named_after_attr;
use super::select::{select_apply_selected_index, select_options};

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
attr_string_getter!(button_value_get, "value");
attr_string_setter!(button_value_set, "value");
attr_string_getter!(button_name_get, "name");
attr_string_setter!(button_name_set, "name");
bool_attr_getter!(button_disabled_get, "disabled");
bool_attr_setter!(button_disabled_set, "disabled");
attr_string_setter!(button_form_action_set, "formaction");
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
pub(super) fn form_method_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let method = attr_string(vm, node, "method")
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "get".to_owned());
    Ok(str_value(vm, &method))
}
pub(super) fn form_method_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0).to_ascii_lowercase();
    set_attr_raw(vm, node, "method", &value);
    Ok(Value::UNDEFINED)
}
attr_string_getter!(form_name_get, "name");
attr_string_setter!(form_name_set, "name");
attr_string_getter!(form_target_get, "target");
attr_string_setter!(form_target_set, "target");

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

pub(super) fn form_submit(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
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
