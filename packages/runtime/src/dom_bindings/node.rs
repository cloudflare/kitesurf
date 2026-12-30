// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Node prototype getters, methods, tree operations and Node prototype install block.

use std::collections::HashMap;
use markup5ever::{LocalName, Namespace, Prefix};
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::atom::Atom;
use wind::error::JsError;
use wind::host::{HostHooks, PropDesc};
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm};
use crate::state::{
    WaveWindState, install_accessor, install_data, install_method, make_js_array, type_error,
    with_state, with_state_mut,
};
use crate::strings::with_js_str;
use crate::traits::{WaveCharacterData, WaveDocument, WaveElement, WaveNode, WavePage};

use super::character_data::{
    char_data_append_data, char_data_delete_data, char_data_get, char_data_insert_data,
    char_data_replace_data, char_data_set, is_char_data_node, pi_data_value, value_to_utf16,
    write_char_data_units,
};
use super::collections::{bump_dom_epoch, current_dom_epoch, node_child_nodes_live};
use super::document_fragments::{ShadowMeta, read_shadow_meta, write_shadow_meta};
use super::document_nodes::stamp_cdata;
use super::helpers::{
    arg, arg_bool, arg_str, ext_notify_character_data, ext_notify_child_list, first_child_of,
    get_internal, get_prop, get_prop_bool, global_proto, global_value, is_connected, is_fragment,
    local_name_string, next_sibling_of, node_children, node_kind, parent_of, prev_sibling_of,
    set_internal, set_reflector_proto, str_of, str_value, this_node, throw_dom_exception,
    try_str_of, wrap_node, wrap_opt,
};

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";
use super::mutation::{
    dom_insert_before, dom_remove_child, on_subtree_connected, parse_html_fragment_nodes,
    validate_insert_args,
};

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
                let qualified = element_qualified_name(node);
                let is_html_ns =
                    with_state(|s| s.page.namespace(node).is_some_and(|n| n.is_html()));
                let value = if is_html_ns && node_in_html_document(vm, host, this, node) {
                    qualified.to_ascii_uppercase()
                } else {
                    qualified
                };
                return Ok(str_value(vm, &value));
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
    let old_child_text =
        if old_children.len() == 1 && node_kind(vm, old_children[0]) == Some(NodeKind::Text) {
            with_state(|s| s.page.data(old_children[0]).map(str::to_owned))
        } else {
            None
        };
    with_state_mut(|s| {
        s.page.set_text_content(node, &text);
    });
    bump_dom_epoch();
    let new_children = node_children(vm, node);
    if old_children == new_children {
        let changed = old_child_text.is_some()
            && old_children.len() == 1
            && node_kind(vm, old_children[0]) == Some(NodeKind::Text);
        if changed {
            ext_notify_child_list(node, &new_children, &old_children, None, None);
        }
        // textContent only inserts Text nodes, which never carry script/style hooks.
        sync_after_child_change(vm, host, node);
        return Ok(Value::UNDEFINED);
    }
    let added: Vec<NodeId> = new_children
        .iter()
        .copied()
        .filter(|child| !old_children.contains(child))
        .collect();
    let removed: Vec<NodeId> = old_children
        .iter()
        .copied()
        .filter(|child| !new_children.contains(child))
        .collect();
    if !added.is_empty() || !removed.is_empty() {
        ext_notify_child_list(node, &added, &removed, None, None);
    }
    for child in new_children {
        if node_kind(vm, child) == Some(NodeKind::Element) {
            on_subtree_connected(vm, child);
        }
    }
    sync_after_child_change(vm, host, node);
    Ok(Value::UNDEFINED)
}

/// Returns `(is_style, is_script, has_pending_scripts)` for an HTML parent in one state borrow.
fn html_style_script_flags(node: NodeId) -> (bool, bool, bool) {
    with_state(|s| {
        let is_html = s.page.namespace(node).is_some_and(|ns| ns.is_html());
        let (is_style, is_script) = if is_html {
            match s.page.local_name(node) {
                Some(name) => {
                    let text: &str = name.as_ref();
                    (text == "style", text == "script")
                }
                None => (false, false),
            }
        } else {
            (false, false)
        };
        (is_style, is_script, !s.pending_scripts.is_empty())
    })
}

/// Runs style/script side effects after mutating `node`'s children with one state borrow.
fn sync_after_child_change(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let (is_style, is_script, pending) = html_style_script_flags(node);
    if is_style {
        invalidate_style_for_node(vm, host, node);
    }
    let queued = is_script && queue_script_node(vm, node);
    if queued || pending {
        crate::run_sync_scripts(vm, host);
    }
}

pub(super) fn invalidate_style_sheet_if_style(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
) {
    let is_style = with_state(|s| {
        s.page.namespace(node).is_some_and(|ns| ns.is_html())
            && s.page.local_name(node).is_some_and(|n| {
                let s: &str = n.as_ref();
                s == "style"
            })
    });
    if is_style {
        invalidate_style_for_node(vm, host, node);
    }
}

fn invalidate_style_for_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, node: NodeId) {
    let Some(global) = vm.global_object else {
        return;
    };
    let Ok(registry) = get_prop(vm, host, Value::from_object(global), "__ks_webapis") else {
        return;
    };
    if !registry.is_object() {
        return;
    }
    let key = vm.intern(&format!("node_sheet_{}", node.raw()));
    let _ = wind::vm::delete_property(vm, host, registry, key);
}

pub(super) fn queue_script_parent_if_needed(vm: &mut Vm, parent: NodeId) {
    let is_script = with_state(|s| {
        s.page.namespace(parent).is_some_and(|ns| ns.is_html())
            && s.page.local_name(parent).is_some_and(|n| {
                let s: &str = n.as_ref();
                s == "script"
            })
    });
    if is_script {
        let _ = queue_script_node(vm, parent);
    }
}

