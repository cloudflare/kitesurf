// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `TreeWalker`, `NodeFilter` bits and prototype installer.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, is_callable};

use crate::state::{
    install_accessor, install_ctor, install_data, install_method, make_proto, type_error,
    with_state, with_state_mut,
};
use crate::traits::WaveNode;

use super::helpers::{
    arg, get_hidden, get_hidden_node, get_prop_named, global_object_id, illegal_constructor,
    install_symbol_data, new_object_with_proto, proto_of_global, registry_set, set_hidden,
    set_hidden_node, str_value, this_obj, to_bool, unwrap_node_arg, value_to_number,
    wrap_node_value,
};
use super::node_iterator::{
    ni_detach, ni_filter_getter, ni_next_node, ni_pointer_before_getter, ni_previous_node,
    ni_reference_node_getter, ni_root_getter, ni_what_getter,
};
use super::dom_exception::throw_dom_exception;

// TreeWalker and NodeFilter

pub(super) fn node_filter_bit(node_type: u16) -> u32 {
    match node_type {
        1 => 1,
        2 => 2,
        3 => 4,
        4 => 8,
        7 => 0x40,
        8 => 0x80,
        9 => 0x100,
        10 => 0x200,
        11 => 0x400,
        _ => 0,
    }
}

fn number_to_uint16(value: f64) -> u16 {
    if !value.is_finite() || value == 0.0 {
        return 0;
    }
    value.trunc().rem_euclid(65536.0) as u16
}

pub(super) fn tw_filter_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    what: u32,
    filter: Value,
    active_obj: Option<ObjectId>,
) -> Result<u16, JsError> {
    let node_type = with_state(|s| s.page.node_type(node));
    let bit = node_filter_bit(node_type);
    if what & bit == 0 {
        return Ok(3);
    }
    if filter.is_undefined() || filter.is_null() {
        return Ok(1);
    }
    if let Some(obj) = active_obj {
        let active = get_hidden(vm, host, obj, "__ks_active")
            .map(|v| to_bool(vm, v))
            .unwrap_or(false);
        if active {
            return Err(throw_dom_exception(
                vm,
                host,
                "InvalidStateError",
                "The filter is already active.",
            ));
        }
        set_hidden(vm, host, obj, "__ks_active", Value::TRUE)?;
    }
    let clear_active = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>| {
        if let Some(obj) = active_obj {
            let _ = set_hidden(vm, host, obj, "__ks_active", Value::FALSE);
        }
    };
    let node_val = wrap_node_value(vm, node);
    let (func, this_val) = if is_callable(vm, filter) {
        (filter, Value::UNDEFINED)
    } else if filter.is_object() {
        let accept = match get_prop_named(vm, host, filter, "acceptNode") {
            Ok(v) => v,
            Err(err) => {
                clear_active(vm, host);
                return Err(err);
            }
        };
        if !is_callable(vm, accept) {
            clear_active(vm, host);
            return Err(type_error("NodeFilter.acceptNode is not callable"));
        }
        (accept, filter)
    } else {
        clear_active(vm, host);
        return Err(type_error("NodeFilter is not callable"));
    };
    let result = vm.call_value(func, this_val, &[node_val], host);
    clear_active(vm, host);
    let result = result?;
    let number = value_to_number(vm, host, result)?;
    Ok(number_to_uint16(number))
}

pub(super) fn tw_accept(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    node: NodeId,
    what: u32,
    filter: Value,
) -> Result<u16, JsError> {
    tw_filter_node(vm, host, node, what, filter, Some(obj))
}

pub(super) fn tw_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<(NodeId, NodeId, u32, Value), JsError> {
    let root = get_hidden_node(vm, host, obj, "__ks_root")?;
    let current = get_hidden_node(vm, host, obj, "__ks_current")?;
    let what_val = get_hidden(vm, host, obj, "__ks_what")?;
    let what = if let Some(i) = what_val.as_i32() {
        i as u32
    } else if let Some(f) = what_val.as_f64() {
        f as u32
    } else {
        0xFFFF_FFFF
    };
    let filter = get_hidden(vm, host, obj, "__ks_filter")?;
    Ok((root, current, what, filter))
}

pub fn create_tree_walker(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    what_to_show: u32,
    filter: Value,
) -> Value {
    let proto = match with_state(|s| s.protos.tree_walker) {
        Some(p) => Some(p),
        None => match proto_of_global(vm, host, "TreeWalker") {
            Ok(p) => {
                with_state_mut(|s| s.protos.tree_walker = p);
                p
            }
            Err(_) => None,
        },
    };
    let obj = new_object_with_proto(vm, proto);
    let _ = set_hidden(vm, host, obj, "__ks_root", Value::from_u32(root.raw()));
    let _ = set_hidden(vm, host, obj, "__ks_current", Value::from_u32(root.raw()));
    let _ = set_hidden(vm, host, obj, "__ks_what", Value::from_u32(what_to_show));
    let _ = set_hidden(vm, host, obj, "__ks_filter", filter);
    let _ = set_hidden(vm, host, obj, "__ks_active", Value::FALSE);
    Value::from_object(obj)
}

