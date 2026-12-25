// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Accessibility tree builder over Wave's live DOM for the Drop-V8 CDP bridge.

mod names;
mod roles;
mod states;
mod tree;

use std::collections::HashMap;

use markup5ever::LocalName;
use wave_dom::{Document, NodeId};

use crate::traits::{WaveElement, WaveNode, WavePage};

use super::json::{CdpError, CdpResult, Json, json_obj};

use tree::{build_tree, render_ancestors, render_children, render_full, render_partial, render_query};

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

pub(super) fn empty_nodes() -> Json {
    json_obj(vec![("nodes", Json::Array(Vec::new()))])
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

fn parse_number(raw: &str) -> Option<f64> {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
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

#[cfg(test)]
mod tests;
