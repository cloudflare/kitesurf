// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM tree mutation helpers that keep observers and connected-subtree hooks in sync.

use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{NodeId, NodeKind};
use wind::error::{ErrorKind, JsError};
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;
use crate::state::{WaveWindState, with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode};

use super::collections::{bump_dom_epoch, is_in_main_document};
use super::helpers::{
    attr_string, ext_notify_child_list, is_connected, is_fragment, local_name_string,
    next_sibling_of, node_children, node_kind, parent_of, prev_sibling_of, str_of,
    throw_dom_exception,
};
use super::named_props::{register_named_subtree, unregister_named_subtree};

fn stylesheet_link_href(vm: &mut Vm, node: NodeId) -> Option<String> {
    let rel = attr_string(vm, node, "rel")?;
    if !rel
        .split_ascii_whitespace()
        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
    {
        return None;
    }
    attr_string(vm, node, "href")
}

#[derive(Clone, Copy)]
enum SubtreeHook {
    Style,
    Script,
    Link,
}

fn special_element_hook(_vm: &Vm, node: NodeId) -> Option<SubtreeHook> {
    with_state(|s| {
        if !s.page.namespace(node).is_some_and(|ns| ns.is_html()) {
            return None;
        }
        match s.page.local_name(node).map(|n| n.as_ref()) {
            Some("style") => Some(SubtreeHook::Style),
            Some("script") => Some(SubtreeHook::Script),
            Some("link") => Some(SubtreeHook::Link),
            _ => None,
        }
    })
}

fn apply_stylesheet_link(_vm: &mut Vm, node: NodeId, _href: &str) {
    with_state_mut(|s| {
        if let Some((css, _)) = crate::style_gate::ensure_link(s, node) {
            crate::style_gate::apply_link_css(s, node, &css);
            if !s.pending_links.contains(&node) {
                s.pending_links.push(node);
            }
        } else {
            s.page.doc.remove_stylesheet_for_node(node);
        }
    });
}

/// Re-evaluates a connected `<link rel=stylesheet>` after an attribute that affects its load.
pub(super) fn sync_link_after_attr(vm: &mut Vm, node: NodeId, attr: &str) {
    if !matches!(
        attr.to_ascii_lowercase().as_str(),
        "href" | "rel" | "crossorigin" | "nonce" | "integrity"
    ) || !with_state(|s| s.page.is_connected(node))
    {
        return;
    }
    if let Some(href) = stylesheet_link_href(vm, node) {
        apply_stylesheet_link(vm, node, &href);
    } else {
        with_state_mut(|s| {
            let _ = s.link_styles.remove(&node.raw());
            s.page.doc.remove_stylesheet_for_node(node);
        });
    }
}

fn push_children(_vm: &Vm, node: NodeId, stack: &mut Vec<NodeId>) {
    with_state(|s| {
        let mut child = s.page.first_child(node);
        while let Some(c) = child {
            stack.push(c);
            child = s.page.next_sibling(c);
        }
    });
}

/// Marks a subtree's newly connected elements: `<style>` gets settled into the cascade,
/// `<link rel=stylesheet>` fetches its sheet, and `<script>` is queued in `pending_scripts`.
pub(super) fn on_subtree_connected(vm: &mut Vm, root: NodeId) {
    if !is_connected(vm, root) {
        return;
    }
    if with_state(|s| s.page.first_child(root).is_none()) {
        match special_element_hook(vm, root) {
            Some(SubtreeHook::Style) => {
                with_state_mut(|s| {
                    s.page.doc.update_style_element(root);
                    s.page.mark_mutated();
                });
            }
            Some(SubtreeHook::Script) => {
                with_state_mut(|s| {
                    if !s.pending_scripts.contains(&root) {
                        s.pending_scripts.push(root);
                    }
                });
            }
            Some(SubtreeHook::Link) => {
                if let Some(href) = stylesheet_link_href(vm, root) {
                    apply_stylesheet_link(vm, root, &href);
                }
            }
            None => {}
        }
        return;
    }
    let mut stack = vec![root];
    let mut styles: Vec<NodeId> = Vec::new();
    let mut scripts: Vec<NodeId> = Vec::new();
    let mut links: Vec<(NodeId, String)> = Vec::new();
    while let Some(node) = stack.pop() {
        match special_element_hook(vm, node) {
            Some(SubtreeHook::Style) => styles.push(node),
            Some(SubtreeHook::Script) => scripts.push(node),
            Some(SubtreeHook::Link) => {
                if let Some(href) = stylesheet_link_href(vm, node) {
                    links.push((node, href));
                }
            }
            None => {}
        }
        push_children(vm, node, &mut stack);
    }
    if !styles.is_empty() {
        with_state_mut(|s| {
            for node in styles {
                s.page.doc.update_style_element(node);
            }
            s.page.mark_mutated();
        });
    }
    for (node, href) in links {
        apply_stylesheet_link(vm, node, &href);
    }
    if !scripts.is_empty() {
        with_state_mut(|s| {
            for node in scripts {
                if !s.pending_scripts.contains(&node) {
                    s.pending_scripts.push(node);
                }
            }
        });
    }
}

