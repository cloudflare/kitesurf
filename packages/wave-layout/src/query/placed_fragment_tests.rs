// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::{lookup_steps, LayoutEngine};
use wave_dom::Document;
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } .in { padding: 3px 0 0 2px; } p { margin: 0; height: 20px; }\
    .turn { transform: rotate(30deg) scale(1.5); transform-origin: 10px 20%; }\
    .near { transform: perspective(10px) translateZ(5px); }\
    </style></head><body>";

fn layout(body: &str) -> LayoutEngine {
    let mut doc = Document::from_html(&format!("{HEAD}{body}</body></html>"));
    doc.resolve_styles();
    let mut engine = LayoutEngine::new();
    engine.layout_document(&doc, &mut TextContext::new());
    engine
}

fn nested(depth: usize, inner: &str) -> String {
    let (open, close) = ("<div class='in'>".repeat(depth), "</div>".repeat(depth));
    format!("{open}{inner}{close}")
}

#[test]
fn placing_every_fragment_visits_each_once_at_any_depth() {
    for depth in [2, 40] {
        let leaves = "<p></p>".repeat(100);
        let engine = layout(&nested(depth, &leaves));
        let tree = engine.fragments();
        let root = tree.root().expect("root fragment");
        let mut placed = Vec::new();
        let steps = lookup_steps::during(|| {
            visit_placed_fragments(tree, root, IDENTITY, |id, _, matrix| {
                placed.push((id, matrix));
                true
            });
        });
        // The root is an `html` box with one `body` around the nested boxes and their leaves.
        // One visit for each of those, whatever the depth, is all the work there is.
        assert_eq!(steps, 1 + depth + 100);
        for (id, matrix) in placed {
            assert_eq!(matrix, composed_transform(tree, id), "{id:?}");
        }
    }
}

#[test]
fn placing_through_transforms_matches_composing_from_each_fragment() {
    let turned = format!("<div class='turn'>{}</div>", nested(6, "<p></p><p></p>"));
    let near = format!("<div class='near'>{turned}</div>");
    let engine = layout(&nested(4, &format!("<p></p>{near}<p class='turn'></p>")));
    let tree = engine.fragments();
    let root = tree.root().expect("root fragment");
    let start = tree.children(root).next().expect("body fragment");
    let start_matrix = composed_transform(tree, start);
    let mut turned = 0;
    visit_placed_fragments(tree, start, start_matrix, |id, _, matrix| {
        let composed = composed_transform(tree, id);
        let close = |(a, b): (&f32, &f32)| (a - b).abs() < 1e-2;
        let same = matrix.iter().zip(&composed).all(close);
        assert!(same, "{id:?}: {matrix:?} vs {composed:?}");
        turned += usize::from(matrix[1] != 0.0);
        true
    });
    assert!(turned > 8, "only {turned} fragments are transformed");
}
