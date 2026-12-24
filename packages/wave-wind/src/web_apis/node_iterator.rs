// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `NodeIterator` registration, traversal and live pointer adjustment.

use wave_dom::NodeId;
use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::{ObjectId, Value};
use wind::vm::{Vm, get_element, set_element};

use crate::state::{make_js_array, with_state};
use crate::traits::WaveNode;

use super::helpers::{
    arg, array_len, bool_val, define_hidden, get_hidden, get_hidden_node, new_object_with_proto,
    registry_get, registry_set, set_hidden, set_hidden_node, this_obj, to_bool, unwrap_node_arg,
    value_to_number, wrap_node_value,
};
use super::tree_walker::tw_filter_node;

pub(super) fn node_iterator_register(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iter: ObjectId) {
    if let Ok(existing) = registry_get(vm, host, "nodeIterators")
        && existing.is_object()
    {
        let len = array_len(vm, host, existing);
        let _ = set_element(
            vm,
            host,
            existing,
            Value::from_i32(len as i32),
            Value::from_object(iter),
            false,
        );
        return;
    }
    let value = Value::from_object(iter);
    let array = make_js_array(vm, host, &[value], None);
    let _ = registry_set(vm, host, "nodeIterators", array);
}

pub(super) fn doc_create_node_iterator_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = unwrap_node_arg(vm, arg(args, 0))?;
    let what = if args.get(1).is_none_or(|v| v.is_undefined()) {
        u32::MAX
    } else {
        let n = value_to_number(vm, host, arg(args, 1)).unwrap_or(0.0);
        if n.is_finite() { n.trunc() as u32 } else { 0 }
    };
    let filter = arg(args, 2);
    let proto = match registry_get(vm, host, "nodeIteratorProto") {
        Ok(v) => v.as_object(),
        Err(_) => None,
    };
    let obj = new_object_with_proto(vm, proto);
    define_hidden(vm, host, obj, "__ks_root", Value::from_u32(root.raw()));
    define_hidden(vm, host, obj, "__ks_what", Value::from_u32(what));
    define_hidden(vm, host, obj, "__ks_filter", filter);
    define_hidden(vm, host, obj, "__ks_reference", Value::from_u32(root.raw()));
    define_hidden(vm, host, obj, "__ks_pointer_before", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_candidate", Value::NULL);
    define_hidden(vm, host, obj, "__ks_candidate_before", Value::TRUE);
    define_hidden(vm, host, obj, "__ks_active", Value::FALSE);
    node_iterator_register(vm, host, obj);
    Ok(Value::from_object(obj))
}

pub(super) fn ni_root_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_root")?;
    Ok(wrap_node_value(vm, node))
}

pub(super) fn ni_reference_node_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let node = get_hidden_node(vm, host, obj, "__ks_reference")?;
    Ok(wrap_node_value(vm, node))
}

pub(super) fn ni_pointer_before_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _: &[Value],
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let value = get_hidden(vm, host, obj, "__ks_pointer_before")?;
    Ok(bool_val(to_bool(vm, value)))
}

pub(super) fn ni_what_getter(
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

pub(super) fn ni_filter_getter(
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

pub(super) fn ni_candidate_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    obj: ObjectId,
) -> Result<Option<NodeId>, JsError> {
    let value = get_hidden(vm, host, obj, "__ks_candidate")?;
    if value.is_nullish() {
        return Ok(None);
    }
    let raw = if let Some(i) = value.as_i32() {
        i as u32
    } else if let Some(f) = value.as_f64() {
        f as u32
    } else {
        return Ok(None);
    };
    Ok(NodeId::from_raw(raw))
}

pub(super) fn next_in_subtree(_vm: &mut Vm, node: NodeId, root: NodeId) -> Option<NodeId> {
    with_state(|s| {
        if let Some(c) = s.page.first_child(node) {
            return Some(c);
        }
        let mut n = node;
        loop {
            if n == root {
                return None;
            }
            if let Some(sib) = s.page.next_sibling(n) {
                return Some(sib);
            }
            match s.page.parent_node(n) {
                Some(p) => n = p,
                None => return None,
            }
        }
    })
}

pub(super) fn prev_in_subtree(_vm: &mut Vm, node: NodeId, root: NodeId) -> Option<NodeId> {
    if node == root {
        return None;
    }
    with_state(|s| {
        if let Some(prev) = s.page.prev_sibling(node) {
            let mut n = prev;
            while let Some(last) = s.page.last_child(n) {
                n = last;
            }
            return Some(n);
        }
        s.page.parent_node(node)
    })
}

pub(super) fn node_iterator_traverse(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    next: bool,
) -> Result<Value, JsError> {
    let obj = this_obj(this)?;
    let root = get_hidden_node(vm, host, obj, "__ks_root")?;
    let what_val = get_hidden(vm, host, obj, "__ks_what")?;
    let what = if let Some(i) = what_val.as_i32() {
        i as u32
    } else if let Some(f) = what_val.as_f64() {
        f as u32
    } else {
        u32::MAX
    };
    let filter = get_hidden(vm, host, obj, "__ks_filter")?;
    let mut cand_node = get_hidden_node(vm, host, obj, "__ks_reference")?;
    let mut cand_before = get_hidden(vm, host, obj, "__ks_pointer_before")
        .map(|v| to_bool(vm, v))
        .unwrap_or(true);
    loop {
        if next {
            if cand_before {
                cand_before = false;
            } else {
                let Some(following) = next_in_subtree(vm, cand_node, root) else {
                    set_hidden(vm, host, obj, "__ks_candidate", Value::NULL)?;
                    return Ok(Value::NULL);
                };
                cand_node = following;
                cand_before = false;
            }
        } else if cand_before {
            let Some(preceding) = prev_in_subtree(vm, cand_node, root) else {
                set_hidden(vm, host, obj, "__ks_candidate", Value::NULL)?;
                return Ok(Value::NULL);
            };
            cand_node = preceding;
            cand_before = true;
        } else {
            cand_before = true;
        }
        set_hidden_node(vm, host, obj, "__ks_candidate", cand_node)?;
        set_hidden(
            vm,
            host,
            obj,
            "__ks_candidate_before",
            bool_val(cand_before),
        )?;
        let result = match tw_filter_node(vm, host, cand_node, what, filter, Some(obj)) {
            Ok(r) => r,
            Err(err) => {
                let _ = set_hidden(vm, host, obj, "__ks_candidate", Value::NULL);
                return Err(err);
            }
        };
        if result == 1 {
            let final_node = ni_candidate_node(vm, host, obj)?.unwrap_or(cand_node);
            let final_before = get_hidden(vm, host, obj, "__ks_candidate_before")
                .map(|v| to_bool(vm, v))
                .unwrap_or(cand_before);
            set_hidden_node(vm, host, obj, "__ks_reference", final_node)?;
            set_hidden(vm, host, obj, "__ks_pointer_before", bool_val(final_before))?;
            return Ok(wrap_node_value(vm, cand_node));
        }
        if let Some(adjusted) = ni_candidate_node(vm, host, obj)? {
            cand_node = adjusted;
        }
        cand_before = get_hidden(vm, host, obj, "__ks_candidate_before")
            .map(|v| to_bool(vm, v))
            .unwrap_or(cand_before);
    }
}

pub(super) fn ni_next_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    node_iterator_traverse(vm, host, this, true)
}

