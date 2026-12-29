// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! DOM selector queries over a Wave document, matched by Sand.

use std::sync::Arc;

use sand::dom::{DomView, NodeId as SandNodeId};
use sand::limits::StyleLimits;
use sand::selectors::{
    matches_selector as matches_sand_selector, matches_selector_list, parse_selector_list,
    MatchContext, SelectorList,
};

use crate::sand_dom::SandDom;
use crate::simple_query::{is_plain_ident, SimpleQuery};
use crate::{Document, NodeId, NodeKind};

const SELECTOR_CACHE_CAP: usize = 256;
const PARSE_ERROR: &str = "the selector could not be parsed";

/// Parse a selector list for DOM queries.
pub fn try_parse_selector_list(doc: &Document, selector: &str) -> Result<SelectorList, String> {
    let Some(rare) = doc.rare_doc.as_deref() else {
        return parse_selector(selector);
    };
    if let Some(found) = rare.sand_selector_cache.borrow().get(selector) {
        return Ok(found.clone());
    }
    let parsed = parse_selector(selector)?;
    let mut cache = rare.sand_selector_cache.borrow_mut();
    if cache.len() < SELECTOR_CACHE_CAP {
        cache.insert(Arc::from(selector), parsed.clone());
    }
    Ok(parsed)
}

fn parse_selector(selector: &str) -> Result<SelectorList, String> {
    parse_selector_list(selector, &StyleLimits::default()).map_err(|_| PARSE_ERROR.to_owned())
}

/// Parse a selector list against an explicit namespace map.
pub fn try_parse_selector_list_with_namespaces(
    _doc: &Document,
    input: &str,
    default_namespace: Option<&str>,
    prefixes: &[(String, String)],
) -> Result<SelectorList, String> {
    let namespaces = sand::selectors::NamespaceMap::from_declarations(default_namespace, prefixes);
    sand::selectors::parse_selector_list_with_namespaces(
        input,
        &StyleLimits::default(),
        &namespaces,
    )
    .map_err(|_| PARSE_ERROR.to_owned())
}

fn sand_node(node: NodeId) -> SandNodeId {
    SandNodeId(node.index())
}

fn wave_node(doc: &Document, node: SandNodeId) -> Option<NodeId> {
    NodeId::from_parts(node.0, doc.node_slot_generation(node.0)?)
}

/// The context of a query from `scope`. `:host` only means something inside of a shadow tree.
fn query_context(doc: &Document, scope: NodeId) -> MatchContext {
    let is_shadow_root = doc
        .links(scope)
        .is_some_and(|links| links.kind == NodeKind::ShadowRoot);
    let in_shadow_tree = is_shadow_root
        || (doc.has_shadow_roots() && doc.containing_shadow_root_id(scope).is_some());
    MatchContext {
        scope_root: doc.element(scope).map(|_| sand_node(scope)),
        document_sheet: !in_shadow_tree,
        ..MatchContext::default()
    }
}

/// Whether `node` matches `list` for a DOM query; pseudo-element selectors match nothing.
fn matches_list(
    dom: &SandDom<'_>,
    node: SandNodeId,
    list: &SelectorList,
    ctx: &MatchContext,
) -> bool {
    if list
        .selectors
        .iter()
        .all(|sel| sel.pseudo_element.is_none())
    {
        return matches_selector_list(dom, node, list, ctx);
    }
    list.selectors
        .iter()
        .any(|sel| sel.pseudo_element.is_none() && matches_sand_selector(dom, node, sel, ctx))
}

/// The first child a DOM query visits: template contents when scripting, light tree only.
fn query_first_child(doc: &Document, node: NodeId) -> Option<NodeId> {
    let template = doc
        .scripting()
        .then_some(doc.element(node))
        .flatten()
        .filter(|el| el.ns().is_html() && &**doc.tag_name(el) == "template");
    if let Some(contents) = template.and_then(|el| el.template_contents()) {
        return doc.links(contents)?.first_child();
    }
    doc.links(node)?.first_child()
}

fn next_query_node(doc: &Document, node: NodeId, scope: NodeId) -> Option<NodeId> {
    if let Some(child) = query_first_child(doc, node) {
        return Some(child);
    }
    let mut current = node;
    loop {
        if current == scope {
            return None;
        }
        if let Some(sibling) = doc.links(current).and_then(|links| links.next_sibling) {
            return Some(sibling);
        }
        current = doc.links(current)?.parent?;
    }
}

/// Visit `scope`'s descendants in tree order until `visit` returns false.
fn visit_descendants(doc: &Document, scope: NodeId, mut visit: impl FnMut(NodeId) -> bool) {
    let mut current = query_first_child(doc, scope);
    while let Some(node) = current {
        if !visit(node) {
            return;
        }
        current = next_query_node(doc, node, scope);
    }
}

