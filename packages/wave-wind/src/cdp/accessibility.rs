// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Accessibility tree builder over Wave's live DOM for the Drop-V8 CDP bridge.

use std::collections::HashMap;

use markup5ever::LocalName;
use style::properties::ComputedValues;
use wave_dom::{Document, NodeId};

use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::json::{CdpError, CdpResult, Json, json_obj};

const ROOT_WEB_AREA_ROLE_ID: f64 = 144.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Full,
    Root,
    Partial,
    Children,
    Ancestors,
    Query,
}

impl Method {
    fn parse(raw: Option<&str>) -> Result<Self, CdpError> {
        match raw.unwrap_or("full") {
            "full" => Ok(Self::Full),
            "root" => Ok(Self::Root),
            "partial" => Ok(Self::Partial),
            "children" => Ok(Self::Children),
            "ancestors" => Ok(Self::Ancestors),
            "query" => Ok(Self::Query),
            other => Err(CdpError::new(
                -32602,
                format!("Unknown accessibility method: {other}"),
            )),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Inherited {
    aria_hidden: bool,
    hidden: bool,
    list_depth: usize,
    disabled_fieldsets: u32,
    disabled_choice: bool,
    aria_disabled: bool,
}

struct ElemStatus {
    role: String,
    explicit: bool,
    reason: Option<&'static str>,
    no_box: bool,
    next: Inherited,
}

struct AxNode {
    ax_id: String,
    backend_dom_node_id: u32,
    parent: Option<usize>,
    ignored: bool,
    ignored_reason: Option<&'static str>,
    role: String,
    role_kind: &'static str,
    name: String,
    description: String,
    value: Option<Json>,
    properties: Vec<Json>,
    children: Vec<usize>,
}

struct AxTree {
    frame_id: String,
    title: String,
    url: String,
    doc_root_raw: u32,
    root_ax: Option<usize>,
    nodes: Vec<AxNode>,
}

struct Pending {
    node: NodeId,
    parent: Option<usize>,
    inherited: Inherited,
}

struct Builder<'a> {
    page: &'a WavePage,
    doc: &'a Document,
    url: &'a str,
    label_for: HashMap<String, NodeId>,
    active: Option<NodeId>,
    nodes: Vec<AxNode>,
}

pub(super) fn cdp_accessibility_tree(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let method = Method::parse(param_str(params, "method"))?;
    let frame_id = param_str(params, "frameId").unwrap_or("main");
    let title = param_str(params, "title").unwrap_or("");
    let url = param_str(params, "url").unwrap_or("");
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    page.doc.resolve_styles();
    let tree = build_tree(page, frame_id, title, url);
    Ok(render_reply(&tree, method, params))
}

fn param_str<'a>(params: &'a Json, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Json::as_str)
}

fn param_u32(params: &Json, key: &str) -> Option<u32> {
    params
        .get(key)
        .and_then(Json::as_u32)
        .filter(|value| *value > 0)
}

