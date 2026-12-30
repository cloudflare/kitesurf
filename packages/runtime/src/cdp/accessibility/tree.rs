// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Accessibility tree construction and CDP node rendering.

use std::collections::HashMap;

use style::properties::ComputedValues;
use wave_dom::{Document, NodeId};

use crate::traits::{WaveDocument, WaveNode, WavePage};

use super::super::json::{Json, json_obj};
use super::roles::{implicit_role, input_type, role_attribute};
use super::states::{ax_property, bool_value, string_value};
use super::{
    AxNode, AxTree, Builder, ElemStatus, Inherited, Pending, attr, collapse, empty_nodes,
    hidden_by_closed_details, is_skipped_tag, param_bool, param_i32, param_str, param_u32, tag_of,
};

const ROOT_WEB_AREA_ROLE_ID: f64 = 144.0;

pub(super) fn build_tree(page: &WavePage, frame_id: &str, title: &str, url: &str) -> AxTree {
    let doc = &page.doc;
    let mut builder = Builder {
        page,
        doc,
        url,
        label_for: collect_label_for(page, doc),
        active: page.active_element(),
        nodes: Vec::new(),
    };
    let mut stack: Vec<Pending> = page
        .child_nodes(doc.root())
        .into_iter()
        .rev()
        .map(|node| Pending {
            node,
            parent: None,
            inherited: Inherited::default(),
        })
        .collect();
    let mut root_ax = None;
    while let Some(pending) = stack.pop() {
        let Some((index, descend)) = builder.visit(pending.node, pending.parent, pending.inherited)
        else {
            continue;
        };
        if pending.parent.is_none() && root_ax.is_none() {
            root_ax = Some(index);
        }
        let Some(next) = descend else {
            continue;
        };
        let children = page.child_nodes(pending.node);
        for child in children.into_iter().rev() {
            stack.push(Pending {
                node: child,
                parent: Some(index),
                inherited: next,
            });
        }
    }
    AxTree {
        frame_id: frame_id.to_owned(),
        title: title.to_owned(),
        url: url.to_owned(),
        doc_root_raw: doc.root().raw(),
        root_ax,
        nodes: builder.nodes,
    }
}

fn collect_label_for(page: &WavePage, doc: &Document) -> HashMap<String, NodeId> {
    let mut labels = HashMap::new();
    let mut stack = page.child_nodes(doc.root());
    while let Some(node) = stack.pop() {
        if page.node_type(node) != 1 {
            continue;
        }
        if tag_of(page, node) == "label"
            && let Some(for_id) = attr(page, node, "for").filter(|value| !value.is_empty())
        {
            labels.entry(for_id).or_insert(node);
        }
        stack.extend(page.child_nodes(node));
    }
    labels
}