/// Query the first descendant of `scope` matching `selector_list`.
pub fn query_selector_in_raw(
    doc: &Document,
    scope: NodeId,
    selector_list: &SelectorList,
) -> Option<NodeId> {
    let dom = SandDom::new(doc);
    let ctx = query_context(doc, scope);
    let mut found = None;
    visit_descendants(doc, scope, |node| {
        if doc.element(node).is_some() && matches_list(&dom, sand_node(node), selector_list, &ctx) {
            found = Some(node);
            return false;
        }
        true
    });
    found
}

/// Query every descendant of `scope` matching `selector_list`, in tree order.
pub fn query_selector_all_in_raw(
    doc: &Document,
    scope: NodeId,
    selector_list: &SelectorList,
) -> Vec<NodeId> {
    let dom = SandDom::new(doc);
    let ctx = query_context(doc, scope);
    let mut results = Vec::new();
    visit_descendants(doc, scope, |node| {
        if doc.element(node).is_some() && matches_list(&dom, sand_node(node), selector_list, &ctx) {
            results.push(node);
        }
        true
    });
    results
}

/// Whether `node` matches `selector_list`.
pub fn matches_selector_raw(doc: &Document, node: NodeId, selector_list: &SelectorList) -> bool {
    let dom = SandDom::new(doc);
    let ctx = query_context(doc, node);
    let node = sand_node(node);
    if !dom.is_element(node) {
        return false;
    }
    matches_list(&dom, node, selector_list, &ctx)
}

/// Find the closest matching element at or above `node`.
pub fn closest_raw(doc: &Document, node: NodeId, selector_list: &SelectorList) -> Option<NodeId> {
    let dom = SandDom::new(doc);
    let start = sand_node(node);
    if !dom.is_element(start) {
        return None;
    }
    let ctx = query_context(doc, node);
    let mut current = Some(start);
    while let Some(candidate) = current {
        if matches_list(&dom, candidate, selector_list, &ctx) {
            return wave_node(doc, candidate);
        }
        current = dom
            .parent(candidate)
            .filter(|&parent| dom.is_element(parent));
    }
    None
}

/// Find the first element matching a CSS selector list under `scope`.
pub fn query_selector(
    doc: &Document,
    scope: NodeId,
    selector_str: &str,
) -> Result<Option<NodeId>, String> {
    if scope == doc.root() {
        if let Some(id) = plain_id_selector(selector_str) {
            if let Some(found) = doc.query_first_by_id(id) {
                return Ok(found);
            }
        }
    }
    if let Some(query) = SimpleQuery::parse(doc, selector_str) {
        return Ok(query.first(doc, scope));
    }
    let selector_list = try_parse_selector_list(doc, selector_str)?;
    Ok(query_selector_in_raw(doc, scope, &selector_list))
}

/// Find all elements matching a CSS selector list under `scope`.
pub fn query_selector_all(
    doc: &Document,
    scope: NodeId,
    selector_str: &str,
) -> Result<Vec<NodeId>, String> {
    if let Some(query) = SimpleQuery::parse(doc, selector_str) {
        return Ok(query.all(doc, scope));
    }
    let selector_list = try_parse_selector_list(doc, selector_str)?;
    Ok(query_selector_all_in_raw(doc, scope, &selector_list))
}

/// Whether `node` matches `selector_str`.
pub fn matches_selector(doc: &Document, node: NodeId, selector_str: &str) -> Result<bool, String> {
    let selector_list = try_parse_selector_list(doc, selector_str)?;
    Ok(matches_selector_raw(doc, node, &selector_list))
}

fn plain_id_selector(selector: &str) -> Option<&str> {
    selector.strip_prefix('#').filter(|&id| is_plain_ident(id))
}

#[cfg(test)]
mod tests {
    use super::{
        closest_raw, matches_selector, query_selector, query_selector_all, try_parse_selector_list,
    };
    use crate::element::{NamespaceId, ShadowRootMode};
    use crate::stylo_bridge;
    use crate::{Document, NodeId};
    use markup5ever::LocalName;
    use stylo_dom::ElementState;

    const SELECTORS: &[&str] = &[
        "div",
        "div span",
        "div > span",
        "div + p",
        "div ~ p",
        "body div p",
        ".a",
        "#x",
        "div.a",
        "*",
        "DIV",
        ".bar",
        "li:nth-child(2n+1)",
        "li:nth-child(odd)",
        "li:nth-last-child(2)",
        "div:nth-of-type(2)",
        "li:nth-child(2n of .a)",
        ":is(div, p)",
        "div:not(.a)",
        "div:has(> span)",
        "p:has(+ div)",
        ":where(.a, #x)",
        "[data-x]",
        "[data-x=v]",
        "[data-x~=v]",
        "[data-x|=v]",
        "[data-x^=v]",
        "[data-x=v i]",
        "[data-x=v s]",
        ":empty",
        ":root",
        ":scope",
        ":scope > div",
        ":scope div",
        ":checked",
        ":disabled",
        ":hover",
        ":focus",
        "a:link",
        "div::before",
        "p::first-line",
        "",
        "div[",
        "div >",
        ":not(",
        "#1a",
        "a:bogus",
    ];

