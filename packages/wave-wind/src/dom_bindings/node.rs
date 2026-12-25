// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Node prototype getters, methods, tree operations and Node prototype install block.

use markup5ever::{LocalName, Namespace, Prefix};
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, type_error, with_state, with_state_mut};
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveNode};

use super::character_data::{is_char_data_node, pi_data_value, value_to_utf16, write_char_data_units};
use super::collections::{bump_dom_epoch, node_child_nodes_live};
use super::document_nodes::stamp_cdata;
use super::helpers::{
    arg, arg_bool, ext_notify_character_data, ext_notify_child_list, first_child_of, get_internal,
    get_prop, is_connected, is_fragment, local_name_string, next_sibling_of, node_children,
    node_kind, parent_of, prev_sibling_of, set_internal, set_reflector_proto, str_of, str_value,
    this_node, wrap_node, wrap_opt,
};
use super::mutation::{dom_insert_before, dom_remove_child, on_subtree_connected};

pub(super) fn node_type(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let ty = with_state(|s| s.page.node_type(node));
    if ty == 3 && get_internal(vm, host, this, "__ks_cdata").is_some() {
        return Ok(Value::from_u32(4));
    }
    Ok(Value::from_u32(u32::from(ty)))
}

pub(super) fn node_name(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let kind = node_kind(vm, node);
    if kind == Some(NodeKind::Text) && get_internal(vm, host, this, "__ks_cdata").is_some() {
        return Ok(str_value(vm, "#cdata-section"));
    }
    if let Some(kind) = kind {
        match kind {
            NodeKind::Element => {
                let (local, is_html) = with_state(|s| {
                    let local = s
                        .page
                        .local_name(node)
                        .cloned()
                        .unwrap_or_else(|| LocalName::from(""));
                    let is_html = s.page.namespace(node).is_some_and(|n| n.is_html());
                    (local, is_html)
                });
                let value = with_state_mut(|s| {
                    let id = s.strings.intern_local_name(vm, local);
                    if is_html {
                        s.strings.upper_js(id)
                    } else {
                        s.strings.lower_js(id)
                    }
                });
                return Ok(value);
            }
            NodeKind::Text => return Ok(with_state(|s| s.strings.text_node_name)),
            NodeKind::Comment => return Ok(with_state(|s| s.strings.comment_node_name)),
            NodeKind::Document if is_fragment(vm, node) => {
                return Ok(with_state(|s| s.strings.frag_node_name));
            }
            NodeKind::Document => return Ok(with_state(|s| s.strings.doc_node_name)),
            NodeKind::DocumentType => {
                let name = with_state(|s| {
                    s.page
                        .doc
                        .doctype_info(node)
                        .map(|d| d.name.clone())
                        .unwrap_or_default()
                });
                return Ok(str_value(vm, &name));
            }
            NodeKind::ShadowRoot => return Ok(str_value(vm, "#document-fragment")),
            NodeKind::ProcessingInstruction => return Ok(str_value(vm, "#processing-instruction")),
        }
    }
    Ok(Value::NULL)
}

pub(super) fn node_owner_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let kind = node_kind(vm, node);
    if kind == Some(NodeKind::Document) && !is_fragment(vm, node) {
        return Ok(Value::NULL);
    }
    let connected_root = with_state(|s| s.page.is_connected(node).then(|| s.page.document_root()));
    if let Some(root) = connected_root {
        return Ok(wrap_node(vm, root));
    }
    if let Some(doc) = get_internal(vm, host, this, "__ks_owner_document") {
        return Ok(doc);
    }
    let root = with_state(|s| s.page.document_root());
    Ok(wrap_node(vm, root))
}

pub(super) fn node_parent_node(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, parent_of(vm, node)))
}

pub(super) fn node_first_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, first_child_of(vm, node)))
}

pub(super) fn node_last_child(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let last = with_state(|s| s.page.last_child(node));
    Ok(wrap_opt(vm, last))
}

pub(super) fn node_next_sibling(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, next_sibling_of(vm, node)))
}

pub(super) fn node_previous_sibling(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(wrap_opt(vm, prev_sibling_of(vm, node)))
}

pub(super) fn node_child_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    node_child_nodes_live(vm, host, this, node)
}