pub(super) fn tw_root_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_root")?;
    Ok(wrap_node_value(vm, node))
}

pub(super) fn tw_current_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_current")?;
    Ok(wrap_node_value(vm, node))
}

pub(super) fn tw_current_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = unwrap_node_arg(vm, arg(args, 0))?;
    set_hidden_node(vm, host, obj, "__ks_current", node)?;
    Ok(Value::UNDEFINED)
}

pub(super) fn tw_what_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_what")?;
    if value.is_undefined() {
        Ok(Value::from_number(f64::from(u32::MAX)))
    } else {
        Ok(value)
    }
}

pub(super) fn tw_filter_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_filter")?;
    if value.is_undefined() || value.is_null() {
        Ok(Value::NULL)
    } else {
        Ok(value)
    }
}

pub(super) fn tw_parent_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut cur = current;
    while cur != root {
        let Some(parent) = with_state(|s| s.page.parent_node(cur)) else {
            break;
        };
        cur = parent;
        if tw_accept(vm, host, obj, cur, what, filter)? == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", cur)?;
            return Ok(wrap_node_value(vm, cur));
        }
    }
    Ok(Value::NULL)
}

pub(super) fn tw_traverse_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    first: bool,
) -> Result<Value, JsError> {
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let start_current = current;
    let mut node = with_state(|s| {
        if first {
            s.page.first_child(start_current)
        } else {
            s.page.last_child(start_current)
        }
    });
    while let Some(n) = node {
        let result = tw_accept(vm, host, obj, n, what, filter)?;
        if result == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", n)?;
            return Ok(wrap_node_value(vm, n));
        }
        if result == 3 {
            let child = with_state(|s| {
                if first {
                    s.page.first_child(n)
                } else {
                    s.page.last_child(n)
                }
            });
            if let Some(c) = child {
                node = Some(c);
                continue;
            }
        }
        let mut cur = n;
        let next = loop {
            let sibling = with_state(|s| {
                if first {
                    s.page.next_sibling(cur)
                } else {
                    s.page.prev_sibling(cur)
                }
            });
            if let Some(s) = sibling {
                break s;
            }
            let parent = with_state(|s| s.page.parent_node(cur));
            let Some(p) = parent else {
                return Ok(Value::NULL);
            };
            if p == root || p == start_current {
                return Ok(Value::NULL);
            }
            cur = p;
        };
        node = Some(next);
    }
    Ok(Value::NULL)
}

pub(super) fn tw_first_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_children(vm, host, obj, true)
}

pub(super) fn tw_last_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_children(vm, host, obj, false)
}

pub(super) fn tw_traverse_siblings(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
    next: bool,
) -> Result<Value, JsError> {
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut node = current;
    if node == root {
        return Ok(Value::NULL);
    }
    loop {
        let mut sibling = with_state(|s| {
            if next {
                s.page.next_sibling(node)
            } else {
                s.page.prev_sibling(node)
            }
        });
        while let Some(s) = sibling {
            node = s;
            let result = tw_accept(vm, host, obj, node, what, filter)?;
            if result == 1 {
                set_hidden_node(vm, host, obj, "__ks_current", node)?;
                return Ok(wrap_node_value(vm, node));
            }
            let child = with_state(|s| {
                if next {
                    s.page.first_child(node)
                } else {
                    s.page.last_child(node)
                }
            });
            sibling = if result == 2 || child.is_none() {
                with_state(|s| {
                    if next {
                        s.page.next_sibling(node)
                    } else {
                        s.page.prev_sibling(node)
                    }
                })
            } else {
                child
            };
        }
        let parent = with_state(|s| s.page.parent_node(node));
        let Some(p) = parent else {
            return Ok(Value::NULL);
        };
        node = p;
        if node == root {
            return Ok(Value::NULL);
        }
        if tw_accept(vm, host, obj, node, what, filter)? == 1 {
            return Ok(Value::NULL);
        }
    }
}

pub(super) fn tw_next_sibling(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_siblings(vm, host, obj, true)
}

pub(super) fn tw_previous_sibling(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    tw_traverse_siblings(vm, host, obj, false)
}

pub(super) fn tw_next_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut node = current;
    let mut result = 1u16;
    loop {
        while result != 2 {
            let child = with_state(|s| s.page.first_child(node));
            let Some(c) = child else {
                break;
            };
            node = c;
            result = tw_accept(vm, host, obj, node, what, filter)?;
            if result == 1 {
                set_hidden_node(vm, host, obj, "__ks_current", node)?;
                return Ok(wrap_node_value(vm, node));
            }
        }
        let mut temporary = Some(node);
        let sibling = loop {
            let Some(t) = temporary else {
                return Ok(Value::NULL);
            };
            if t == root {
                return Ok(Value::NULL);
            }
            if let Some(s) = with_state(|s| s.page.next_sibling(t)) {
                break Some(s);
            }
            temporary = with_state(|s| s.page.parent_node(t));
        };
        let Some(s) = sibling else {
            return Ok(Value::NULL);
        };
        node = s;
        result = tw_accept(vm, host, obj, node, what, filter)?;
        if result == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", node)?;
            return Ok(wrap_node_value(vm, node));
        }
    }
}

