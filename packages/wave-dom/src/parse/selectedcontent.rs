// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `<selectedcontent>` syncing for select elements.

use html5ever::local_name;

use crate::{CloneOptions, Document, NodeId};

pub(super) fn on_option_closed(doc: &mut Document, option: NodeId) {
    if !doc.has_selectedcontent_elements() {
        return;
    }
    let Some(select) = crate::select_ancestor(doc, option) else {
        return;
    };
    if doc.attr(select, &local_name!("multiple")).is_some() {
        return;
    }
    let explicit = doc.attr(option, &local_name!("selected")).is_some();
    let disabled = doc.attr(option, &local_name!("disabled")).is_some()
        || crate::control_disabled_by_ancestor(doc, option);
    let current = doc
        .element(select)
        .and_then(|el| el.rare())
        .and_then(|rare| rare.selected_option);
    let new_selected = if explicit || (current.is_none() && !disabled) {
        Some(option)
    } else {
        current
    };
    if new_selected != current {
        if let Some(el) = doc.element_mut(select) {
            let rare = el.ensure_rare();
            rare.selected_option = new_selected;
            rare.select_has_selection = new_selected.is_some();
        }
        sync_selectedcontent(doc, select, new_selected);
    }
}

/// The enabled `<selectedcontent>` elements of `select` in tree order. HTML disables those inside
/// an `<option>`, a nested `<select>` or another `<selectedcontent>`, so a copy never feeds itself.
fn collect_selectedcontents(doc: &Document, select: NodeId) -> Vec<NodeId> {
    let mut targets = Vec::new();
    let mut stack = Vec::new();
    doc.push_children_reversed(select, &mut stack);
    while let Some(id) = stack.pop() {
        let Some(el) = doc.element(id) else {
            continue;
        };
        let is_html = el.ns().is_html();
        if is_html && *doc.tag_name(el) == local_name!("selectedcontent") {
            targets.push(id);
            continue;
        }
        if is_html
            && (*doc.tag_name(el) == local_name!("select")
                || *doc.tag_name(el) == local_name!("option"))
        {
            continue;
        }
        doc.push_children_reversed(id, &mut stack);
    }
    targets
}

pub(crate) fn subtree_contains_selectedcontent(doc: &Document, root: NodeId) -> bool {
    let Some(root_el) = doc.element(root) else {
        return false;
    };
    if root_el.ns().is_html() {
        if *doc.tag_name(root_el) == local_name!("selectedcontent") {
            return true;
        }
        if *doc.tag_name(root_el) == local_name!("select") {
            return false;
        }
    }
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let mut child = doc.links(id).and_then(|links| links.first_child());
        while let Some(child_id) = child {
            child = doc.links(child_id).and_then(|links| links.next_sibling);
            let Some(el) = doc.element(child_id) else {
                continue;
            };
            if el.ns().is_html() {
                if *doc.tag_name(el) == local_name!("selectedcontent") {
                    return true;
                }
                if *doc.tag_name(el) == local_name!("select") {
                    continue;
                }
            }
            stack.push(child_id);
        }
    }
    false
}

pub(crate) fn sync_selectedcontent(doc: &mut Document, select: NodeId, selected: Option<NodeId>) {
    if !doc.has_selectedcontent_elements() {
        return;
    }
    let targets = collect_selectedcontents(doc, select);
    if targets.is_empty() {
        return;
    }
    let multiple = doc.attr(select, &local_name!("multiple")).is_some();
    let option = if multiple {
        None
    } else {
        selected.filter(|&id| doc.links(id).is_some())
    };
    let mut children = Vec::new();
    let mut child = option
        .and_then(|option| doc.links(option))
        .and_then(|links| links.first_child());
    while let Some(id) = child {
        children.push(id);
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    for &content in &targets {
        while let Some(old) = doc.links(content).and_then(|links| links.first_child()) {
            doc.remove_node(old);
        }
    }
    for content in targets {
        for &child in &children {
            if let Some(cloned) = doc.clone_subtree(child, CloneOptions::SELECTED_CONTENT) {
                doc.append_fresh_child(content, cloned);
            }
        }
        doc.mark_node_dirty(content, true, true);
        doc.mark_style_change_at(content);
        doc.sync_url_target_after_move(content);
    }
}