/// Removes all children of `parent`, notifying observers and returning the removed nodes.
pub(super) fn remove_all_children(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
) -> Vec<NodeId> {
    let children = node_children(vm, parent);
    if children.is_empty() {
        return children;
    }
    let in_main = is_in_main_document(vm, parent);
    with_state_mut(|s| {
        for &child in &children {
            s.page.remove_child(parent, child);
        }
    });
    bump_dom_epoch();
    ext_notify_child_list(parent, &[], &children, None, None);
    if in_main {
        for &child in &children {
            unregister_named_subtree(vm, host, child);
        }
    }
    children
}

/// Inserts `child` into `parent` before `reference` (or at the end), handling fragments and
/// notifying observers.
pub(super) fn dom_insert_before(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    child: NodeId,
    reference: Option<NodeId>,
) -> Result<(), JsError> {
    if !matches!(
        node_kind(vm, parent),
        Some(NodeKind::Element | NodeKind::Document | NodeKind::ShadowRoot)
    ) {
        return Err(throw_dom_exception(
            vm,
            host,
            "HierarchyRequestError",
            "Node can only have children if it is a Document, DocumentFragment, or Element.",
        ));
    }
    if reference == Some(child) {
        return Ok(());
    }
    let child_is_fragment = is_fragment(vm, child);
    let fragment_children: Vec<NodeId> = if child_is_fragment {
        node_children(vm, child)
    } else {
        Vec::new()
    };
    let added: &[NodeId] = if child_is_fragment {
        &fragment_children
    } else {
        std::slice::from_ref(&child)
    };
    let prev = match reference {
        Some(r) => prev_sibling_of(vm, r),
        None => with_state(|s| s.page.last_child(parent)),
    };
    let next = reference;
    // Detach from any old parent first, so observers see the removal too.
    if let Some(old_parent) = parent_of(vm, child) {
        let old_prev = prev_sibling_of(vm, child);
        let old_next = next_sibling_of(vm, child);
        let ok = with_state_mut(|s| s.page.remove_child(old_parent, child));
        if ok {
            ext_notify_child_list(old_parent, &[], &[child], old_prev, old_next);
        }
    }
    let ok = with_state_mut(|s| s.page.insert_before(parent, child, reference));
    if !ok {
        return Err(JsError::new(ErrorKind::Error, "insertBefore failed"));
    }
    bump_dom_epoch();
    ext_notify_child_list(parent, added, &[], prev, next);
    let in_main = is_in_main_document(vm, parent);
    for &node in added {
        on_subtree_connected(vm, node);
        if in_main {
            register_named_subtree(vm, host, node);
        }
    }
    Ok(())
}

pub(super) fn dom_remove_child(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    child: NodeId,
) -> Result<(), JsError> {
    if parent_of(vm, child) != Some(parent) {
        return Err(JsError::new(
            ErrorKind::Error,
            "The node to be removed is not a child of this node.",
        ));
    }
    let in_main = is_in_main_document(vm, parent);
    let prev = prev_sibling_of(vm, child);
    let next = next_sibling_of(vm, child);
    let ok = with_state_mut(|s| s.page.remove_child(parent, child));
    if !ok {
        return Err(JsError::new(ErrorKind::Error, "removeChild failed"));
    }
    bump_dom_epoch();
    ext_notify_child_list(parent, &[], &[child], prev, next);
    if in_main {
        unregister_named_subtree(vm, host, child);
    }
    Ok(())
}