pub(super) fn ni_previous_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    node_iterator_traverse(vm, host, this, false)
}

pub(super) fn ni_detach(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(Value::UNDEFINED)
}

pub(super) fn next_after_subtree_within(
    _vm: &mut Vm,
    removed: NodeId,
    root: NodeId,
) -> Option<NodeId> {
    with_state(|s| {
        let mut n = removed;
        loop {
            if n == root {
                return None;
            }
            if let Some(sib) = s.page.next_sibling(n) {
                return Some(sib);
            }
            match s.page.parent_node(n) {
                Some(p) => n = p,
                None => return None,
            }
        }
    })
}

pub(super) fn adjust_node_pointer(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    removed: NodeId,
    root: NodeId,
    node: NodeId,
    before: bool,
) -> (NodeId, bool) {
    let (removed_is_ancestor, removed_ancestor_of_root) = with_state(|s| {
        (
            s.page.contains(removed, node),
            s.page.contains(removed, root),
        )
    });
    if !removed_is_ancestor || removed_ancestor_of_root {
        return (node, before);
    }
    if before && let Some(next) = next_after_subtree_within(vm, removed, root) {
        return (next, true);
    }
    let prev_sib = with_state(|s| s.page.prev_sibling(removed));
    let new_node = match prev_sib {
        Some(ps) => {
            let mut n = ps;
            while let Some(last) = with_state(|s| s.page.last_child(n)) {
                n = last;
            }
            n
        }
        None => with_state(|s| s.page.parent_node(removed)).unwrap_or(root),
    };
    let _ = host;
    (new_node, false)
}

pub(super) fn node_iterator_pre_remove(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, removed: NodeId) {
    let Ok(iters_val) = registry_get(vm, host, "nodeIterators") else {
        return;
    };
    if !iters_val.is_object() {
        return;
    }
    let len = array_len(vm, host, iters_val);
    for i in 0..len {
        let Ok(iter_val) = get_element(vm, host, iters_val, Value::from_i32(i as i32)) else {
            continue;
        };
        let Some(iter) = iter_val.as_object() else {
            continue;
        };
        let Ok(root) = get_hidden_node(vm, host, iter, "__ks_root") else {
            continue;
        };
        if let Ok(reference) = get_hidden_node(vm, host, iter, "__ks_reference") {
            let before = get_hidden(vm, host, iter, "__ks_pointer_before")
                .map(|v| to_bool(vm, v))
                .unwrap_or(true);
            let (new_ref, new_before) =
                adjust_node_pointer(vm, host, removed, root, reference, before);
            let _ = set_hidden_node(vm, host, iter, "__ks_reference", new_ref);
            let _ = set_hidden(vm, host, iter, "__ks_pointer_before", bool_val(new_before));
        }
        if let Ok(Some(candidate)) = ni_candidate_node(vm, host, iter) {
            let before = get_hidden(vm, host, iter, "__ks_candidate_before")
                .map(|v| to_bool(vm, v))
                .unwrap_or(true);
            let (new_cand, new_before) =
                adjust_node_pointer(vm, host, removed, root, candidate, before);
            let _ = set_hidden_node(vm, host, iter, "__ks_candidate", new_cand);
            let _ = set_hidden(
                vm,
                host,
                iter,
                "__ks_candidate_before",
                bool_val(new_before),
            );
        }
    }
}