fn queue_script_node(vm: &mut Vm, parent: NodeId) -> bool {
    if !is_connected(vm, parent) {
        return false;
    }
    with_state_mut(|s| {
        if s.pending_scripts.contains(&parent) {
            return false;
        }
        s.pending_scripts.push(parent);
        true
    })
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

fn hierarchy_error(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, message: &str) -> JsError {
    throw_dom_exception(vm, host, "HierarchyRequestError", message)
}

fn document_has_child_kind(vm: &Vm, parent: NodeId, kind: NodeKind) -> bool {
    node_children(vm, parent)
        .into_iter()
        .any(|child| node_kind(vm, child) == Some(kind))
}

fn document_has_doctype_after(vm: &Vm, parent: NodeId, reference: NodeId) -> bool {
    let children = node_children(vm, parent);
    let Some(pos) = children.iter().position(|&child| child == reference) else {
        return false;
    };
    children[pos + 1..]
        .iter()
        .any(|&child| node_kind(vm, child) == Some(NodeKind::DocumentType))
}

fn document_has_element_before(vm: &Vm, parent: NodeId, reference: NodeId) -> bool {
    let children = node_children(vm, parent);
    let Some(pos) = children.iter().position(|&child| child == reference) else {
        return false;
    };
    children[..pos]
        .iter()
        .any(|&child| node_kind(vm, child) == Some(NodeKind::Element))
}

fn document_cannot_take_element(vm: &Vm, parent: NodeId, reference: Option<NodeId>) -> bool {
    if document_has_child_kind(vm, parent, NodeKind::Element) {
        return true;
    }
    let Some(reference) = reference else {
        return false;
    };
    if node_kind(vm, reference) == Some(NodeKind::DocumentType) {
        return true;
    }
    document_has_doctype_after(vm, parent, reference)
}

fn fragment_child_counts(vm: &Vm, node: NodeId) -> (usize, bool) {
    let mut elements = 0usize;
    let mut has_text = false;
    for child in node_children(vm, node) {
        match node_kind(vm, child) {
            Some(NodeKind::Element) => elements += 1,
            Some(NodeKind::Text) => has_text = true,
            _ => {}
        }
    }
    (elements, has_text)
}

fn validate_document_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    node: NodeId,
    reference: Option<NodeId>,
    is_fragment_node: bool,
) -> Result<(), JsError> {
    if is_fragment_node {
        let (elements, has_text) = fragment_child_counts(vm, node);
        if elements > 1 || has_text {
            return Err(hierarchy_error(
                vm,
                host,
                "A DocumentFragment with text or multiple elements cannot be inserted into a document.",
            ));
        }
        if elements == 1 && document_cannot_take_element(vm, parent, reference) {
            return Err(hierarchy_error(
                vm,
                host,
                "The document already has a root element or a conflicting child.",
            ));
        }
        return Ok(());
    }
    match node_kind(vm, node) {
        Some(NodeKind::Element) => {
            if document_cannot_take_element(vm, parent, reference) {
                return Err(hierarchy_error(
                    vm,
                    host,
                    "The document already has a root element or a conflicting child.",
                ));
            }
        }
        Some(NodeKind::DocumentType) => {
            if document_has_child_kind(vm, parent, NodeKind::DocumentType) {
                return Err(hierarchy_error(
                    vm,
                    host,
                    "The document already has a doctype.",
                ));
            }
            let conflict = match reference {
                Some(reference) => document_has_element_before(vm, parent, reference),
                None => document_has_child_kind(vm, parent, NodeKind::Element),
            };
            if conflict {
                return Err(hierarchy_error(
                    vm,
                    host,
                    "A doctype cannot be inserted after the document element.",
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn pre_insert_validity(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    node: NodeId,
    reference: Option<NodeId>,
) -> Result<(), JsError> {
    let (parent_kind, contains, reference_ok, kind, is_fragment_node, parent_is_doc) =
        with_state(|s| {
            let parent_kind = s.page.doc.links(parent).map(|l| l.kind);
            let kind = s.page.doc.links(node).map(|l| l.kind);
            let contains = node == parent
                || (s.page.first_child(node).is_some() && s.page.contains(node, parent));
            let reference_ok = match reference {
                Some(reference) => s.page.parent_node(reference) == Some(parent),
                None => true,
            };
            let is_fragment_node = kind == Some(NodeKind::ShadowRoot)
                || (kind == Some(NodeKind::Document) && s.page.is_fragment(node));
            let parent_is_doc =
                parent_kind == Some(NodeKind::Document) && !s.page.is_fragment(parent);
            (
                parent_kind,
                contains,
                reference_ok,
                kind,
                is_fragment_node,
                parent_is_doc,
            )
        });
    if !matches!(
        parent_kind,
        Some(NodeKind::Element | NodeKind::Document | NodeKind::ShadowRoot)
    ) {
        return Err(hierarchy_error(
            vm,
            host,
            "Node can only have children if it is a Document, DocumentFragment, or Element.",
        ));
    }
    if contains {
        return Err(hierarchy_error(
            vm,
            host,
            "The new child is an ancestor of the parent node.",
        ));
    }
    if !reference_ok {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotFoundError",
            "The reference child is not a child of this node.",
        ));
    }
    let allowed = is_fragment_node
        || matches!(
            kind,
            Some(
                NodeKind::Element
                    | NodeKind::Text
                    | NodeKind::Comment
                    | NodeKind::ProcessingInstruction
                    | NodeKind::DocumentType
            )
        );
    if !allowed {
        return Err(hierarchy_error(
            vm,
            host,
            "The node cannot be inserted in this parent node.",
        ));
    }
    if kind == Some(NodeKind::Text) && parent_is_doc {
        return Err(hierarchy_error(
            vm,
            host,
            "A Text node cannot be inserted into a document.",
        ));
    }
    if kind == Some(NodeKind::DocumentType) && !parent_is_doc {
        return Err(hierarchy_error(
            vm,
            host,
            "A doctype can only be inserted into a document.",
        ));
    }
    if parent_is_doc {
        return validate_document_child(vm, host, parent, node, reference, is_fragment_node);
    }
    Ok(())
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
    pre_insert_validity(vm, host, parent, child, None)?;
    let fragment_children = with_state(|s| {
        if s.page.is_fragment(child) {
            s.page.child_nodes(child)
        } else {
            Vec::new()
        }
    });
    dom_insert_before(vm, host, parent, child, None)?;
    if !fragment_children.is_empty() {
        ext_notify_child_list(child, &[], &fragment_children, None, None);
    }
    sync_after_child_change(vm, host, parent);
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
    if args.len() < 2 {
        return Err(type_error(
            "Failed to execute 'insertBefore': 2 arguments required.",
        ));
    }
    let ref_val = arg(args, 1);
    let reference = if ref_val.is_nullish() {
        None
    } else {
        match WaveWindState::unwrap_node(vm, ref_val) {
            Some(r) => Some(r),
            None => return Err(type_error("insertBefore reference is not a Node")),
        }
    };
    pre_insert_validity(vm, host, parent, child, reference)?;
    let fragment_children = with_state(|s| {
        if s.page.is_fragment(child) {
            s.page.child_nodes(child)
        } else {
            Vec::new()
        }
    });
    dom_insert_before(vm, host, parent, child, reference)?;
    if !fragment_children.is_empty() {
        ext_notify_child_list(child, &[], &fragment_children, None, None);
    }
    sync_after_child_change(vm, host, parent);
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
    pre_insert_validity(vm, host, parent, new_child, Some(old_child))?;
    if new_child == old_child {
        let prev = prev_sibling_of(vm, old_child);
        let next = next_sibling_of(vm, old_child);
        with_state_mut(|s| {
            s.page.remove_child(parent, old_child);
            s.page.insert_before(parent, old_child, next);
        });
        bump_dom_epoch();
        ext_notify_child_list(parent, &[], &[old_child], prev, next);
        ext_notify_child_list(parent, &[old_child], &[], prev, next);
        return Ok(old_val);
    }
    if let Some(old_parent) = parent_of(vm, new_child) {
        let prev = prev_sibling_of(vm, new_child);
        let next = next_sibling_of(vm, new_child);
        with_state_mut(|s| {
            s.page.remove_child(old_parent, new_child);
        });
        ext_notify_child_list(old_parent, &[], &[new_child], prev, next);
    }
    let fragment_children = with_state(|s| {
        if s.page.is_fragment(new_child) {
            s.page.child_nodes(new_child)
        } else {
            Vec::new()
        }
    });
    if !fragment_children.is_empty() {
        let prev = prev_sibling_of(vm, old_child);
        let next = next_sibling_of(vm, old_child);
        with_state_mut(|s| {
            s.page.remove_child(parent, old_child);
            for &child in &fragment_children {
                s.page.remove_child(new_child, child);
                s.page.insert_before(parent, child, next);
            }
        });
        bump_dom_epoch();
        ext_notify_child_list(new_child, &[], &fragment_children, None, None);
        ext_notify_child_list(parent, &fragment_children, &[old_child], prev, next);
        for &child in &fragment_children {
            on_subtree_connected(vm, child);
        }
    } else {
        let prev = prev_sibling_of(vm, old_child);
        let next = next_sibling_of(vm, old_child);
        with_state_mut(|s| {
            s.page.remove_child(parent, old_child);
            s.page.insert_before(parent, new_child, next);
        });
        bump_dom_epoch();
        ext_notify_child_list(parent, &[new_child], &[old_child], prev, next);
        on_subtree_connected(vm, new_child);
    }
    let in_main = super::collections::is_in_main_document(vm, parent);
    if in_main {
        super::named_props::unregister_named_subtree(vm, host, old_child);
        super::named_props::register_named_subtree(vm, host, new_child);
    }
    sync_after_child_change(vm, host, parent);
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
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let options = arg(args, 0);
    let composed = options.is_object() && get_prop_bool(vm, host, options, "composed");
    let root = with_state(|s| {
        let mut cur = s.page.get_root_node(node);
        if composed {
            while let Some(data) = s.page.doc.shadow_root_data(cur) {
                cur = s.page.get_root_node(data.host);
            }
        }
        cur
    });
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
    let mut stack = vec![(a, b)];
    while let Some((a, b)) = stack.pop() {
        if a == b {
            continue;
        }
        let (kind_a, kind_b) = (node_kind(vm, a), node_kind(vm, b));
        if kind_a != kind_b {
            return false;
        }
        match kind_a {
            Some(NodeKind::Text | NodeKind::Comment) => {
                let da = with_state(|s| s.page.data(a).map(str::to_owned));
                let db = with_state(|s| s.page.data(b).map(str::to_owned));
                if da != db {
                    return false;
                }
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
                if pa != pb {
                    return false;
                }
            }
            Some(NodeKind::DocumentType) => {
                let da = with_state(|s| {
                    s.page
                        .doc
                        .doctype_info(a)
                        .map(|d| (d.name.clone(), d.public_id.clone(), d.system_id.clone()))
                });
                let db = with_state(|s| {
                    s.page
                        .doc
                        .doctype_info(b)
                        .map(|d| (d.name.clone(), d.public_id.clone(), d.system_id.clone()))
                });
                if da != db {
                    return false;
                }
            }
            _ => {
                if kind_a == Some(NodeKind::Element) {
                    let (name_a, ns_a, prefix_a, attrs_a) = element_signature(vm, a);
                    let (name_b, ns_b, prefix_b, attrs_b) = element_signature(vm, b);
                    if name_a != name_b
                        || ns_a != ns_b
                        || prefix_a != prefix_b
                        || attrs_a != attrs_b
                    {
                        return false;
                    }
                }
                let ca = node_children(vm, a);
                let cb = node_children(vm, b);
                if ca.len() != cb.len() {
                    return false;
                }
                stack.extend(ca.into_iter().zip(cb));
            }
        }
    }
    true
}

pub(super) fn element_signature(
    vm: &Vm,
    node: NodeId,
) -> (
    String,
    Option<String>,
    Option<String>,
    Vec<(String, String, String)>,
) {
    let name = local_name_string(vm, node).unwrap_or_default();
    let (ns, prefix, attrs) = with_state(|s| {
        let ns = s.page.doc.element_namespace(node).map(|n| n.to_string());
        let prefix = s
            .page
            .doc
            .element(node)
            .and_then(|el| el.prefix())
            .map(|p| p.to_string());
        let mut out = Vec::new();
        if let Some(el) = s.page.doc.element(node) {
            let pool = s.page.doc.attr_pool();
            let strings = s.page.doc.strings();
            for (rel, attr) in el.attrs(pool).iter().enumerate() {
                let slot = el.attr_start + rel as u32;
                let attr_ns = match attr.name.ns() {
                    NamespaceId::Custom => pool
                        .custom_attr_ns(slot)
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                    other => super::element_attrs::namespace_uri_for(other).unwrap_or_default(),
                };
                out.push((
                    pool.names.name(attr.name).to_string(),
                    attr_ns,
                    strings.get(attr.value).to_owned(),
                ));
            }
        }
        out.sort();
        (ns, prefix, out)
    });
    (name, ns, prefix, attrs)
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

pub(super) fn normalize_subtree(vm: &mut Vm, root: NodeId) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        normalize_node_children(vm, node, &mut stack);
    }
}

fn normalize_node_children(vm: &mut Vm, node: NodeId, stack: &mut Vec<NodeId>) {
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
            stack.push(child);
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
                        local: pool.names.name(a.name).clone(),
                        ns: a.name.ns(),
                        prefix: pool.prefix(slot).cloned(),
                        custom_ns: pool.custom_attr_ns(slot).cloned(),
                        value: strings.get(a.value).to_owned(),
                    }
                })
                .collect::<Vec<_>>();
            (
                s.page.doc.tag_name(el).clone(),
                el.ns(),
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
                s.page.doc.set_attr_with_custom_ns(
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

pub(super) fn clone_node_with_clonable_shadows(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    deep: bool,
) -> NodeId {
    if is_fragment(vm, node) {
        let frag = with_state_mut(|s| s.page.create_document_fragment());
        if deep {
            let children = with_state(|s| s.page.child_nodes(node));
            for child in children {
                let cloned = clone_node_with_clonable_shadows(vm, host, child, true);
                let _ = with_state_mut(|s| s.page.append_child(frag, cloned));
            }
        }
        return frag;
    }
    let kind = node_kind(vm, node);
    let cloned = if kind == Some(NodeKind::Element) && !deep {
        clone_element_shallow(node)
    } else {
        with_state_mut(|s| s.page.clone_node(node, deep))
    };
    sync_clonable_roots(vm, host, node, cloned, deep);
    cloned
}

fn copy_form_control_clone_state(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: NodeId,
    cloned: NodeId,
) {
    let copied = with_state_mut(|s| {
        let state = s.page.doc.form_control_state(source).cloned()?;
        if let Some(dst) = s.page.doc.ensure_form_control_state(cloned) {
            *dst = state;
        }
        Some(())
    });
    let _ = copied;
    let src_val = wrap_node(vm, source);
    let dst_val = wrap_node(vm, cloned);
    for key in [
        "__ks_checked",
        "__ks_indeterminate",
        "__ks_range_set",
        "__ks_sel_dir",
        "__ks_input_files",
    ] {
        if let Some(val) = get_internal(vm, host, src_val, key) {
            set_internal(vm, host, dst_val, key, val);
        }
    }
}

fn sync_clonable_roots(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: NodeId,
    cloned: NodeId,
    deep: bool,
) {
    let mut stack = vec![(source, cloned, deep)];
    while let Some((source, cloned, deep)) = stack.pop() {
        sync_one_clonable(vm, host, source, cloned, deep, &mut stack);
    }
}

fn sync_one_clonable(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: NodeId,
    cloned: NodeId,
    deep: bool,
    stack: &mut Vec<(NodeId, NodeId, bool)>,
) {
    copy_clonable_shadow_root(vm, host, source, cloned);
    copy_form_control_clone_state(vm, host, source, cloned);
    let is_script = with_state(|s| {
        s.page.namespace(source).is_some_and(|ns| ns.is_html())
            && s.page.local_name(source).is_some_and(|name| {
                let text: &str = name.as_ref();
                text == "script"
            })
    });
    if is_script && crate::script_started(source) {
        crate::mark_script_started(cloned);
    }
    if !deep {
        return;
    }
    let (src_template, dst_template) = with_state(|s| {
        (
            s.page.doc.template_contents(source),
            s.page.doc.template_contents(cloned),
        )
    });
    if let (Some(src_template), Some(dst_template)) = (src_template, dst_template) {
        sync_clonable_children(src_template, dst_template, stack);
    }
    sync_clonable_children(source, cloned, stack);
}

fn sync_clonable_children(
    source_parent: NodeId,
    cloned_parent: NodeId,
    stack: &mut Vec<(NodeId, NodeId, bool)>,
) {
    let (source_children, cloned_children) = with_state(|s| {
        (
            s.page.doc.children(source_parent),
            s.page.doc.children(cloned_parent),
        )
    });
    if source_children.len() != cloned_children.len() {
        return;
    }
    for (source, cloned) in source_children.into_iter().zip(cloned_children) {
        stack.push((source, cloned, true));
    }
}

fn clone_shadow_subtree(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: NodeId) -> NodeId {
    let cloned = with_state_mut(|s| s.page.clone_node(source, true));
    sync_clonable_roots(vm, host, source, cloned, true);
    cloned
}

fn copy_clonable_shadow_root(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: NodeId,
    cloned: NodeId,
) {
    let source_shadow = with_state(|s| {
        let shadow = s.page.doc.element(source).and_then(|el| el.shadow_root())?;
        let mode = s.page.doc.shadow_root_data(shadow).map(|data| data.mode)?;
        Some((shadow, mode))
    });
    let Some((source_shadow, mode)) = source_shadow else {
        return;
    };
    if with_state(|s| {
        s.page
            .doc
            .element(cloned)
            .and_then(|el| el.shadow_root())
            .is_some()
    }) {
        return;
    }
    let meta = read_shadow_meta(vm, host, source_shadow);
    if !meta.clonable {
        return;
    }
    let Some(new_shadow) = with_state_mut(|s| s.page.doc.attach_shadow(cloned, mode)) else {
        return;
    };
    write_shadow_meta(
        vm,
        host,
        cloned,
        new_shadow,
        ShadowMeta {
            imperative: true,
            ..meta
        },
    );
    let children = with_state(|s| s.page.doc.children(source_shadow));
    for child in children {
        let child_clone = clone_shadow_subtree(vm, host, child);
        let _ = with_state_mut(|s| s.page.append_child(new_shadow, child_clone));
    }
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
    if kind == Some(NodeKind::ShadowRoot) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NotSupportedError",
            "Shadow roots cannot be cloned.",
        ));
    }
    let is_doc = kind == Some(NodeKind::Document) && !is_fragment(vm, node);
    let cloned = if is_doc {
        if deep {
            let cloned = with_state_mut(|s| s.page.clone_node(node, true));
            sync_clonable_roots(vm, host, node, cloned, true);
            cloned
        } else {
            with_state_mut(|s| s.page.doc.create_node(NodeKind::Document))
        }
    } else {
        clone_node_with_clonable_shadows(vm, host, node, deep)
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

fn element_qualified_name(node: NodeId) -> String {
    with_state(|s| {
        let local = s
            .page
            .local_name(node)
            .map(|name| name.to_string())
            .unwrap_or_default();
        let prefix = s
            .page
            .doc
            .element(node)
            .and_then(|el| el.prefix())
            .map(|prefix| prefix.to_string())
            .filter(|prefix| !prefix.is_empty());
        match prefix {
            Some(prefix) => format!("{prefix}:{local}"),
            None => local,
        }
    })
}

fn node_in_html_document(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> bool {
    let (root, main_root, main_xml, root_is_doc, root_is_fragment) = with_state(|s| {
        let root = s.page.get_root_node(node);
        let main_root = s.page.document_root();
        let root_is_doc = s.page.node_type(root) == 9;
        let root_is_fragment = s.page.is_fragment(root);
        (
            root,
            main_root,
            s.page.doc.is_xml(),
            root_is_doc,
            root_is_fragment,
        )
    });
    if root == main_root {
        return !main_xml;
    }
    if root_is_doc && !root_is_fragment {
        let doc_val = with_state_mut(|s| s.wrap_node(vm, root));
        return get_internal(vm, host, doc_val, "__ks_xml_document").is_none();
    }
    if let Some(doc) = get_internal(vm, host, this, "__ks_owner_document") {
        return get_internal(vm, host, doc, "__ks_xml_document").is_none();
    }
    !main_xml
}

fn element_tag_name_override(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let qualified = element_qualified_name(node);
    let is_html_ns = with_state(|s| s.page.namespace(node).is_some_and(|n| n.is_html()));
    let value = if is_html_ns && node_in_html_document(vm, host, this, node) {
        qualified.to_ascii_uppercase()
    } else {
        qualified
    };
    Ok(str_value(vm, &value))
}

fn node_base_uri(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    if this.as_object().is_none() {
        return Err(type_error("Illegal invocation"));
    }
    if WaveWindState::unwrap_node(vm, this).is_none() {
        let node_type = get_prop(vm, host, this, "nodeType")?;
        let is_attr = node_type.as_i32() == Some(2) || node_type.as_f64() == Some(2.0);
        if !is_attr {
            return Err(type_error("Illegal invocation"));
        }
    }
    let url = with_state(|s| s.url.to_string());
    Ok(str_value(vm, &url))
}

fn element_class_list_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let value = arg_str(vm, host, args, 0);
    let old = with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from("class"))
            .map(|(_, value)| value.to_owned())
    });
    with_state_mut(|s| {
        let _ = s.page.set_attribute(node, LocalName::from("class"), &value);
    });
    crate::observers::notify_attribute(node, "class", old);
    Ok(Value::UNDEFINED)
}