pub(super) fn node_is_connected(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    Ok(if is_connected(vm, node) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn node_text_content(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if matches!(
        node_kind(vm, node),
        Some(NodeKind::Document | NodeKind::DocumentType)
    ) && !is_fragment(vm, node)
    {
        return Ok(Value::NULL);
    }
    if matches!(
        node_kind(vm, node),
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction)
    ) {
        if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
            && v.is_string()
        {
            return Ok(v);
        }
        if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
            return Ok(pi_data_value(vm, host, this, node));
        }
    }
    let text = with_state(|s| s.page.text_content(node));
    Ok(str_value(vm, &text))
}

pub(super) fn node_text_content_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if matches!(
        node_kind(vm, node),
        Some(NodeKind::Document | NodeKind::DocumentType)
    ) && !is_fragment(vm, node)
    {
        return Ok(Value::UNDEFINED);
    }
    if is_char_data_node(vm, node) {
        let value = arg(args, 0);
        let units = if value.is_null() {
            Vec::new()
        } else {
            value_to_utf16(vm, host, value)
        };
        write_char_data_units(vm, host, this, node, &units);
        return Ok(Value::UNDEFINED);
    }
    let value = arg(args, 0);
    let text = if value.is_null() {
        String::new()
    } else {
        str_of(vm, host, value)
    };
    let old_children = node_children(vm, node);
    let old_text = with_state(|s| s.page.data(node).map(str::to_owned));
    let was_char_data = old_text.is_some();
    with_state_mut(|s| {
        s.page.set_text_content(node, &text);
    });
    bump_dom_epoch();
    if let Some(old) = old_text {
        ext_notify_character_data(node, Some(old));
    } else {
        ext_notify_child_list(node, &[], &old_children, None, None);
    }
    let new_children = node_children(vm, node);
    if !was_char_data {
        ext_notify_child_list(node, &new_children, &[], None, None);
        for child in new_children {
            on_subtree_connected(vm, child);
        }
    } else if let Some(child) = new_children.first() {
        on_subtree_connected(vm, *child);
    }
    Ok(Value::UNDEFINED)
}

pub(super) fn node_node_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if matches!(
        node_kind(vm, node),
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction)
    ) {
        if let Some(v) = get_internal(vm, host, this, "__ks_char_utf16")
            && v.is_string()
        {
            return Ok(v);
        }
        if node_kind(vm, node) == Some(NodeKind::ProcessingInstruction) {
            return Ok(pi_data_value(vm, host, this, node));
        }
    }
    let data = with_state(|s| s.page.data(node).map(str::to_owned));
    match data {
        Some(text) => Ok(str_value(vm, &text)),
        None => Ok(Value::NULL),
    }
}

pub(super) fn node_node_value_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let is_char = is_char_data_node(vm, node);
    if !is_char {
        return Ok(Value::UNDEFINED);
    }
    let value = arg(args, 0);
    let units = if value.is_null() {
        Vec::new()
    } else {
        value_to_utf16(vm, host, value)
    };
    write_char_data_units(vm, host, this, node, &units);
    Ok(Value::UNDEFINED)
}

pub(super) fn node_append_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child_val = arg(args, 0);
    let Some(child) = WaveWindState::unwrap_node(vm, child_val) else {
        return Err(type_error(
            "Failed to execute 'appendChild': parameter 1 is not of type 'Node'.",
        ));
    };
    dom_insert_before(vm, host, parent, child, None)?;
    Ok(child_val)
}

pub(super) fn node_insert_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child_val = arg(args, 0);
    let Some(child) = WaveWindState::unwrap_node(vm, child_val) else {
        return Err(type_error(
            "Failed to execute 'insertBefore': parameter 1 is not of type 'Node'.",
        ));
    };
    let ref_val = arg(args, 1);
    let reference = if ref_val.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, ref_val) {
            Some(r) => Some(r),
            None => return Err(type_error("insertBefore reference is not a Node")),
        }
    };
    dom_insert_before(vm, host, parent, child, reference)?;
    Ok(child_val)
}

pub(super) fn node_remove_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let child_val = arg(args, 0);
    let Some(child) = WaveWindState::unwrap_node(vm, child_val) else {
        return Err(type_error(
            "Failed to execute 'removeChild': parameter 1 is not of type 'Node'.",
        ));
    };
    dom_remove_child(vm, host, parent, child)?;
    Ok(child_val)
}

