// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! HTML element directionality for `:dir()`. The CSS `direction` property plays no part.

use super::matcher::{tree_parent, MatchCache};
use crate::ascii::{eq_ci, eq_ci_any};
use crate::dom::{DomView, NamespaceId, NodeId};
use crate::inline_vec::InlineVec;

/// Cache keys below the position keys of `nth_key`. An `auto` element caches its own scan
/// apart from the answer its children inherit.
const DIR_KEY: usize = usize::MAX - 8;
const AUTO_KEY: usize = usize::MAX - 9;

/// Input types whose value has no direction. Every other type reads `value`.
const INPUTS_WITHOUT_TEXT: &[&str] = &[
    "checkbox",
    "color",
    "date",
    "datetime-local",
    "file",
    "image",
    "month",
    "number",
    "radio",
    "range",
    "time",
    "week",
];

/// Direction of a strong character: `Some(true)` is right-to-left.
fn strong_direction(ch: char) -> Option<bool> {
    match ch {
        '\u{200E}' => Some(false),
        '\u{200F}' => Some(true),
        _ if !ch.is_alphabetic() => None,
        '\u{0590}'..='\u{08FF}'
        | '\u{FB1D}'..='\u{FDFF}'
        | '\u{FE70}'..='\u{FEFF}'
        | '\u{10800}'..='\u{10FFF}'
        | '\u{1E800}'..='\u{1EFFF}' => Some(true),
        _ => Some(false),
    }
}

fn text_direction(text: &str) -> Option<bool> {
    text.chars().find_map(strong_direction)
}

/// Whether the element is right-to-left. The nearest element that sets a direction decides,
/// so an element without one reuses the answer of its parent.
#[cold]
#[inline(never)]
pub(crate) fn is_rtl<D: DomView>(dom: &D, node: NodeId, cache: &mut MatchCache) -> bool {
    if let Some(own) = cached_own_direction(dom, node, cache) {
        return own;
    }
    let parent = tree_parent(dom, node);
    let mut current = parent;
    let mut rtl = false;
    while let Some(ancestor) = current {
        let known = cache
            .chain(ancestor, DIR_KEY, u32::MAX)
            .or_else(|| cached_own_direction(dom, ancestor, cache));
        if let Some(known) = known {
            rtl = known;
            break;
        }
        current = tree_parent(dom, ancestor);
    }
    if let Some(parent) = parent {
        cache.store_chain(parent, DIR_KEY, u32::MAX, rtl);
    }
    rtl
}

/// The subtree whose directions a change below `root` can alter: the parent of the outermost
/// ancestor that reads its direction from its text, so that its siblings restyle too.
pub(crate) fn auto_direction_root<D: DomView>(dom: &D, root: NodeId) -> NodeId {
    let mut widest = root;
    let mut current = Some(root);
    while let Some(node) = current {
        let parent = tree_parent(dom, node);
        if reads_own_text(dom, node) {
            widest = parent.unwrap_or(node);
        }
        current = parent;
    }
    widest
}

fn reads_own_text<D: DomView>(dom: &D, node: NodeId) -> bool {
    match dom.attr_value(node, "dir") {
        Some(dir) if eq_ci_any(dir, &["ltr", "rtl"]) => false,
        Some(dir) if eq_ci(dir, "auto") => true,
        _ => dom.tag_name(node).is_some_and(|tag| eq_ci(tag, "bdi")),
    }
}

/// How an element sets its own direction.
enum OwnDirection {
    /// The value is `true` for right-to-left.
    Fixed(bool),
    /// The element's text or value decides.
    Auto,
}

fn declared_direction<D: DomView>(dom: &D, node: NodeId) -> Option<OwnDirection> {
    if dom.namespace(node) != NamespaceId::Html {
        return None;
    }
    if let Some(dir) = dom.attr_value(node, "dir") {
        if eq_ci(dir, "ltr") {
            return Some(OwnDirection::Fixed(false));
        }
        if eq_ci(dir, "rtl") {
            return Some(OwnDirection::Fixed(true));
        }
        if eq_ci(dir, "auto") {
            return Some(OwnDirection::Auto);
        }
    }
    let tag = dom.tag_name(node)?;
    if eq_ci(tag, "bdi") {
        return Some(OwnDirection::Auto);
    }
    let is_tel = eq_ci(tag, "input") && input_type(dom, node).is_some_and(|ty| eq_ci(ty, "tel"));
    is_tel.then_some(OwnDirection::Fixed(false))
}

/// Whether the text or value of an `auto` element is right-to-left.
fn auto_is_rtl<D: DomView>(dom: &D, node: NodeId) -> bool {
    let is_input = dom.tag_name(node).is_some_and(|tag| eq_ci(tag, "input"));
    let found = if !is_input {
        first_strong_in(dom, node)
    } else if input_type(dom, node).is_some_and(|ty| eq_ci_any(ty, INPUTS_WITHOUT_TEXT)) {
        None
    } else {
        dom.attr_value(node, "value").and_then(text_direction)
    };
    found.unwrap_or(false)
}

/// The direction the element sets for itself, if any. `Some(true)` is right-to-left.
pub(crate) fn own_direction<D: DomView>(dom: &D, node: NodeId) -> Option<bool> {
    match declared_direction(dom, node)? {
        OwnDirection::Fixed(rtl) => Some(rtl),
        OwnDirection::Auto => Some(auto_is_rtl(dom, node)),
    }
}

/// `own_direction` that scans the text of an `auto` element once per cache.
fn cached_own_direction<D: DomView>(dom: &D, node: NodeId, cache: &mut MatchCache) -> Option<bool> {
    if let OwnDirection::Fixed(rtl) = declared_direction(dom, node)? {
        return Some(rtl);
    }
    if let Some(known) = cache.chain(node, AUTO_KEY, u32::MAX) {
        return Some(known);
    }
    let rtl = auto_is_rtl(dom, node);
    cache.store_chain(node, AUTO_KEY, u32::MAX, rtl);
    Some(rtl)
}

fn input_type<D: DomView>(dom: &D, node: NodeId) -> Option<&str> {
    dom.attr_value(node, "type")
}

/// The first strong character below `root`, in tree order.
fn first_strong_in<D: DomView>(dom: &D, root: NodeId) -> Option<bool> {
    let mut stack: InlineVec<NodeId, 32> = InlineVec::new();
    push_children(dom, root, &mut stack);
    while let Some(node) = stack.pop() {
        if dom.is_text(node) {
            let found = dom.text(node).and_then(text_direction);
            if found.is_some() {
                return found;
            }
        } else if dom.is_element(node) && !isolates_text(dom, node) {
            push_children(dom, node, &mut stack);
        }
    }
    None
}

fn push_children<D: DomView>(dom: &D, node: NodeId, stack: &mut InlineVec<NodeId, 32>) {
    let mut child = dom.last_child(node);
    while let Some(id) = child {
        stack.push(id);
        child = dom.prev_sibling(id);
    }
}

/// Elements whose text never decides the direction of an `auto` ancestor.
fn isolates_text<D: DomView>(dom: &D, node: NodeId) -> bool {
    if dom.namespace(node) != NamespaceId::Html {
        return false;
    }
    let sets_dir = dom
        .attr_value(node, "dir")
        .is_some_and(|dir| eq_ci_any(dir, &["ltr", "rtl", "auto"]));
    sets_dir
        || dom
            .tag_name(node)
            .is_some_and(|tag| eq_ci_any(tag, &["bdi", "script", "style", "textarea"]))
}