// ---------------------------------------------------------------------------
// Late DOM overrides: HTMLCollection-backed getters and post-web_apis fixes.
// ---------------------------------------------------------------------------

const HC_PREFIX: &str = "__ks_hc_";

fn hc_parse_index(name: &str) -> Option<u32> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 || !bytes.iter().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let n = name.parse::<u64>().ok()?;
    if n >= u64::from(u32::MAX) {
        return None;
    }
    Some(n as u32)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HcKey {
    Internal,
    Target,
    Length,
    Index(u32),
    Other,
}

/// Classifies a proxy key without allocating for internal, `length`, target and index keys.
fn hc_key_info(vm: &Vm, key: Value) -> HcKey {
    if !key.is_string() {
        return HcKey::Other;
    }
    with_js_str(vm, key, |text| {
        if text.starts_with(HC_PREFIX) {
            HcKey::Internal
        } else if text == "__ks_col_target" {
            HcKey::Target
        } else if text == "length" {
            HcKey::Length
        } else if let Some(idx) = hc_parse_index(text) {
            HcKey::Index(idx)
        } else {
            HcKey::Other
        }
    })
}

fn hc_is_internal_key(vm: &Vm, key: Value) -> bool {
    key.is_string() && with_js_str(vm, key, |s| s.starts_with(HC_PREFIX))
}

fn hc_get_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    key: Value,
) -> Result<Value, JsError> {
    if let Some(sym) = key.as_symbol() {
        return wind::vm::get_property(vm, host, target, Atom::from_symbol(sym));
    }
    let text = if key.is_string() {
        str_of(vm, host, key)
    } else {
        return Ok(Value::UNDEFINED);
    };
    let atom = vm.intern(&text);
    wind::vm::get_property(vm, host, target, atom)
}

fn hc_has_own(target: Value, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, key: Value) -> bool {
    if hc_is_internal_key(vm, key) {
        return false;
    }
    wind::vm::get_own_property_desc(vm, host, target, key)
        .ok()
        .flatten()
        .is_some()
}

fn hc_items_len(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> u32 {
    get_internal(vm, host, target, "__ks_hc_len")
        .and_then(|v| v.as_f64())
        .map(|n| n.max(0.0) as u32)
        .unwrap_or(0)
}

fn hc_named_lookup(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    name: &str,
) -> Option<Value> {
    let names = get_internal(vm, host, target, "__ks_hc_names")?;
    let vals = get_internal(vm, host, target, "__ks_hc_vals")?;
    if !names.is_object() || !vals.is_object() {
        return None;
    }
    let len_atom = vm.intern("length");
    let len = wind::vm::get_property(vm, host, names, len_atom)
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
        .max(0.0) as u32;
    for i in 0..len {
        let item = wind::vm::get_element(vm, host, names, Value::from_u32(i)).ok()?;
        if item.is_string() && str_of(vm, host, item) == name {
            return wind::vm::get_element(vm, host, vals, Value::from_u32(i)).ok();
        }
    }
    None
}

fn hc_collect_nodes(kind: &str, root: NodeId, arg: &str) -> Vec<NodeId> {
    match kind {
        "children" => with_state(|s| s.page.element_children(root)),
        "class" => with_state(|s| s.page.get_elements_by_class_name(root, arg)),
        "tag" => {
            let all = with_state(|s| s.page.get_elements_by_tag_name(root, "*"));
            if arg == "*" {
                return all;
            }
            let lower = arg.to_ascii_lowercase();
            with_state(|s| {
                let is_xml = s.page.doc.is_xml();
                all.into_iter()
                    .filter(|&node| {
                        let Some(el) = s.page.doc.element(node) else {
                            return false;
                        };
                        let local: &str = s.page.doc.tag_name(el).as_ref();
                        let prefix = el.prefix().filter(|p| !p.is_empty()).map(|p| {
                            let text: &str = p.as_ref();
                            text
                        });
                        let wanted = if el.ns().is_html() && !is_xml {
                            lower.as_str()
                        } else {
                            arg
                        };
                        match prefix {
                            Some(prefix) => match wanted.split_once(':') {
                                Some((p, l)) => p == prefix && l == local,
                                None => false,
                            },
                            None => wanted == local,
                        }
                    })
                    .collect()
            })
        }
        "table_bodies" => with_state(|s| {
            s.page
                .element_children(root)
                .into_iter()
                .filter(|&c| {
                    s.page.namespace(c).is_some_and(|ns| ns.is_html())
                        && s.page.local_name(c).is_some_and(|n| {
                            let name: &str = n.as_ref();
                            name.eq_ignore_ascii_case("tbody")
                        })
                })
                .collect()
        }),
        "table_rows" => with_state(|s| {
            let mut out = Vec::new();
            for child in s.page.element_children(root) {
                let Some(local) = s.page.local_name(child) else {
                    continue;
                };
                let is_html = s.page.namespace(child).is_some_and(|ns| ns.is_html());
                let local: &str = local.as_ref();
                if is_html && matches!(local, "thead" | "tbody" | "tfoot") {
                    out.extend(s.page.element_children(child).into_iter().filter(|&r| {
                        s.page.local_name(r).is_some_and(|n| {
                            let name: &str = n.as_ref();
                            name.eq_ignore_ascii_case("tr")
                        })
                    }));
                } else if local.eq_ignore_ascii_case("tr") {
                    out.push(child);
                }
            }
            out
        }),
        "section_rows" => with_state(|s| {
            s.page
                .element_children(root)
                .into_iter()
                .filter(|&c| {
                    s.page.local_name(c).is_some_and(|n| {
                        let name: &str = n.as_ref();
                        name.eq_ignore_ascii_case("tr")
                    })
                })
                .collect()
        }),
        "row_cells" => with_state(|s| {
            s.page
                .element_children(root)
                .into_iter()
                .filter(|&c| {
                    s.page.local_name(c).is_some_and(|n| {
                        let name: &str = n.as_ref();
                        name.eq_ignore_ascii_case("td") || name.eq_ignore_ascii_case("th")
                    })
                })
                .collect()
        }),
        _ => Vec::new(),
    }
}

fn hc_named_pairs(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    nodes: &[NodeId],
) -> Vec<(String, Value)> {
    let id_key = LocalName::from("id");
    let name_key = LocalName::from("name");
    let mut out: Vec<(String, Value)> = Vec::new();
    for &node in nodes {
        let (id, name) = with_state(|s| {
            let id = s
                .page
                .get_attribute(node, &id_key)
                .map(|(_, v)| v.to_owned())
                .filter(|v| !v.is_empty());
            let is_html = s.page.namespace(node).is_some_and(|ns| ns.is_html());
            let name = if is_html {
                s.page
                    .get_attribute(node, &name_key)
                    .map(|(_, v)| v.to_owned())
                    .filter(|v| !v.is_empty())
            } else {
                None
            };
            (id, name)
        });
        if let Some(id) = id
            && hc_parse_index(&id).is_none()
            && !out.iter().any(|(n, _)| *n == id)
        {
            let value = wrap_node(vm, node);
            out.push((id, value));
        }
        if let Some(name) = name
            && hc_parse_index(&name).is_none()
            && !out.iter().any(|(n, _)| *n == name)
        {
            let value = wrap_node(vm, node);
            out.push((name, value));
        }
    }
    out
}

fn hc_refresh(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> Result<(), JsError> {
    let Some(stored) = get_internal(vm, host, target, "__ks_hc_epoch") else {
        return Ok(());
    };
    let stored = stored.as_f64().unwrap_or(-1.0);
    let current = current_dom_epoch() as f64;
    if stored == current {
        return Ok(());
    }
    let Some(kind_val) = get_internal(vm, host, target, "__ks_hc_kind") else {
        return Ok(());
    };
    if !kind_val.is_string() {
        return Ok(());
    }
    let kind = str_of(vm, host, kind_val);
    let root_raw = get_internal(vm, host, target, "__ks_hc_root")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u32;
    let root = NodeId::from_raw(root_raw).unwrap_or_else(|| with_state(|s| s.page.document_root()));
    let arg = get_internal(vm, host, target, "__ks_hc_arg")
        .map(|v| str_of(vm, host, v))
        .unwrap_or_default();
    let nodes = hc_collect_nodes(&kind, root, &arg);
    let mut items = Vec::with_capacity(nodes.len());
    for &node in &nodes {
        items.push(wrap_node(vm, node));
    }
    let items_arr = make_js_array(vm, host, &items, None);
    set_internal(vm, host, target, "__ks_hc_items", items_arr);
    set_internal(
        vm,
        host,
        target,
        "__ks_hc_len",
        Value::from_u32(nodes.len() as u32),
    );
    let pairs = hc_named_pairs(vm, host, &nodes);
    if pairs.is_empty() {
        set_internal(vm, host, target, "__ks_hc_names", Value::NULL);
        set_internal(vm, host, target, "__ks_hc_vals", Value::NULL);
    } else {
        let names: Vec<Value> = pairs.iter().map(|(n, _)| str_value(vm, n)).collect();
        let vals: Vec<Value> = pairs.iter().map(|(_, v)| *v).collect();
        let names_arr = make_js_array(vm, host, &names, None);
        set_internal(vm, host, target, "__ks_hc_names", names_arr);
        let vals_arr = make_js_array(vm, host, &vals, None);
        set_internal(vm, host, target, "__ks_hc_vals", vals_arr);
    }
    set_internal(
        vm,
        host,
        target,
        "__ks_hc_epoch",
        Value::from_number(current),
    );
    Ok(())
}

fn hc_item_at(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    idx: u32,
) -> Result<Value, JsError> {
    let Some(items) = get_internal(vm, host, target, "__ks_hc_items") else {
        return Ok(Value::UNDEFINED);
    };
    if !items.is_object() {
        return Ok(Value::UNDEFINED);
    }
    wind::vm::get_element(vm, host, items, Value::from_u32(idx))
}

fn hc_prop_desc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, desc: PropDesc) -> Value {
    let mut entries: Vec<(&str, Value)> = Vec::new();
    if let Some(value) = desc.value {
        entries.push(("value", value));
    }
    if let Some(get) = desc.get {
        entries.push(("get", get));
    }
    if let Some(set) = desc.set {
        entries.push(("set", set));
    }
    if let Some(writable) = desc.writable {
        entries.push((
            "writable",
            if writable { Value::TRUE } else { Value::FALSE },
        ));
    }
    if let Some(enumerable) = desc.enumerable {
        entries.push((
            "enumerable",
            if enumerable {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ));
    }
    if let Some(configurable) = desc.configurable {
        entries.push((
            "configurable",
            if configurable {
                Value::TRUE
            } else {
                Value::FALSE
            },
        ));
    }
    super::helpers::make_plain_object(vm, host, &entries)
}

fn hc_js_desc(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, obj: Value) -> PropDesc {
    let field = |vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str| -> Option<Value> {
        get_prop(vm, host, obj, name).ok()
    };
    PropDesc {
        value: field(vm, host, "value"),
        get: field(vm, host, "get"),
        set: field(vm, host, "set"),
        writable: field(vm, host, "writable").map(|v| arg_bool(vm, &[v], 0)),
        enumerable: field(vm, host, "enumerable").map(|v| arg_bool(vm, &[v], 0)),
        configurable: field(vm, host, "configurable").map(|v| arg_bool(vm, &[v], 0)),
    }
}

fn hc_handler(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let key = vm.intern("__ks_hc_handler");
    if let Some(binding) = vm.global_binding(key)
        && binding.value.is_object()
    {
        return Ok(binding.value);
    }
    let mut header = wind::heap::ObjHeader::new(wind::heap::ObjectKind::Ordinary);
    header.proto = None;
    let id = vm.heap.alloc_object(wind::heap::SlabClass::Class0, header);
    let traps: [(&str, NativeFnPtr); 7] = [
        ("get", hc_trap_get),
        ("set", hc_trap_set),
        ("has", hc_trap_has),
        ("deleteProperty", hc_trap_delete),
        ("ownKeys", hc_trap_own_keys),
        ("getOwnPropertyDescriptor", hc_trap_get_own_desc),
        ("defineProperty", hc_trap_define),
    ];
    for (name, func) in traps {
        let atom = vm.intern(name);
        let function = vm.register_native(atom, func);
        install_data(vm, host, id, name, function, true, false, true);
    }
    let handler = Value::from_object(id);
    vm.declare_global(key, handler, true);
    Ok(handler)
}

fn hc_new_collection(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    root: NodeId,
    kind: &str,
    arg: &str,
) -> Result<Value, JsError> {
    let target = super::collections::make_collection_object(vm, true);
    let kind_val = str_value(vm, kind);
    set_internal(vm, host, target, "__ks_hc_kind", kind_val);
    set_internal(
        vm,
        host,
        target,
        "__ks_hc_root",
        Value::from_number(root.raw() as f64),
    );
    let arg_val = str_value(vm, arg);
    set_internal(vm, host, target, "__ks_hc_arg", arg_val);
    set_internal(vm, host, target, "__ks_hc_epoch", Value::from_number(-1.0));
    let handler = hc_handler(vm, host)?;
    let proxy_ctor = global_value(vm, host, "Proxy");
    if !proxy_ctor.is_object() {
        return Ok(target);
    }
    let proxy = vm.construct_value_with_target(host, proxy_ctor, &[target, handler], proxy_ctor)?;
    set_internal(vm, host, target, "__ks_hc_proxy", proxy);
    Ok(proxy)
}

fn hc_item_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = get_prop(vm, host, this, "__ks_col_target")?;
    if get_internal(vm, host, target, "__ks_hc_kind").is_none() {
        return super::collections::list_item(vm, host, this, args);
    }
    hc_refresh(vm, host, target)?;
    let index_value = super::helpers::arg_webidl_u32(vm, host, args, 0);
    let item = hc_item_at(vm, host, target, index_value)?;
    if item.is_undefined() {
        Ok(Value::NULL)
    } else {
        Ok(item)
    }
}

fn hc_named_item_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = get_prop(vm, host, this, "__ks_col_target")?;
    if get_internal(vm, host, target, "__ks_hc_kind").is_none() {
        return super::collections::list_named_item(vm, host, this, args);
    }
    let name = arg_str(vm, host, args, 0);
    if name.is_empty() {
        return Ok(Value::NULL);
    }
    hc_refresh(vm, host, target)?;
    Ok(hc_named_lookup(vm, host, target, &name).unwrap_or(Value::NULL))
}

