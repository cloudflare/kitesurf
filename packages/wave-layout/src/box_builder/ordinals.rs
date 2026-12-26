// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numbers of list items. They are a sequence of their own: `counters(list-item)` follows the CSS
//! counter properties, but a marker follows the list, its attributes and its items.

use rustc_hash::FxHashMap;
use style::selector_parser::PseudoElement;
use wave_dom::element::ElementData;
use wave_dom::flat_tree::{flat_children, flat_parent};
use wave_dom::{Document, NodeId};

use super::element_display;
use crate::style_extract::{extract_box_style, DisplayMode};

/// The running number of one list, or of the items without a list in one parent.
struct Scope {
    owner: NodeId,
    value: i32,
    reversed: bool,
}

#[derive(Default)]
pub(crate) struct ListOrdinals {
    /// Lists around the current element, the innermost last.
    lists: Vec<Scope>,
    /// Numbers of items that are in no list, by parent element.
    loose: FxHashMap<NodeId, i32>,
    outer: usize, // Lists around the part of the page that is built, if one is known.
}

impl ListOrdinals {
    pub(crate) fn enter_list(&mut self, owner: NodeId, before_first: i32, reversed: bool) {
        self.lists.push(Scope {
            owner,
            value: before_first,
            reversed,
        });
    }

    /// Go on in a list around the part of the page that is built, from the number of the item in
    /// front of that.
    pub(crate) fn go_on_in(&mut self, list: NodeId, number: i32) {
        self.enter_list(list, number, false);
        self.outer = self.lists.len();
    }

    /// Pops only when `node` is the innermost list.
    pub(crate) fn exit(&mut self, node: NodeId) {
        if self.lists.last().is_some_and(|scope| scope.owner == node) {
            self.lists.pop();
        }
    }

    /// Whether an item here is in no list that is being built. If only a part of the page is built,
    /// it can be in one around that.
    pub(crate) fn are_loose(&self) -> bool {
        self.lists.len() == self.outer
    }

    /// The innermost list, and the number that it goes on from.
    /// Items outside of any list count by their parent, and have none.
    pub(crate) fn list(&self) -> Option<(NodeId, i32)> {
        let scope = self.lists.last()?;
        Some((scope.owner, scope.value))
    }

    /// Count one item and return its number.
    pub(crate) fn next_item(
        &mut self,
        parent: Option<NodeId>,
        step: Option<i32>,
        fixed: Option<i32>,
    ) -> i32 {
        let (value, reversed) = match self.lists.last() {
            Some(scope) => (scope.value, scope.reversed),
            None => (
                parent
                    .and_then(|parent| self.loose.get(&parent).copied())
                    .unwrap_or(0),
                false,
            ),
        };
        let next = fixed.unwrap_or_else(|| {
            let delta = step.unwrap_or(if reversed { -1 } else { 1 });
            value.saturating_add(delta)
        });
        if let Some(scope) = self.lists.last_mut() {
            scope.value = next;
        } else if let Some(parent) = parent {
            self.loose.insert(parent, next);
        }
        next
    }
}

/// The list that counts the items in `node`, which can be that itself. Boxes for a part of the
/// page have to find it here, because they are built without a look at what is around them.
pub(crate) fn list_around(doc: &Document, node: NodeId) -> Option<NodeId> {
    let parent = |&node: &NodeId| flat_parent(doc, node);
    std::iter::successors(Some(node), parent).find(|&node| doc.element(node).is_some_and(is_list))
}

pub(crate) fn is_list(el: &ElementData) -> bool {
    el.ns.is_html() && matches!(&*el.local_name, "ol" | "ul" | "menu" | "dir")
}

pub(crate) fn parse_integer(raw: &str) -> Option<i32> {
    let mut chars = raw.chars().peekable();
    while chars
        .peek()
        .is_some_and(|c| matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r'))
    {
        chars.next();
    }
    let mut negative = false;
    match chars.peek() {
        Some('+') => {
            chars.next();
        }
        Some('-') => {
            negative = true;
            chars.next();
        }
        _ => {}
    }
    let mut digits = 0usize;
    let mut value: i64 = 0;
    while let Some(&c) = chars.peek() {
        if !c.is_ascii_digit() {
            break;
        }
        chars.next();
        digits += 1;
        value = value
            .checked_mul(10)?
            .checked_add((c as u8 - b'0') as i64)?;
    }
    if digits == 0 {
        return None;
    }
    let signed = if negative { -value } else { value };
    i32::try_from(signed).ok()
}

fn pseudo_is_item(doc: &Document, node: NodeId, pseudo: PseudoElement) -> bool {
    let Some(data) = doc.stylo_data(node) else {
        return false;
    };
    let data = data.borrow();
    let Some(cv) = data.styles.pseudos.get(&pseudo) else {
        return false;
    };
    let style = extract_box_style(cv);
    style.display != DisplayMode::None
        && !style.content_none()
        && (style.display == DisplayMode::ListItem || style.is_inline_list_item())
}

pub(crate) fn count_items(doc: &Document, list: NodeId, budget: &mut usize) -> i32 {
    let mut count = 0i32;
    for pseudo in [PseudoElement::Before, PseudoElement::After] {
        if pseudo_is_item(doc, list, pseudo) {
            count = count.saturating_add(1);
        }
    }
    let mut stack: Vec<NodeId> = flat_children(doc, list);
    while let Some(node) = stack.pop() {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let Some(el) = doc.element(node) else {
            continue;
        };
        let Some((is_none, is_list_item)) = element_display(doc, node) else {
            continue;
        };
        if is_none {
            continue;
        }
        if is_list_item {
            count = count.saturating_add(1);
        }
        for pseudo in [PseudoElement::Before, PseudoElement::After] {
            if pseudo_is_item(doc, node, pseudo) {
                count = count.saturating_add(1);
            }
        }
        if is_list(el) {
            continue;
        }
        stack.extend(flat_children(doc, node));
    }
    count
}