pub(super) fn node_replace_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let new_val = arg(args, 0);
    let old_val = arg(args, 1);
    let Some(new_child) = WaveWindState::unwrap_node(vm, new_val) else {
        return Err(type_error("replaceChild: new child is not a Node"));
    };
    let Some(old_child) = WaveWindState::unwrap_node(vm, old_val) else {
        return Err(type_error("replaceChild: old child is not a Node"));
    };
    if parent_of(vm, old_child) != Some(parent) {
        return Err(JsError::new(
            ErrorKind::Error,
            "The node to be replaced is not a child of this node.",
        ));
    }
    dom_insert_before(vm, host, parent, new_child, Some(old_child))?;
    dom_remove_child(vm, host, parent, old_child)?;
    Ok(old_val)
}

pub(super) fn node_has_child_nodes(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let has = with_state(|s| s.page.has_child_nodes(node));
    Ok(if has { Value::TRUE } else { Value::FALSE })
}

pub(super) fn node_contains(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(other) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Ok(Value::FALSE);
    };
    let result = with_state(|s| s.page.contains(node, other));
    Ok(if result { Value::TRUE } else { Value::FALSE })
}

pub(super) fn node_get_root_node(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let root = with_state(|s| s.page.get_root_node(node));
    Ok(wrap_node(vm, root))
}

