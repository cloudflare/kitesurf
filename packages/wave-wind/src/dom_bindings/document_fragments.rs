// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DocumentFragment and ShadowRoot prototype bindings.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement};

use super::element_ops::selector_error;
use super::helpers::{
    arg_str, attr_string, element_children_of, first_child_of, node_list_value, this_node,
    wrap_node, wrap_opt,
};
use super::mutation::{args_to_nodes, dom_insert_before, remove_all_children};

pub(super) fn fragment_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let children = element_children_of(vm, node);
    Ok(node_list_value(vm, host, children, true))
}
pub(super) fn fragment_child_element_count(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let count = element_children_of(vm, node).len();
    Ok(Value::from_u32(count as u32))
}
pub(super) fn fragment_first_element_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.first_element_child(node));
    Ok(wrap_opt(vm, child))
}
pub(super) fn fragment_last_element_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let child = with_state(|s| s.page.last_element_child(node));
    Ok(wrap_opt(vm, child))
}
pub(super) fn fragment_query_selector(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found =
        with_state_mut(|s| s.page.query_selector(node, &selector)).map_err(selector_error)?;
    Ok(wrap_opt(vm, found))
}
pub(super) fn fragment_query_selector_all(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let selector = arg_str(vm, host, args, 0);
    let found =
        with_state_mut(|s| s.page.query_selector_all(node, &selector)).map_err(selector_error)?;
    Ok(node_list_value(vm, host, found, false))
}
pub(super) fn fragment_get_element_by_id(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let id = arg_str(vm, host, args, 0);
    let all = with_state(|s| s.page.get_elements_by_tag_name(node, "*"));
    for candidate in all {
        if attr_string(vm, candidate, "id").as_deref() == Some(id.as_str()) {
            return Ok(wrap_node(vm, candidate));
        }
    }
    Ok(Value::NULL)
}
pub(super) fn fragment_get_elements_by_tag_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_tag_name(node, &tag));
    Ok(node_list_value(vm, host, found, true))
}
pub(super) fn fragment_get_elements_by_class_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let names = arg_str(vm, host, args, 0);
    let found = with_state(|s| s.page.get_elements_by_class_name(node, &names));
    Ok(node_list_value(vm, host, found, true))
}
pub(super) fn fragment_append(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn fragment_prepend(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let nodes = args_to_nodes(vm, host, args)?;
    let reference = first_child_of(vm, node);
    for child in nodes {
        dom_insert_before(vm, host, node, child, reference)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn fragment_replace_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    remove_all_children(vm, host, node);
    let nodes = args_to_nodes(vm, host, args)?;
    for child in nodes {
        dom_insert_before(vm, host, node, child, None)?;
    }
    Ok(Value::UNDEFINED)
}
pub(super) fn fragment_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = with_state_mut(|s| s.page.create_document_fragment());
    Ok(wrap_node(vm, node))
}