fn hc_trap_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        return hc_get_prop(vm, host, target, key);
    }
    match hc_key_info(vm, key) {
        HcKey::Target => return Ok(target),
        HcKey::Internal => return Ok(Value::UNDEFINED),
        HcKey::Length => {
            hc_refresh(vm, host, target)?;
            return Ok(Value::from_u32(hc_items_len(vm, host, target)));
        }
        HcKey::Index(idx) => {
            hc_refresh(vm, host, target)?;
            return hc_item_at(vm, host, target, idx);
        }
        HcKey::Other => {}
    }
    if hc_has_own(target, vm, host, key) {
        return hc_get_prop(vm, host, target, key);
    }
    hc_refresh(vm, host, target)?;
    let Some(text) = key.is_string().then(|| str_of(vm, host, key)) else {
        return Ok(Value::UNDEFINED);
    };
    if let Some(value) = hc_named_lookup(vm, host, target, &text) {
        return Ok(value);
    }
    let atom = vm.intern(&text);
    wind::vm::get_property(vm, host, target, atom)
}

fn hc_trap_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let value = arg(args, 2);
    let receiver = arg(args, 3);
    if let Some(proxy) = get_internal(vm, host, target, "__ks_hc_proxy")
        && proxy.is_object()
        && receiver.to_bits() != proxy.to_bits()
    {
        let desc = PropDesc::data(value, true, true, true);
        let ok = wind::vm::define_own_property(vm, host, receiver, key, &desc)?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    if key.is_symbol() {
        let ok = wind::vm::set_property(
            vm,
            host,
            target,
            Atom::from_symbol(key.as_symbol().unwrap()),
            value,
            false,
        )?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    match hc_key_info(vm, key) {
        HcKey::Internal | HcKey::Length | HcKey::Index(_) => return Ok(Value::FALSE),
        HcKey::Target | HcKey::Other => {}
    }
    let Some(text) = key.is_string().then(|| str_of(vm, host, key)) else {
        return Ok(Value::FALSE);
    };
    hc_refresh(vm, host, target)?;
    if hc_has_own(target, vm, host, key) {
        let atom = vm.intern(&text);
        let ok = wind::vm::set_property(vm, host, target, atom, value, false)?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    if hc_parse_index(&text).is_some() || hc_named_lookup(vm, host, target, &text).is_some() {
        return Ok(Value::FALSE);
    }
    let desc = PropDesc::data(value, true, true, true);
    let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}

fn hc_trap_has(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        let present = wind::vm::has_property(
            vm,
            host,
            target,
            Atom::from_symbol(key.as_symbol().unwrap()),
        )?;
        return Ok(if present { Value::TRUE } else { Value::FALSE });
    }
    match hc_key_info(vm, key) {
        HcKey::Internal | HcKey::Target => return Ok(Value::FALSE),
        HcKey::Length => return Ok(Value::TRUE),
        HcKey::Index(idx) => {
            hc_refresh(vm, host, target)?;
            return Ok(if idx < hc_items_len(vm, host, target) {
                Value::TRUE
            } else {
                Value::FALSE
            });
        }
        HcKey::Other => {}
    }
    let Some(text) = key.is_string().then(|| str_of(vm, host, key)) else {
        return Ok(Value::FALSE);
    };
    hc_refresh(vm, host, target)?;
    if hc_named_lookup(vm, host, target, &text).is_some() {
        return Ok(Value::TRUE);
    }
    let atom = vm.intern(&text);
    let present = wind::vm::has_property(vm, host, target, atom)?;
    Ok(if present { Value::TRUE } else { Value::FALSE })
}

fn hc_trap_delete(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        let ok = wind::vm::delete_element(vm, host, target, key)?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    match hc_key_info(vm, key) {
        HcKey::Internal => return Ok(Value::FALSE),
        HcKey::Target | HcKey::Length => return Ok(Value::TRUE),
        HcKey::Index(idx) => {
            hc_refresh(vm, host, target)?;
            return Ok(if idx < hc_items_len(vm, host, target) {
                Value::FALSE
            } else {
                Value::TRUE
            });
        }
        HcKey::Other => {}
    }
    let Some(text) = key.is_string().then(|| str_of(vm, host, key)) else {
        return Ok(Value::TRUE);
    };
    hc_refresh(vm, host, target)?;
    if hc_has_own(target, vm, host, key) {
        let ok = wind::vm::delete_element(vm, host, target, key)?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    if hc_named_lookup(vm, host, target, &text).is_some() {
        return Ok(Value::FALSE);
    }
    Ok(Value::TRUE)
}

fn hc_trap_own_keys(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    hc_refresh(vm, host, target)?;
    let len = hc_items_len(vm, host, target);
    let mut keys: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for i in 0..len {
        let text = i.to_string();
        keys.push(str_value(vm, &text));
        seen.push(text);
    }
    if let Some(names) = get_internal(vm, host, target, "__ks_hc_names")
        && names.is_object()
    {
        let len_atom = vm.intern("length");
        let nlen = wind::vm::get_property(vm, host, names, len_atom)
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        for i in 0..nlen {
            if let Ok(item) = wind::vm::get_element(vm, host, names, Value::from_u32(i))
                && item.is_string()
            {
                let name = str_of(vm, host, item);
                if seen.iter().any(|s| s == &name) {
                    continue;
                }
                seen.push(name.clone());
                keys.push(str_value(vm, &name));
            }
        }
    }
    let mut symbols = Vec::new();
    for key in wind::vm::own_property_keys(vm, host, target)? {
        if key.is_symbol() {
            symbols.push(key);
            continue;
        }
        let text = str_of(vm, host, key);
        if text.starts_with(HC_PREFIX) || seen.iter().any(|s| s == &text) {
            continue;
        }
        seen.push(text);
        keys.push(key);
    }
    keys.extend(symbols);
    Ok(make_js_array(vm, host, &keys, None))
}

fn hc_trap_get_own_desc(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    if key.is_symbol() {
        let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
        return Ok(desc
            .map(|d| hc_prop_desc(vm, host, d))
            .unwrap_or(Value::UNDEFINED));
    }
    let Some(text) = key.is_string().then(|| str_of(vm, host, key)) else {
        return Ok(Value::UNDEFINED);
    };
    if text.starts_with(HC_PREFIX) {
        return Ok(Value::UNDEFINED);
    }
    hc_refresh(vm, host, target)?;
    if hc_has_own(target, vm, host, key) {
        let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
        return Ok(desc
            .map(|d| hc_prop_desc(vm, host, d))
            .unwrap_or(Value::UNDEFINED));
    }
    if let Some(idx) = hc_parse_index(&text) {
        let item = hc_item_at(vm, host, target, idx)?;
        if item.is_undefined() {
            return Ok(Value::UNDEFINED);
        }
        let desc = PropDesc::data(item, false, true, true);
        return Ok(hc_prop_desc(vm, host, desc));
    }
    if let Some(item) = hc_named_lookup(vm, host, target, &text) {
        let desc = PropDesc::data(item, false, false, true);
        return Ok(hc_prop_desc(vm, host, desc));
    }
    let desc = wind::vm::get_own_property_desc(vm, host, target, key)?;
    Ok(desc
        .map(|d| hc_prop_desc(vm, host, d))
        .unwrap_or(Value::UNDEFINED))
}

fn hc_trap_define(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let target = arg(args, 0);
    let key = arg(args, 1);
    let desc = hc_js_desc(vm, host, arg(args, 2));
    if key.is_symbol() {
        let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    let Some(text) = key.is_string().then(|| str_of(vm, host, key)) else {
        return Ok(Value::FALSE);
    };
    if text.starts_with(HC_PREFIX) {
        return Ok(Value::FALSE);
    }
    hc_refresh(vm, host, target)?;
    if hc_has_own(target, vm, host, key) {
        let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
        return Ok(if ok { Value::TRUE } else { Value::FALSE });
    }
    if hc_parse_index(&text).is_some() || hc_named_lookup(vm, host, target, &text).is_some() {
        return Ok(Value::FALSE);
    }
    let ok = wind::vm::define_own_property(vm, host, target, key, &desc)?;
    Ok(if ok { Value::TRUE } else { Value::FALSE })
}

pub(super) fn element_children_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(cached) = get_internal(vm, host, this, "__ks_hc_children")
        && cached.is_object()
    {
        return Ok(cached);
    }
    let collection = hc_new_collection(vm, host, node, "children", "")?;
    set_internal(vm, host, this, "__ks_hc_children", collection);
    Ok(collection)
}

pub(super) fn element_get_elements_by_tag_name_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let tag = arg_str(vm, host, args, 0);
    hc_new_collection(vm, host, node, "tag", &tag)
}

fn cached_table_prop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    key: &str,
    kind: &str,
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    if let Some(cached) = get_internal(vm, host, this, key)
        && cached.is_object()
    {
        return Ok(cached);
    }
    let collection = hc_new_collection(vm, host, node, kind, "")?;
    set_internal(vm, host, this, key, collection);
    Ok(collection)
}

