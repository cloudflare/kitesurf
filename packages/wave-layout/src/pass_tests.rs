// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A pass that changes a small part of a page keeps the work it did for the rest.

use wave_dom::{Document, NodeId};
use wave_text::TextContext;

use crate::fc::inline::{reset_shape_calls, shape_calls};
use crate::incremental_random_tests::compare;
use crate::LayoutEngine;
const PARAGRAPHS: usize = 2200;
const PASSES: usize = 10;
const ADDED: usize = 10;

fn flex_page(paragraphs: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><style>\
         body{display:flex;margin:0} p{margin:0;height:20px}\
         </style></head><body>",
    );
    for i in 0..paragraphs {
        html.push_str(&format!("<p>para {i} some words to shape on a line</p>"));
    }
    html.push_str("</body></html>");
    html
}

fn new_paragraph(doc: &mut Document, index: usize) -> NodeId {
    let p = doc.create_element(
        markup5ever::LocalName::from("p"),
        wave_dom::element::NamespaceId::Html,
        None,
    );
    let text = doc.create_text(&format!("added {index} more words"));
    assert!(doc.append_child(p, text));
    p
}

fn append_paragraphs(doc: &mut Document, body: NodeId, count: usize, first: usize) {
    for i in first..first + count {
        let p = new_paragraph(doc, i);
        assert!(doc.append_child(body, p));
    }
}

fn body_node(doc: &Document) -> NodeId {
    doc.query_selector(doc.root(), "body")
        .expect("valid selector")
        .expect("body")
}

fn paragraphs(doc: &Document) -> Vec<NodeId> {
    doc.query_selector_all(doc.root(), "p")
        .expect("valid selector")
}

fn layout(doc: &mut Document, text: &mut TextContext, engine: &mut LayoutEngine) {
    doc.resolve_styles();
    let _ = engine.layout_document_incremental(doc, text);
}

#[test]
fn appending_to_a_flex_body_keeps_prepared_inline_content() {
    let mut doc = Document::from_html(&flex_page(PARAGRAPHS));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    let body = body_node(&doc);
    let mut shaped = Vec::new();
    let mut kept = Vec::new();
    for pass in 0..PASSES {
        append_paragraphs(&mut doc, body, ADDED, pass * ADDED);
        doc.resolve_styles();
        reset_shape_calls();
        let _ = engine.layout_document_incremental(&mut doc, &mut text);
        shaped.push(shape_calls());
        kept.push(!engine.cache.prepared.is_empty());
    }
    assert!(
        kept.iter().all(|&kept| kept),
        "prepared inline content kept per pass: {kept:?}"
    );
    assert!(
        shaped.iter().all(|&count| count < 100),
        "inline roots shaped per pass: {shaped:?}"
    );
}

fn evicting_page(paragraphs: usize) -> String {
    let mut html = String::from(
        "<!doctype html><html><head><style>\
         body{margin:0} p{margin:0;height:20px}\
         </style></head><body>",
    );
    for i in 0..paragraphs {
        html.push_str(&format!("<p>para {i} some words to shape on a line</p>"));
    }
    html.push_str("</body></html>");
    html
}

#[test]
fn edits_across_a_page_with_evicted_text_match_a_fresh_page() {
    let mut doc = Document::from_html(&evicting_page(400));
    doc.resolve_styles();
    let mut text = TextContext::new();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document_incremental(&mut doc, &mut text);
    assert!(engine.fragments().has_evicted());
    compare(&doc, &engine).expect("initial layout");
    let body = body_node(&doc);
    append_paragraphs(&mut doc, body, 5, 0);
    layout(&mut doc, &mut text, &mut engine);
    compare(&doc, &engine).expect("append");
    let middle = paragraphs(&doc)[200];
    for i in 0..5 {
        let p = new_paragraph(&mut doc, i);
        assert!(doc.insert_before(middle, p));
    }
    layout(&mut doc, &mut text, &mut engine);
    compare(&doc, &engine).expect("insert in the middle");
    for node in paragraphs(&doc)[100..110].to_vec() {
        doc.remove_node(node);
    }
    layout(&mut doc, &mut text, &mut engine);
    compare(&doc, &engine).expect("remove in the middle");
    let taller = paragraphs(&doc)[300];
    let style = markup5ever::LocalName::from("style");
    assert!(doc.set_attr(
        taller,
        style,
        wave_dom::element::NamespaceId::None,
        None,
        "height:200px"
    ));
    layout(&mut doc, &mut text, &mut engine);
    compare(&doc, &engine).expect("height change in the middle");
}