pub(super) fn tw_previous_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let (root, current, what, filter) = tw_parts(vm, host, obj)?;
    let mut node = current;
    while node != root {
        let mut sibling = with_state(|s| s.page.prev_sibling(node));
        while let Some(s) = sibling {
            node = s;
            let mut result = tw_accept(vm, host, obj, node, what, filter)?;
            while result != 2 {
                let child = with_state(|s| s.page.last_child(node));
                let Some(c) = child else {
                    break;
                };
                node = c;
                result = tw_accept(vm, host, obj, node, what, filter)?;
            }
            if result == 1 {
                set_hidden_node(vm, host, obj, "__ks_current", node)?;
                return Ok(wrap_node_value(vm, node));
            }
            sibling = with_state(|s| s.page.prev_sibling(node));
        }
        if node == root {
            return Ok(Value::NULL);
        }
        let parent = with_state(|s| s.page.parent_node(node));
        let Some(p) = parent else {
            return Ok(Value::NULL);
        };
        node = p;
        if tw_accept(vm, host, obj, node, what, filter)? == 1 {
            set_hidden_node(vm, host, obj, "__ks_current", node)?;
            return Ok(wrap_node_value(vm, node));
        }
    }
    Ok(Value::NULL)
}

pub(super) fn tw_detach(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn install_tree_walker(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let proto = make_proto(vm, None);
    with_state_mut(|s| s.protos.tree_walker = Some(proto));
    install_ctor(vm, host, "TreeWalker", proto, illegal_constructor);
    install_accessor(vm, host, proto, "root", Some(tw_root_getter), None);
    install_accessor(
        vm,
        host,
        proto,
        "currentNode",
        Some(tw_current_getter),
        Some(tw_current_setter),
    );
    install_accessor(vm, host, proto, "whatToShow", Some(tw_what_getter), None);
    install_accessor(vm, host, proto, "filter", Some(tw_filter_getter), None);
    install_method(vm, host, proto, "parentNode", tw_parent_node);
    install_method(vm, host, proto, "firstChild", tw_first_child);
    install_method(vm, host, proto, "lastChild", tw_last_child);
    install_method(vm, host, proto, "previousSibling", tw_previous_sibling);
    install_method(vm, host, proto, "nextSibling", tw_next_sibling);
    install_method(vm, host, proto, "previousNode", tw_previous_node);
    install_method(vm, host, proto, "nextNode", tw_next_node);
    install_method(vm, host, proto, "detach", tw_detach);
    let tw_tag = str_value(vm, "TreeWalker");
    install_symbol_data(vm, host, proto, "toStringTag", tw_tag);

    let iter_proto = make_proto(vm, None);
    install_ctor(vm, host, "NodeIterator", iter_proto, illegal_constructor);
    install_accessor(vm, host, iter_proto, "root", Some(ni_root_getter), None);
    install_accessor(
        vm,
        host,
        iter_proto,
        "referenceNode",
        Some(ni_reference_node_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        iter_proto,
        "pointerBeforeReferenceNode",
        Some(ni_pointer_before_getter),
        None,
    );
    install_accessor(
        vm,
        host,
        iter_proto,
        "whatToShow",
        Some(ni_what_getter),
        None,
    );
    install_accessor(vm, host, iter_proto, "filter", Some(ni_filter_getter), None);
    install_method(vm, host, iter_proto, "nextNode", ni_next_node);
    install_method(vm, host, iter_proto, "previousNode", ni_previous_node);
    install_method(vm, host, iter_proto, "detach", ni_detach);
    let ni_tag = str_value(vm, "NodeIterator");
    install_symbol_data(vm, host, iter_proto, "toStringTag", ni_tag);
    let _ = registry_set(
        vm,
        host,
        "nodeIteratorProto",
        Value::from_object(iter_proto),
    );

    let filter = new_object_with_proto(vm, None);
    for (name, value) in [
        ("SHOW_ALL", 0xFFFF_FFFFu32),
        ("SHOW_ELEMENT", 1),
        ("SHOW_ATTRIBUTE", 2),
        ("SHOW_TEXT", 4),
        ("SHOW_CDATA_SECTION", 8),
        ("SHOW_ENTITY_REFERENCE", 0x10),
        ("SHOW_ENTITY", 0x20),
        ("SHOW_PROCESSING_INSTRUCTION", 0x40),
        ("SHOW_COMMENT", 0x80),
        ("SHOW_DOCUMENT", 0x100),
        ("SHOW_DOCUMENT_TYPE", 0x200),
        ("SHOW_DOCUMENT_FRAGMENT", 0x400),
        ("SHOW_NOTATION", 0x800),
        ("FILTER_ACCEPT", 1),
        ("FILTER_REJECT", 2),
        ("FILTER_SKIP", 3),
    ] {
        install_data(
            vm,
            host,
            filter,
            name,
            Value::from_number(f64::from(value)),
            false,
            true,
            false,
        );
    }
    let global = global_object_id(vm);
    install_data(
        vm,
        host,
        global,
        "NodeFilter",
        Value::from_object(filter),
        true,
        false,
        true,
    );
}