pub(super) fn table_t_bodies_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    cached_table_prop(vm, host, this, "__ks_hc_table_bodies", "table_bodies")
}

pub(super) fn table_rows_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    cached_table_prop(vm, host, this, "__ks_hc_table_rows", "table_rows")
}

pub(super) fn table_section_rows_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    cached_table_prop(vm, host, this, "__ks_hc_section_rows", "section_rows")
}

pub(super) fn table_row_cells_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    cached_table_prop(vm, host, this, "__ks_hc_row_cells", "row_cells")
}

pub(super) fn element_outer_html_fixed(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = with_state(|s| s.page.outer_html(node));
    Ok(str_value(vm, &html))
}

pub(super) fn element_outer_html_set_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let html = str_of(vm, host, arg(args, 0));
    let Some(parent) = parent_of(vm, node) else {
        return Err(throw_dom_exception(
            vm,
            host,
            "NoModificationAllowedError",
            "The element has no parent node.",
        ));
    };
    if matches!(node_kind(vm, parent), Some(NodeKind::Document)) {
        return Err(throw_dom_exception(
            vm,
            host,
            "NoModificationAllowedError",
            "Cannot set outerHTML on the document element.",
        ));
    }
    let nodes = parse_html_fragment_nodes(vm, parent, &html);
    let prev = prev_sibling_of(vm, node);
    let next = next_sibling_of(vm, node);
    let in_main = super::collections::is_in_main_document(vm, parent);
    with_state_mut(|s| {
        let removed = s.page.remove_child(parent, node);
        if removed {
            for &child in &nodes {
                if let Some(old_parent) = s.page.parent_node(child) {
                    s.page.remove_child(old_parent, child);
                }
                s.page.insert_before(parent, child, next);
            }
        }
    });
    bump_dom_epoch();
    ext_notify_child_list(parent, &nodes, &[node], prev, next);
    if in_main {
        super::named_props::unregister_named_subtree(vm, host, node);
        for &child in &nodes {
            super::named_props::register_named_subtree(vm, host, child);
        }
    }
    for &child in &nodes {
        on_subtree_connected(vm, child);
    }
    crate::run_sync_scripts(vm, host);
    Ok(Value::UNDEFINED)
}

pub(super) fn element_local_name_fixed(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(local) = with_state(|s| s.page.local_name(node).cloned()) else {
        return Ok(with_state(|s| s.strings.empty_str));
    };
    let value = with_state_mut(|s| {
        let id = s.strings.intern_local_name(vm, local);
        s.strings.lower_js(id)
    });
    Ok(value)
}

fn create_ns_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    super::document_nodes::doc_create_element_ns(vm, host, this, args)
}

fn original_hidden(vm: &mut Vm, name: &str) -> Value {
    let atom = vm.intern(name);
    vm.global_binding(atom)
        .map(|b| b.value)
        .unwrap_or(Value::UNDEFINED)
}

fn call_original_hidden(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    key: &str,
) -> Result<Value, JsError> {
    let original = original_hidden(vm, key);
    if wind::vm::is_callable(vm, original) {
        return vm.call_value(original, this, args, host);
    }
    Ok(Value::UNDEFINED)
}

fn parent_append_guarded(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    validate_insert_args(vm, host, node, args)?;
    let key = if node_kind(vm, node) == Some(NodeKind::Element) {
        "__ks_orig_element_append"
    } else {
        "__ks_orig_fragment_append"
    };
    call_original_hidden(vm, host, this, args, key)
}

fn parent_prepend_guarded(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    validate_insert_args(vm, host, node, args)?;
    let key = if node_kind(vm, node) == Some(NodeKind::Element) {
        "__ks_orig_element_prepend"
    } else {
        "__ks_orig_fragment_prepend"
    };
    call_original_hidden(vm, host, this, args, key)
}

fn parent_replace_children_guarded(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    validate_insert_args(vm, host, node, args)?;
    let key = if node_kind(vm, node) == Some(NodeKind::Element) {
        "__ks_orig_element_replace_children"
    } else {
        "__ks_orig_fragment_replace_children"
    };
    call_original_hidden(vm, host, this, args, key)
}

struct EncodingGuard {
    url: String,
    saved: Option<crate::state::FetchResponse>,
}

fn element_owner_charset(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> Option<String> {
    if is_connected(vm, node) {
        return None;
    }
    if let Some(doc) = get_internal(vm, host, this, "__ks_owner_document") {
        if super::document::is_main_doc_this(vm, doc) {
            return None;
        }
        let charset = get_internal(vm, host, doc, "__ks_character_set")?;
        return charset.is_string().then(|| str_of(vm, host, charset));
    }
    let main_root = with_state(|s| s.page.document_root());
    let root = with_state(|s| s.page.get_root_node(node));
    if root == main_root {
        return None;
    }
    let doc_val = wrap_node(vm, root);
    let charset = get_internal(vm, host, doc_val, "__ks_character_set")?;
    charset.is_string().then(|| str_of(vm, host, charset))
}

fn enter_encoding_guard(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
) -> Option<EncodingGuard> {
    let charset = element_owner_charset(vm, host, this, node)?;
    let url = with_state(|s| s.url.to_string());
    let saved = with_state_mut(|s| {
        let old = s.preloaded_resources.remove(&url);
        s.preloaded_resources.insert(
            url.clone(),
            crate::state::FetchResponse {
                status: 200,
                content_type: format!("text/html; charset={charset}"),
                body: Vec::new(),
            },
        );
        old
    });
    Some(EncodingGuard { url, saved })
}

fn leave_encoding_guard(guard: Option<EncodingGuard>) {
    let Some(guard) = guard else {
        return;
    };
    with_state_mut(|s| {
        s.preloaded_resources.remove(&guard.url);
        if let Some(old) = guard.saved {
            s.preloaded_resources.insert(guard.url, old);
        }
    });
}

fn html_href_get_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let Some(raw) = super::helpers::attr_string(vm, node, "href") else {
        return Ok(str_value(vm, ""));
    };
    let guard = enter_encoding_guard(vm, host, this, node);
    let resolved = super::anchor_url::parse_anchor_href(&raw);
    leave_encoding_guard(guard);
    match resolved {
        Some(resolved) => {
            let href = resolved.parts().href;
            Ok(str_value(vm, &href))
        }
        None => Ok(str_value(vm, &raw)),
    }
}

struct AttrItemInfo {
    local: LocalName,
    ns: NamespaceId,
    prefix: Option<Prefix>,
    custom_ns: Option<Namespace>,
    ns_uri: Option<String>,
    value: String,
}

fn find_attr_item_info(
    page: &crate::traits::WavePage,
    node: NodeId,
    local: &LocalName,
    ns_uri: Option<&str>,
) -> Option<AttrItemInfo> {
    let el = page.doc.element(node)?;
    let pool = page.doc.attr_pool();
    let strings = page.doc.strings();
    let ns_id = super::element_attrs::ns_id_from_uri(ns_uri);
    for (rel, entry) in el.attrs(pool).iter().enumerate() {
        if pool.names.name(entry.name) != local || entry.name.ns() != ns_id {
            continue;
        }
        let slot = el.attr_start + rel as u32;
        let entry_uri = match entry.name.ns() {
            NamespaceId::Custom => pool.custom_attr_ns(slot).map(|n| n.to_string()),
            other => super::element_attrs::namespace_uri_for(other),
        };
        if entry_uri != ns_uri.map(str::to_owned) {
            continue;
        }
        return Some(AttrItemInfo {
            local: pool.names.name(entry.name).clone(),
            ns: entry.name.ns(),
            prefix: pool.prefix(slot).cloned(),
            custom_ns: pool.custom_attr_ns(slot).cloned(),
            ns_uri: entry_uri,
            value: strings.get(entry.value).to_owned(),
        });
    }
    None
}

