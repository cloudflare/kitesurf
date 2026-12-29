// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The overflow of the root and of the body belongs to the viewport, not to their boxes.

use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

/// Whether the boxes of `html`, `body` and `#box` cut what is outside of them.
fn clips(css: &str, body: &str) -> [bool; 3] {
    let html = format!("<!doctype html><style>{css}</style><body>{body}</body>");
    let mut doc = Document::from_html(&html);
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    let _ = engine.layout_document(&doc, &mut TextContext::new());
    ["html", "body", "#box"].map(|selector| {
        let found = doc.query_selector(doc.root(), selector).expect("selector");
        let node = found.unwrap_or_else(|| panic!("no {selector}"));
        let tree = engine.fragments();
        let mut pieces = tree.fragments_for_node(node).iter();
        pieces.any(|&id| tree.get(id).is_some_and(|piece| piece.clips_overflow()))
    })
}

const PLACED: &str = "<div id=box style='position:absolute;width:9px;height:9px'></div>";

#[test]
fn the_viewport_takes_the_overflow_of_the_root_and_the_body() {
    for display in ["block", "flex", "grid", "table"] {
        for content in [PLACED.to_string(), format!("text{PLACED}")] {
            let root = format!("html{{overflow:hidden;display:{display}}}");
            assert_eq!(clips(&root, &content), [false; 3], "{root} {content}");
            let body = format!("body{{overflow:hidden;display:{display}}}");
            assert_eq!(clips(&body, &content), [false; 3], "{body} {content}");
        }
    }
}

#[test]
fn a_body_below_a_root_with_overflow_keeps_its_own() {
    for display in ["block", "flex", "grid"] {
        let css = format!("html,body{{overflow:hidden}}body{{display:{display}}}");
        assert_eq!(clips(&css, PLACED), [false, true, false], "{css}");
    }
}

#[test]
fn other_boxes_and_contained_roots_still_cut() {
    let css = "#box{overflow:hidden}";
    assert_eq!(clips(css, PLACED), [false, false, true]);
    let css = "html{overflow:hidden;contain:paint}";
    assert_eq!(clips(css, PLACED), [true, false, false]);
}
