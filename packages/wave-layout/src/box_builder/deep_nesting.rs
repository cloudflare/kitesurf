// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::LayoutEngine;
use wave_dom::Document;
use wave_text::TextContext;

/// The width of a text inside `levels` elements with this `display`.
fn innermost_width(display: &str, levels: usize) -> f32 {
    let open = format!("<div style='display:{display}'>").repeat(levels);
    let mut doc = Document::from_html(&format!("<!doctype html>{open}<i id=z>xyz</i>"));
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    let text = doc
        .query_selector(doc.root(), "#z")
        .expect("valid selector")
        .expect("innermost element");
    engine
        .bounding_client_rect(text)
        .map_or(0.0, |rect| rect.width)
}

/// Test builds need more stack for each level than the wasm.
fn with_large_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(test)
        .expect("thread")
        .join()
        .expect("test");
}

#[test]
fn content_at_the_deepest_level_of_the_parser_has_a_box() {
    with_large_stack(|| {
        for display in ["block", "grid", "inline-block", "table"] {
            let shallow = innermost_width(display, 1);
            assert!(shallow > 0.0);
            assert_eq!(innermost_width(display, 600), shallow, "{display}");
        }
    });
}