    fn create(doc: &mut Document, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = doc.create_element(LocalName::from(tag), NamespaceId::Html, None);
        for (name, value) in attrs {
            doc.set_attr(id, LocalName::from(*name), NamespaceId::None, None, value);
        }
        id
    }

    struct Fixture {
        doc: Document,
        scopes: Vec<NodeId>,
    }

    fn fixtures() -> Vec<Fixture> {
        let mut html = Document::from_html(
            "<!doctype html><html><body>\
             <div id=host class=a data-x=v><span class=a><i class=b></i></span>\
             <template><i class=a></i></template></div>\
             <ul><li class=a>1</li><li class=b>2</li><li class=a>3</li></ul>\
             <p class=a data-x=\"v w\"></p><p></p>\
             <input id=in type=checkbox checked disabled>\
             <a href=/x>link</a><svg><circle class=a /></svg>\
             </body></html>",
        );
        let host = html.get_element_by_id("host").expect("host");
        let shadow = html
            .attach_shadow(host, ShadowRootMode::Open)
            .expect("shadow root");
        let inner = create(&mut html, "span", &[("class", "a"), ("data-x", "v")]);
        html.append_child(shadow, inner);
        let input = html.get_element_by_id("in").expect("input");
        html.set_element_state(input, ElementState::CHECKED | ElementState::DISABLED, true);
        html.set_element_state(input, ElementState::HOVER | ElementState::FOCUS, true);

        let mut quirks = Document::from_html(
            "<!doctype html><body><div id=FOO class=Bar data-x=V><p class=bar></p></div>\
             <div id=x class=a><span class=b></span></div></body>",
        );
        quirks.set_quirks_mode(style::context::QuirksMode::Quirks);

        let mut detached = Document::from_html(
            "<!doctype html><body><div id=x class=a><span class=a></span><p></p></div></body>",
        );
        let detached_root = detached.get_element_by_id("x").expect("x");
        detached.detach_node(detached_root);

        vec![
            Fixture {
                doc: html,
                scopes: vec![shadow],
            },
            Fixture {
                doc: quirks,
                scopes: Vec::new(),
            },
            Fixture {
                doc: detached,
                scopes: vec![detached_root],
            },
        ]
    }

    fn connected_nodes(doc: &Document) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![doc.root()];
        while let Some(node) = stack.pop() {
            out.push(node);
            let mut child = doc.links(node).and_then(|links| links.first_child());
            while let Some(id) = child {
                stack.push(id);
                child = doc.links(id).and_then(|links| links.next_sibling);
            }
            let el = doc.element(node);
            if let Some(shadow) = el.and_then(|el| el.shadow_root()) {
                stack.push(shadow);
            }
            if let Some(contents) = el.and_then(|el| el.template_contents()) {
                stack.push(contents);
            }
        }
        out
    }

    #[test]
    fn sand_selector_queries_match_stylo() {
        for fixture in fixtures() {
            let doc = &fixture.doc;
            let nodes = connected_nodes(doc);
            let mut scopes = vec![doc.root()];
            scopes.extend(
                nodes
                    .iter()
                    .copied()
                    .filter(|&id| doc.element(id).is_some()),
            );
            scopes.extend_from_slice(&fixture.scopes);
            for &selector in SELECTORS {
                let stylo_list = stylo_bridge::try_parse_selector_list(doc, selector);
                let sand_list = try_parse_selector_list(doc, selector);
                assert_eq!(stylo_list.is_ok(), sand_list.is_ok(), "parse {selector:?}");
                let (Ok(stylo_list), Ok(sand_list)) = (stylo_list, sand_list) else {
                    continue;
                };
                for &scope in &scopes {
                    assert_eq!(
                        query_selector(doc, scope, selector),
                        stylo_bridge::query_selector(doc, scope, selector),
                        "querySelector {selector:?} scope {scope:?}"
                    );
                    assert_eq!(
                        query_selector_all(doc, scope, selector),
                        stylo_bridge::query_selector_all(doc, scope, selector),
                        "querySelectorAll {selector:?} scope {scope:?}"
                    );
                }
                for &node in &nodes {
                    assert_eq!(
                        matches_selector(doc, node, selector),
                        stylo_bridge::matches_selector(doc, node, selector),
                        "matches {selector:?} node {node:?}"
                    );
                    assert_eq!(
                        closest_raw(doc, node, &sand_list),
                        stylo_bridge::closest_raw(doc, node, &stylo_list),
                        "closest {selector:?} node {node:?}"
                    );
                }
            }
        }
    }
}
