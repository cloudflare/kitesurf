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