/// Converts arguments into nodes (strings become text nodes).
pub(super) fn args_to_nodes(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> Result<Vec<NodeId>, JsError> {
    let mut out = Vec::with_capacity(args.len());
    for &value in args {
        if let Some(node) = WaveWindState::unwrap_node(vm, value) {
            out.push(node);
        } else {
            let text = str_of(vm, host, value);
            let node = with_state_mut(|s| s.page.create_text_node(&text));
            out.push(node);
        }
    }
    Ok(out)
}

/// Validates a `(Node or DOMString)...` argument list before any insertion mutates the tree.
pub(super) fn validate_insert_args(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    parent: NodeId,
    args: &[Value],
) -> Result<(), JsError> {
    for &value in args {
        let Some(node) = WaveWindState::unwrap_node(vm, value) else {
            continue;
        };
        super::node::pre_insert_validity(vm, host, parent, node, None)?;
    }
    Ok(())
}

/// First following sibling of `node` that is not in `exclude` (spec's viable next sibling).
pub(super) fn viable_next_sibling(vm: &Vm, node: NodeId, exclude: &[NodeId]) -> Option<NodeId> {
    let mut cur = next_sibling_of(vm, node);
    while let Some(sibling) = cur {
        if !exclude.contains(&sibling) {
            return Some(sibling);
        }
        cur = next_sibling_of(vm, sibling);
    }
    None
}

/// Inserts nodes relative to `node` for `before`/`after`/`replaceWith`.
pub(super) fn insert_relative(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    node: NodeId,
    args: &[Value],
    mode: RelativeInsert,
) -> Result<(), JsError> {
    let Some(parent) = parent_of(vm, node) else {
        // Detached node: `before`/`after` are no-ops, `replaceWith` removes nothing.
        return Ok(());
    };
    let nodes = args_to_nodes(vm, host, args)?;
    if matches!(mode, RelativeInsert::Before) {
        for &n in &nodes {
            super::node::pre_insert_validity(vm, host, parent, n, Some(node))?;
        }
    } else {
        let reference = if matches!(mode, RelativeInsert::ReplaceWith) && !nodes.contains(&node) {
            Some(node)
        } else {
            viable_next_sibling(vm, node, &nodes)
        };
        for &n in &nodes {
            super::node::pre_insert_validity(vm, host, parent, n, reference)?;
        }
    }
    match mode {
        RelativeInsert::Before => {
            for &n in &nodes {
                dom_insert_before(vm, host, parent, n, Some(node))?;
            }
        }
        RelativeInsert::After => {
            let reference = viable_next_sibling(vm, node, &nodes);
            for &n in &nodes {
                dom_insert_before(vm, host, parent, n, reference)?;
            }
        }
        RelativeInsert::ReplaceWith => {
            if nodes.contains(&node) {
                let reference = viable_next_sibling(vm, node, &nodes);
                for &n in &nodes {
                    dom_insert_before(vm, host, parent, n, reference)?;
                }
            } else {
                for &n in &nodes {
                    dom_insert_before(vm, host, parent, n, Some(node))?;
                }
                dom_remove_child(vm, host, parent, node)?;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum RelativeInsert {
    Before,
    After,
    ReplaceWith,
}

/// Unwraps a parsed full-document fragment (`<html><head>…</head><body>…</body></html>`) to its
/// body children so document.write and body.innerHTML never nest `<html>`/`<head>` in the body.
pub(super) fn unwrap_body_document_nodes(vm: &mut Vm, nodes: Vec<NodeId>) -> Vec<NodeId> {
    let mut out = Vec::new();
    for node in nodes {
        let tag = local_name_string(vm, node);
        match tag.as_deref() {
            Some("html") => {
                let mut body_kids = None;
                let mut other = Vec::new();
                for child in node_children(vm, node) {
                    match local_name_string(vm, child).as_deref() {
                        Some("head") => {}
                        Some("body") => body_kids = Some(node_children(vm, child)),
                        _ => other.push(child),
                    }
                }
                if let Some(body) = body_kids {
                    out.extend(body);
                } else {
                    out.extend(other);
                }
            }
            Some("head") => {}
            Some("body") => out.extend(node_children(vm, node)),
            _ => out.push(node),
        }
    }
    out
}

/// Parses an HTML fragment in the context of `context` and returns detached child nodes.
pub(super) fn parse_html_fragment_nodes(vm: &mut Vm, context: NodeId, html: &str) -> Vec<NodeId> {
    let (context_local, context_ns) = with_state(|s| {
        let local = s
            .page
            .local_name(context)
            .cloned()
            .unwrap_or_else(|| LocalName::from("div"));
        let ns = s.page.namespace(context).unwrap_or(NamespaceId::Html);
        (local, ns)
    });
    let nodes = with_state_mut(|s| {
        let frag = s
            .page
            .doc
            .parse_fragment(html, context_local.clone(), context_ns, true);
        s.page.child_nodes(frag)
    });
    if *context_local == *"body" || *context_local == *"html" {
        unwrap_body_document_nodes(vm, nodes)
    } else {
        nodes
    }
}
