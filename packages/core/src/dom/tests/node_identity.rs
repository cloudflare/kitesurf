// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::dom::cdp::{
    describe_node_identity, identity_tag_table, KNOWN_HTML_TAGS, KNOWN_SVG_TAGS,
    NODE_IDENTITY_BUSY, NODE_IDENTITY_DOCUMENT, NODE_IDENTITY_FALLBACK, NODE_IDENTITY_MISSING,
    NODE_IDENTITY_SHADOW_ROOT, NODE_IDENTITY_TEXT,
};
use crate::DomHandle;
use wave_dom::NodeKind;

const HTML: &str = r##"<!DOCTYPE html>
<html><body id="body">
<div id="div"><span id="span">text</span></div>
<form id="form"></form>
<select id="select"><option>o</option></select>
<input id="input">
<section id="section"></section>
<svg id="svg"><path id="path" d="M0 0"/><clipPath id="clip"></clipPath><a id="svg-a"></a></svg>
<x-card id="custom"></x-card>
<!-- note -->
</body></html>"##;

fn by_id(dom: &DomHandle, id: &str) -> u32 {
    let found = dom.get_element_by_id(id);
    assert!(found >= 0, "element #{id}");
    found as u32
}

fn kind_of(dom: &DomHandle, external: u32) -> Option<NodeKind> {
    let internal = dom.resolve_node_id(external)?;
    let doc = dom.doc.borrow();
    let kind = doc.links(internal).map(|links| links.kind);
    drop(doc);
    kind
}

fn collect_subtree(dom: &DomHandle, id: u32, out: &mut Vec<u32>) {
    out.push(id);
    for child in dom.child_ids(id) {
        collect_subtree(dom, child, out);
    }
}

#[test]
fn known_tag_tables_are_sorted_and_roundtrip_table() {
    assert_eq!(KNOWN_HTML_TAGS.len(), 132);
    assert_eq!(KNOWN_SVG_TAGS.len(), 31);
    assert!(KNOWN_HTML_TAGS.windows(2).all(|w| w[0] < w[1]));
    assert!(KNOWN_SVG_TAGS.windows(2).all(|w| w[0] < w[1]));

    let table = identity_tag_table();
    let (html, svg) = table.split_once('|').expect("separator");
    let html: Vec<&str> = html.split(',').collect();
    let svg: Vec<&str> = svg.split(',').collect();
    assert_eq!(html, KNOWN_HTML_TAGS);
    assert_eq!(svg, KNOWN_SVG_TAGS);
}

#[test]
fn node_identity_code_matches_describe_node_identity() {
    let dom = DomHandle::new(HTML, "https://example.test/");

    let div = by_id(&dom, "div");
    let span = by_id(&dom, "span");
    let form = by_id(&dom, "form");
    let select = by_id(&dom, "select");
    let input = by_id(&dom, "input");
    let section = by_id(&dom, "section");
    let svg = by_id(&dom, "svg");
    let path = by_id(&dom, "path");
    let clip = by_id(&dom, "clip");
    let svg_a = by_id(&dom, "svg-a");
    let custom = by_id(&dom, "custom");
    let body = by_id(&dom, "body");

    let text = dom.child_ids(span)[0];
    let shadow = dom.attach_shadow(div, "open");
    assert!(shadow >= 0, "shadow root attached");
    let shadow = shadow as u32;

    let prefixed = dom.create_element_ns("http://example.test/ns", "p:item");
    assert!(dom.append_child_node(body, prefixed));

    let dropped = dom.create_element("span");
    assert!(dom.drop_node(dropped));

    let mut all = Vec::new();
    collect_subtree(&dom, dom.document_node_id(), &mut all);
    all.push(shadow);
    let doctype = all
        .iter()
        .copied()
        .find(|&id| kind_of(&dom, id) == Some(NodeKind::DocumentType))
        .expect("doctype");
    let comment = all
        .iter()
        .copied()
        .find(|&id| kind_of(&dom, id) == Some(NodeKind::Comment))
        .expect("comment");

    assert_eq!(
        dom.node_identity_code(dom.document_node_id()),
        NODE_IDENTITY_DOCUMENT
    );
    assert_eq!(dom.node_identity_code(shadow), NODE_IDENTITY_SHADOW_ROOT);
    assert_eq!(dom.node_identity_code(text), NODE_IDENTITY_TEXT);
    for id in [
        div, span, form, select, input, section, svg, path, clip, svg_a,
    ] {
        assert!(dom.node_identity_code(id) > 0, "node {id} has a code");
    }
    for id in [custom, prefixed, comment, doctype] {
        assert_eq!(
            dom.node_identity_code(id),
            NODE_IDENTITY_FALLBACK,
            "node {id} falls back"
        );
    }
    assert_eq!(dom.node_identity_code(dropped), NODE_IDENTITY_MISSING);
    assert_eq!(dom.node_identity_code(u32::MAX), NODE_IDENTITY_MISSING);

    let _busy = dom.doc.borrow_mut();
    assert_eq!(dom.node_identity_code(div), NODE_IDENTITY_BUSY);
    drop(_busy);

    let table = dom.identity_tag_table();
    let (html_part, svg_part) = table.split_once('|').expect("separator");
    let html_tags: Vec<&str> = html_part.split(',').collect();
    let svg_tags: Vec<&str> = svg_part.split(',').collect();

    for external in all.into_iter().chain([dropped]) {
        let code = dom.node_identity_code(external);
        if code <= 0 {
            continue;
        }
        let internal = dom.resolve_node_id(external).expect("live node");
        let doc = dom.doc.borrow();
        let info = describe_node_identity(&doc, internal).expect("described");
        drop(doc);
        let (node_type, node_name, local_name, namespace_uri) = if code as usize <= html_tags.len()
        {
            let local = html_tags[code as usize - 1];
            (1u32, local.to_ascii_uppercase(), local.to_string(), None)
        } else {
            let idx = code as usize - html_tags.len() - 1;
            let local = *svg_tags.get(idx).expect("svg tag");
            (
                1u32,
                local.to_string(),
                local.to_string(),
                Some("http://www.w3.org/2000/svg".to_string()),
            )
        };
        assert_eq!(info.node_type, node_type, "node {external} type");
        assert_eq!(info.node_name, node_name, "node {external} name");
        assert_eq!(info.local_name, local_name, "node {external} local name");
        assert_eq!(info.node_value, "", "node {external} value");
        assert_eq!(
            info.namespace_uri, namespace_uri,
            "node {external} namespace"
        );
    }
}
