// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Accessible name and description computation.

use wave_dom::NodeId;

use crate::traits::{WaveElement, WaveNode, WavePage};

use super::roles::{input_type, role_attribute};
use super::{
    Builder, attr, collapse, hidden_by_closed_details, is_skipped_tag, js_trim, split_js_ws, tag_of,
};

fn tree_root(page: &WavePage, node: NodeId) -> NodeId {
    let mut cur = node;
    while let Some(parent) = page.parent_node(cur) {
        if page.node_type(parent) == 11 {
            return parent;
        }
        cur = parent;
    }
    cur
}

impl Builder<'_> {
    pub(super) fn text_from_subtree(&self, node: NodeId, exclude: Option<NodeId>) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut stack = self.page.child_nodes(node);
        stack.reverse();
        while let Some(id) = stack.pop() {
            if Some(id) == exclude {
                continue;
            }
            match self.page.node_type(id) {
                3 => {
                    if hidden_by_closed_details(self.page, id) {
                        continue;
                    }
                    let text = self.page.text_content(id);
                    if !text.is_empty() {
                        parts.push(text);
                    }
                }
                1 => self.push_subtree_element(id, exclude, &mut parts, &mut stack),
                _ => {}
            }
        }
        collapse(&parts.join(" "))
    }

    fn push_subtree_element(
        &self,
        id: NodeId,
        exclude: Option<NodeId>,
        parts: &mut Vec<String>,
        stack: &mut Vec<NodeId>,
    ) {
        let tag = tag_of(self.page, id);
        if is_skipped_tag(&tag)
            || attr(self.page, id, "aria-hidden").as_deref() == Some("true")
            || hidden_by_closed_details(self.page, id)
        {
            return;
        }
        if let Some(label) = attr(self.page, id, "aria-label")
            .map(|value| js_trim(&value).to_owned())
            .filter(|value| !value.is_empty())
        {
            parts.push(label);
            return;
        }
        if tag == "img" {
            if let Some(alt) = attr(self.page, id, "alt").filter(|value| !value.is_empty()) {
                parts.push(alt);
            }
            return;
        }
        let mut children = self.page.child_nodes(id);
        children.reverse();
        for child in children {
            if Some(child) != exclude {
                stack.push(child);
            }
        }
    }

    fn referenced_text(&self, value: &str, scope: NodeId) -> String {
        let root = tree_root(self.page, scope);
        let elements = self.page.get_elements_by_tag_name(root, "*");
        let parts: Vec<String> = split_js_ws(value)
            .into_iter()
            .filter_map(|id| {
                elements
                    .iter()
                    .copied()
                    .find(|&node| attr(self.page, node, "id").as_deref() == Some(id))
            })
            .map(|id| self.text_from_subtree(id, None))
            .collect();
        js_trim(&parts.join(" ")).to_owned()
    }

    pub(super) fn name(&self, node: NodeId, tag: &str) -> String {
        if let Some(text) = self.labelledby_name(node) {
            return text;
        }
        if let Some(label) = attr(self.page, node, "aria-label")
            .map(|value| js_trim(&value).to_owned())
            .filter(|value| !value.is_empty())
        {
            return label;
        }
        if let Some(text) = self.markup_name(node, tag) {
            return text;
        }
        if let Some(text) = self.control_label(node, tag) {
            return text;
        }
        if let Some(text) = self.child_caption_name(node, tag) {
            return text;
        }
        if let Some(text) = self.content_name(node, tag) {
            return text;
        }
        attr(self.page, node, "title")
            .map(|value| js_trim(&value).to_owned())
            .unwrap_or_default()
    }

    fn labelledby_name(&self, node: NodeId) -> Option<String> {
        let ids = attr(self.page, node, "aria-labelledby").filter(|value| !value.is_empty())?;
        let text = self.referenced_text(&ids, node);
        (!text.is_empty()).then_some(text)
    }

    fn markup_name(&self, node: NodeId, tag: &str) -> Option<String> {
        if matches!(tag, "img" | "area")
            && let Some(alt) = attr(self.page, node, "alt").filter(|value| !value.is_empty())
        {
            return Some(alt);
        }
        if tag != "input" {
            return None;
        }
        let kind = input_type(self.page, node);
        if matches!(kind.as_str(), "button" | "submit" | "reset") {
            if let Some(value) = attr(self.page, node, "value").filter(|value| !value.is_empty()) {
                return Some(value);
            }
            if kind == "submit" {
                return Some("Submit".to_owned());
            }
            if kind == "reset" {
                return Some("Reset".to_owned());
            }
        }
        if kind == "image"
            && let Some(alt) = attr(self.page, node, "alt").filter(|value| !value.is_empty())
        {
            return Some(alt);
        }
        None
    }

    fn control_label(&self, node: NodeId, tag: &str) -> Option<String> {
        if !matches!(
            tag,
            "button" | "input" | "meter" | "output" | "progress" | "select" | "textarea"
        ) {
            return None;
        }
        if let Some(label) =
            attr(self.page, node, "id").and_then(|id| self.label_for.get(&id).copied())
        {
            let exclude = self.page.contains(label, node).then_some(node);
            let text = self.text_from_subtree(label, exclude);
            if !text.is_empty() {
                return Some(text);
            }
        }
        let wrapped = self.wrapping_label(node);
        if !wrapped.is_empty() {
            return Some(wrapped);
        }
        if !matches!(tag, "input" | "textarea") {
            return None;
        }
        attr(self.page, node, "placeholder").filter(|value| !value.is_empty())
    }

    fn labelable_control(&self, node: NodeId) -> bool {
        if self.page.node_type(node) != 1 {
            return false;
        }
        match tag_of(self.page, node).as_str() {
            "input" => attr(self.page, node, "type")
                .is_none_or(|value| !value.trim().eq_ignore_ascii_case("hidden")),
            "button" | "select" | "textarea" | "meter" | "output" | "progress" => true,
            _ => false,
        }
    }

    fn first_labelable_descendant(&self, parent: NodeId) -> Option<NodeId> {
        let mut stack = self.page.child_nodes(parent);
        stack.reverse();
        while let Some(node) = stack.pop() {
            if self.labelable_control(node) {
                return Some(node);
            }
            let children = self.page.child_nodes(node);
            for child in children.into_iter().rev() {
                stack.push(child);
            }
        }
        None
    }

    fn label_control(&self, label: NodeId) -> Option<NodeId> {
        if let Some(raw_for) = attr(self.page, label, "for") {
            let id = raw_for.trim();
            if id.is_empty() {
                return None;
            }
            let root = tree_root(self.page, label);
            return self
                .page
                .get_elements_by_tag_name(root, "*")
                .into_iter()
                .find(|&node| {
                    node != label
                        && attr(self.page, node, "id").as_deref() == Some(id)
                        && self.labelable_control(node)
                });
        }
        self.first_labelable_descendant(label)
    }

    fn wrapping_label(&self, node: NodeId) -> String {
        let mut parent = self.page.parent_node(node);
        for _ in 0..8 {
            let Some(id) = parent else {
                break;
            };
            if tag_of(self.page, id) == "label" && self.label_control(id) == Some(node) {
                return self.text_from_subtree(id, Some(node));
            }
            parent = self.page.parent_node(id);
        }
        String::new()
    }

    fn child_caption_name(&self, node: NodeId, tag: &str) -> Option<String> {
        let child_tag = match tag {
            "fieldset" => "legend",
            "table" => "caption",
            "figure" => "figcaption",
            "svg" => "title",
            _ => return None,
        };
        let child = self
            .page
            .child_nodes(node)
            .into_iter()
            .find(|&id| tag_of(self.page, id) == child_tag)?;
        Some(self.text_from_subtree(child, None))
    }

    fn content_name(&self, node: NodeId, tag: &str) -> Option<String> {
        let from_tag = matches!(
            tag,
            "a" | "button"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "summary"
                | "th"
                | "td"
                | "option"
                | "figcaption"
                | "label"
                | "legend"
        );
        let from_role = matches!(
            role_attribute(self.page, node).as_str(),
            "button"
                | "cell"
                | "checkbox"
                | "columnheader"
                | "gridcell"
                | "heading"
                | "link"
                | "menuitem"
                | "menuitemcheckbox"
                | "menuitemradio"
                | "option"
                | "radio"
                | "row"
                | "rowheader"
                | "switch"
                | "tab"
                | "tooltip"
                | "treeitem"
        );
        if !from_tag && !from_role {
            return None;
        }
        let text = self.text_from_subtree(node, None);
        (!text.is_empty()).then_some(text)
    }

    pub(super) fn description(&self, node: NodeId) -> String {
        if let Some(value) = attr(self.page, node, "aria-describedby").filter(|v| !v.is_empty()) {
            let text = self.referenced_text(&value, node);
            if !text.is_empty() {
                return text;
            }
        }
        attr(self.page, node, "aria-description")
            .map(|value| js_trim(&value).to_owned())
            .unwrap_or_default()
    }
}
