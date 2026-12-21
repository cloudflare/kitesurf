// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::during;
use crate::box_tree::BoxTree;
use crate::fragment::FragmentTree;
use crate::style_extract::{BoxStyle, LengthPctAuto};
use crate::{FragmentId, LayoutEngine};
use markup5ever::LocalName;
use wave_dom::element::NamespaceId;
use wave_dom::{Document, NodeId};
use wave_text::TextContext;

const HEAD: &str = "<!doctype html><html><head><style>\
    body { margin: 0; } p { margin: 0; height: 20px; }\
    i { position: absolute; width: 5px; height: 5px; } b { display: inline-block; }\
    .column { display: flex; flex-direction: column; } .rtl { direction: rtl; }\
    </style></head>";

struct Page {
    doc: Document,
    text: TextContext,
    engine: LayoutEngine,
}

impl Page {
    fn new(body: &str) -> Self {
        let mut doc = Document::from_html(&format!("{HEAD}<body>{body}</body></html>"));
        doc.resolve_styles();
        let mut page = Self {
            doc,
            text: TextContext::new(),
            engine: LayoutEngine::new(),
        };
        page.layout();
        page
    }

    fn layout(&mut self) {
        let Self { doc, text, engine } = self;
        let _ = engine.layout_document_incremental(doc, text);
    }

    fn select(&self, selector: &str) -> Vec<NodeId> {
        self.doc
            .query_selector_all(self.doc.root(), selector)
            .expect("valid selector")
    }

    fn move_boxes(&mut self, boxes: &[NodeId], offset: usize) -> usize {
        let doc = &mut self.doc;
        for (index, &node) in boxes.iter().enumerate() {
            let style = format!("left:{}px", index + offset);
            let name = LocalName::from("style");
            assert!(doc.set_attr(node, name, NamespaceId::None, None, &style));
        }
        doc.resolve_styles();
        during(|| self.layout())
    }

    fn assert_matches_fresh_layout(&self, nodes: &[NodeId]) {
        let mut fresh = LayoutEngine::new();
        fresh.set_inline_eviction_enabled(false);
        let _ = fresh.layout_document(&self.doc, &mut TextContext::new());
        for &node in nodes {
            let rect = self.engine.bounding_client_rect(node);
            assert!(rect.is_some(), "{node:?}");
            assert_eq!(rect, fresh.bounding_client_rect(node), "{node:?}");
        }
    }
}

fn is_attached(tree: &FragmentTree, id: FragmentId) -> bool {
    let mut current = id;
    while let Some(parent) = tree.get(current).and_then(|fragment| fragment.parent) {
        if !tree.children(parent).any(|child| child == current) {
            return false;
        }
        current = parent;
    }
    tree.root() == Some(current)
}

#[test]
fn moving_every_absolute_box_looks_at_one_style_for_each() {
    let count = 200;
    let body: String = (0..count)
        .map(|index| format!("<i style='left:{index}px'></i>"))
        .collect();
    let mut page = Page::new(&body);
    let boxes = page.select("i");
    let built = page.engine.boxes().style_count();
    for (offset, label) in [(1000, "new styles"), (0, "built"), (1000, "seen before")] {
        let steps = page.move_boxes(&boxes, offset);
        assert!(steps <= count, "{label}: {steps} steps");
        let styles = page.engine.boxes().style_count();
        assert_eq!(styles, built + count, "{label}: one style per position");
        page.assert_matches_fresh_layout(&boxes);
    }
}

#[test]
fn styles_that_share_a_hash_stay_distinct() {
    let style = |width| BoxStyle {
        width: LengthPctAuto::Px(width),
        ..BoxStyle::default()
    };
    let mut tree = BoxTree::new();
    let first = tree.push_style_hashed(style(1.0), 7);
    let other_hash = tree.push_style_hashed(style(3.0), 8);
    let second = tree.push_style_hashed(style(2.0), 7);
    let _ = tree.push_style_hashed(style(2.0), 7);
    assert_eq!(tree.find_style_with_hash(&style(1.0), 7), Some(first));
    assert_eq!(tree.find_style_with_hash(&style(2.0), 7), Some(second));
    assert_eq!(tree.find_style_with_hash(&style(3.0), 8), Some(other_hash));
    assert_eq!(tree.find_style_with_hash(&style(3.0), 7), None);
    assert_eq!(tree.find_style_with_hash(&style(1.0), 9), None);
    tree.clear();
    assert_eq!(tree.find_style_with_hash(&style(1.0), 7), None);
}

#[test]
fn reshaping_many_paragraphs_costs_one_walk_of_the_page() {
    let spacer = "<div style='height:5000px'></div>";
    let paragraph = "<p>text <b>block</b> <span>more</span></p>";
    let [small, large] = [64, 256].map(|count| {
        let body = format!("{spacer}{}", paragraph.repeat(count));
        let mut page = Page::new(&body);
        page.engine.set_inline_eviction_enabled(false);
        let Page { doc, text, engine } = &mut page;
        let mut reshaped = 0;
        let steps = during(|| reshaped = engine.ensure_visible_inline_shaped(doc, text));
        assert_eq!(reshaped, count, "an inline block goes with its paragraph");
        let blocks = page.select("b");
        let tree = page.engine.fragments();
        for &block in &blocks {
            let label = page.doc.links(block).and_then(|links| links.first_child);
            let shaped = label.and_then(|text| tree.inline_fragment_for_node(text));
            assert!(shaped.is_some_and(|id| is_attached(tree, id)), "{block:?}");
        }
        page.assert_matches_fresh_layout(&page.select("p, b, span"));
        steps
    });
    assert!(small > 0);
    assert!(
        large <= small * 5,
        "4x the paragraphs took {small} -> {large} steps"
    );
}

#[test]
fn first_layout_looks_up_in_proportion_to_the_page() {
    for (name, open, repeated) in [
        ("flex column", "<div class='column'>", "<div>x</div>"),
        ("inline images", "<div>", "<img width='4' height='4'>"),
        (
            "mixed directions",
            "<div class='rtl'>",
            "<span>abc \u{05D0}\u{05D1} 12</span> ",
        ),
    ] {
        let [small, large] = [64, 256].map(|count| {
            let body = format!("{open}{}</div>", repeated.repeat(count));
            during(|| {
                Page::new(&body);
            })
        });
        assert!(small > 0, "{name}: no lookup was counted");
        assert!(
            large <= small * 5,
            "{name}: 4x the boxes took {small} -> {large} steps"
        );
    }
}