impl Builder<'_> {
    fn visit(
        &mut self,
        node: NodeId,
        parent: Option<usize>,
        inherited: Inherited,
    ) -> Option<(usize, Option<Inherited>)> {
        match self.page.node_type(node) {
            3 => self
                .push_text(node, parent, inherited)
                .map(|index| (index, None)),
            1 => self.push_element(node, parent, inherited),
            _ => None,
        }
    }

    fn push_text(
        &mut self,
        node: NodeId,
        parent: Option<usize>,
        inherited: Inherited,
    ) -> Option<usize> {
        let text = collapse(&self.page.text_content(node));
        if text.is_empty() {
            return None;
        }
        let closed = hidden_by_closed_details(self.page, node);
        let hidden = inherited.hidden || inherited.aria_hidden || closed;
        let reason = if hidden {
            Some(if inherited.aria_hidden {
                "ariaHiddenSubtree"
            } else {
                "notRendered"
            })
        } else {
            None
        };
        let index = self.nodes.len();
        if let Some(parent_index) = parent {
            self.nodes[parent_index].children.push(index);
        }
        let ax = AxNode {
            ax_id: node.raw().to_string(),
            backend_dom_node_id: node.raw(),
            parent,
            ignored: hidden,
            ignored_reason: reason,
            role: if hidden {
                String::new()
            } else {
                "StaticText".to_owned()
            },
            role_kind: "internalRole",
            name: if hidden { String::new() } else { text },
            description: String::new(),
            value: None,
            properties: Vec::new(),
            children: Vec::new(),
        };
        self.nodes.push(ax);
        Some(index)
    }

    fn push_element(
        &mut self,
        node: NodeId,
        parent: Option<usize>,
        inherited: Inherited,
    ) -> Option<(usize, Option<Inherited>)> {
        let tag = tag_of(self.page, node);
        if is_skipped_tag(&tag) {
            return None;
        }
        let status = self.element_status(node, &tag, inherited);
        let index = self.nodes.len();
        if let Some(parent_index) = parent {
            self.nodes[parent_index].children.push(index);
        }
        let ignored = status.reason.is_some();
        let mut ax = AxNode {
            ax_id: node.raw().to_string(),
            backend_dom_node_id: node.raw(),
            parent,
            ignored,
            ignored_reason: status.reason,
            role: String::new(),
            role_kind: "internalRole",
            name: String::new(),
            description: String::new(),
            value: None,
            properties: Vec::new(),
            children: Vec::new(),
        };
        if !ignored {
            ax.role = status.role.clone();
            ax.role_kind = if status.explicit {
                "role"
            } else {
                "internalRole"
            };
            ax.name = self.name(node, &tag);
            ax.description = self.description(node);
            ax.value = self.value(node, &tag);
            let mut properties = self.properties(node, &tag, &status.role, inherited);
            push_invalid_property(self.page, node, &mut properties);
            ax.properties = properties;
        }
        self.nodes.push(ax);
        let descend = !status.no_box;
        Some((index, descend.then_some(status.next)))
    }

    fn element_status(&self, node: NodeId, tag: &str, inherited: Inherited) -> ElemStatus {
        let self_aria = attr(self.page, node, "aria-hidden").as_deref() == Some("true");
        let aria_hidden = inherited.aria_hidden || self_aria;
        let no_box = self.has_no_box(node, tag);
        let hidden = inherited.hidden || aria_hidden || no_box;
        let explicit_role = role_attribute(self.page, node);
        let explicit = !explicit_role.is_empty();
        let role = if explicit {
            explicit_role
        } else {
            implicit_role(self.page, node, tag)
        };
        let reason = if hidden {
            Some(if self_aria {
                "ariaHiddenElement"
            } else if aria_hidden {
                "ariaHiddenSubtree"
            } else {
                "notRendered"
            })
        } else if matches!(role.as_str(), "presentation" | "none") {
            Some("presentationalRole")
        } else if tag == "html" {
            Some("uninteresting")
        } else {
            None
        };
        let mut next = inherited;
        next.aria_hidden = aria_hidden;
        next.hidden = hidden;
        next.list_depth += usize::from(tag == "ul" || tag == "ol");
        let self_disabled = attr(self.page, node, "disabled").is_some();
        if tag == "fieldset" && self_disabled {
            next.disabled_fieldsets = next.disabled_fieldsets.saturating_add(1);
        }
        if tag == "legend" && self.escapes_disabled_fieldset(node) {
            next.disabled_fieldsets = next.disabled_fieldsets.saturating_sub(1);
        }
        next.disabled_choice |= matches!(tag, "select" | "optgroup") && self_disabled;
        match attr(self.page, node, "aria-disabled").as_deref() {
            Some("true") => next.aria_disabled = true,
            Some("false") => next.aria_disabled = false,
            _ => {}
        }
        ElemStatus {
            role,
            explicit,
            reason,
            no_box,
            next,
        }
    }

    fn escapes_disabled_fieldset(&self, node: NodeId) -> bool {
        let Some(parent) = self.page.parent_node(node) else {
            return false;
        };
        if tag_of(self.page, parent) != "fieldset" || attr(self.page, parent, "disabled").is_none()
        {
            return false;
        }
        self.page
            .child_nodes(parent)
            .into_iter()
            .find(|&child| tag_of(self.page, child) == "legend")
            .is_some_and(|first| first == node)
    }

    fn has_no_box(&self, node: NodeId, tag: &str) -> bool {
        if attr(self.page, node, "hidden").is_some() {
            return true;
        }
        if tag == "input" && input_type(self.page, node) == "hidden" {
            return true;
        }
        if hidden_by_closed_details(self.page, node) {
            return true;
        }
        is_display_none(self.doc, node)
    }
}

impl AxTree {
    fn depth_of(&self, mut index: usize) -> u32 {
        let mut depth = 0;
        while let Some(parent) = self.nodes[index].parent {
            depth += 1;
            index = parent;
        }
        depth
    }