fn param_i32(params: &Json, key: &str) -> Option<i32> {
    params
        .get(key)
        .and_then(Json::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

fn param_bool(params: &Json, key: &str, default: bool) -> bool {
    params.get(key).and_then(Json::as_bool).unwrap_or(default)
}

fn build_tree(page: &WavePage, frame_id: &str, title: &str, url: &str) -> AxTree {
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
            ax.properties = self.properties(node, &tag, &status.role, inherited);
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

    fn text_from_subtree(&self, node: NodeId, exclude: Option<NodeId>) -> String {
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

    fn referenced_text(&self, value: &str) -> String {
        let parts: Vec<String> = split_js_ws(value)
            .into_iter()
            .filter_map(|id| self.page.get_element_by_id(id))
            .map(|id| self.text_from_subtree(id, None))
            .collect();
        js_trim(&parts.join(" ")).to_owned()
    }

    fn name(&self, node: NodeId, tag: &str) -> String {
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
        let text = self.referenced_text(&ids);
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
        if !matches!(tag, "input" | "textarea" | "select") {
            return None;
        }
        if let Some(label) =
            attr(self.page, node, "id").and_then(|id| self.label_for.get(&id).copied())
        {
            let text = self.text_from_subtree(label, None);
            if !text.is_empty() {
                return Some(text);
            }
        }
        let wrapped = self.wrapping_label(node);
        if !wrapped.is_empty() {
            return Some(wrapped);
        }
        if tag == "select" {
            return None;
        }
        attr(self.page, node, "placeholder").filter(|value| !value.is_empty())
    }

    fn wrapping_label(&self, node: NodeId) -> String {
        let mut parent = self.page.parent_node(node);
        for _ in 0..8 {
            let Some(id) = parent else {
                break;
            };
            if tag_of(self.page, id) == "label" {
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

    fn description(&self, node: NodeId) -> String {
        if let Some(value) = attr(self.page, node, "aria-describedby").filter(|v| !v.is_empty()) {
            let text = self.referenced_text(&value);
            if !text.is_empty() {
                return text;
            }
        }
        attr(self.page, node, "aria-description")
            .map(|value| js_trim(&value).to_owned())
            .unwrap_or_default()
    }

    fn value(&self, node: NodeId, tag: &str) -> Option<Json> {
        if tag == "input" {
            let kind = input_type(self.page, node);
            if matches!(kind.as_str(), "range" | "number") {
                let raw = attr(self.page, node, "value").filter(|value| !value.is_empty());
                if let Some(raw) = raw
                    && let Some(number) = parse_number(&raw)
                {
                    return Some(number_value("number", number));
                }
            } else {
                let live = self.page.input_value(node);
                if !live.is_empty() && !matches!(kind.as_str(), "checkbox" | "radio") {
                    return Some(string_value("string", live));
                }
                if let Some(value) = attr(self.page, node, "value") {
                    return Some(string_value("string", value));
                }
            }
        }
        if tag == "textarea" {
            let live = self.page.input_value(node);
            if !live.is_empty() {
                return Some(string_value("string", live));
            }
            let text = self.text_from_subtree(node, None);
            if !text.is_empty() {
                return Some(string_value("string", text));
            }
        }
        if tag == "select"
            && let Some(label) = self.selected_option_label(node)
        {
            return Some(string_value("string", label));
        }
        if attr(self.page, node, "contenteditable")
            .is_some_and(|value| !value.eq_ignore_ascii_case("false"))
        {
            return Some(string_value("string", self.text_from_subtree(node, None)));
        }
        if let Some(value) = attr(self.page, node, "aria-valuenow")
            .as_deref()
            .and_then(parse_number)
        {
            return Some(number_value("number", value));
        }
        attr(self.page, node, "aria-valuetext")
            .filter(|value| !value.is_empty())
            .map(|value| string_value("string", value))
    }

    fn selected_option_label(&self, node: NodeId) -> Option<String> {
        let mut options = Vec::new();
        for child in self.page.child_nodes(node) {
            match tag_of(self.page, child).as_str() {
                "option" => options.push(child),
                "optgroup" => options.extend(
                    self.page
                        .child_nodes(child)
                        .into_iter()
                        .filter(|&id| tag_of(self.page, id) == "option"),
                ),
                _ => {}
            }
        }
        let chosen = options
            .iter()
            .rev()
            .copied()
            .find(|&id| attr(self.page, id, "selected").is_some())
            .or_else(|| options.first().copied())?;
        let label = attr(self.page, chosen, "label")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| self.text_from_subtree(chosen, None));
        (!label.is_empty()).then_some(label)
    }

    fn properties(&self, node: NodeId, tag: &str, role: &str, inherited: Inherited) -> Vec<Json> {
        let mut raw: Vec<(String, Json)> = Vec::new();
        self.identity_properties(&mut raw, node, tag, role, inherited);
        self.state_properties(&mut raw, node, tag, inherited);
        self.value_properties(&mut raw, node, tag);
        keep_last_of_each(&mut raw);
        raw.into_iter()
            .map(|(name, value)| ax_property(&name, value))
            .collect()
    }

    fn identity_properties(
        &self,
        out: &mut Vec<(String, Json)>,
        node: NodeId,
        tag: &str,
        role: &str,
        inherited: Inherited,
    ) {
        if tag.len() == 2
            && tag.starts_with('h')
            && let Some(level @ b'1'..=b'6') = tag.as_bytes().get(1).copied()
        {
            out.push((
                "level".to_owned(),
                number_value("integer", f64::from(level - b'0')),
            ));
        }
        let aria_level = attr(self.page, node, "aria-level");
        if let Some(level) = aria_level.as_deref().and_then(parse_number) {
            out.push(("level".to_owned(), number_value("integer", level)));
        }
        if role == "listitem" && aria_level.is_none() && inherited.list_depth > 0 {
            out.push((
                "level".to_owned(),
                number_value("integer", inherited.list_depth as f64),
            ));
        }
        if let Some(raw) = self.url_attribute(node, tag, role) {
            let resolved = resolve_url(&raw, self.url);
            out.push(("url".to_owned(), string_value("string", resolved)));
        }
        if self.is_focusable(node, tag, inherited) {
            out.push((
                "focusable".to_owned(),
                bool_value("booleanOrUndefined", true),
            ));
        }
        if self.active == Some(node) {
            out.push(("focused".to_owned(), bool_value("boolean", true)));
        }
        if let Some(key) = attr(self.page, node, "accesskey").filter(|value| !value.is_empty())
            && attr(self.page, node, "aria-keyshortcuts").is_none_or(|value| value.is_empty())
        {
            out.push((
                "keyshortcuts".to_owned(),
                string_value("string", format!("Ctrl+Alt+{key}")),
            ));
        }
    }

    fn url_attribute(&self, node: NodeId, tag: &str, role: &str) -> Option<String> {
        let attribute = match role {
            "link" => "href",
            _ if tag == "img" => "src",
            _ => return None,
        };
        attr(self.page, node, attribute)
    }

    fn is_focusable(&self, node: NodeId, tag: &str, inherited: Inherited) -> bool {
        if inherited.disabled_fieldsets > 0 || attr(self.page, node, "disabled").is_some() {
            return false;
        }
        if attr(self.page, node, "tabindex").is_some() {
            return true;
        }
        if attr(self.page, node, "contenteditable").is_some_and(|value| value != "false") {
            return true;
        }
        match tag {
            "a" | "area" => attr(self.page, node, "href").is_some(),
            "button" | "input" | "select" | "textarea" | "summary" | "iframe" => true,
            "audio" | "video" => attr(self.page, node, "controls").is_some(),
            _ => false,
        }
    }

    fn state_properties(
        &self,
        out: &mut Vec<(String, Json)>,
        node: NodeId,
        tag: &str,
        inherited: Inherited,
    ) {
        for (property, aria) in [
            ("expanded", "aria-expanded"),
            ("disabled", "aria-disabled"),
            ("required", "aria-required"),
            ("readonly", "aria-readonly"),
            ("selected", "aria-selected"),
            ("modal", "aria-modal"),
            ("multiline", "aria-multiline"),
            ("multiselectable", "aria-multiselectable"),
            ("atomic", "aria-atomic"),
            ("busy", "aria-busy"),
        ] {
            match attr(self.page, node, aria).as_deref() {
                Some("true") => out.push((property.to_owned(), bool_value("boolean", true))),
                Some("false") => out.push((property.to_owned(), bool_value("boolean", false))),
                _ => {}
            }
        }
        for (property, aria) in [("checked", "aria-checked"), ("pressed", "aria-pressed")] {
            if let Some(value @ ("true" | "false" | "mixed")) =
                attr(self.page, node, aria).as_deref()
            {
                out.push((property.to_owned(), string_value("tristate", value)));
            }
        }
        if matches!(tag, "input" | "textarea" | "select" | "button") {
            for property in ["disabled", "required", "readonly"] {
                if attr(self.page, node, property).is_some() {
                    out.push((property.to_owned(), bool_value("boolean", true)));
                }
            }
        }
        let inherited_disabled = inherited.disabled_fieldsets > 0
            || (inherited.disabled_choice && matches!(tag, "option" | "optgroup"))
            || inherited.aria_disabled;
        if inherited_disabled && attr(self.page, node, "disabled").is_none() && takes_disabled(tag)
        {
            out.push(("disabled".to_owned(), bool_value("boolean", true)));
        }
        if tag == "input" && matches!(input_type(self.page, node).as_str(), "checkbox" | "radio") {
            let checked = self.page.input_checked(node);
            out.push((
                "checked".to_owned(),
                string_value("tristate", if checked { "true" } else { "false" }),
            ));
        }
        if tag == "option"
            && attr(self.page, node, "aria-selected").is_none()
            && attr(self.page, node, "selected").is_some()
        {
            out.push(("selected".to_owned(), bool_value("boolean", true)));
        }
        if tag == "details" && attr(self.page, node, "open").is_some() {
            out.push(("expanded".to_owned(), bool_value("boolean", true)));
        }
        if let Some(value) = attr(self.page, node, "aria-haspopup")
            .filter(|value| !value.is_empty() && value != "false")
        {
            let token = if value == "true" {
                "menu"
            } else {
                value.as_str()
            };
            out.push(("hasPopup".to_owned(), string_value("token", token)));
        }
    }

    fn value_properties(&self, out: &mut Vec<(String, Json)>, node: NodeId, tag: &str) {
        for (property, aria) in [
            ("keyshortcuts", "aria-keyshortcuts"),
            ("roledescription", "aria-roledescription"),
            ("autocomplete", "aria-autocomplete"),
            ("orientation", "aria-orientation"),
            ("live", "aria-live"),
            ("relevant", "aria-relevant"),
            ("placeholder", "aria-placeholder"),
            ("valuetext", "aria-valuetext"),
        ] {
            if let Some(value) = attr(self.page, node, aria).filter(|value| !value.is_empty()) {
                out.push((property.to_owned(), string_value("string", value)));
            }
        }
        for (property, aria) in [
            ("valuemin", "aria-valuemin"),
            ("valuemax", "aria-valuemax"),
            ("valuenow", "aria-valuenow"),
            ("setsize", "aria-setsize"),
            ("posinset", "aria-posinset"),
            ("colcount", "aria-colcount"),
            ("rowcount", "aria-rowcount"),
            ("colindex", "aria-colindex"),
            ("rowindex", "aria-rowindex"),
            ("colspan", "aria-colspan"),
            ("rowspan", "aria-rowspan"),
        ] {
            if let Some(value) = attr(self.page, node, aria)
                .as_deref()
                .and_then(parse_number)
            {
                out.push((property.to_owned(), number_value("integer", value)));
            }
        }
        if tag == "input" && matches!(input_type(self.page, node).as_str(), "range" | "number") {
            for (property, attribute, aria) in [
                ("valuemin", "min", "aria-valuemin"),
                ("valuemax", "max", "aria-valuemax"),
                ("valuenow", "value", ""),
            ] {
                if !aria.is_empty() && attr(self.page, node, aria).is_some() {
                    continue;
                }
                if let Some(value) = attr(self.page, node, attribute)
                    .as_deref()
                    .and_then(parse_number)
                {
                    out.push((property.to_owned(), number_value("number", value)));
                }
            }
        }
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

    fn root_json(&self) -> Json {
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

fn render_reply(tree: &AxTree, method: Method, params: &Json) -> Json {
    match method {
        Method::Root => json_obj(vec![("node", tree.root_json())]),
        Method::Full => render_full(tree, params),
        Method::Partial => render_partial(tree, params),
        Method::Children => render_children(tree, params),
        Method::Ancestors => render_ancestors(tree, params),
        Method::Query => render_query(tree, params),
    }
}

fn empty_nodes() -> Json {
    json_obj(vec![("nodes", Json::Array(Vec::new()))])
}

fn render_full(tree: &AxTree, params: &Json) -> Json {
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

fn render_partial(tree: &AxTree, params: &Json) -> Json {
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

fn render_ancestors(tree: &AxTree, params: &Json) -> Json {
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

fn render_children(tree: &AxTree, params: &Json) -> Json {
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

fn render_query(tree: &AxTree, params: &Json) -> Json {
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

fn attr(page: &WavePage, node: NodeId, name: &str) -> Option<String> {
    page.get_attribute(node, &LocalName::from(name))
        .map(|(_, value)| value.to_owned())
}

fn tag_of(page: &WavePage, node: NodeId) -> String {
    match page.local_name(node) {
        Some(name) => {
            let text: &str = name.as_ref();
            text.to_ascii_lowercase()
        }
        None => String::new(),
    }
}

fn is_skipped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "noscript" | "template" | "meta" | "link" | "base" | "head" | "title"
    )
}

fn hidden_by_closed_details(page: &WavePage, node: NodeId) -> bool {
    let mut current = node;
    while let Some(parent) = page.parent_node(current) {
        if tag_of(page, parent) == "details" && attr(page, parent, "open").is_none() {
            let summary = page
                .child_nodes(parent)
                .into_iter()
                .find(|&child| page.node_type(child) == 1 && tag_of(page, child) == "summary");
            if summary != Some(current) {
                return true;
            }
        }
        current = parent;
    }
    false
}

fn role_attribute(page: &WavePage, node: NodeId) -> String {
    attr(page, node, "role")
        .and_then(|value| split_js_ws(&value).into_iter().next().map(str::to_owned))
        .unwrap_or_default()
}

fn input_type(page: &WavePage, node: NodeId) -> String {
    attr(page, node, "type")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "text".to_owned())
        .to_ascii_lowercase()
}

fn implicit_role(page: &WavePage, node: NodeId, tag: &str) -> String {
    let role = match tag {
        "a" | "area" => {
            if attr(page, node, "href").is_some() {
                "link"
            } else {
                "generic"
            }
        }
        "article" => "article",
        "aside" => "complementary",
        "blockquote" => "blockquote",
        "body" => "generic",
        "button" | "summary" => "button",
        "caption" => "caption",
        "code" => "code",
        "datalist" => "listbox",
        "del" => "deletion",
        "details" | "fieldset" => "group",
        "dfn" | "dt" => "term",
        "dialog" => "dialog",
        "dd" => "definition",
        "em" => "emphasis",
        "figure" => "figure",
        "footer" => "contentinfo",
        "form" => "form",
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
        "header" => "banner",
        "hr" => "separator",
        "html" => "document",
        "iframe" => "Iframe",
        "img" => {
            if attr(page, node, "alt").as_deref() == Some("") {
                "presentation"
            } else {
                "image"
            }
        }
        "input" => match input_type(page, node).as_str() {
            "button" | "submit" | "reset" | "image" => "button",
            "checkbox" => "checkbox",
            "radio" => "radio",
            "range" => "slider",
            "number" => "spinbutton",
            "search" => "searchbox",
            _ => "textbox",
        },
        "ins" => "insertion",
        "li" => "listitem",
        "main" => "main",
        "mark" => "mark",
        "math" => "math",
        "menu" | "ol" | "ul" => "list",
        "meter" => "meter",
        "nav" => "navigation",
        "option" => "option",
        "output" => "status",
        "p" => "paragraph",
        "progress" => "progressbar",
        "search" => "search",
        "section" => {
            if attr(page, node, "aria-label").is_some()
                || attr(page, node, "aria-labelledby").is_some()
            {
                "region"
            } else {
                "generic"
            }
        }
        "select" => {
            if attr(page, node, "multiple").is_some()
                || attr(page, node, "size")
                    .as_deref()
                    .and_then(parse_number)
                    .is_some_and(|size| size > 1.0)
            {
                "listbox"
            } else {
                "combobox"
            }
        }
        "strong" => "strong",
        "sub" => "subscript",
        "sup" => "superscript",
        "svg" => "graphics-document",
        "table" => "table",
        "textarea" => "textbox",
        "tbody" | "thead" | "tfoot" => "rowgroup",
        "td" => "cell",
        "th" => {
            if attr(page, node, "scope").as_deref() == Some("row") {
                "rowheader"
            } else {
                "columnheader"
            }
        }
        "time" => "time",
        "tr" => "row",
        _ => "generic",
    };
    role.to_owned()
}

fn takes_disabled(tag: &str) -> bool {
    matches!(
        tag,
        "input" | "textarea" | "select" | "button" | "option" | "optgroup" | "fieldset"
    )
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

fn parse_number(raw: &str) -> Option<f64> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn resolve_url(raw: &str, base: &str) -> String {
    let parsed = if base.is_empty() {
        url::Url::parse(raw)
    } else {
        url::Url::parse(base).and_then(|url| url.join(raw))
    };
    parsed
        .map(|url| url.to_string())
        .unwrap_or_else(|_| raw.to_owned())
}

fn is_js_ws(ch: char) -> bool {
    matches!(ch, '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' |
        '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_ws)
}

fn split_js_ws(value: &str) -> Vec<&str> {
    value
        .split(is_js_ws)
        .filter(|part| !part.is_empty())
        .collect()
}

fn collapse(value: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for ch in value.chars() {
        if is_js_ws(ch) {
            space = !out.is_empty();
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(ch);
        }
    }
    out
}

fn string_value(kind: &str, value: impl Into<String>) -> Json {
    json_obj(vec![
        ("type", Json::String(kind.to_owned())),
        ("value", Json::String(value.into())),
    ])
}

fn number_value(kind: &str, value: f64) -> Json {
    json_obj(vec![
        ("type", Json::String(kind.to_owned())),
        ("value", Json::Number(value)),
    ])
}

fn bool_value(kind: &str, value: bool) -> Json {
    json_obj(vec![
        ("type", Json::String(kind.to_owned())),
        ("value", Json::Bool(value)),
    ])
}

fn ax_property(name: &str, value: Json) -> Json {
    json_obj(vec![
        ("name", Json::String(name.to_owned())),
        ("value", value),
    ])
}

fn keep_last_of_each(properties: &mut Vec<(String, Json)>) {
    let mut index = 0;
    while index < properties.len() {
        let duplicate = properties[index + 1..]
            .iter()
            .any(|later| later.0 == properties[index].0);
        if duplicate {
            properties.remove(index);
        } else {
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WaveWindEngine;
    use crate::cdp::dispatch_cdp;

    fn load(html: &str) -> WaveWindEngine {
        let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
        let params = json_obj(vec![("html", Json::String(html.to_owned()))]).to_json_string();
        let response = dispatch_cdp(&mut engine, "Page.setDocumentContent", &params);
        let parsed = super::super::json::parse_json(&response).expect("response");
        assert!(parsed.get("error").is_none(), "setDocumentContent failed");
        engine
    }

    fn tree(engine: &mut WaveWindEngine, method: &str) -> Json {
        let params = json_obj(vec![
            ("method", Json::String(method.to_owned())),
            ("frameId", Json::String("main".to_owned())),
            ("title", Json::String("Test Page".to_owned())),
            ("url", Json::String("https://example.test/".to_owned())),
        ]);
        cdp_accessibility_tree(engine, &params).expect("accessibility tree")
    }

    fn nodes_of(reply: &Json) -> &[Json] {
        match reply.get("nodes") {
            Some(Json::Array(nodes)) => nodes.as_slice(),
            other => panic!("expected nodes array, got {other:?}"),
        }
    }

    fn role_of(node: &Json) -> &str {
        node.get("role")
            .and_then(|role| role.get("value"))
            .and_then(Json::as_str)
            .unwrap_or("")
    }

    fn name_of(node: &Json) -> &str {
        node.get("name")
            .and_then(|name| name.get("value"))
            .and_then(Json::as_str)
            .unwrap_or("")
    }

    fn prop_of<'a>(node: &'a Json, name: &str) -> Option<&'a Json> {
        let Some(Json::Array(props)) = node.get("properties") else {
            return None;
        };
        props
            .iter()
            .find(|prop| prop.get("name").and_then(Json::as_str) == Some(name))
            .and_then(|prop| prop.get("value"))
    }

    fn ignored_reason(node: &Json) -> &str {
        let Some(Json::Array(reasons)) = node.get("ignoredReasons") else {
            return "";
        };
        reasons
            .first()
            .and_then(|reason| reason.get("name"))
            .and_then(Json::as_str)
            .unwrap_or("")
    }

    const PAGE: &str = "<!doctype html><html><head><title>Test Page</title></head><body>\
        <nav aria-label=\"Site\"><a href=\"/docs\">Docs</a></nav>\
        <main><h1>Title</h1><p>Hello</p>\
        <button aria-label=\"Go\">Press</button>\
        <label for=\"email\">Email</label><input id=\"email\" type=\"text\">\
        <label><input id=\"agree\" type=\"checkbox\" checked>Agree</label>\
        <div aria-hidden=\"true\"><span>Secret</span></div>\
        <div id=\"gone\" style=\"display:none\">Hidden</div></main></body></html>";

    #[test]
    fn full_tree_exposes_roles_names_states_and_ignored_nodes() {
        let mut engine = load(PAGE);
        let reply = tree(&mut engine, "full");
        let nodes = nodes_of(&reply);
        let roots: Vec<&Json> = nodes
            .iter()
            .filter(|node| role_of(node) == "RootWebArea")
            .collect();
        assert_eq!(roots.len(), 1);
        assert_eq!(name_of(roots[0]), "Test Page");

        let heading = nodes
            .iter()
            .find(|node| role_of(node) == "heading" && name_of(node) == "Title")
            .expect("heading");
        assert_eq!(
            prop_of(heading, "level")
                .and_then(|value| value.get("value"))
                .and_then(Json::as_f64),
            Some(1.0)
        );
        let button = nodes
            .iter()
            .find(|node| role_of(node) == "button" && name_of(node) == "Go")
            .expect("button");
        assert_eq!(button.get("ignored").and_then(Json::as_bool), Some(false));
        let link = nodes
            .iter()
            .find(|node| role_of(node) == "link" && name_of(node) == "Docs")
            .expect("link");
        assert_eq!(link.get("ignored").and_then(Json::as_bool), Some(false));
        let textbox = nodes
            .iter()
            .find(|node| role_of(node) == "textbox" && name_of(node) == "Email")
            .expect("textbox");
        assert_eq!(
            prop_of(textbox, "focusable")
                .and_then(|value| value.get("value"))
                .and_then(Json::as_bool),
            Some(true)
        );
        let checkbox = nodes
            .iter()
            .find(|node| role_of(node) == "checkbox" && name_of(node) == "Agree")
            .expect("checkbox");
        assert_eq!(
            prop_of(checkbox, "checked")
                .and_then(|value| value.get("value"))
                .and_then(Json::as_str),
            Some("true")
        );
        assert!(
            nodes
                .iter()
                .any(|node| role_of(node) == "navigation" && name_of(node) == "Site")
        );
        assert!(nodes.iter().any(|node| role_of(node) == "main"));

        let aria_hidden = nodes
            .iter()
            .find(|node| ignored_reason(node) == "ariaHiddenElement")
            .expect("aria hidden node");
        assert_eq!(
            aria_hidden.get("ignored").and_then(Json::as_bool),
            Some(true)
        );
        assert_eq!(role_of(aria_hidden), "none");
        assert!(aria_hidden.get("name").is_none());
        assert!(
            nodes
                .iter()
                .any(|node| ignored_reason(node) == "ariaHiddenSubtree")
        );
        let gone = nodes
            .iter()
            .find(|node| ignored_reason(node) == "notRendered")
            .expect("display none node");
        assert_eq!(gone.get("ignored").and_then(Json::as_bool), Some(true));
        assert!(gone.get("childIds").is_none());
        assert!(!nodes.iter().any(|node| name_of(node) == "Hidden"));
        assert!(!nodes.iter().any(|node| name_of(node) == "Secret"));
        assert!(nodes.iter().any(|node| name_of(node) == "Hello"));
    }

    #[test]
    fn root_query_children_partial_and_ancestors_shapes() {
        let mut engine = load(PAGE);
        let root = tree(&mut engine, "root");
        let root_node = root.get("node").expect("root node");
        assert_eq!(role_of(root_node), "RootWebArea");
        let root_children = root_node
            .get("childIds")
            .and_then(|ids| match ids {
                Json::Array(items) => items.first().and_then(Json::as_str),
                _ => None,
            })
            .expect("root child id");

        let params = json_obj(vec![
            ("method", Json::String("children".to_owned())),
            ("axId", Json::String(root_children.to_owned())),
            ("frameId", Json::String("main".to_owned())),
        ]);
        let children = cdp_accessibility_tree(&mut engine, &params).expect("children");
        let child_nodes = nodes_of(&children);
        assert!(!child_nodes.is_empty());

        let params = json_obj(vec![
            ("method", Json::String("query".to_owned())),
            ("role", Json::String("button".to_owned())),
            ("frameId", Json::String("main".to_owned())),
            ("title", Json::String("Test Page".to_owned())),
        ]);
        let query = cdp_accessibility_tree(&mut engine, &params).expect("query");
        let matches = nodes_of(&query);
        assert_eq!(matches.len(), 1);
        assert_eq!(role_of(&matches[0]), "button");
        assert_eq!(name_of(&matches[0]), "Go");

        let button_raw = matches[0]
            .get("backendDOMNodeId")
            .and_then(Json::as_f64)
            .expect("backend id");
        let params = json_obj(vec![
            ("method", Json::String("partial".to_owned())),
            ("nodeId", Json::Number(button_raw)),
            ("fetchRelatives", Json::Bool(true)),
            ("frameId", Json::String("main".to_owned())),
            ("title", Json::String("Test Page".to_owned())),
        ]);
        let partial = cdp_accessibility_tree(&mut engine, &params).expect("partial");
        let partial_nodes = nodes_of(&partial);
        assert_eq!(role_of(&partial_nodes[0]), "button");
        assert!(
            partial_nodes
                .iter()
                .any(|node| role_of(node) == "RootWebArea")
        );
        assert!(partial_nodes.iter().any(|node| role_of(node) == "main"));

        let params = json_obj(vec![
            ("method", Json::String("ancestors".to_owned())),
            ("nodeId", Json::Number(button_raw)),
            ("frameId", Json::String("main".to_owned())),
            ("title", Json::String("Test Page".to_owned())),
        ]);
        let ancestors = cdp_accessibility_tree(&mut engine, &params).expect("ancestors");
        let chain = nodes_of(&ancestors);
        assert_eq!(role_of(&chain[0]), "button");
        assert_eq!(role_of(chain.last().expect("root")), "RootWebArea");
    }

    #[test]
    fn runtime_evaluate_and_properties_keep_unserializable_values() {
        let mut engine = load(PAGE);
        for (expression, expected) in [
            ("-0", "-0"),
            ("NaN", "NaN"),
            ("Infinity", "Infinity"),
            ("-Infinity", "-Infinity"),
            ("123n", "123n"),
        ] {
            let params = json_obj(vec![("expression", Json::String(expression.to_owned()))]);
            let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
            let parsed = super::super::json::parse_json(&response).expect("response");
            let remote = parsed
                .get("result")
                .and_then(|result| result.get("result"))
                .expect("remote");
            assert_eq!(
                remote.get("unserializableValue").and_then(Json::as_str),
                Some(expected),
                "expression {expression}"
            );
            assert!(remote.get("value").is_none(), "expression {expression}");
        }

        let params = json_obj(vec![("expression", Json::String("throw 42".to_owned()))]);
        let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
        let parsed = super::super::json::parse_json(&response).expect("response");
        let exception = parsed
            .get("result")
            .and_then(|result| result.get("exceptionDetails"))
            .and_then(|details| details.get("exception"))
            .expect("exception remote");
        assert_eq!(exception.get("type").and_then(Json::as_str), Some("number"));
        assert_eq!(exception.get("value").and_then(Json::as_f64), Some(42.0));

        let params = json_obj(vec![(
            "expression",
            Json::String("throw \"err-str\"".to_owned()),
        )]);
        let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
        let parsed = super::super::json::parse_json(&response).expect("response");
        let exception = parsed
            .get("result")
            .and_then(|result| result.get("exceptionDetails"))
            .and_then(|details| details.get("exception"))
            .expect("exception remote");
        assert_eq!(exception.get("type").and_then(Json::as_str), Some("string"));
        assert_eq!(
            exception.get("value").and_then(Json::as_str),
            Some("err-str")
        );
    }

    #[test]
    fn runtime_get_properties_reports_descriptors_and_accessors() {
        let mut engine = load(PAGE);
        let expression = concat!(
            "var o = {a: 1};",
            "Object.defineProperty(o, 'hidden', {value: 2, enumerable: false});",
            "Object.defineProperty(o, 'acc', {get: function(){ return 3; }, enumerable: true});",
            "o"
        );
        let params = json_obj(vec![("expression", Json::String(expression.to_owned()))]);
        let response = dispatch_cdp(&mut engine, "Runtime.evaluate", &params.to_json_string());
        let parsed = super::super::json::parse_json(&response).expect("response");
        let object_id = parsed
            .get("result")
            .and_then(|result| result.get("result"))
            .and_then(|remote| remote.get("objectId"))
            .and_then(Json::as_str)
            .expect("objectId")
            .to_owned();
        let params = json_obj(vec![
            ("objectId", Json::String(object_id)),
            ("ownProperties", Json::Bool(true)),
        ]);
        let response = dispatch_cdp(
            &mut engine,
            "Runtime.getProperties",
            &params.to_json_string(),
        );
        let parsed = super::super::json::parse_json(&response).expect("response");
        let Some(Json::Array(props)) = parsed.get("result").and_then(|result| result.get("result"))
        else {
            panic!("expected properties array");
        };
        let names: Vec<&str> = props
            .iter()
            .filter_map(|prop| prop.get("name").and_then(Json::as_str))
            .collect();
        assert!(names.contains(&"a"), "names: {names:?}");
        assert!(names.contains(&"hidden"), "names: {names:?}");
        let hidden = props
            .iter()
            .find(|prop| prop.get("name").and_then(Json::as_str) == Some("hidden"))
            .expect("hidden prop");
        assert_eq!(
            hidden.get("enumerable").and_then(Json::as_bool),
            Some(false)
        );
        let acc = props
            .iter()
            .find(|prop| prop.get("name").and_then(Json::as_str) == Some("acc"))
            .expect("accessor prop");
        assert!(acc.get("get").is_some());
        assert!(acc.get("value").is_none());
    }
}
