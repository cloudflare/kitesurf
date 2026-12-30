// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylesheet requests through the document gate, including nested CSS `@import`.

use markup5ever::LocalName;
use url::Url;
use wave_dom::NodeId;

use crate::cssom::rule_text::{at_keyword, import_url, split_top_level_rules};
use crate::state::{ApprovedStyle, LinkStyle, PendingStyleLoad, WaveWindState};
use crate::traits::{WaveElement, WaveNode};

pub enum StyleOutcome {
    None,
    LinkLoad(NodeId),
    LinkError(NodeId),
}

fn attr(s: &WaveWindState, node: NodeId, name: &str) -> Option<String> {
    s.page
        .get_attribute(node, &LocalName::from(name))
        .map(|(_, value)| value.to_owned())
}

pub(crate) fn resolve(base: &str, raw: &str) -> Option<String> {
    Url::parse(base)
        .ok()?
        .join(raw)
        .ok()
        .map(|url| url.to_string())
}

fn link_attrs(
    s: &WaveWindState,
    node: NodeId,
) -> Option<(String, Option<String>, Option<String>, &'static str)> {
    let rel = attr(s, node, "rel")?;
    if !rel
        .split_ascii_whitespace()
        .any(|t| t.eq_ignore_ascii_case("stylesheet"))
    {
        return None;
    }
    let href = attr(s, node, "href")?;
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    let url = s
        .resolve_url(href)
        .map(|u| u.to_string())
        .unwrap_or_else(|| href.to_owned());
    let nonce = attr(s, node, "nonce").filter(|v| !v.is_empty());
    let integrity = attr(s, node, "integrity").filter(|v| !v.is_empty());
    let cors = if attr(s, node, "crossorigin").is_some() {
        "cors"
    } else {
        "no-cors"
    };
    Some((url, nonce, integrity, cors))
}

fn next_request_id(s: &mut WaveWindState) -> (u32, String) {
    let id = s.next_resource_load_id + 1;
    s.next_resource_load_id = id;
    (id, format!("style-{id}"))
}

fn push_request(
    s: &mut WaveWindState,
    node_raw: u32,
    url: String,
    kind: &'static str,
    nonce: Option<String>,
    integrity: Option<String>,
    cors_mode: &'static str,
) -> String {
    let (id, request_id) = next_request_id(s);
    s.pending_style_loads.push(PendingStyleLoad {
        id,
        request_id: request_id.clone(),
        node_raw,
        url,
        kind,
        nonce,
        integrity,
        cors_mode,
    });
    request_id
}

fn queue_imports(s: &mut WaveWindState, base: &str, css: &str) {
    for rule in split_top_level_rules(css) {
        if at_keyword(&rule).as_deref() != Some("import") {
            continue;
        }
        let Some(url) = import_url(&rule).and_then(|raw| resolve(base, &raw)) else {
            continue;
        };
        if !s.style_urls.insert(url.clone()) {
            continue;
        }
        let request_id = push_request(s, 0, url.clone(), "style-import", None, None, "no-cors");
        let _ = s.import_requests.insert(url, request_id);
    }
}

fn expand_css(s: &WaveWindState, base: &str, css: &str) -> String {
    let mut out = String::new();
    for rule in split_top_level_rules(css) {
        if at_keyword(&rule).as_deref() == Some("import") {
            if let Some(raw) = import_url(&rule)
                && let Some(url) = resolve(base, &raw)
                && let Some(id) = s.import_requests.get(&url)
                && let Some(approved) = s.approved_styles.get(id)
            {
                out.push_str(&expand_css(s, &url, &approved.css));
                out.push('\n');
            }
            continue;
        }
        out.push_str(&rule);
        out.push('\n');
    }
    out
}

