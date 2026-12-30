// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style sheet enumeration and selector matching queries.

use wave_dom::NodeId;

use crate::state::WaveWindState;
use crate::traits::{WaveDocument, WaveElement, WaveNode, WavePage};

use super::super::dispatch::opt_str;
use super::super::json::{CdpResult, Json, json_obj};
use super::parse::split_top_level;
use super::{MAX_ANCESTOR_STYLE_HOPS, attr_string, node_id_param};

pub(crate) fn cdp_get_ancestor_element_ids(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let state = engine.state.borrow();
    let page = &state.page;
    let mut ids = Vec::new();
    let start = node_id_param(params, "nodeId").filter(|&node| page.doc.links(node).is_some());
    if let Some(mut current) = start {
        collect_ancestor_element_ids(page, &mut current, &mut ids);
    }
    Ok(json_obj(vec![("ancestorIds", Json::Array(ids))]))
}

fn collect_ancestor_element_ids(page: &WavePage, current: &mut NodeId, out: &mut Vec<Json>) {
    for _ in 0..MAX_ANCESTOR_STYLE_HOPS {
        let Some(parent) = page.parent_node(*current) else {
            return;
        };
        let node_type = page.node_type(parent);
        if node_type == 9 {
            return;
        }
        if node_type == 1 {
            out.push(Json::Number(f64::from(parent.raw())));
        }
        *current = parent;
    }
}

pub(crate) fn cdp_match_selector_list(
    engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let Some(selector_text) = opt_str(params, "selectorListText") else {
        return Ok(json_obj(vec![("matches", Json::Array(Vec::new()))]));
    };
    let mut state = engine.state.borrow_mut();
    let page = &mut state.page;
    let mut matches = Vec::new();
    let node = node_id_param(params, "nodeId").filter(|&node| page.doc.links(node).is_some());
    if let Some(node) = node {
        collect_selector_matches(page, node, selector_text, &mut matches);
    }
    Ok(json_obj(vec![("matches", Json::Array(matches))]))
}

fn collect_selector_matches(
    page: &mut WavePage,
    node: NodeId,
    selector_text: &str,
    out: &mut Vec<Json>,
) {
    for (index, part) in split_top_level(selector_text, b',').into_iter().enumerate() {
        let selector = part.trim();
        if selector.is_empty() {
            continue;
        }
        if page.matches(node, selector).unwrap_or(false) {
            out.push(Json::Number(index as f64));
        }
    }
}

// ---------------------------------------------------------------------------
// Style sheet enumeration
// ---------------------------------------------------------------------------

pub(crate) fn cdp_enumerate_style_sheets(
    engine: &mut crate::WaveWindEngine,
    _params: &Json,
) -> CdpResult {
    let mut state = engine.state.borrow_mut();
    let mut sheets = Vec::new();
    push_ua_sheet(&mut sheets);
    push_inline_sheets(&mut state, &mut sheets);
    push_linked_sheets(&mut state, &mut sheets);
    Ok(json_obj(vec![("sheets", Json::Array(sheets))]))
}

fn push_ua_sheet(sheets: &mut Vec<Json>) {
    let text = wave_dom::ua_css::HTML_UA_CSS;
    if text.is_empty() {
        return;
    }
    sheets.push(json_obj(vec![
        ("ownerNodeId", Json::Number(-1.0)),
        ("text", Json::String(text.to_owned())),
        ("isInline", Json::Bool(false)),
        ("origin", Json::String("user-agent".to_owned())),
    ]));
}

fn push_inline_sheets(state: &mut WaveWindState, sheets: &mut Vec<Json>) {
    let root = state.page.document_root();
    let nodes = state.page.get_elements_by_tag_name(root, "style");
    for node in nodes {
        let text = state.page.text_content(node);
        sheets.push(json_obj(vec![
            ("ownerNodeId", Json::Number(f64::from(node.raw()))),
            ("text", Json::String(text)),
            ("isInline", Json::Bool(true)),
        ]));
    }
}

fn stylesheet_link_href(page: &WavePage, node: NodeId) -> Option<String> {
    let rel = attr_string(page, node, "rel")?;
    let tokens: Vec<String> = rel
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    if !tokens.iter().any(|token| token == "stylesheet")
        || tokens.iter().any(|token| token == "alternate")
    {
        return None;
    }
    let href = attr_string(page, node, "href")?;
    (!href.is_empty()).then_some(href)
}

fn push_linked_sheets(state: &mut WaveWindState, sheets: &mut Vec<Json>) {
    let root = state.page.document_root();
    let link_nodes = state.page.get_elements_by_tag_name(root, "link");
    let mut links = Vec::new();
    for node in link_nodes {
        let Some(href) = stylesheet_link_href(&state.page, node) else {
            continue;
        };
        let resolved = state
            .page
            .doc
            .linked_stylesheet_url(node)
            .map(str::to_owned)
            .or_else(|| state.resolve_url(&href).map(|url| url.to_string()));
        if let Some(url) = resolved {
            links.push((node, url));
        }
    }
    for (node, url) in links {
        let fetched = state
            .fetch_resource("GET", &url)
            .filter(|resp| resp.status < 400);
        let (text, cors) = match fetched {
            Some(resp) => (String::from_utf8_lossy(&resp.body).into_owned(), "clean"),
            None => (String::new(), "pending"),
        };
        sheets.push(json_obj(vec![
            ("ownerNodeId", Json::Number(f64::from(node.raw()))),
            ("text", Json::String(text)),
            ("sourceURL", Json::String(url)),
            ("isInline", Json::Bool(false)),
            ("cors", Json::String(cors.to_owned())),
        ]));
    }
}