fn attr_item_node(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Option<NodeId> {
    let raw = get_internal(vm, host, this, "__ks_attr_node")?.as_f64()? as u32;
    NodeId::from_raw(raw)
}

fn attr_item_local(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> LocalName {
    let raw = get_internal(vm, host, this, "__ks_attr_local")
        .map(|v| str_of(vm, host, v))
        .unwrap_or_default();
    LocalName::from(raw.as_str())
}

fn attr_item_ns(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> Option<String> {
    get_internal(vm, host, this, "__ks_attr_ns_uri")
        .filter(|v| v.is_string())
        .map(|v| str_of(vm, host, v))
}

fn attr_value_getter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = attr_item_node(vm, host, this) else {
        return Ok(str_value(vm, ""));
    };
    let local = attr_item_local(vm, host, this);
    let ns = attr_item_ns(vm, host, this);
    let value = with_state(|s| {
        find_attr_item_info(&s.page, node, &local, ns.as_deref()).map(|info| info.value)
    });
    Ok(str_value(vm, value.as_deref().unwrap_or("")))
}

fn attr_value_setter(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(node) = attr_item_node(vm, host, this) else {
        return Ok(Value::UNDEFINED);
    };
    let local = attr_item_local(vm, host, this);
    let ns_uri = attr_item_ns(vm, host, this);
    let value = str_of(vm, host, arg(args, 0));
    let info = with_state(|s| find_attr_item_info(&s.page, node, &local, ns_uri.as_deref()));
    let Some(info) = info else {
        return Ok(Value::UNDEFINED);
    };
    if info.value == value && with_state(|s| s.observers.mutation_observers.is_empty()) {
        return Ok(Value::UNDEFINED);
    }
    with_state_mut(|s| {
        s.page.dom_ops += 1;
        s.page.mark_mutated();
        if info.ns == NamespaceId::Custom {
            s.page.doc.set_attr_with_custom_ns(
                node,
                info.local.clone(),
                info.ns,
                info.prefix.clone(),
                info.custom_ns.as_ref(),
                &value,
            );
        } else {
            s.page.doc.set_attr(
                node,
                info.local.clone(),
                info.ns,
                info.prefix.clone(),
                &value,
            );
        }
    });
    bump_dom_epoch();
    let name = info.local.to_string();
    let record = super::element_attrs::encode_mutation_attr_name(&name, info.ns_uri.as_deref());
    crate::observers::notify_attribute(node, &record, Some(info.value));
    if name.eq_ignore_ascii_case("id") || name.eq_ignore_ascii_case("name") {
        super::named_props::sync_named_after_attr(vm, host, node);
    }
    Ok(Value::UNDEFINED)
}

fn attr_accessor_value(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    key: &str,
    func: NativeFnPtr,
) -> Value {
    let atom = vm.intern(key);
    if let Some(binding) = vm.global_binding(atom)
        && binding.value.is_object()
    {
        return binding.value;
    }
    let name_atom = vm.intern(key);
    let value = vm.register_native(name_atom, func);
    vm.declare_global(atom, value, true);
    value
}

fn patch_attr_item(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    item: Value,
    node: NodeId,
    get: Value,
    set: Value,
) -> Result<(), JsError> {
    let Some(obj) = item.as_object() else {
        return Ok(());
    };
    let name = get_prop(vm, host, item, "name")
        .ok()
        .map(|v| str_of(vm, host, v))
        .unwrap_or_default();
    let local_raw = get_prop(vm, host, item, "localName")
        .ok()
        .map(|v| str_of(vm, host, v))
        .unwrap_or_else(|| name.clone());
    let ns_v = get_prop(vm, host, item, "namespaceURI").unwrap_or(Value::NULL);
    let ns_uri = if ns_v.is_nullish() {
        None
    } else {
        let text = str_of(vm, host, ns_v);
        if text.is_empty() { None } else { Some(text) }
    };
    set_internal(
        vm,
        host,
        item,
        "__ks_attr_node",
        Value::from_number(node.raw() as f64),
    );
    let local_val = str_value(vm, &local_raw);
    set_internal(vm, host, item, "__ks_attr_local", local_val);
    let ns_val = match &ns_uri {
        Some(uri) => str_value(vm, uri),
        None => Value::NULL,
    };
    set_internal(vm, host, item, "__ks_attr_ns_uri", ns_val);
    for prop in ["value", "nodeValue", "textContent"] {
        let key = crate::strings::intern_js_str(vm, prop);
        let desc = PropDesc {
            value: None,
            writable: None,
            get: Some(get),
            set: Some(set),
            enumerable: Some(true),
            configurable: Some(true),
        };
        let _ = wind::vm::define_own_property(vm, host, Value::from_object(obj), key, &desc)?;
    }
    Ok(())
}

pub(super) fn element_attributes_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let node = this_node(vm, this)?;
    let proxy = super::collections::element_attributes_collection(vm, host, this, args)?;
    let length_value = get_prop(vm, host, proxy, "length")?;
    let len = length_value.as_f64().unwrap_or(0.0).max(0.0) as u32;
    let target = get_prop(vm, host, proxy, "__ks_col_target").unwrap_or(Value::UNDEFINED);
    if target.is_object() {
        let epoch = current_dom_epoch() as f64;
        if get_internal(vm, host, target, "__ks_col_attrs_epoch").and_then(|v| v.as_f64())
            == Some(epoch)
        {
            return Ok(proxy);
        }
        if len > 0 {
            let get = attr_accessor_value(vm, host, "__ks_attr_value_get", attr_value_getter);
            let set = attr_accessor_value(vm, host, "__ks_attr_value_set", attr_value_setter);
            let container = get_internal(vm, host, target, "__ks_col_items")
                .filter(|items| items.is_object())
                .unwrap_or(proxy);
            for i in 0..len {
                let item = wind::vm::get_element(vm, host, container, Value::from_u32(i))?;
                if item.is_object() {
                    patch_attr_item(vm, host, item, node, get, set)?;
                }
            }
        }
        set_internal(
            vm,
            host,
            target,
            "__ks_col_attrs_epoch",
            Value::from_number(epoch),
        );
        return Ok(proxy);
    }
    if len > 0 {
        let get = attr_accessor_value(vm, host, "__ks_attr_value_get", attr_value_getter);
        let set = attr_accessor_value(vm, host, "__ks_attr_value_set", attr_value_setter);
        for i in 0..len {
            let item = wind::vm::get_element(vm, host, proxy, Value::from_u32(i))?;
            if item.is_object() {
                patch_attr_item(vm, host, item, node, get, set)?;
            }
        }
    }
    Ok(proxy)
}

#[derive(Clone)]
struct RangeSnapNode {
    data: Option<String>,
    children: Vec<NodeId>,
}

struct RangeSnapshot {
    order: Vec<NodeId>,
    nodes: HashMap<NodeId, RangeSnapNode>,
}

fn snapshot_walk(
    page: &crate::traits::WavePage,
    node: NodeId,
    order: &mut Vec<NodeId>,
    nodes: &mut HashMap<NodeId, RangeSnapNode>,
) {
    let children = page.child_nodes(node);
    let data = match page.doc.links(node).map(|l| l.kind) {
        Some(NodeKind::Text | NodeKind::Comment) => page.data(node).map(str::to_owned),
        _ => None,
    };
    order.push(node);
    nodes.insert(
        node,
        RangeSnapNode {
            data,
            children: children.clone(),
        },
    );
    for child in children {
        snapshot_walk(page, child, order, nodes);
    }
}

fn range_snapshot(root: NodeId) -> RangeSnapshot {
    let mut order = Vec::new();
    let mut nodes = HashMap::new();
    with_state(|s| snapshot_walk(&s.page, root, &mut order, &mut nodes));
    RangeSnapshot { order, nodes }
}

fn range_emit_diff(before: &RangeSnapshot, after: &RangeSnapshot, surround: bool) {
    for &node in &before.order {
        let Some(old) = before.nodes.get(&node) else {
            continue;
        };
        let Some(after_node) = after.nodes.get(&node) else {
            continue;
        };
        if let Some(old_data) = &old.data
            && after_node.data.as_deref() != Some(old_data.as_str())
        {
            crate::observers::notify_character_data(node, Some(old_data.clone()));
        }
    }
    for &parent in &before.order {
        let Some(old) = before.nodes.get(&parent) else {
            continue;
        };
        let new_children = after
            .nodes
            .get(&parent)
            .map(|n| n.children.clone())
            .unwrap_or_default();
        if old.children == new_children {
            continue;
        }
        let removed: Vec<NodeId> = old
            .children
            .iter()
            .copied()
            .filter(|c| !new_children.contains(c))
            .collect();
        let added: Vec<NodeId> = new_children
            .iter()
            .copied()
            .filter(|c| !old.children.contains(c))
            .collect();
        if removed.is_empty() && added.is_empty() {
            continue;
        }
        if removed.is_empty() {
            let pos = old
                .children
                .iter()
                .position(|c| added.contains(c))
                .unwrap_or(0);
            let prev = if pos > 0 {
                Some(old.children[pos - 1])
            } else {
                None
            };
            let last_pos = new_children
                .iter()
                .position(|c| Some(*c) == added.last().copied())
                .unwrap_or(pos);
            let next = new_children.get(last_pos + 1).copied();
            crate::observers::notify_child_list(parent, &added, &[], prev, next);
            continue;
        }
        if added.is_empty() {
            let pos = old
                .children
                .iter()
                .position(|c| removed.contains(c))
                .unwrap_or(0);
            let prev = if pos > 0 {
                Some(old.children[pos - 1])
            } else {
                None
            };
            let last_pos = old
                .children
                .iter()
                .position(|c| Some(*c) == removed.last().copied())
                .unwrap_or(pos);
            let next = old.children.get(last_pos + 1).copied();
            crate::observers::notify_child_list(parent, &[], &removed, prev, next);
            continue;
        }
        if surround
            && added.len() == 1
            && removed.len() == old.children.len()
            && !removed.is_empty()
        {
            let added_node = added[0];
            let moved = with_state(|s| s.page.child_nodes(added_node));
            if moved == removed {
                for (i, &child) in old.children.iter().enumerate() {
                    let next = old.children.get(i + 1).copied();
                    crate::observers::notify_child_list(parent, &[], &[child], None, next);
                }
                crate::observers::notify_child_list(parent, &added, &[], None, None);
                continue;
            }
        }
        let pos = old
            .children
            .iter()
            .position(|c| removed.contains(c))
            .unwrap_or(0);
        let prev = if pos > 0 {
            Some(old.children[pos - 1])
        } else {
            None
        };
        let last_old = old
            .children
            .iter()
            .position(|c| added.contains(c))
            .or_else(|| old.children.iter().position(|c| removed.contains(c)))
            .unwrap_or(pos);
        let next = old.children.get(last_old + 1).copied();
        crate::observers::notify_child_list(parent, &added, &removed, prev, next);
    }
}

fn range_root_of(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, range: Value) -> Option<NodeId> {
    let sc = get_prop(vm, host, range, "startContainer").ok()?;
    let node = WaveWindState::unwrap_node(vm, sc)?;
    with_state(|s| Some(s.page.get_root_node(node)))
}

fn range_offset_prop(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, range: Value, name: &str) -> usize {
    get_prop(vm, host, range, name)
        .ok()
        .map(|v| {
            v.as_f64()
                .or_else(|| v.as_i32().map(f64::from))
                .unwrap_or(0.0)
                .max(0.0) as usize
        })
        .unwrap_or(0)
}

fn range_delete_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = range_root_of(vm, host, this);
    let before = root.map(range_snapshot);
    let original = original_hidden(vm, "__ks_hc_orig_range_delete");
    let result = if wind::vm::is_callable(vm, original) {
        vm.call_value(original, this, args, host)?
    } else {
        Value::UNDEFINED
    };
    if let (Some(before), Some(root)) = (before, root) {
        let after = range_snapshot(root);
        range_emit_diff(&before, &after, false);
    }
    Ok(result)
}

fn range_extract_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = range_root_of(vm, host, this);
    let before = root.map(range_snapshot);
    let original = original_hidden(vm, "__ks_hc_orig_range_extract");
    let result = if wind::vm::is_callable(vm, original) {
        vm.call_value(original, this, args, host)?
    } else {
        Value::UNDEFINED
    };
    if let (Some(before), Some(root)) = (before, root) {
        let after = range_snapshot(root);
        range_emit_diff(&before, &after, false);
    }
    Ok(result)
}

fn range_surround_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let root = range_root_of(vm, host, this);
    let before = root.map(range_snapshot);
    let original = original_hidden(vm, "__ks_hc_orig_range_surround");
    let result = if wind::vm::is_callable(vm, original) {
        vm.call_value(original, this, args, host)?
    } else {
        Value::UNDEFINED
    };
    if let (Some(before), Some(root)) = (before, root) {
        let after = range_snapshot(root);
        range_emit_diff(&before, &after, true);
    }
    Ok(result)
}