/// Reads approved link bytes or queues the one gate request for the link's current href.
pub fn ensure_link(s: &mut WaveWindState, node: NodeId) -> Option<(String, bool)> {
    let (url, nonce, integrity, cors) = link_attrs(s, node)?;
    if let Some(response) = s.preloaded_resources.get(&url).filter(|r| r.status < 400) {
        let css = String::from_utf8_lossy(&response.body).into_owned();
        s.style_urls.insert(url.clone());
        let _ = s.link_styles.insert(
            node.raw(),
            LinkStyle {
                request_id: None,
                url: url.clone(),
            },
        );
        queue_imports(s, &url, &css);
        return Some((css, true));
    }
    if let Some(entry) = s
        .link_styles
        .get(&node.raw())
        .filter(|entry| entry.url == url)
    {
        return entry
            .request_id
            .as_ref()
            .and_then(|id| s.approved_styles.get(id))
            .map(|approved| (approved.css.clone(), approved.readable));
    }
    s.pending_style_loads
        .retain(|load| !(load.kind == "style-link" && load.node_raw == node.raw()));
    let request_id = push_request(
        s,
        node.raw(),
        url.clone(),
        "style-link",
        nonce,
        integrity,
        cors,
    );
    s.style_urls.insert(url.clone());
    let _ = s.link_styles.insert(
        node.raw(),
        LinkStyle {
            request_id: Some(request_id),
            url,
        },
    );
    None
}

pub fn link_sheet(s: &mut WaveWindState, node: NodeId) -> (String, bool) {
    ensure_link(s, node).unwrap_or_else(|| (String::new(), true))
}

/// Returns an import's approved CSS and readability, queueing it when the parent sheet did not.
pub fn import_sheet(s: &mut WaveWindState, url: &str) -> (String, bool) {
    if let Some(request_id) = s.import_requests.get(url).cloned()
        && let Some(approved) = s.approved_styles.get(&request_id)
    {
        return (approved.css.clone(), approved.readable);
    }
    if s.style_urls.insert(url.to_owned()) {
        let request_id = push_request(s, 0, url.to_owned(), "style-import", None, None, "no-cors");
        let _ = s.import_requests.insert(url.to_owned(), request_id);
    }
    (String::new(), true)
}

/// Applies a link's sheet to layout with its loaded `@import` rules expanded in place.
pub fn apply_link_css(s: &mut WaveWindState, node: NodeId, css: &str) {
    let base = s
        .link_styles
        .get(&node.raw())
        .map(|entry| entry.url.clone())
        .unwrap_or_default();
    let expanded = expand_css(s, &base, css);
    s.page.doc.add_linked_stylesheet(node, &expanded, None);
    s.page.mark_mutated();
}

fn reapply_links(s: &mut WaveWindState) {
    let loaded: Vec<(u32, String)> = s
        .link_styles
        .iter()
        .filter_map(|(raw, entry)| {
            let approved = entry
                .request_id
                .as_ref()
                .and_then(|id| s.approved_styles.get(id))?;
            let node = NodeId::from_raw(*raw)?;
            s.page
                .is_connected(node)
                .then(|| (*raw, approved.css.clone()))
        })
        .collect();
    for (raw, css) in loaded {
        if let Some(node) = NodeId::from_raw(raw) {
            apply_link_css(s, node, &css);
        }
    }
}

/// Applies one gate reply to its pending link or import request.
pub fn deliver_reply(
    s: &mut WaveWindState,
    id: u32,
    request_id: &str,
    ok: bool,
    css: &str,
    readable: bool,
) -> StyleOutcome {
    let index = s
        .pending_style_loads
        .iter()
        .position(|load| load.id == id && (request_id.is_empty() || load.request_id == request_id));
    let Some(index) = index else {
        return StyleOutcome::None;
    };
    let pending = s.pending_style_loads.remove(index);
    if pending.kind == "style-link" {
        let Some(node) = NodeId::from_raw(pending.node_raw) else {
            return StyleOutcome::None;
        };
        let current = s
            .link_styles
            .get(&node.raw())
            .is_some_and(|entry| entry.request_id.as_deref() == Some(pending.request_id.as_str()));
        if !current || !s.page.is_connected(node) {
            return StyleOutcome::None;
        }
        if !ok {
            return StyleOutcome::LinkError(node);
        }
        let _ = s.approved_styles.insert(
            pending.request_id.clone(),
            ApprovedStyle {
                css: css.to_owned(),
                readable,
            },
        );
        queue_imports(s, &pending.url, css);
        apply_link_css(s, node, css);
        return StyleOutcome::LinkLoad(node);
    }
    if s.import_requests.get(&pending.url).map(String::as_str) != Some(pending.request_id.as_str())
    {
        return StyleOutcome::None;
    }
    if ok {
        let _ = s.approved_styles.insert(
            pending.request_id.clone(),
            ApprovedStyle {
                css: css.to_owned(),
                readable,
            },
        );
        queue_imports(s, &pending.url, css);
        reapply_links(s);
    }
    StyleOutcome::None
}