    fn find_by_raw(&self, raw: u32) -> Option<usize> {
        self.nodes
            .iter()
            .position(|node| node.backend_dom_node_id == raw)
    }

    fn subtree_indices(&self, start: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut stack = vec![start];
        while let Some(index) = stack.pop() {
            out.push(index);
            let children = &self.nodes[index].children;
            stack.extend(children.iter().rev().copied());
        }
        out
    }

    fn ancestor_chain(&self, start: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut current = Some(start);
        while let Some(index) = current {
            chain.push(index);
            current = self.nodes[index].parent;
        }
        chain
    }

    fn parent_id_of(&self, index: usize) -> Option<String> {
        match self.nodes[index].parent {
            Some(parent) => Some(self.nodes[parent].ax_id.clone()),
            None if self.root_ax == Some(index) => Some(format!("root-{}", self.frame_id)),
            None => None,
        }
    }

    fn node_json(&self, index: usize) -> Json {
        let node = &self.nodes[index];
        let mut fields = vec![
            ("nodeId", Json::String(node.ax_id.clone())),
            ("ignored", Json::Bool(node.ignored)),
        ];
        if node.ignored {
            let reason = node.ignored_reason.unwrap_or("notRendered");
            fields.push((
                "ignoredReasons",
                Json::Array(vec![json_obj(vec![
                    ("name", Json::String(reason.to_owned())),
                    ("value", bool_value("boolean", true)),
                ])]),
            ));
            fields.push(("role", string_value("internalRole", "none")));
        } else {
            fields.push(("role", string_value(node.role_kind, node.role.clone())));
            if !node.name.is_empty() {
                fields.push(("name", string_value("computedString", node.name.clone())));
            }
            if !node.description.is_empty() {
                fields.push((
                    "description",
                    string_value("computedString", node.description.clone()),
                ));
            }
            if let Some(value) = &node.value {
                fields.push(("value", value.clone()));
            }
            if !node.properties.is_empty() {
                fields.push(("properties", Json::Array(node.properties.clone())));
            }
        }
        fields.push((
            "backendDOMNodeId",
            Json::Number(f64::from(node.backend_dom_node_id)),
        ));
        fields.push(("frameId", Json::String(self.frame_id.clone())));
        if let Some(parent_id) = self.parent_id_of(index) {
            fields.push(("parentId", Json::String(parent_id)));
        }
        if !node.children.is_empty() {
            let child_ids = node
                .children
                .iter()
                .map(|&child| Json::String(self.nodes[child].ax_id.clone()))
                .collect();
            fields.push(("childIds", Json::Array(child_ids)));
        }
        json_obj(fields)
    }

    pub(super) fn root_json(&self) -> Json {
        let child_ids = self
            .root_ax
            .map(|index| vec![Json::String(self.nodes[index].ax_id.clone())])
            .unwrap_or_default();
        json_obj(vec![
            ("nodeId", Json::String(format!("root-{}", self.frame_id))),
            ("ignored", Json::Bool(false)),
            ("role", string_value("internalRole", "RootWebArea")),
            (
                "chromeRole",
                json_obj(vec![
                    ("type", Json::String("internalRole".to_owned())),
                    ("value", Json::Number(ROOT_WEB_AREA_ROLE_ID)),
                ]),
            ),
            ("name", string_value("computedString", self.title.clone())),
            ("value", string_value("string", self.url.clone())),
            (
                "backendDOMNodeId",
                Json::Number(f64::from(self.doc_root_raw)),
            ),
            ("frameId", Json::String(self.frame_id.clone())),
            ("childIds", Json::Array(child_ids)),
            (
                "properties",
                Json::Array(vec![
                    ax_property("url", string_value("string", self.url.clone())),
                    ax_property("focusable", bool_value("booleanOrUndefined", true)),
                ]),
            ),
        ])
    }

    fn matches(&self, index: usize, role: Option<&str>, name: Option<&str>) -> bool {
        let node = &self.nodes[index];
        if node.ignored {
            return false;
        }
        role.is_none_or(|wanted| wanted == node.role)
            && name.is_none_or(|wanted| wanted == node.name)
    }
}

pub(super) fn render_full(tree: &AxTree, params: &Json) -> Json {
    let depth = param_i32(params, "depth").filter(|depth| *depth >= 0);
    let mut nodes = vec![tree.root_json()];
    for index in 0..tree.nodes.len() {
        if depth.is_some_and(|limit| tree.depth_of(index) > limit as u32) {
            continue;
        }
        nodes.push(tree.node_json(index));
    }
    json_obj(vec![("nodes", Json::Array(nodes))])
}