fn range_insert_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let sc_val = get_prop(vm, host, this, "startContainer")?;
    let Some(sc) = WaveWindState::unwrap_node(vm, sc_val) else {
        return Ok(Value::UNDEFINED);
    };
    let sc_type = with_state(|s| s.page.node_type(sc));
    let new_val = arg(args, 0);
    let Some(new_node) = WaveWindState::unwrap_node(vm, new_val) else {
        return Err(type_error(
            "Failed to execute 'insertNode': parameter 1 is not of type 'Node'.",
        ));
    };
    if sc_type == 3 {
        let offset = range_offset_prop(vm, host, this, "startOffset");
        let old_data = with_state(|s| s.page.data(sc).map(str::to_owned).unwrap_or_default());
        let left: String = old_data.chars().take(offset).collect();
        let right: String = old_data.chars().skip(offset).collect();
        let parent = with_state(|s| s.page.parent_node(sc));
        let Some(parent) = parent else {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "Range start text node has no parent.",
            ));
        };
        if with_state(|s| {
            new_node == parent
                || (s.page.first_child(new_node).is_some() && s.page.contains(new_node, parent))
        }) {
            return Err(throw_dom_exception(
                vm,
                host,
                "HierarchyRequestError",
                "Cannot insert a node into itself or its ancestor.",
            ));
        }
        let old_next = with_state(|s| {
            let mut cur = s.page.next_sibling(sc);
            while let Some(c) = cur {
                if s.page.node_type(c) == 3 || s.page.node_type(c) == 1 {
                    return Some(c);
                }
                cur = s.page.next_sibling(c);
            }
            None
        });
        let mut split_node = None;
        if !offset_looks_zero(vm, host, this) {
            let right_node = with_state_mut(|s| {
                let n = s.page.create_text_node(&right);
                let _ = s.page.insert_before(parent, n, old_next);
                n
            });
            with_state_mut(|s| {
                s.page.set_data(sc, &left);
            });
            bump_dom_epoch();
            crate::observers::notify_character_data(sc, Some(old_data));
            crate::observers::notify_child_list(parent, &[right_node], &[], Some(sc), old_next);
            split_node = Some(right_node);
        } else {
            with_state_mut(|s| {
                s.page.set_data(sc, &left);
            });
            bump_dom_epoch();
            if old_data != left {
                crate::observers::notify_character_data(sc, Some(old_data));
            }
        }
        let (reference, actual_prev, actual_next) = if split_node.is_some() {
            (split_node, Some(sc), split_node)
        } else {
            (Some(sc), with_state(|s| s.page.prev_sibling(sc)), Some(sc))
        };
        with_state_mut(|s| {
            if let Some(old_parent) = s.page.parent_node(new_node) {
                s.page.remove_child(old_parent, new_node);
            }
            s.page.insert_before(parent, new_node, reference);
        });
        bump_dom_epoch();
        crate::observers::notify_child_list(parent, &[new_node], &[], actual_prev, actual_next);
        return Ok(Value::UNDEFINED);
    }
    let children_before = with_state(|s| s.page.child_nodes(sc));
    let original = original_hidden(vm, "__ks_hc_orig_range_insert");
    let result = if wind::vm::is_callable(vm, original) {
        vm.call_value(original, this, args, host)?
    } else {
        Value::UNDEFINED
    };
    let children_after = with_state(|s| s.page.child_nodes(sc));
    if children_before != children_after {
        let added: Vec<NodeId> = children_after
            .iter()
            .copied()
            .filter(|c| !children_before.contains(c))
            .collect();
        if !added.is_empty() {
            let pos = children_after
                .iter()
                .position(|c| *c == added[0])
                .unwrap_or(0);
            let prev = if pos > 0 {
                Some(children_after[pos - 1])
            } else {
                None
            };
            let next = children_after.get(pos + added.len()).copied();
            bump_dom_epoch();
            crate::observers::notify_child_list(sc, &added, &[], prev, next);
        }
    }
    Ok(result)
}

fn offset_looks_zero(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, range: Value) -> bool {
    range_offset_prop(vm, host, range, "startOffset") == 0
}

fn pi_node(this: Value, vm: &Vm) -> Option<NodeId> {
    let node = WaveWindState::unwrap_node(vm, this)?;
    (node_kind(vm, node) == Some(NodeKind::ProcessingInstruction)).then_some(node)
}

fn pi_current_data(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, node: NodeId) -> String {
    let value = super::character_data::pi_data_value(vm, host, this, node);
    str_of(vm, host, value)
}

fn pi_store_data(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    node: NodeId,
    old: String,
    new: String,
) {
    let value = str_value(vm, &new);
    set_internal(vm, host, this, "__ks_pi_data", value);
    crate::observers::notify_character_data(node, Some(old));
}

fn char_data_data_set_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = pi_node(this, vm) {
        let old = pi_current_data(vm, host, this, node);
        let new = str_of(vm, host, arg(args, 0));
        pi_store_data(vm, host, this, node, old, new);
        return Ok(Value::UNDEFINED);
    }
    char_data_set(vm, host, this, args)
}

fn char_data_append_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = pi_node(this, vm) {
        let old = pi_current_data(vm, host, this, node);
        let extra = str_of(vm, host, arg(args, 0));
        let new = format!("{old}{extra}");
        pi_store_data(vm, host, this, node, old, new);
        return Ok(Value::UNDEFINED);
    }
    char_data_append_data(vm, host, this, args)
}

fn char_data_insert_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = pi_node(this, vm) {
        let old = pi_current_data(vm, host, this, node);
        let offset = super::helpers::arg_webidl_u32(vm, host, args, 0) as usize;
        let extra = str_of(vm, host, arg(args, 1));
        let chars: Vec<char> = old.chars().collect();
        let at = offset.min(chars.len());
        let mut out: String = chars[..at].iter().collect();
        out.push_str(&extra);
        out.extend(chars[at..].iter());
        pi_store_data(vm, host, this, node, old, out);
        return Ok(Value::UNDEFINED);
    }
    char_data_insert_data(vm, host, this, args)
}

fn char_data_delete_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = pi_node(this, vm) {
        let old = pi_current_data(vm, host, this, node);
        let offset = super::helpers::arg_webidl_u32(vm, host, args, 0) as usize;
        let count = super::helpers::arg_webidl_u32(vm, host, args, 1) as usize;
        let chars: Vec<char> = old.chars().collect();
        let start = offset.min(chars.len());
        let end = start.saturating_add(count).min(chars.len());
        let mut out: String = chars[..start].iter().collect();
        out.extend(chars[end..].iter());
        pi_store_data(vm, host, this, node, old, out);
        return Ok(Value::UNDEFINED);
    }
    char_data_delete_data(vm, host, this, args)
}

fn char_data_replace_wrap(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    if let Some(node) = pi_node(this, vm) {
        let old = pi_current_data(vm, host, this, node);
        let offset = super::helpers::arg_webidl_u32(vm, host, args, 0) as usize;
        let count = super::helpers::arg_webidl_u32(vm, host, args, 1) as usize;
        let extra = str_of(vm, host, arg(args, 2));
        let chars: Vec<char> = old.chars().collect();
        let start = offset.min(chars.len());
        let end = start.saturating_add(count).min(chars.len());
        let mut out: String = chars[..start].iter().collect();
        out.push_str(&extra);
        out.extend(chars[end..].iter());
        pi_store_data(vm, host, this, node, old, out);
        return Ok(Value::UNDEFINED);
    }
    char_data_replace_data(vm, host, this, args)
}

fn node_replace_child_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let parent = this_node(vm, this)?;
    let new_val = arg(args, 0);
    let old_val = arg(args, 1);
    let new_child = WaveWindState::unwrap_node(vm, new_val);
    let old_child = WaveWindState::unwrap_node(vm, old_val);
    if let (Some(new_child), Some(old_child)) = (new_child, old_child)
        && new_child == old_child
        && parent_of(vm, old_child) == Some(parent)
    {
        let prev = prev_sibling_of(vm, old_child);
        let next = next_sibling_of(vm, old_child);
        with_state_mut(|s| {
            s.page.remove_child(parent, old_child);
            s.page.insert_before(parent, old_child, next);
        });
        bump_dom_epoch();
        ext_notify_child_list(parent, &[], &[old_child], prev, next);
        ext_notify_child_list(parent, &[old_child], &[], prev, next);
        return Ok(old_val);
    }
    let original = original_hidden(vm, "__ks_hc_orig_replace_child");
    if wind::vm::is_callable(vm, original) {
        return vm.call_value(original, this, args, host);
    }
    node_replace_child(vm, host, this, args)
}

fn namespace_argument(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    index: usize,
) -> Result<Option<String>, JsError> {
    let value = arg(args, index);
    if value.is_nullish() {
        return Ok(None);
    }
    let text = try_str_of(vm, host, value)?;
    Ok((!text.is_empty()).then_some(text))
}

fn namespace_lookup_start(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
) -> Result<Option<NodeId>, JsError> {
    if let Some(node) = WaveWindState::unwrap_node(vm, this) {
        return Ok(start_node_for_namespace_lookup(vm, node));
    }
    let node_type = get_prop(vm, host, this, "nodeType")
        .ok()
        .and_then(|value| value.as_i32());
    if node_type == Some(2) {
        let owner = get_prop(vm, host, this, "ownerElement")?;
        if owner.is_nullish() {
            return Ok(None);
        }
        let Some(node) = WaveWindState::unwrap_node(vm, owner) else {
            return Ok(None);
        };
        return Ok(start_node_for_namespace_lookup(vm, node));
    }
    Err(type_error("Illegal invocation"))
}

fn start_node_for_namespace_lookup(vm: &Vm, node: NodeId) -> Option<NodeId> {
    match node_kind(vm, node) {
        Some(NodeKind::Element) => Some(node),
        Some(NodeKind::Document) if !is_fragment(vm, node) => {
            with_state(|s| s.page.document_element_of(node))
        }
        Some(NodeKind::Text | NodeKind::Comment | NodeKind::ProcessingInstruction) => {
            with_state(|s| s.page.parent_element(node))
        }
        _ => None,
    }
}

fn element_namespace_string(page: &WavePage, node: NodeId) -> Option<String> {
    page.doc
        .element_namespace(node)
        .map(|ns| ns.to_string())
        .filter(|ns| !ns.is_empty())
}

fn element_prefix_string(page: &WavePage, node: NodeId) -> Option<String> {
    page.doc
        .element(node)
        .and_then(|el| el.prefix())
        .map(|prefix| prefix.to_string())
        .filter(|prefix| !prefix.is_empty())
}

fn find_xmlns_attribute(
    page: &WavePage,
    node: NodeId,
    prefix: &Option<String>,
) -> Option<Option<String>> {
    let el = page.doc.element(node)?;
    let pool = page.doc.attr_pool();
    let strings = page.doc.strings();
    for (rel, entry) in el.attrs(pool).iter().enumerate() {
        if entry.name.ns() != NamespaceId::Xmlns {
            continue;
        }
        let slot = el.attr_start + rel as u32;
        let attr_prefix = pool
            .prefix(slot)
            .map(|prefix| prefix.to_string())
            .filter(|prefix| !prefix.is_empty());
        let local = pool.names.name(entry.name);
        let matches = match prefix {
            None => attr_prefix.is_none() && local == "xmlns",
            Some(wanted) => attr_prefix.as_deref() == Some("xmlns") && local == wanted.as_str(),
        };
        if matches {
            let value = strings.get(entry.value).to_owned();
            return Some((!value.is_empty()).then_some(value));
        }
    }
    None
}

fn locate_namespace_on_element(
    page: &WavePage,
    start: NodeId,
    prefix: &Option<String>,
) -> Option<String> {
    let mut current = Some(start);
    while let Some(node) = current {
        if page.doc.element(node).is_none() {
            break;
        }
        let namespace = element_namespace_string(page, node);
        let element_prefix = element_prefix_string(page, node);
        if namespace.is_some() && element_prefix.as_deref() == prefix.as_deref() {
            return namespace;
        }
        if let Some(declared) = find_xmlns_attribute(page, node, prefix) {
            return declared;
        }
        current = page.parent_element(node);
    }
    None
}

fn locate_prefix_on_element(page: &WavePage, start: NodeId, namespace: &str) -> Option<String> {
    let mut current = Some(start);
    while let Some(node) = current {
        if page.doc.element(node).is_none() {
            break;
        }
        if element_namespace_string(page, node).as_deref() == Some(namespace)
            && let Some(prefix) = element_prefix_string(page, node)
        {
            return Some(prefix);
        }
        let el = page.doc.element(node)?;
        let pool = page.doc.attr_pool();
        let strings = page.doc.strings();
        for (rel, entry) in el.attrs(pool).iter().enumerate() {
            if entry.name.ns() != NamespaceId::Xmlns {
                continue;
            }
            let slot = el.attr_start + rel as u32;
            let attr_prefix = pool
                .prefix(slot)
                .map(|prefix| prefix.to_string())
                .filter(|prefix| !prefix.is_empty());
            if attr_prefix.as_deref() == Some("xmlns") && strings.get(entry.value) == namespace {
                return Some(pool.names.name(entry.name).to_string());
            }
        }
        current = page.parent_element(node);
    }
    None
}