pub(super) fn node_is_same_node(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let other = WaveWindState::unwrap_node(vm, arg(args, 0));
    Ok(if other == Some(node) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn nodes_equal(vm: &Vm, a: NodeId, b: NodeId) -> bool {
    if a == b {
        return true;
    }
    let (kind_a, kind_b) = (node_kind(vm, a), node_kind(vm, b));
    if kind_a != kind_b {
        return false;
    }
    match kind_a {
        Some(NodeKind::Text | NodeKind::Comment) => {
            let da = with_state(|s| s.page.data(a).map(str::to_owned));
            let db = with_state(|s| s.page.data(b).map(str::to_owned));
            da == db
        }
        Some(NodeKind::ProcessingInstruction) => {
            let pa = with_state(|s| {
                s.page
                    .doc
                    .pi_info(a)
                    .map(|i| (i.target.clone(), i.data.clone()))
            });
            let pb = with_state(|s| {
                s.page
                    .doc
                    .pi_info(b)
                    .map(|i| (i.target.clone(), i.data.clone()))
            });
            pa == pb
        }
        Some(NodeKind::DocumentType) => {
            let da = with_state(|s| s.page.doc.doctype_info(a).map(|d| d.name.clone()));
            let db = with_state(|s| s.page.doc.doctype_info(b).map(|d| d.name.clone()));
            da == db
        }
        Some(NodeKind::Element) => {
            let (name_a, ns_a, attrs_a) = element_signature(vm, a);
            let (name_b, ns_b, attrs_b) = element_signature(vm, b);
            if name_a != name_b || ns_a != ns_b || attrs_a != attrs_b {
                return false;
            }
            let ca = node_children(vm, a);
            let cb = node_children(vm, b);
            if ca.len() != cb.len() {
                return false;
            }
            ca.iter()
                .zip(cb.iter())
                .all(|(&x, &y)| nodes_equal(vm, x, y))
        }
        Some(NodeKind::Document | NodeKind::ShadowRoot) | None => {
            let ca = node_children(vm, a);
            let cb = node_children(vm, b);
            if ca.len() != cb.len() {
                return false;
            }
            ca.iter()
                .zip(cb.iter())
                .all(|(&x, &y)| nodes_equal(vm, x, y))
        }
    }
}

pub(super) fn element_signature(
    vm: &Vm,
    node: NodeId,
) -> (String, Option<NamespaceId>, Vec<(String, String)>) {
    let name = local_name_string(vm, node).unwrap_or_default();
    let ns = with_state(|s| s.page.namespace(node));
    let attrs = with_state(|s| {
        let mut out = Vec::new();
        if let Some(el) = s.page.doc.element(node) {
            let pool = s.page.doc.attr_pool();
            let strings = s.page.doc.strings();
            for attr in el.attrs(pool) {
                out.push((attr.local.to_string(), strings.get(attr.value).to_owned()));
            }
        }
        out
    });
    (name, ns, attrs)
}

pub(super) fn node_is_equal_node(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(other) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Ok(Value::FALSE);
    };
    Ok(if nodes_equal(vm, node, other) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

pub(super) fn normalize_subtree(vm: &mut Vm, node: NodeId) {
    let mut children = node_children(vm, node);
    // Merge adjacent text nodes and drop empty text nodes.
    let mut i = 0;
    while i < children.len() {
        let child = children[i];
        if node_kind(vm, child) == Some(NodeKind::Text) {
            let data = with_state(|s| s.page.data(child).map(str::to_owned).unwrap_or_default());
            if data.is_empty() {
                let parent = parent_of(vm, child);
                if let Some(p) = parent {
                    let prev = prev_sibling_of(vm, child);
                    let next = next_sibling_of(vm, child);
                    with_state_mut(|s| {
                        s.page.remove_child(p, child);
                    });
                    ext_notify_child_list(p, &[], &[child], prev, next);
                }
                children.remove(i);
                continue;
            }
            if i + 1 < children.len() && node_kind(vm, children[i + 1]) == Some(NodeKind::Text) {
                let next = children[i + 1];
                let next_data =
                    with_state(|s| s.page.data(next).map(str::to_owned).unwrap_or_default());
                let combined = format!("{data}{next_data}");
                let old = with_state_mut(|s| {
                    let old = s.page.data(child).map(str::to_owned);
                    s.page.set_data(child, &combined);
                    old
                });
                ext_notify_character_data(child, old);
                let p = parent_of(vm, next);
                let prev = prev_sibling_of(vm, next);
                let nexts = next_sibling_of(vm, next);
                if let Some(p) = p {
                    with_state_mut(|s| {
                        s.page.remove_child(p, next);
                    });
                    ext_notify_child_list(p, &[], &[next], prev, nexts);
                }
                children.remove(i + 1);
                continue;
            }
        } else {
            normalize_subtree(vm, child);
        }
        i += 1;
    }
}

pub(super) fn node_normalize(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    normalize_subtree(vm, node);
    bump_dom_epoch();
    Ok(Value::UNDEFINED)
}

pub(super) fn node_compare_document_position(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(other) = WaveWindState::unwrap_node(vm, arg(args, 0)) else {
        return Err(type_error("compareDocumentPosition requires a Node"));
    };
    if node == other {
        return Ok(Value::from_i32(0));
    }
    const CONTAINS: i32 = 8;
    const CONTAINED_BY: i32 = 16;
    const PRECEDING: i32 = 2;
    const FOLLOWING: i32 = 4;
    const DISCONNECTED: i32 = 1;
    const IMPLEMENTATION_SPECIFIC: i32 = 32;
    let node_contains_other = with_state(|s| s.page.contains(node, other));
    if node_contains_other {
        return Ok(Value::from_i32(CONTAINED_BY | FOLLOWING));
    }
    let other_contains_node = with_state(|s| s.page.contains(other, node));
    if other_contains_node {
        return Ok(Value::from_i32(CONTAINS | PRECEDING));
    }
    // Same tree? If roots differ, disconnected.
    let root_a = with_state(|s| s.page.get_root_node(node));
    let root_b = with_state(|s| s.page.get_root_node(other));
    if root_a != root_b {
        let key_a = (root_a.raw(), node.raw());
        let key_b = (root_b.raw(), other.raw());
        let side = if key_a < key_b { FOLLOWING } else { PRECEDING };
        return Ok(Value::from_i32(
            DISCONNECTED | IMPLEMENTATION_SPECIFIC | side,
        ));
    }
    // Compare tree order by walking ancestors of both and finding first differing child.
    let mut path_a = Vec::new();
    let mut cur = node;
    while let Some(p) = parent_of(vm, cur) {
        path_a.push(cur);
        cur = p;
    }
    path_a.push(cur);
    let mut path_b = Vec::new();
    let mut cur = other;
    while let Some(p) = parent_of(vm, cur) {
        path_b.push(cur);
        cur = p;
    }
    path_b.push(cur);
    let mut i = path_a.len();
    let mut j = path_b.len();
    let mut common = None;
    while i > 0 && j > 0 && path_a[i - 1] == path_b[j - 1] {
        common = Some(path_a[i - 1]);
        i -= 1;
        j -= 1;
    }
    if let Some(common_parent) = common {
        let child_a = if i > 0 { Some(path_a[i - 1]) } else { None };
        let child_b = if j > 0 { Some(path_b[j - 1]) } else { None };
        if let (Some(a), Some(b)) = (child_a, child_b) {
            let mut c = first_child_of(vm, common_parent);
            while let Some(x) = c {
                if x == a {
                    return Ok(Value::from_i32(FOLLOWING));
                }
                if x == b {
                    return Ok(Value::from_i32(PRECEDING));
                }
                c = next_sibling_of(vm, x);
            }
        }
    }
    Ok(Value::from_i32(
        PRECEDING | FOLLOWING | IMPLEMENTATION_SPECIFIC,
    ))
}

struct ClonedAttr {
    local: LocalName,
    ns: NamespaceId,
    prefix: Option<Prefix>,
    custom_ns: Option<Namespace>,
    value: String,
}

fn clone_element_shallow(node: NodeId) -> NodeId {
    with_state_mut(|s| {
        let data = {
            let Some(el) = s.page.doc.element(node) else {
                return s.page.clone_node(node, false);
            };
            let pool = s.page.doc.attr_pool();
            let strings = s.page.doc.strings();
            let start = el.attr_start;
            let attrs = el
                .attrs(pool)
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let slot = start + i as u32;
                    ClonedAttr {
                        local: a.local.clone(),
                        ns: a.ns,
                        prefix: pool.prefix(slot).cloned(),
                        custom_ns: pool.custom_attr_ns(slot).cloned(),
                        value: strings.get(a.value).to_owned(),
                    }
                })
                .collect::<Vec<_>>();
            (
                el.local_name.clone(),
                el.ns,
                el.prefix().cloned(),
                el.custom_namespace().cloned(),
                attrs,
            )
        };
        let (local, ns, prefix, custom_ns, attrs) = data;
        let cloned = s.page.doc.create_element(local, ns, prefix);
        if ns == NamespaceId::Custom
            && let Some(custom) = custom_ns
        {
            s.page.doc.set_element_custom_namespace(cloned, custom);
        }
        for attr in attrs {
            if attr.ns == NamespaceId::Custom {
                s.page.doc.set_attr_with_custom_ns_public(
                    cloned,
                    attr.local,
                    attr.ns,
                    attr.prefix,
                    attr.custom_ns.as_ref(),
                    &attr.value,
                );
            } else {
                s.page
                    .doc
                    .set_attr(cloned, attr.local, attr.ns, attr.prefix, &attr.value);
            }
        }
        cloned
    })
}

fn copy_document_state(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, from: Value, to: Value) {
    if let Some(obj) = from.as_object()
        && let Some(proto) = vm.heap.header(obj).proto
    {
        set_reflector_proto(vm, to, Some(proto));
    }
    for key in [
        "__ks_content_type",
        "__ks_xml_document",
        "__ks_detached_document",
    ] {
        if let Some(value) = get_internal(vm, host, from, key) {
            set_internal(vm, host, to, key, value);
        }
    }
}

fn clone_attr_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Value, JsError> {
    let Some(obj) = this.as_object() else {
        return Err(type_error("Illegal invocation"));
    };
    let is_attr = get_prop(vm, host, this, "nodeType")
        .ok()
        .and_then(|v| v.as_i32())
        == Some(2);
    if !is_attr {
        return Err(type_error("Illegal invocation"));
    }
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = vm.heap.header(obj).proto.or(vm.intrinsics.object_proto);
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let clone = Value::from_object(id);
    let keys = wind::vm::own_property_keys(vm, host, this)?;
    for key in keys {
        let Some(desc) = wind::vm::get_own_property_desc(vm, host, this, key)? else {
            continue;
        };
        let Some(value) = desc.value else {
            continue;
        };
        let new_desc = PropDesc::data(
            value,
            desc.writable.unwrap_or(false),
            desc.enumerable.unwrap_or(true),
            desc.configurable.unwrap_or(true),
        );
        let _ = wind::vm::define_own_property(vm, host, clone, key, &new_desc)?;
    }
    Ok(clone)
}

pub(super) fn node_clone_node(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let deep = arg_bool(vm, args, 0);
    let Some(node) = WaveWindState::unwrap_node(vm, this) else {
        return clone_attr_object(vm, host, this);
    };
    let kind = node_kind(vm, node);
    let is_doc = kind == Some(NodeKind::Document) && !is_fragment(vm, node);
    let cloned = if is_doc {
        if deep {
            with_state_mut(|s| s.page.clone_node(node, true))
        } else {
            with_state_mut(|s| s.page.doc.create_node(NodeKind::Document))
        }
    } else if kind == Some(NodeKind::Element) && !deep {
        clone_element_shallow(node)
    } else {
        with_state_mut(|s| s.page.clone_node(node, deep))
    };
    let val = wrap_node(vm, cloned);
    if is_doc {
        copy_document_state(vm, host, this, val);
    }
    if get_internal(vm, host, this, "__ks_cdata").is_some() {
        stamp_cdata(vm, host, val);
    }
    Ok(val)
}