pub(super) fn render_partial(tree: &AxTree, params: &Json) -> Json {
    let Some(start) = param_u32(params, "nodeId").and_then(|raw| tree.find_by_raw(raw)) else {
        return empty_nodes();
    };
    let mut nodes: Vec<Json> = tree
        .subtree_indices(start)
        .into_iter()
        .map(|index| tree.node_json(index))
        .collect();
    if param_bool(params, "fetchRelatives", true) {
        let chain = tree.ancestor_chain(start);
        for &index in chain.iter().skip(1) {
            nodes.push(tree.node_json(index));
        }
        if tree.root_ax == chain.last().copied() {
            nodes.push(tree.root_json());
        }
    }
    json_obj(vec![("nodes", Json::Array(nodes))])
}

pub(super) fn render_ancestors(tree: &AxTree, params: &Json) -> Json {
    let Some(start) = param_u32(params, "nodeId").and_then(|raw| tree.find_by_raw(raw)) else {
        return empty_nodes();
    };
    let chain = tree.ancestor_chain(start);
    let mut nodes: Vec<Json> = chain.iter().map(|&index| tree.node_json(index)).collect();
    if tree.root_ax == chain.last().copied() {
        nodes.push(tree.root_json());
    }
    json_obj(vec![("nodes", Json::Array(nodes))])
}

fn ax_id_param(params: &Json) -> String {
    if let Some(value) = param_str(params, "axId") {
        return value.to_owned();
    }
    match params.get("id") {
        Some(Json::String(value)) => value.clone(),
        Some(Json::Number(value)) => format!("{}", value.trunc() as u64),
        _ => String::new(),
    }
}

pub(super) fn render_children(tree: &AxTree, params: &Json) -> Json {
    let ax_id = ax_id_param(params);
    let mut nodes = Vec::new();
    if ax_id == format!("root-{}", tree.frame_id) {
        if let Some(root_ax) = tree.root_ax {
            nodes.push(tree.node_json(root_ax));
        }
    } else if let Ok(raw) = ax_id.parse::<u32>()
        && let Some(index) = tree.find_by_raw(raw)
    {
        for &child in &tree.nodes[index].children {
            nodes.push(tree.node_json(child));
        }
    }
    json_obj(vec![("nodes", Json::Array(nodes))])
}

pub(super) fn render_query(tree: &AxTree, params: &Json) -> Json {
    let role = param_str(params, "role").filter(|value| !value.is_empty());
    let name = param_str(params, "accessibleName");
    let mut nodes = Vec::new();
    if let Some(raw) = param_u32(params, "nodeId") {
        let Some(start) = tree.find_by_raw(raw) else {
            return empty_nodes();
        };
        for index in tree.subtree_indices(start) {
            if tree.matches(index, role, name) {
                nodes.push(tree.node_json(index));
            }
        }
        return json_obj(vec![("nodes", Json::Array(nodes))]);
    }
    let root_role_ok = role.is_none_or(|wanted| wanted == "RootWebArea");
    let root_name_ok = name.is_none_or(|wanted| wanted == tree.title);
    if root_role_ok && root_name_ok {
        nodes.push(tree.root_json());
    }
    for index in 0..tree.nodes.len() {
        if tree.matches(index, role, name) {
            nodes.push(tree.node_json(index));
        }
    }
    json_obj(vec![("nodes", Json::Array(nodes))])
}

fn push_invalid_property(page: &WavePage, node: NodeId, properties: &mut Vec<Json>) {
    let Some(raw) = attr(page, node, "aria-invalid") else {
        return;
    };
    let token = match raw.trim().to_ascii_lowercase().as_str() {
        "" | "false" => "false",
        "true" => "true",
        "grammar" => "grammar",
        "spelling" => "spelling",
        _ => "true",
    };
    properties.push(ax_property("invalid", string_value("token", token)));
}

fn is_display_none(doc: &Document, node: NodeId) -> bool {
    doc.with_computed_style(node, display_is_none)
        .unwrap_or(false)
}

fn display_is_none(cv: &ComputedValues) -> bool {
    use style::values::specified::box_::{DisplayInside, DisplayOutside};
    let display = *cv.get_box().get_display();
    display.outside() == DisplayOutside::None && display.inside() == DisplayInside::None
}