pub(super) fn node_lookup_namespace_uri(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let prefix = namespace_argument(vm, host, args, 0)?;
    let Some(start) = namespace_lookup_start(vm, host, this)? else {
        return Ok(Value::NULL);
    };
    if prefix.as_deref() == Some("xml") {
        return Ok(str_value(vm, XML_NS));
    }
    if prefix.as_deref() == Some("xmlns") {
        return Ok(str_value(vm, XMLNS_NS));
    }
    let found = with_state(|s| locate_namespace_on_element(&s.page, start, &prefix));
    Ok(match found {
        Some(namespace) => str_value(vm, &namespace),
        None => Value::NULL,
    })
}

pub(super) fn node_lookup_prefix(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let Some(namespace) = namespace_argument(vm, host, args, 0)? else {
        return Ok(Value::NULL);
    };
    let Some(start) = namespace_lookup_start(vm, host, this)? else {
        return Ok(Value::NULL);
    };
    let found = with_state(|s| locate_prefix_on_element(&s.page, start, &namespace));
    Ok(match found {
        Some(prefix) => str_value(vm, &prefix),
        None => Value::NULL,
    })
}

pub(super) fn node_is_default_namespace(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let namespace = namespace_argument(vm, host, args, 0)?;
    let start = namespace_lookup_start(vm, host, this)?;
    let no_prefix: Option<String> = None;
    let default = start
        .and_then(|start| with_state(|s| locate_namespace_on_element(&s.page, start, &no_prefix)));
    Ok(if default == namespace {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

fn install_late_overrides(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    if let Some(element) = global_proto(vm, host, "Element") {
        install_accessor(
            vm,
            host,
            element,
            "attributes",
            Some(element_attributes_fixed),
            None,
        );
        install_accessor(
            vm,
            host,
            element,
            "children",
            Some(element_children_fixed),
            None,
        );
        install_accessor(
            vm,
            host,
            element,
            "outerHTML",
            Some(element_outer_html_fixed),
            Some(element_outer_html_set_fixed),
        );
        install_accessor(
            vm,
            host,
            element,
            "localName",
            Some(element_local_name_fixed),
            None,
        );
        install_method(
            vm,
            host,
            element,
            "getElementsByTagName",
            element_get_elements_by_tag_name_fixed,
        );
        install_method(
            vm,
            host,
            element,
            "setAttributeNS",
            super::element_attrs::element_set_attribute_ns,
        );
        install_method(
            vm,
            host,
            element,
            "webkitMatchesSelector",
            super::element_ops::element_matches,
        );
        for (name, key) in [
            ("append", "__ks_orig_element_append"),
            ("prepend", "__ks_orig_element_prepend"),
            ("replaceChildren", "__ks_orig_element_replace_children"),
        ] {
            if let Ok(existing) = get_prop(vm, host, Value::from_object(element), name) {
                let atom = vm.intern(key);
                vm.declare_global(atom, existing, true);
            }
        }
        install_method(vm, host, element, "append", parent_append_guarded);
        install_method(vm, host, element, "prepend", parent_prepend_guarded);
        install_method(
            vm,
            host,
            element,
            "replaceChildren",
            parent_replace_children_guarded,
        );
        super::html_element::install_aria_element_reflections(vm, host, element);
    }
    for proto_name in ["DocumentFragment", "ShadowRoot"] {
        if let Some(proto) = global_proto(vm, host, proto_name) {
            for (name, key) in [
                ("append", "__ks_orig_fragment_append"),
                ("prepend", "__ks_orig_fragment_prepend"),
                ("replaceChildren", "__ks_orig_fragment_replace_children"),
            ] {
                let atom = vm.intern(key);
                if vm.global_binding(atom).is_none()
                    && let Ok(existing) = get_prop(vm, host, Value::from_object(proto), name)
                {
                    vm.declare_global(atom, existing, true);
                }
            }
            install_method(vm, host, proto, "append", parent_append_guarded);
            install_method(vm, host, proto, "prepend", parent_prepend_guarded);
            install_method(
                vm,
                host,
                proto,
                "replaceChildren",
                parent_replace_children_guarded,
            );
        }
    }
    for name in ["HTMLElement", "SVGElement"] {
        if let Some(proto) = global_proto(vm, host, name) {
            install_accessor(
                vm,
                host,
                proto,
                "translate",
                Some(super::html_element::html_translate_get),
                Some(super::html_element::html_translate_set),
            );
        }
    }
    if let Some(title) = global_proto(vm, host, "HTMLTitleElement") {
        install_accessor(
            vm,
            host,
            title,
            "text",
            Some(super::html_element::title_element_text_get),
            Some(super::html_element::title_element_text_set),
        );
    }
    for name in ["HTMLAnchorElement", "HTMLAreaElement"] {
        if let Some(proto) = global_proto(vm, host, name) {
            install_accessor(
                vm,
                host,
                proto,
                "href",
                Some(html_href_get_fixed),
                Some(super::anchor::anchor_href_set),
            );
        }
    }
    if let Some(document) = global_proto(vm, host, "Document") {
        install_method(
            vm,
            host,
            document,
            "getElementsByTagName",
            element_get_elements_by_tag_name_fixed,
        );
        install_method(vm, host, document, "createElementNS", create_ns_element);
        install_method(
            vm,
            host,
            document,
            "createProcessingInstruction",
            super::document_impl::create_processing_instruction_checked,
        );
    }
    if let Some(collection) = global_proto(vm, host, "HTMLCollection") {
        for (method, wrapper) in [
            ("item", hc_item_method as NativeFnPtr),
            ("namedItem", hc_named_item_method as NativeFnPtr),
        ] {
            install_method(vm, host, collection, method, wrapper);
        }
    }
    if let Some(table) = global_proto(vm, host, "HTMLTableElement") {
        install_accessor(vm, host, table, "tBodies", Some(table_t_bodies_get), None);
        install_accessor(vm, host, table, "rows", Some(table_rows_get), None);
    }
    if let Some(section) = global_proto(vm, host, "HTMLTableSectionElement") {
        install_accessor(
            vm,
            host,
            section,
            "rows",
            Some(table_section_rows_get),
            None,
        );
    }
    if let Some(row) = global_proto(vm, host, "HTMLTableRowElement") {
        install_accessor(vm, host, row, "cells", Some(table_row_cells_get), None);
    }
    if let Some(node_proto) = with_state(|s| s.protos.node) {
        if let Ok(existing) = get_prop(vm, host, Value::from_object(node_proto), "replaceChild") {
            let atom = vm.intern("__ks_hc_orig_replace_child");
            vm.declare_global(atom, existing, true);
        }
        install_method(
            vm,
            host,
            node_proto,
            "replaceChild",
            node_replace_child_fixed,
        );
    }
    if let Some(cd) = global_proto(vm, host, "CharacterData") {
        let key = crate::strings::intern_js_str(vm, "data");
        if let Ok(Some(desc)) =
            wind::vm::get_own_property_desc(vm, host, Value::from_object(cd), key)
        {
            let atom = vm.intern("data");
            let getter = match desc.get {
                Some(getter) => getter,
                None => vm.register_native(atom, char_data_get),
            };
            let setter = vm.register_native(atom, char_data_data_set_wrap);
            let next = PropDesc {
                value: None,
                writable: None,
                get: Some(getter),
                set: Some(setter),
                enumerable: Some(true),
                configurable: Some(true),
            };
            let _ = wind::vm::define_own_property(vm, host, Value::from_object(cd), key, &next);
        }
        for (method, wrapper) in [
            ("appendData", char_data_append_wrap as NativeFnPtr),
            ("insertData", char_data_insert_wrap as NativeFnPtr),
            ("deleteData", char_data_delete_wrap as NativeFnPtr),
            ("replaceData", char_data_replace_wrap as NativeFnPtr),
        ] {
            install_method(vm, host, cd, method, wrapper);
        }
    }
    if let Some(range) = global_proto(vm, host, "Range") {
        for (method, key, wrapper) in [
            (
                "deleteContents",
                "__ks_hc_orig_range_delete",
                range_delete_wrap as NativeFnPtr,
            ),
            (
                "extractContents",
                "__ks_hc_orig_range_extract",
                range_extract_wrap as NativeFnPtr,
            ),
            (
                "insertNode",
                "__ks_hc_orig_range_insert",
                range_insert_wrap as NativeFnPtr,
            ),
            (
                "surroundContents",
                "__ks_hc_orig_range_surround",
                range_surround_wrap as NativeFnPtr,
            ),
        ] {
            if let Ok(existing) = get_prop(vm, host, Value::from_object(range), method) {
                let atom = vm.intern(key);
                vm.declare_global(atom, existing, true);
            }
            install_method(vm, host, range, method, wrapper);
        }
    }
}

pub(super) fn install_post_install(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    crate::register_late_install(install_late_overrides);
    if let Some(element_proto) = with_state(|s| s.protos.element) {
        install_accessor(
            vm,
            host,
            element_proto,
            "classList",
            Some(super::element::element_class_list),
            Some(element_class_list_set),
        );
        install_accessor(
            vm,
            host,
            element_proto,
            "tagName",
            Some(element_tag_name_override),
            None,
        );
        for (name, method) in [
            ("getHTML", super::element::element_get_html as NativeFnPtr),
            (
                "setHTMLUnsafe",
                super::element::element_set_html_unsafe as NativeFnPtr,
            ),
            (
                "setAttributeNode",
                super::element::element_set_attribute_node as NativeFnPtr,
            ),
            (
                "setAttributeNodeNS",
                super::element::element_set_attribute_node as NativeFnPtr,
            ),
            (
                "removeAttributeNode",
                super::element::element_remove_attribute_node as NativeFnPtr,
            ),
        ] {
            install_method(vm, host, element_proto, name, method);
        }
    }
    if let Some(template_proto) = with_state(|s| s.protos.html_template) {
        for (name, getter, setter) in [
            (
                "shadowRootMode",
                super::element::template_shadow_root_mode_get as NativeFnPtr,
                super::element::template_shadow_root_mode_set as NativeFnPtr,
            ),
            (
                "shadowRootDelegatesFocus",
                super::element::template_shadow_delegates_focus_get as NativeFnPtr,
                super::element::template_shadow_delegates_focus_set as NativeFnPtr,
            ),
            (
                "shadowRootSerializable",
                super::element::template_shadow_serializable_get as NativeFnPtr,
                super::element::template_shadow_serializable_set as NativeFnPtr,
            ),
            (
                "shadowRootClonable",
                super::element::template_shadow_clonable_get as NativeFnPtr,
                super::element::template_shadow_clonable_set as NativeFnPtr,
            ),
            (
                "shadowRootSlotAssignment",
                super::element::template_shadow_slot_assignment_get as NativeFnPtr,
                super::element::template_shadow_slot_assignment_set as NativeFnPtr,
            ),
        ] {
            install_accessor(vm, host, template_proto, name, Some(getter), Some(setter));
        }
    }
    if let Some(shadow_proto) = with_state(|s| s.protos.shadow_root) {
        install_accessor(
            vm,
            host,
            shadow_proto,
            "mode",
            Some(super::document_fragments::shadow_root_mode),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "delegatesFocus",
            Some(super::document_fragments::shadow_root_delegates_focus),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "serializable",
            Some(super::document_fragments::shadow_root_serializable),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "clonable",
            Some(super::document_fragments::shadow_root_clonable),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "slotAssignment",
            Some(super::document_fragments::shadow_root_slot_assignment),
            None,
        );
        install_accessor(
            vm,
            host,
            shadow_proto,
            "host",
            Some(super::document_fragments::shadow_root_host),
            None,
        );
        install_method(
            vm,
            host,
            shadow_proto,
            "getHTML",
            super::document_fragments::shadow_root_get_html,
        );
        install_method(
            vm,
            host,
            shadow_proto,
            "setHTMLUnsafe",
            super::document_fragments::shadow_root_set_html_unsafe,
        );
    }
    if let Some(document_ctor) = global_value(vm, host, "Document").as_object() {
        install_method(
            vm,
            host,
            document_ctor,
            "parseHTMLUnsafe",
            super::document_nodes::doc_parse_html_unsafe,
        );
    }
    if let Some(node_proto) = with_state(|s| s.protos.node) {
        install_accessor(vm, host, node_proto, "baseURI", Some(node_base_uri), None);
    }
}
